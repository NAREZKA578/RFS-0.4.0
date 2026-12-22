use super::*;
use crate::socket::bind_udp_socket;
use std::sync::atomic::Ordering;
use tracing::{debug, info, warn};

/// Connect retransmit cadence (bug №74).
const CONNECT_RETRY_INTERVAL: Duration = Duration::from_millis(250);
/// Give up waiting for ConnectAccept after this long.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

impl NetClient {
    pub async fn new(config: ClientConfig) -> Result<Self, std::io::Error> {
        let socket = Arc::new(bind_udp_socket(
            config.bind_addr,
            config.connection_config.send_buffer_size,
            config.connection_config.receive_buffer_size,
        )?);
        socket.connect(config.server_addr).await?;
        let (event_tx, event_receiver) = mpsc::channel(CLIENT_EVENT_QUEUE);
        let events_dropped = Arc::new(AtomicU64::new(0));
        let event_sender = EventSink::new(event_tx, events_dropped.clone());
        // The sink owns its own `closed` counter; hand the client a handle to
        // the same one so `event_channel_closed()` and the sink cannot drift.
        let events_closed = event_sender.closed.clone();
        // Bug №172: outbox for the synchronous send entry points.
        // Bug №613: bounded, for the same reason as the server's — an unbounded
        // queue is an OOM waiting for a producer that outruns the writer.
        let (outbox, outbox_rx) = mpsc::channel(CLIENT_OUTBOX_QUEUE_LIMIT);

        let client = Self {
            socket,
            config: config.clone(),
            connection: Arc::new(Mutex::new(None)),
            connection_id: Arc::new(Mutex::new(None)),
            connect_attempt: Arc::new(Mutex::new(None)),
            snapshot_buffer: Arc::new(SnapshotBuffer::new(config.snapshot_history)),
            bandwidth_tracker: Arc::new(BandwidthTracker::new()),
            bandwidth_limiter: Arc::new(BandwidthLimiter::new(config.max_bandwidth_bps)),
            current_tick: Arc::new(Mutex::new(Tick(0))),
            server_tick: Arc::new(Mutex::new(Tick(0))),
            server_time: Arc::new(Mutex::new(0.0)),
            rtt: Arc::new(Mutex::new(Duration::from_millis(100))),
            running: Arc::new(Mutex::new(false)),
            send_handle: Mutex::new(None),
            recv_handle: Mutex::new(None),
            connect_handle: Mutex::new(None),
            event_sender,
            event_receiver: Mutex::new(Some(event_receiver)),
            latest_state: Arc::new(Mutex::new(None)),
            events_dropped,
            events_closed,
            outbox: Mutex::new(Some(outbox)),
            outbox_handle: Mutex::new(None),
            outbox_rx: Mutex::new(Some(outbox_rx)),
            dropped_outbox: Arc::new(AtomicU64::new(0)),
            flush_send_failures: Arc::new(AtomicU64::new(0)),
            input_sequence: Arc::new(Mutex::new(0)),
            pending_inputs: Arc::new(Mutex::new(HashMap::new())),
            last_explicit_input_at: Arc::new(Mutex::new(None)),
            last_acknowledged_tick: Arc::new(Mutex::new(0)),
            entity_states: Arc::new(RwLock::new(HashMap::new())),
            projectile_states: Arc::new(RwLock::new(HashMap::new())),
            last_applied_layer: Arc::new(Mutex::new([0; LAYER_COUNT])),
            applied_delta_count: Arc::new(AtomicU64::new(0)),
            applied_delta_count_by_layer: Arc::new(parking_lot::Mutex::new(vec![
                0u64;
                LAYER_COUNT
            ])),
            base_mismatch_drops: Arc::new(AtomicU64::new(0)),
            base_mismatch_drops_by_layer: Arc::new(parking_lot::Mutex::new(vec![
                0u64;
                LAYER_COUNT
            ])),
            stall_logged: Arc::new(parking_lot::Mutex::new(vec![false; LAYER_COUNT])),
            stale_delta_drops: Arc::new(AtomicU64::new(0)),
            match_id: Arc::new(Mutex::new(None)),
            session_resets: Arc::new(AtomicU64::new(0)),
            stale_full_state_drops: Arc::new(AtomicU64::new(0)),
            resync_requests: ResyncRequestChannel::new(),
            pending_deltas: Arc::new(Mutex::new(PendingLayerDeltas::default())),
            resync_requests_sent: Arc::new(AtomicU64::new(0)),
            map_description: Arc::new(RwLock::new(None)),
            weather: Arc::new(RwLock::new(None)),
            // Bug №700: one secret for the client's whole life; blank means
            // the unsigned dialect, same rule the server applies to its token.
            // Bug №1057: the salts on top of it are per connect attempt.
            wire_keys: Arc::new(Mutex::new(WireKeys::new(
                config
                    .auth_token
                    .as_ref()
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .map(String::into_bytes),
            ))),
            wire_seq: Arc::new(Mutex::new(0)),
            server_replay: Arc::new(Mutex::new(crate::auth::ReplayWindow::default())),
        };

        Ok(client)
    }

    pub fn connect(&self) {
        // connect() is a session boundary, not a restart button: calling it
        // again while a handshake is in flight (or while a connection is
        // live) would mint a second handshake nonce under the live loops and
        // spawn a second receive/send pair.
        // Read one lock at a time: the connect task takes them in the other
        // order (attempt, then running).
        let already_running = *self.running.lock();
        let attempt_in_flight = self.connect_attempt.lock().is_some();
        let connected = self.connection.lock().is_some();
        if attempt_in_flight || (already_running && connected) {
            warn!("connect() ignored: the client is already running; disconnect() first");
            return;
        }
        // A handshake that ended in a timeout or a Reject cleared
        // `connect_attempt` but left `running` set and its send/receive loops
        // parked. Without this teardown the next connect() used to refuse
        // ("already running"), forcing a disconnect() nobody asked for; and
        // if `running` were simply re-set, the parked loops would wake up as a
        // second pair. Abort them and own exactly one pair per attempt.
        if let Some(handle) = self.connect_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.send_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.recv_handle.lock().take() {
            handle.abort();
        }
        // A new session cannot inherit the old Connection: its reliable
        // receive state (hcr/gaps), pending acks, send ledger and fragment
        // assembler all belong to the previous session's sequence spaces. A
        // remote Disconnect deliberately leaves the object in place (its id
        // stays useful as diagnostics), so the session boundary drops it
        // here instead of letting the next accept reuse it.
        *self.connection.lock() = None;
        *self.running.lock() = true;
        *self.connect_attempt.lock() = Some(Instant::now());
        // Bug №1057: connect() is also the key boundary. A fresh handshake
        // nonce and no session key from the previous attempt; the wire
        // sequence may keep counting, but the key it counts under must not
        // be the old connection's.
        self.wire_keys.lock().reset();
        // Bug №1057: the per-layer applied clocks belong to the session that
        // set them. A reconnect starts from whatever full state the new
        // session sends, never from a previous session's (possibly poisoned)
        // high-water marks.
        *self.last_applied_layer.lock() = [0; LAYER_COUNT];
        // Stage I: a connect() call is the client's session boundary. The
        // server's outbound counter belongs to the SERVER instance, not to
        // this client: after a server restart it starts again at 1, and a
        // window left over from the previous instance would reject every
        // handshake datagram before the Challenge could ever be parsed.
        // Reset here (on our own state change), never from an inbound packet.
        self.server_replay.lock().reset();
        // Bug №1065: a new session owns a new tick space; held deltas from the
        // previous one could otherwise match a fresh tick by accident.
        self.pending_deltas.lock().clear_all();
        // A reconnect on the same NetClient must be a fresh session from the
        // event consumer's point of view. `disconnect()` intentionally leaves
        // the last connection id behind (it is still useful as diagnostics),
        // so clear it here; otherwise the next ConnectAccept would see
        // `already == true` and suppress `ClientEvent::Connected` forever.
        *self.connection_id.lock() = None;
        self.start_outbox_writer();
        self.start_receive_loop();
        self.start_send_loop();
        self.send_connect_request();
        info!("NetClient connecting to {}", self.config.server_addr);
    }

    /// Tear the connection down locally.
    ///
    /// Deliberately silent: the caller is the one who asked for it, so it
    /// already knows. Only a *remote* disconnect (a `Disconnect` packet
    /// arriving in the receive loop) emits `ClientEvent::Disconnected`.
    ///
    /// Emitting here as well was tried and reverted — a consumer that treats
    /// `Disconnected` as "the connection is gone" and calls `disconnect()` in
    /// response would receive the event back and could loop. See №245.
    pub fn disconnect(&self, reason: DisconnectReason) {
        *self.running.lock() = false;
        *self.connect_attempt.lock() = None;

        // Bug №68: this datagram used to be spawned and then aborted a
        // microsecond later, so it almost never left and the server only freed
        // the slot via the 10 s timeout. `disconnect` is synchronous, so send
        // it inline with `try_send` — no task to abort, no await needed. UDP
        // only fails this way if the socket buffer is full, and then the
        // outbox fallback still gets it out.
        let session = {
            let mut guard = self.connection.lock();
            guard.take().map(|conn| conn.session())
        };
        // Bug №1057: a farewell handed to the outbox lives in the writer's
        // queue; aborting the writer below would lose exactly the packet the
        // fallback exists to save.
        let mut farewell_queued = false;
        if let Some(session) = session {
            let packet = DisconnectPacket { reason, session };
            match rfs_core::packet::encode(&packet) {
                Ok(payload) => {
                    let Ok(len) = u16::try_from(payload.len()) else {
                        warn!("disconnect: payload too large to frame");
                        return;
                    };
                    let mut header = PacketHeader::new(
                        PacketType::Disconnect,
                        ChannelType::ReliableOrdered,
                        0,
                        0,
                        0,
                        0,
                    );
                    header.payload_size = len;
                    // Bug №732: the header stays a hand-rolled 24 bytes
                    // (`PacketHeader::to_wire`); only the payload switched
                    // to postcard.
                    let head = header.to_wire();
                    // Bug №700: the farewell carries the same auth
                    // block as every datagram, so the server unwraps
                    // it the same way it unwraps the rest.
                    let total = crate::auth::AUTH_WIRE_LEN + HEADER_SIZE + payload.len();
                    if total > MAX_PACKET_SIZE {
                        warn!("disconnect: {total} exceeds the MTU, not sending");
                    } else {
                        let mut packet_bytes = head; // to_wire already owns exact bytes
                        packet_bytes.extend_from_slice(&payload);
                        let seq = {
                            let mut seq = self.wire_seq.lock();
                            *seq = seq.wrapping_add(1);
                            if *seq == 0 {
                                *seq = 1;
                            }
                            *seq
                        };
                        let mut buffer = Vec::with_capacity(total);
                        // The farewell uses the connection's current key; the
                        // server still holds it until it processes this packet.
                        let key = self.wire_keys.lock().send_key(PacketType::Disconnect as u8);
                        crate::auth::seal_key(
                            key.as_ref(),
                            crate::auth::Direction::ClientToServer,
                            seq,
                            &packet_bytes,
                            &mut buffer,
                        );
                        match self.socket.try_send(&buffer) {
                            Ok(n) => {
                                self.bandwidth_tracker.record_sent(n);
                            }
                            Err(e) => {
                                // Buffer full or socket closing: fall
                                // back to the ordered outbox.
                                warn!("disconnect: try_send failed ({e}), queueing");
                                farewell_queued = self.enqueue(header, payload);
                            }
                        }
                    }
                }
                Err(e) => warn!("disconnect: serialize failed: {e}"),
            }
        }

        if let Some(handle) = self.connect_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.send_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.recv_handle.lock().take() {
            handle.abort();
        }
        if abort_writer_after_disconnect(farewell_queued) {
            if let Some(handle) = self.outbox_handle.lock().take() {
                handle.abort();
            }
        } else {
            // Leave the writer alive to drain the farewell; it exits on its
            // own once the queue is closed and empty. A following connect()
            // mints a fresh queue and writer (bug №1064), and overwriting the
            // handle detaches this one without aborting it.
            debug!("disconnect: farewell queued, letting the outbox writer drain it");
        }
        // Bug №1064: the queue is closed until the next connect() mints a
        // fresh one. Buffered items (the farewell) are still delivered to the
        // writer after the sender is dropped.
        *self.outbox.lock() = None;

        info!("NetClient disconnected");
    }

    fn send_connect_request(&self) {
        // One client_id per connect() call; the packet is re-sent until the
        // server answers (bug №74: a single lost Connect hung bots forever).
        // Bug №1057: the handshake nonce and the ephemeral public key are
        // fixed for the whole connect() attempt and every retry carries the
        // same ones, so the server's answer stays openable even when a retry
        // crosses it on the wire.
        let (client_nonce, client_pubkey) = {
            let keys = self.wire_keys.lock();
            (keys.client_nonce, keys.public)
        };
        let packet = ConnectPacket {
            client_id: Uuid::new_v4(),
            protocol_version: PROTOCOL_VERSION,
            player_name: self.config.player_name.clone(),
            build_version: self.config.build_version.clone(),
            client_nonce,
            client_pubkey,
        };

        let header = PacketHeader::new(
            PacketType::Connect,
            ChannelType::ReliableOrdered,
            0,
            0,
            0,
            0,
        );

        let socket = self.socket.clone();
        let bandwidth = self.bandwidth_tracker.clone();
        let limiter = self.bandwidth_limiter.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        let attempt = self.connect_attempt.clone();
        let running = self.running.clone();
        let event_sender = self.event_sender.clone();
        // Bug №700: the Connect itself travels signed.
        let wire_keys = self.wire_keys.clone();
        let wire_seq = self.wire_seq.clone();
        let flush_send_failures = self.flush_send_failures.clone();
        let handle = tokio::spawn(async move {
            let mut first = true;
            loop {
                if attempt.lock().is_none() {
                    break; // Accept, Reject, timeout or disconnect.
                }
                if !first {
                    tokio::time::sleep(CONNECT_RETRY_INTERVAL).await;
                    if attempt.lock().is_none() || !*running.lock() {
                        break;
                    }
                }
                first = false;
                if attempt.lock().map(|t| t.elapsed()).unwrap_or_default() > CONNECT_TIMEOUT {
                    *attempt.lock() = None;
                    event_sender
                        .send_critical(ClientEvent::Error {
                            error: "connect timeout: no ConnectAccept".into(),
                        })
                        .await;
                    break;
                }
                match Self::send_packet_static(
                    &socket,
                    &bandwidth,
                    &limiter,
                    limit_enabled,
                    &header,
                    &packet,
                    &wire_keys,
                    &wire_seq,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
        });
        // Bug №1057: own the task. disconnect() aborts it, so a following
        // connect() cannot wake it up with a fresh `running`/`attempt` and
        // have it send its old nonce and public key under the new key state.
        *self.connect_handle.lock() = Some(handle);
    }
}
