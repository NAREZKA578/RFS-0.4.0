use super::*;
use crate::bandwidth::Admission;
use crate::connection::{is_reliable_channel, ConnectionState, OutgoingPacket, SESSION_UNSET};
use rfs_core::time::TICK_DURATION;
use std::sync::atomic::Ordering;
use tracing::debug;

/// Bug №30 (B): the send loop's per-tick fan-out, named so each match arm
/// reads as dataflow rather than a four-line type annotation (clippy's
/// type-complexity check vetoes the annotation verbatim).
type ScheduledFanout = (
    Option<(PacketHeader, InputPacket)>,
    Option<OutgoingPacket>,
    Vec<OutgoingPacket>,
    Option<(PacketHeader, LayerSyncPacket)>,
);

/// How long a reliable packet may wait for bandwidth tokens before
/// the send path gives up and returns an error instead of silently discarding
/// a message that has no retransmit behind it. Bounded so one slow client
/// cannot stall the whole send loop.
const RELIABLE_ADMIT_BUDGET: std::time::Duration = std::time::Duration::from_millis(250);

impl NetClient {
    /// Bug №169: `limiter` is the client's own `BandwidthLimiter`, finally
    /// consulted. `limit_enabled` mirrors the server's flag.
    ///
    /// Bug №171: an unreliable packet may be dropped when the bucket is empty,
    /// but a reliable one must not be — there is no retransmit queue yet, so
    /// the drop would be permanent. It waits for tokens instead, up to
    /// `RELIABLE_ADMIT_BUDGET`; exceeding that is reported as an error rather
    /// than silently losing the message.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_packet_static(
        socket: &Arc<UdpSocket>,
        bandwidth: &BandwidthTracker,
        limiter: &BandwidthLimiter,
        limit_enabled: bool,
        header: &PacketHeader,
        packet: &impl Serializable,
        // Bug №700: the key state this datagram is keyed from and the counter
        // whose next number this send consumes.
        wire_keys: &Arc<Mutex<WireKeys>>,
        wire_seq: &Arc<Mutex<u64>>,
    ) -> anyhow::Result<bool> {
        // Bug №81: a serialization failure must surface — not silently turn
        // into an empty payload the peer drops as invalid.
        let payload = rfs_core::packet::encode(packet)?;
        // The header length field is a u16: refuse to truncate instead of
        // lying about the size on the wire.
        let payload_len = u16::try_from(payload.len())
            .map_err(|_| anyhow::anyhow!("payload {} bytes exceeds u16 header", payload.len()))?;
        // Bug №700: the auth block rides on every datagram, so the MTU guard
        // and the limiter both count it.
        let total_size = crate::auth::AUTH_WIRE_LEN + HEADER_SIZE + payload.len();
        // Bug №30/#81: the peer deserializes strictly and discards oversized
        // datagrams — honour the MTU here so nothing bogus goes out.
        if total_size > MAX_PACKET_SIZE {
            return Err(anyhow::anyhow!(
                "packet too large: {total_size} > {MAX_PACKET_SIZE}"
            ));
        }
        let mut header = *header;
        header.payload_size = payload_len;

        let reliable = is_reliable_channel(header.channel);
        let mut budget = RELIABLE_ADMIT_BUDGET;
        loop {
            let decision = if limit_enabled {
                limiter.admit(total_size, reliable)
            } else {
                Admission::Send
            };
            match decision {
                Admission::Send => break,
                Admission::Drop => return Ok(false),
                Admission::Retry(wait) => {
                    if wait >= budget {
                        return Err(anyhow::anyhow!(
                            "limiter: reliable {} packet ({total_size} B) could not be admitted \
                             within {RELIABLE_ADMIT_BUDGET:?}",
                            header.channel
                        ));
                    }
                    tokio::time::sleep(wait).await;
                    budget -= wait;
                }
            }
        }

        // Bug №732: the header is the hand-rolled fixed codec
        // (`PacketHeader::to_wire`), not a serializer's output — same 24
        // bytes as before, no `?` needed, nothing here can fail.
        let mut packet_bytes = header.to_wire();
        packet_bytes.extend_from_slice(&payload);
        let seq = {
            let mut seq = wire_seq.lock();
            *seq = seq.wrapping_add(1);
            if *seq == 0 {
                *seq = 1;
            }
            *seq
        };
        let mut buffer = Vec::with_capacity(total_size);
        // Bug №1057: the packet type selects the key generation (Connect is
        // the one datagram that must open before the server knows the nonce).
        let key = wire_keys.lock().send_key(header.packet_type);
        crate::auth::seal_key(
            key.as_ref(),
            crate::auth::Direction::ClientToServer,
            seq,
            &packet_bytes,
            &mut buffer,
        );

        socket.send(&buffer).await?;
        bandwidth.record_sent(total_size);
        Ok(true)
    }

    /// Send a pre-framed OutgoingPacket (used for packets built by the
    /// Connection itself, e.g. the periodic heartbeat).
    pub(super) async fn send_raw(
        socket: &Arc<UdpSocket>,
        bandwidth: &BandwidthTracker,
        limiter: &BandwidthLimiter,
        limit_enabled: bool,
        out: &OutgoingPacket,
        // Bug №700: the key state and the sequence counter, same as
        // `send_packet_static`.
        wire_keys: &Arc<Mutex<WireKeys>>,
        wire_seq: &Arc<Mutex<u64>>,
    ) -> anyhow::Result<bool> {
        // Bug №700: the block rides on every datagram and both guards count it.
        let total_size = crate::auth::AUTH_WIRE_LEN + out.total_size();
        if total_size > MAX_PACKET_SIZE {
            return Err(anyhow::anyhow!(
                "packet too large: {total_size} > {MAX_PACKET_SIZE}"
            ));
        }

        // Same admission rule as `send_packet_static` (bugs №169, №171).
        let reliable = is_reliable_channel(out.header.channel);
        let mut budget = RELIABLE_ADMIT_BUDGET;
        loop {
            let decision = if limit_enabled {
                limiter.admit(total_size, reliable)
            } else {
                Admission::Send
            };
            match decision {
                Admission::Send => break,
                Admission::Drop => return Ok(false),
                Admission::Retry(wait) => {
                    if wait >= budget {
                        return Err(anyhow::anyhow!(
                            "limiter: reliable {} packet ({total_size} B) could not be admitted \
                             within {RELIABLE_ADMIT_BUDGET:?}",
                            out.header.channel
                        ));
                    }
                    tokio::time::sleep(wait).await;
                    budget -= wait;
                }
            }
        }

        // Bug №732: hand-rolled fixed header (`to_wire`), same 24 bytes.
        let mut packet_bytes = out.header.to_wire();
        packet_bytes.extend_from_slice(&out.payload);
        let seq = {
            let mut seq = wire_seq.lock();
            *seq = seq.wrapping_add(1);
            if *seq == 0 {
                *seq = 1;
            }
            *seq
        };
        let mut buffer = Vec::with_capacity(total_size);
        let key = wire_keys.lock().send_key(out.header.packet_type);
        crate::auth::seal_key(
            key.as_ref(),
            crate::auth::Direction::ClientToServer,
            seq,
            &packet_bytes,
            &mut buffer,
        );

        socket.send(&buffer).await?;
        bandwidth.record_sent(total_size);
        Ok(true)
    }

    pub(super) fn start_send_loop(&self) {
        let socket = self.socket.clone();
        let connection = self.connection.clone();
        let running = self.running.clone();
        let current_tick = self.current_tick.clone();
        let input_sequence = self.input_sequence.clone();
        let pending_inputs = self.pending_inputs.clone();
        let bandwidth_tracker = self.bandwidth_tracker.clone();
        // Bug №169: the send loop needs the limiter too, otherwise the client's
        // outbound rate stays uncapped.
        let limiter = self.bandwidth_limiter.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        // Bug №700: the seal and its counter are the send loop's, too.
        // Bug №1057: the key state carries the session key installed by the
        // receive loop, so both loops share one handle.
        let wire_keys = self.wire_keys.clone();
        let wire_seq = self.wire_seq.clone();
        // Bug №30 (B): the applied report reads the same per-layer applied
        // clock the delta guard checks against — one fact, two consumers.
        let last_applied_layer = self.last_applied_layer.clone();
        // Bug №783: suppress synthetic pump inputs while explicit input is active.
        let last_explicit_input_at = self.last_explicit_input_at.clone();
        let flush_send_failures = self.flush_send_failures.clone();
        // Bug №31: a degenerate tick_rate would panic on 1000/0 or busy-loop the
        // send task (interval 0 ms). Clamp to the sane 1..=1000 ticks/sec.
        let tick_rate = self.config.tick_rate.clamp(1, 1000);

        let handle = tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(Duration::from_millis(1000 / tick_rate as u64));

            // Bug №30 (B): the applied-report throttle. The epoch-minus trick is
            // the resync channel's: the first change goes out immediately
            // instead of waiting out the floor from process start.
            let mut last_reported = [0u32; LAYER_COUNT];
            let mut last_report_at = Instant::now()
                .checked_sub(LAYER_REPORT_INTERVAL)
                .unwrap_or_else(Instant::now);
            let mut last_input_resend: Option<Instant> = None;

            while *running.lock() {
                interval.tick().await;

                let tick = {
                    let mut ct = current_tick.lock();
                    *ct = ct.next();
                    *ct
                };

                let (pending, heartbeat, retransmits, layer_sync): ScheduledFanout = {
                    let conn_guard = connection.lock();
                    match conn_guard.as_ref() {
                        Some(conn) if conn.state() == ConnectionState::Connected => {
                            // Bug №77: carry the server's sequence high-water
                            // mark so it can GC its reliable queue instead of
                            // pinning it at the window cap.
                            // Bug №167: it is the real SACK state, not the last
                            // sequence we happened to see.
                            let (ack, ack_bitfield) = conn.ack_info();

                            // Bug №783: suppress synthetic pump input while the app is
                            // actively sending real inputs; preserve liveness when silent.
                            let suppress_synthetic = last_explicit_input_at
                                .lock()
                                .is_some_and(|t| t.elapsed() < Duration::from_millis(200));
                            let pending_input = if suppress_synthetic {
                                None
                            } else {
                                let applied = *last_applied_layer.lock();
                                let input = Self::build_input_packet(
                                    Self::synthetic_input_tick(tick, applied),
                                    conn.session(),
                                );
                                let seq = {
                                    let mut iseq = input_sequence.lock();
                                    *iseq = iseq.wrapping_add(1);
                                    *iseq
                                };

                                // Bug №82: store under input.tick - the very value
                                // the server echoes back in ack.tick (main.rs).
                                // Bug №171: bounded, the ack may never arrive.
                                Self::track_pending_input(&pending_inputs, &input);

                                let header = PacketHeader::new(
                                    PacketType::Input,
                                    ChannelType::UnreliableSequenced,
                                    seq,
                                    ack,
                                    ack_bitfield,
                                    0,
                                );
                                Some((header, input))
                            };

                            // Bug №12: the client pings the server itself and
                            // stamps the moment here; the HeartbeatAck handler
                            // measures RTT against this stamp.
                            let heartbeat = if conn.should_send_heartbeat() {
                                conn.update_heartbeat();
                                let hseq = conn.next_sequence(ChannelType::ReliableOrdered);
                                let hb_header = PacketHeader::new(
                                    PacketType::Heartbeat,
                                    ChannelType::ReliableOrdered,
                                    hseq,
                                    ack,
                                    ack_bitfield,
                                    0,
                                );
                                OutgoingPacket::new(
                                    hb_header,
                                    HeartbeatPacket {
                                        client_time: conn.heartbeat_token(),
                                        server_time: 0.0,
                                        // Bug №216: the beat proves the session;
                                        // a beat without the session the accept
                                        // carried keeps no connection alive.
                                        session: conn.session(),
                                    },
                                )
                            } else {
                                None
                            };

                            // Bug №215: mirror the just-built heartbeat into
                            // the ledger — the payload here is exactly what
                            // the wire sees.
                            if let Some(hb) = heartbeat.as_ref() {
                                conn.register_reliable_send(&hb.header, &hb.payload);
                            }

                            // Bug №215: retransmit pass on the same cadence as
                            // the input send; the ledger clamps per-pass count.
                            let retransmits = conn.collect_retransmits();

                            // Bug №30 (B): the applied-layer report rides the
                            // input cadence. Each tick we check whether any
                            // layer's applied tick moved forward past the one
                            // we last put on the wire (a four-entry compare at
                            // tick rate is nothing) and floor the rate at
                            // LAYER_REPORT_INTERVAL. The numbers are the same
                            // `last_applied_layer` the mismatch guard checks
                            // deltas against — so a report that arrives means
                            // the server's confirmed base is what this client
                            // ACTUALLY holds, not the state we last queued and
                            // hoped it got.
                            let applied_now = *last_applied_layer.lock();
                            let layer_sync = if Self::layer_report_due(
                                &last_reported,
                                &applied_now,
                                last_report_at.elapsed(),
                            ) {
                                // u32 on the wire over u64 bookkeeping: every
                                // applied tick came from a u32 server tick
                                // (delta.server_tick), so the cast is lossless.
                                let applied = std::array::from_fn(|i| applied_now[i] as u32);
                                let ls_header = PacketHeader::new(
                                    PacketType::LayerSync,
                                    ChannelType::UnreliableSequenced,
                                    conn.next_sequence(ChannelType::UnreliableSequenced),
                                    ack,
                                    ack_bitfield,
                                    0,
                                );
                                Some((
                                    ls_header,
                                    LayerSyncPacket {
                                        applied,
                                        // Bug №216 contract: the session echo
                                        // rides the report like on every other
                                        // gated type.
                                        session: conn.session(),
                                    },
                                ))
                            } else {
                                None
                            };

                            (pending_input, heartbeat, retransmits, layer_sync)
                        }
                        _ => (None, None, Vec::new(), None),
                    }
                };

                if let Some((header, input)) = pending {
                    match Self::send_packet_static(
                        &socket,
                        &bandwidth_tracker,
                        &limiter,
                        limit_enabled,
                        &header,
                        &input,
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
                // Bug №922: resend a few recent unacked inputs to reduce loss
                // impact. Keep the cap small and the floor honest: repeating
                // the same three inputs on every 33 ms send tick tripled the
                // input traffic and fed the server's stale-watermark path.
                if Self::input_resend_due(last_input_resend, Instant::now()) {
                    last_input_resend = Some(Instant::now());
                    let resend: Vec<InputPacket> = {
                        let pending_map = pending_inputs.lock();
                        let mut ticks: Vec<u32> = pending_map.keys().copied().collect();
                        ticks.sort_unstable();
                        ticks
                            .into_iter()
                            .rev()
                            .take(3)
                            .filter_map(|t| pending_map.get(&t).copied())
                            .collect()
                    };
                    if !resend.is_empty() {
                        let (ack, ack_bitfield, session) = {
                            let cg = connection.lock();
                            match cg.as_ref() {
                                Some(c) if c.state() == ConnectionState::Connected => {
                                    let (a, b) = c.ack_info();
                                    (a, b, c.session())
                                }
                                _ => (0, 0, SESSION_UNSET),
                            }
                        };
                        if session != SESSION_UNSET {
                            for mut inp in resend {
                                inp.session = session;
                                let seq = {
                                    let mut iseq = input_sequence.lock();
                                    *iseq = iseq.wrapping_add(1);
                                    *iseq
                                };
                                let h = PacketHeader::new(
                                    PacketType::Input,
                                    ChannelType::UnreliableSequenced,
                                    seq,
                                    ack,
                                    ack_bitfield,
                                    0,
                                );
                                match Self::send_packet_static(
                                    &socket,
                                    &bandwidth_tracker,
                                    &limiter,
                                    limit_enabled,
                                    &h,
                                    &inp,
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
                        }
                    }
                }
                if let Some(hb) = heartbeat {
                    match Self::send_raw(
                        &socket,
                        &bandwidth_tracker,
                        &limiter,
                        limit_enabled,
                        &hb,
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
                if let Some((ls_header, report)) = layer_sync {
                    // Bug №30 (B): a dropped or limiter-refused report costs one
                    // report interval of freshness — the next applied delta
                    // changes the same comparison again and the report goes
                    // out again. The stamp lands on the attempt, the way the
                    // resync channel's cooldown lands on the arm.
                    match Self::send_packet_static(
                        &socket,
                        &bandwidth_tracker,
                        &limiter,
                        limit_enabled,
                        &ls_header,
                        &report,
                        &wire_keys,
                        &wire_seq,
                    )
                    .await
                    {
                        Ok(true) => {}
                        Ok(false) => {
                            flush_send_failures.fetch_add(1, Ordering::Relaxed);
                            debug!("layer sync report not admitted");
                        }
                        Err(e) => {
                            flush_send_failures.fetch_add(1, Ordering::Relaxed);
                            debug!("layer sync report send failed: {e}");
                        }
                    }
                    last_reported = report.applied;
                    last_report_at = Instant::now();
                }
                // Bug №215: retransmits go through the plain raw path — the
                // ledger entry already exists, so no registration on this
                // side. Bug №1057: the retry is spent only after the send.
                for packet in &retransmits {
                    match Self::send_raw(
                        &socket,
                        &bandwidth_tracker,
                        &limiter,
                        limit_enabled,
                        packet,
                        &wire_keys,
                        &wire_seq,
                    )
                    .await
                    {
                        Ok(true) => {
                            if let Some(conn) = connection.lock().as_ref() {
                                conn.note_retransmit_sent(packet.header.sequence);
                            }
                        }
                        Ok(false) | Err(_) => {
                            flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                }
            }
        });

        *self.send_handle.lock() = Some(handle);
    }

    pub(super) fn build_input_packet(tick: Tick, session: u128) -> InputPacket {
        InputPacket {
            tick: tick.value() as u32,
            delta_time: TICK_DURATION.as_secs_f32(),
            move_forward: 0.0,
            move_right: 0.0,
            move_up: 0.0,
            yaw: 0.0,
            pitch: 0.0,
            roll: 0.0,
            actions: InputActions::NONE,
            station_interaction: None,
            // Bug №216: the session echo rides every input.
            session,
        }
    }

    /// Whether the redundant input resend is due (see [`INPUT_RESEND_FLOOR`]).
    /// Extracted so the floor is testable without a socket.
    pub(super) fn input_resend_due(last: Option<Instant>, now: Instant) -> bool {
        last.is_none_or(|at| now.saturating_duration_since(at) >= INPUT_RESEND_FLOOR)
    }

    /// The tick a synthetic input may claim.
    ///
    /// The send loop advances a local clock at a fixed 30 Hz, while the server
    /// skips ticks whenever a round overruns its budget. Nothing clamped the
    /// two together, so a drifted client could stamp its own input with a tick
    /// the server had not reached and have it refused as a future tick. The
    /// newest APPLIED layer tick is never ahead of the server, so it is the
    /// honest ceiling (plus the gate's own slack).
    pub(super) fn synthetic_input_tick(current: Tick, applied: [u64; LAYER_COUNT]) -> Tick {
        let newest_applied = applied.iter().copied().max().unwrap_or(0);
        Tick(
            current
                .0
                .min(newest_applied.saturating_add(crate::limits::MAX_INPUT_FUTURE_TICKS)),
        )
    }

    /// Bug №30 (B): whether an applied report is due on the wire.
    ///
    /// `last_reported` is what we last put out; `applied` is the current
    /// per-layer applied state; `since_report` is the time since that send.
    /// A report fires only when some layer's applied tick moved FORWARD past
    /// what we last reported AND the floor has elapsed. Extracted so the
    /// throttle (progress check + interval floor) is testable without a
    /// socket.
    ///
    /// A regression is never news: the server's merge is `max`, so a rewound
    /// value cannot move its confirmed base no matter how often we repeat it.
    /// What heals a rewind is the resync machinery (the base-mismatch guard
    /// arming №267 (A)), not this report.
    pub(super) fn layer_report_due(
        last_reported: &[u32; LAYER_COUNT],
        applied: &[u64; LAYER_COUNT],
        since_report: Duration,
    ) -> bool {
        let progressed = applied
            .iter()
            .zip(last_reported.iter())
            .any(|(a, r)| *a > u64::from(*r));
        progressed && since_report >= LAYER_REPORT_INTERVAL
    }

    /// Bug №171: record an input and keep the map bounded. The server acks
    /// over UDP, so acks are lost whenever they are dropped, filtered by the
    /// bandwidth limiter, or simply never sent — without a cap the map grows
    /// by ~30 entries/s for the whole session. The oldest ticks are evicted
    /// first: they are the ones a late ack is least likely to refer to.
    pub(super) fn track_pending_input(
        pending_inputs: &Arc<Mutex<HashMap<u32, InputPacket>>>,
        input: &InputPacket,
    ) {
        /// Roughly two seconds of input at the 30 Hz server tick.
        const MAX_PENDING_INPUTS: usize = 64;

        let mut pending = pending_inputs.lock();
        pending.insert(input.tick, *input);

        let excess = pending.len().saturating_sub(MAX_PENDING_INPUTS);
        if excess == 0 {
            return;
        }
        let mut ticks: Vec<u32> = pending.keys().copied().collect();
        ticks.sort_unstable();
        for tick in ticks.into_iter().take(excess) {
            pending.remove(&tick);
        }
    }
}
