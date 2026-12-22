use super::*;
use crate::connection::{
    channel_from_u8, smooth_rtt, ConnectionError, ConnectionState, ReliableArrival, SESSION_UNSET,
};
use std::sync::atomic::Ordering;
use tracing::{debug, warn};

impl NetClient {
    // The per-connection shared state is passed explicitly rather than
    // bundled into a context struct, to keep the borrow scopes of the
    // individual locks narrow and obvious at each use site.
    #[allow(clippy::too_many_arguments)]
    /// Bug №698 / Stage I: one storage path for the direct and the fragmented
    /// MapDescription. Large maps are fragmented by the server; dropping them
    /// in the reassembly arm left a connected client with no world at all.
    pub(super) fn store_map_description(
        bytes: &[u8],
        map_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
    ) -> Result<(), ConnectionError> {
        // Bug №1057: the map is fragmented like a full state and may reach
        // MAX_REASSEMBLED_SIZE on the server. Keeping the 1 MiB generic cap
        // here silently dropped every map larger than that even though the
        // reassembly arm had accepted it.
        let packet: MapDescriptionPacket =
            deserialize_capped(bytes, crate::fragment::MAX_REASSEMBLED_SIZE as u64)?;
        *map_description.write() = Some(rfs_core::world::MapDescription {
            name: packet.name,
            bounds_min: packet.bounds_min,
            bounds_max: packet.bounds_max,
            obstacles: packet.obstacles,
        });
        Ok(())
    }

    /// Stage III / 6.4: the single storage path for the server's Weather state.
    /// Weather is a few bytes and is never fragmented; the derived fields
    /// (visibility above all) are ALWAYS recomputed here — the wire is
    /// untrusted, and two clients must not draw different horizons from the
    /// same packet.
    pub(super) fn store_weather(
        bytes: &[u8],
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
    ) -> Result<(), ConnectionError> {
        let packet: WeatherPacket = deserialize_limited(bytes)?;
        *weather.write() = Some(packet.weather.sanitized());
        Ok(())
    }

    /// Stage I: the identity pre-check shared by the echo-carrying inbound
    /// types. It must be called before ANY header bookkeeping: a stale
    /// Disconnect or a stranger's HeartbeatAck may not move our remote ACK,
    /// reliable high-water mark or send ledgers just because its branch later
    /// refuses to act on the payload.
    pub(super) fn session_echo_matches(
        packet_type: PacketType,
        payload: &[u8],
        expected: Option<u128>,
    ) -> bool {
        match packet_type {
            PacketType::Disconnect => deserialize_limited::<DisconnectPacket>(payload)
                .is_ok_and(|packet| Some(packet.session) == expected),
            PacketType::Heartbeat | PacketType::HeartbeatAck => {
                deserialize_limited::<HeartbeatPacket>(payload)
                    .is_ok_and(|packet| Some(packet.session) == expected)
            }
            // ConnectAccept establishes the session; other types carry no
            // echo to verify, so they are not gated here.
            _ => true,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_received_packet(
        socket: &Arc<UdpSocket>,
        connection: &Arc<Mutex<Option<Connection>>>,
        connection_id: &Arc<Mutex<Option<u32>>>,
        config: &ClientConfig,
        snapshot_buffer: &Arc<SnapshotBuffer>,
        event_sender: &EventSink,
        latest_state: &Arc<Mutex<Option<ClientEvent>>>,
        current_tick: &Arc<Mutex<Tick>>,
        server_tick: &Arc<Mutex<Tick>>,
        server_time: &Arc<Mutex<f64>>,
        rtt: &Arc<Mutex<Duration>>,
        pending_inputs: &Arc<Mutex<HashMap<u32, InputPacket>>>,
        last_ack_tick: &Arc<Mutex<u32>>,
        entity_states: &Arc<RwLock<HashMap<EntityId, EntitySnapshot>>>,
        projectile_states: &Arc<RwLock<HashMap<EntityId, ProjectileSnapshot>>>,
        last_applied_layer: &Arc<Mutex<[u64; LAYER_COUNT]>>,
        // Bug №175: the honest delivery counter. The `latest_state` slot
        // coalesces, so it cannot measure how much arrived.
        applied_delta_count: &Arc<AtomicU64>,
        applied_delta_count_by_layer: &Arc<parking_lot::Mutex<Vec<u64>>>,
        base_mismatch_drops: &Arc<AtomicU64>,
        base_mismatch_drops_by_layer: &Arc<parking_lot::Mutex<Vec<u64>>>,
        stall_logged: &Arc<parking_lot::Mutex<Vec<bool>>>,
        stale_delta_drops: &Arc<AtomicU64>,
        // Bug №636: the session this connection belongs to, and how many times
        // the applied world has been thrown away for a new one.
        match_id: &Arc<Mutex<Option<Uuid>>>,
        session_resets: &Arc<AtomicU64>,
        // Bug №636: same accounting for the full-state twin of the stale-delta
        // guard below.
        stale_full_state_drops: &Arc<AtomicU64>,
        // Bug №267 (A): the apply site arms a layer's resync request here; the
        // receive loop drains and wires it out.
        resync_requests: &ResyncRequestChannel,
        // Bug №1065: the per-layer reorder buffer the apply site drains.
        pending_deltas: &Arc<Mutex<PendingLayerDeltas>>,
        resync_requests_sent: &Arc<AtomicU64>,
        // Bug №698: where the world's static description is stored.
        map_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: where the match weather is stored.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
        running: &Arc<Mutex<bool>>,
        bandwidth: &BandwidthTracker,
        // Bug №169: the HeartbeatAck answer leaves through the limiter too.
        limiter: &BandwidthLimiter,
        limit_enabled: bool,
        connect_attempt: &Arc<Mutex<Option<Instant>>>,
        // Bug №700: the seal on the answers (HeartbeatAck, resync request)
        // and the counter it consumes. Bug №1057: the whole key state, since
        // ConnectAccept installs the session key here.
        wire_keys: &Arc<Mutex<WireKeys>>,
        wire_seq: &Arc<Mutex<u64>>,
        flush_send_failures: &Arc<AtomicU64>,
        data: &[u8],
    ) -> Result<(), ConnectionError> {
        if data.len() < HEADER_SIZE {
            // Bug №89: a short datagram is NOT "too large" — use the variant
            // with matching semantics so error handling keys off the right one.
            return Err(ConnectionError::PacketTooSmall(data.len(), HEADER_SIZE));
        }

        let (header, payload) = deserialize_packet(data)?;

        let packet_type = match PacketType::from_u8(header.packet_type) {
            Some(packet_type) => packet_type,
            None => return Err(ConnectionError::InvalidPacketType(header.packet_type)),
        };

        // Stage I: identity first, bookkeeping second. See the helper's doc.
        let expected_session = connection.lock().as_ref().map(|conn| conn.session());
        if !Self::session_echo_matches(packet_type, payload, expected_session) {
            return Ok(());
        }

        // Bug №77: keep the peer connection's view of the server sequence so
        // outbound headers (Input, Heartbeat) carry a real ack and the server
        // can GC its reliable queue instead of pinning it at the window cap.
        // Bug №167: also feed the reliable tracker, otherwise our own outbound
        // acks would keep claiming the last-seen sequence and the server could
        // never retire anything.
        // Bug №215: the verdict is kept — the dispatch below gates reliable
        // payloads on it (see the CommandAck branch).
        let reliable_arrival: Option<ReliableArrival> = {
            let guard = connection.lock();
            if let Some(conn) = guard.as_ref() {
                conn.record_remote(header.sequence, header.ack, header.ack_bitfield);
                conn.track_received_reliable(header.sequence, channel_from_u8(header.channel))
            } else {
                None
            }
        };

        match packet_type {
            PacketType::ConnectChallenge => {
                // Bug №216: the handshake the server expects before any
                // registration. The answer must not wait for the connect
                // loop's next retry — the loop only ever re-sends Connect,
                // and the server would keep re-challenging; send Confirm
                // straight from here through the same signed send path.
                let challenge: ConnectChallengePacket = deserialize_limited(payload)?;
                // Bug №1057: answer only the Challenge of the attempt this
                // client is actually running. A Challenge for another nonce
                // (a replayed Connect aimed at this address) or one arriving
                // after the Accept must not produce a Confirm: the server
                // would admit it under a root this client never adopted.
                // Bug №1057 (item 1.2): the server's ephemeral public key
                // closes the exchange; the Confirm below is sealed with the
                // handshake key that falls out of it.
                let accepted = {
                    let mut keys = wire_keys.lock();
                    keys.client_nonce == challenge.client_nonce
                        && keys.set_challenge(challenge.server_pubkey, challenge.nonce)
                };
                if !accepted {
                    debug!(
                        "ignoring ConnectChallenge that does not belong to this attempt \
                         (already accepted or a different client nonce)"
                    );
                    return Ok(());
                }
                let confirm = ConnectConfirmPacket {
                    nonce: challenge.nonce,
                };
                let confirm_header = PacketHeader::new(
                    PacketType::ConnectConfirm,
                    ChannelType::ReliableOrdered,
                    0,
                    0,
                    0,
                    0,
                );
                match Self::send_packet_static(
                    socket,
                    bandwidth,
                    limiter,
                    limit_enabled,
                    &confirm_header,
                    &confirm,
                    wire_keys,
                    wire_seq,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("ConnectConfirm send not admitted");
                    }
                    Err(e) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("ConnectConfirm send failed: {e}");
                    }
                }
            }
            PacketType::ConnectAccept => {
                let accept: ConnectAcceptPacket = deserialize_limited(payload)?;
                // Bug №1057: the accept names the session, so from this point
                // every datagram of this connection uses the session key. It
                // is installed before the rest of the accept is applied, so
                // the packets that follow it (map, weather, state) open on
                // the next receive iteration.
                wire_keys.lock().set_session(accept.session);
                // Duplicate Accept (we retried, both got answered): refresh
                // state but emit Connected only once per session.
                let already = connection_id.lock().is_some();

                // Scoped so the guard is dropped before the `.await` below —
                // a parking_lot guard is not `Send` and the receive loop is
                // spawned with `tokio::spawn`.
                {
                    let mut conn_guard = connection.lock();
                    let fresh = conn_guard.is_none();
                    let conn = conn_guard.take().unwrap_or_else(|| {
                        Connection::new(
                            accept.assigned_client_id,
                            config.server_addr,
                            config.connection_config.clone(),
                        )
                    });
                    conn.set_state(ConnectionState::Connected);
                    conn.set_client_id(Some(accept.assigned_client_id));
                    // Bug №216: the accept is the ONLY courier of the session
                    // number. From here on, every Heartbeat/Input/Command we
                    // send carries it, and the server refuses those that do
                    // not echo what it minted for this connection.
                    conn.set_session(accept.session);
                    if fresh {
                        // Bug №1057: the Accept is the first reliable packet
                        // and it arrives before the Connection exists, so the
                        // tracking at the top of this function had nothing to
                        // record it on. Without this its sequence stayed an
                        // eternal hole: hcr never moved and every later
                        // reliable packet looked out of order.
                        conn.record_remote(header.sequence, header.ack, header.ack_bitfield);
                        conn.track_received_reliable(
                            header.sequence,
                            channel_from_u8(header.channel),
                        );
                    }
                    *conn_guard = Some(conn);
                }

                // Bug №636: the accept names a session; a change of session
                // discards everything tied to the old world. Detect this before
                // touching the world clock so a duplicate Accept for the same
                // session cannot rewind it (№944), while a new session can set
                // its own starting tick.
                let session_changed = {
                    let mut slot = match_id.lock();
                    let changed = !matches!(slot.as_ref(), Some(prev) if prev == &accept.match_id);
                    if changed {
                        *slot = Some(accept.match_id);
                    }
                    changed
                };

                // Bug №944: a duplicate ConnectAccept for the same session must
                // not rewind the world clock. On a new session the world is
                // reset below, so taking the accept's tick/time is correct even
                // if it is numerically lower than the previous session's clock.
                if session_changed {
                    *server_tick.lock() = Tick(accept.server_tick);
                    *server_time.lock() = accept.server_time;
                } else {
                    let mut current_tick = server_tick.lock();
                    let mut current_time = server_time.lock();
                    advance_world_clock(
                        &mut current_tick,
                        &mut current_time,
                        accept.server_tick,
                        accept.server_time,
                    );
                }
                *connection_id.lock() = Some(accept.assigned_client_id);
                *connect_attempt.lock() = None;
                // Bug №82: a fresh session owns a fresh tick space — never keep
                // stale pending inputs the new server cannot ack.
                pending_inputs.lock().clear();
                *last_ack_tick.lock() = 0;
                if session_changed {
                    *last_applied_layer.lock() = [0; LAYER_COUNT];
                    entity_states.write().clear();
                    projectile_states.write().clear();
                    snapshot_buffer.reset();
                    *latest_state.lock() = None;
                    // Per-session diagnostics reset with the world they
                    // measured, otherwise the next session starts with a
                    // "stalled" latch it never earned.
                    stall_logged.lock().iter_mut().for_each(|f| *f = false);
                    applied_delta_count.store(0, Ordering::Relaxed);
                    applied_delta_count_by_layer.lock().fill(0);
                    base_mismatch_drops.store(0, Ordering::Relaxed);
                    base_mismatch_drops_by_layer.lock().fill(0);
                    stale_delta_drops.store(0, Ordering::Relaxed);
                    stale_full_state_drops.store(0, Ordering::Relaxed);
                    // Bug №636: the discard is observable, not just counted —
                    // exactly the kind of event that must not happen silently.
                    warn!(
                        "match_id changed to {}: discarded the previous session's applied world",
                        accept.match_id
                    );
                    session_resets.fetch_add(1, Ordering::Relaxed);
                }

                if !already {
                    event_sender
                        .send_critical(ClientEvent::Connected {
                            connection_id: accept.assigned_client_id,
                            server_tick: accept.server_tick,
                            match_id: accept.match_id,
                        })
                        .await;
                }
            }
            PacketType::ConnectReject => {
                let reject: ConnectRejectPacket = deserialize_limited(payload)?;
                *connect_attempt.lock() = None;
                event_sender
                    .send_critical(ClientEvent::ConnectionFailed {
                        reason: reject.reason,
                    })
                    .await;
            }
            PacketType::Disconnect => {
                let disconnect: DisconnectPacket = deserialize_limited(payload)?;
                let session_matches = connection
                    .lock()
                    .as_ref()
                    .is_some_and(|conn| conn.session() == disconnect.session);
                if !session_matches {
                    return Ok(());
                }
                *running.lock() = false;
                if let Some(conn) = connection.lock().as_ref() {
                    conn.set_state(ConnectionState::Disconnected);
                }
                event_sender
                    .send_critical(ClientEvent::Disconnected {
                        reason: disconnect.reason,
                    })
                    .await;
            }
            PacketType::Heartbeat => {
                let hb: HeartbeatPacket = deserialize_limited(payload)?;
                // Bug №216: only the accept carries the session, and the
                // accept went to the claimed socket's listener alone — a
                // beat that echoes a stranger's session is part of a spoof,
                // not of the game; answering it would confirm liveness.
                let known = connection.lock().as_ref().map(|conn| conn.session());
                if !known.is_some_and(|known| known == hb.session) {
                    return Ok(());
                }
                // The server pings us to measure ITS RTT on our ack — no send
                // stamp exists here, so we measure nothing and just answer.
                // Bug №176: this used to go out with sequence 0 and an empty
                // bitfield, so the server's own ack bookkeeping learned
                // nothing from our answers. Bug №167: carry the real SACK
                // state, and a real sequence, like every other send site.
                // Bug №992: a heartbeat ack is liveness, not state — it is not
                // mirrored into a retransmit ledger, so declaring it reliable
                // made the server track a sequence this client would never
                // resend. It goes unreliable, exactly like `InputAck`.
                let (ack, ack_bitfield, ack_seq, session) = {
                    let guard = connection.lock();
                    match guard.as_ref() {
                        Some(conn) => {
                            let (a, b) = conn.ack_info();
                            (
                                a,
                                b,
                                conn.next_sequence(ChannelType::UnreliableSequenced),
                                conn.session(),
                            )
                        }
                        None => (0, 0, 0, SESSION_UNSET),
                    }
                };
                let ack_header = PacketHeader::new(
                    PacketType::HeartbeatAck,
                    ChannelType::UnreliableSequenced,
                    ack_seq,
                    ack,
                    ack_bitfield,
                    0,
                );
                let ack_packet = HeartbeatPacket {
                    // Echo the server's token so ITS round-trip sample can
                    // name the send this answers.
                    client_time: hb.client_time,
                    server_time: 0.0,
                    // Bug №216: echo the session so the server can tell a
                    // real answer from a spoofed one.
                    session,
                };
                match Self::send_packet_static(
                    socket,
                    bandwidth,
                    limiter,
                    limit_enabled,
                    &ack_header,
                    &ack_packet,
                    // Bug №700: the answer is sealed like everything else.
                    wire_keys,
                    wire_seq,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) | Err(_) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            PacketType::HeartbeatAck => {
                // Bug №216: the ack carries the session the beat asked for; an
                // ack from a stranger's session would only drag RTT toward
                // wrong numbers, so it is refused before it moves anything.
                let ack: HeartbeatPacket = deserialize_limited(payload)?;
                let known = connection.lock().as_ref().map(|conn| conn.session());
                if !known.is_some_and(|known| known == ack.session) {
                    return Ok(());
                }
                // The ack echoes the token of the send it answers; resolve it
                // against that send. The old code measured from "the last
                // heartbeat", so a retransmitted beat added a whole RTO to the
                // sample. No nested lock: conn and rtt are distinct.
                let sample = connection
                    .lock()
                    .as_ref()
                    .and_then(|conn| conn.resolve_heartbeat(ack.client_time));
                if let Some(sample) = sample {
                    // Read under the lock, send outside it — the guard is not
                    // `Send` and must not live across an await point.
                    let smoothed = {
                        let mut current = rtt.lock();
                        // Bug №176: clamp the sample — see `smooth_rtt`.
                        *current = smooth_rtt(*current, sample);
                        *current
                    };
                    event_sender
                        .send_critical(ClientEvent::RttUpdate { rtt: smoothed })
                        .await;
                }
            }
            PacketType::State | PacketType::StateDelta | PacketType::StateFull => {
                Self::process_state_packet(
                    packet_type,
                    payload,
                    snapshot_buffer,
                    event_sender,
                    latest_state,
                    current_tick,
                    server_tick,
                    server_time,
                    entity_states,
                    projectile_states,
                    last_applied_layer,
                    // Bug №175: same as the direct path — a
                    // fragmented delta is applied the same way.
                    applied_delta_count,
                    applied_delta_count_by_layer,
                    base_mismatch_drops,
                    base_mismatch_drops_by_layer,
                    stall_logged,
                    stale_delta_drops,
                    stale_full_state_drops,
                    // Bug №267 (A): the drop site arms the request.
                    resync_requests,
                    // Bug №1065: reordered deltas are held here, not dropped.
                    pending_deltas,
                )?;
            }
            PacketType::Fragment => {
                let reassembled = {
                    let guard = connection.lock();
                    guard
                        .as_ref()
                        .and_then(|conn| conn.reassemble_fragment(payload))
                };
                if let Some((orig_type, bytes)) = reassembled {
                    match orig_type {
                        PacketType::State | PacketType::StateDelta | PacketType::StateFull => {
                            Self::process_state_packet(
                                orig_type,
                                &bytes,
                                snapshot_buffer,
                                event_sender,
                                latest_state,
                                current_tick,
                                server_tick,
                                server_time,
                                entity_states,
                                projectile_states,
                                last_applied_layer,
                                // Bug №175: threaded through so the apply site
                                // can count deltas instead of inferring it from
                                // the coalescing slot.
                                applied_delta_count,
                                applied_delta_count_by_layer,
                                base_mismatch_drops,
                                base_mismatch_drops_by_layer,
                                stall_logged,
                                stale_delta_drops,
                                stale_full_state_drops,
                                // Bug №267 (A): the drop site arms the request.
                                resync_requests,
                                // Bug №1065: reordered deltas are held here.
                                pending_deltas,
                            )?;
                        }
                        // Bug №163: these were dropped with a debug!(), so any
                        // reliable message above the MTU was lost silently.
                        // They arrive fragmented exactly like a full state.
                        PacketType::Event => {
                            if let Ok(packet) = deserialize_limited::<EventPacket>(&bytes) {
                                Self::dispatch_events(&packet, event_sender);
                            }
                        }
                        PacketType::CommandAck => {
                            // Bug №943: same gate as the direct path (Bug №215) —
                            // a retransmitted reliable fragment must not re-fire
                            // the command result. The assembler dedups by msg_id,
                            // but the arrival verdict is the authoritative gate.
                            if reliable_arrival != Some(ReliableArrival::New) {
                                return Ok(());
                            }
                            if let Ok(ack) = deserialize_limited::<CommandAckPacket>(&bytes) {
                                event_sender
                                    .send_critical(ClientEvent::CommandAck {
                                        command_id: ack.command_id,
                                        success: ack.success,
                                        error: ack.error,
                                    })
                                    .await;
                            }
                        }
                        PacketType::InputAck => {
                            if let Ok(ack) = deserialize_limited::<InputAckPacket>(&bytes) {
                                Self::apply_input_ack(
                                    &ack,
                                    pending_inputs,
                                    last_ack_tick,
                                    event_sender,
                                );
                            }
                        }
                        PacketType::MapDescription => {
                            Self::store_map_description(&bytes, map_description)?;
                        }
                        other => {
                            debug!("Fragment for unsupported packet type: {:?}", other);
                        }
                    }
                }
            }
            PacketType::Event => {
                let event_packet: EventPacket = deserialize_limited(payload)?;
                Self::dispatch_events(&event_packet, event_sender);
            }
            PacketType::MapDescription => {
                // Bug №698: the world's static description. It is stored, not
                // interpreted: what to do with it is the client's business
                // (draw it, collide against it), and the network layer's job
                // is to make sure the client HAS it.
                Self::store_map_description(payload, map_description)?;
            }
            PacketType::Weather => {
                // Stage III / 6.4: the authoritative match weather. A small
                // direct datagram, stored on the same path every client uses.
                Self::store_weather(payload, weather)?;
            }
            PacketType::InputAck => {
                let ack: InputAckPacket = deserialize_limited(payload)?;
                Self::apply_input_ack(&ack, pending_inputs, last_ack_tick, event_sender);
            }
            PacketType::CommandAck => {
                // Bug №215: only a genuinely NEW reliable datagram applies — a
                // retransmit means our receipt ack was lost, and firing the
                // same command result twice is worse than its (now bounded)
                // delay.
                if reliable_arrival != Some(ReliableArrival::New) {
                    return Ok(());
                }
                let ack: CommandAckPacket = deserialize_limited(payload)?;
                event_sender
                    .send_critical(ClientEvent::CommandAck {
                        command_id: ack.command_id,
                        success: ack.success,
                        error: ack.error,
                    })
                    .await;
            }
            _ => {
                debug!("Unhandled packet type: {:?}", packet_type);
            }
        }

        // Bug №267 (A): the stalled layers armed above want their request out
        // now, not on some later tick. The request itself is unreliable on
        // purpose: losing it costs one cooldown (half a second) of asking
        // again, while a reliable variant would spend the reliable window and
        // its admission budget on a packet the next input stream re-arms for
        // free.
        for layer in resync_requests.take_due() {
            let seq = connection
                .lock()
                .as_ref()
                .map(|c| c.next_sequence(ChannelType::UnreliableSequenced));
            let Some(seq) = seq else {
                break;
            };
            let (ack, ack_bitfield) = connection
                .lock()
                .as_ref()
                .map(|c| c.ack_info())
                .unwrap_or((0, 0));
            let header = PacketHeader::new(
                PacketType::ResyncRequest,
                ChannelType::UnreliableSequenced,
                seq,
                ack,
                ack_bitfield,
                0,
            );
            let session = connection
                .lock()
                .as_ref()
                .map(|c| c.session())
                .unwrap_or(SESSION_UNSET);
            let request = ResyncRequestPacket {
                layer: layer as u8,
                session,
            };
            match Self::send_packet_static(
                socket,
                bandwidth,
                limiter,
                limit_enabled,
                &header,
                &request,
                // Bug №700: the request is sealed like everything else.
                wire_keys,
                wire_seq,
            )
            .await
            {
                Ok(true) => {
                    resync_requests_sent.fetch_add(1, Ordering::Relaxed);
                }
                Ok(false) => {
                    flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    debug!("resync request for layer {layer} not admitted");
                }
                Err(e) => {
                    flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    debug!("resync request for layer {layer} send failed: {e}");
                }
            }
        }

        Ok(())
    }

    /// Bug №163: shared by the direct and the fragmented receive paths.
    fn dispatch_events(packet: &EventPacket, event_sender: &EventSink) {
        for event in &packet.events {
            event_sender.send_delta(ClientEvent::GameEvent {
                event: event.clone(),
            });
        }
    }

    /// Bug №82/#71: the server echoes back input.tick — the very key we stored
    /// under — and every ack releases that slot. A negative ack (unknown
    /// ship/player) still consumes the entry.
    pub(super) fn apply_input_ack(
        ack: &InputAckPacket,
        pending_inputs: &Arc<Mutex<HashMap<u32, InputPacket>>>,
        last_ack_tick: &Arc<Mutex<u32>>,
        event_sender: &EventSink,
    ) {
        pending_inputs.lock().remove(&ack.tick);
        if ack.accepted {
            // Reorder-safe: only move the high-water mark forward.
            let mut guard = last_ack_tick.lock();
            if ack.tick > *guard {
                *guard = ack.tick;
            }
        }
        event_sender.send_delta(ClientEvent::InputAck {
            tick: ack.tick,
            accepted: ack.accepted,
        });
    }
}
