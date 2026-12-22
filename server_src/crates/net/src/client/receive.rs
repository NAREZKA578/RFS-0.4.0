use super::*;
use tracing::{debug, error};

impl NetClient {
    pub(super) fn start_receive_loop(&self) {
        let socket = self.socket.clone();
        let connection = self.connection.clone();
        let connection_id = self.connection_id.clone();
        let config = self.config.clone();
        let snapshot_buffer = self.snapshot_buffer.clone();
        let bandwidth_tracker = self.bandwidth_tracker.clone();
        // Bug №169: the receive loop answers with real traffic, so it needs the
        // limiter as well.
        let limiter = self.bandwidth_limiter.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        // Same rule as the server side: "disabled" selects the finite default
        // budget, never an unbounded receive path, so a config typo cannot
        // remove the cap. The budget is charged only after a datagram
        // authenticates (see the receive loop).
        let inbound_cap = crate::limits::effective_inbound_bps(
            self.config.max_inbound_bps,
            self.config.enable_inbound_limit,
        );
        let running = self.running.clone();
        let event_sender = self.event_sender.clone();
        // Bug №175: the receive loop publishes full snapshots into the
        // coalescing slot, not the (bounded) queue.
        let latest_state = self.latest_state.clone();
        let current_tick = self.current_tick.clone();
        let server_tick = self.server_tick.clone();
        let server_time = self.server_time.clone();
        let rtt = self.rtt.clone();
        let pending_inputs = self.pending_inputs.clone();
        let last_ack_tick = self.last_acknowledged_tick.clone();
        let entity_states = self.entity_states.clone();
        let projectile_states = self.projectile_states.clone();
        let last_applied_layer = self.last_applied_layer.clone();
        // Bug №175: shared with the apply site so it can count deltas where they
        // are applied, rather than inferring it from the coalescing slot.
        let applied_delta_count = self.applied_delta_count.clone();
        let applied_delta_count_by_layer = self.applied_delta_count_by_layer.clone();
        let base_mismatch_drops = self.base_mismatch_drops.clone();
        let base_mismatch_drops_by_layer = self.base_mismatch_drops_by_layer.clone();
        let stall_logged = self.stall_logged.clone();
        let stale_delta_drops = self.stale_delta_drops.clone();
        // Bug №636: the receive loop is where a session change is first
        // observable, so it owns both the record and the counter.
        let match_id = self.match_id.clone();
        let session_resets = self.session_resets.clone();
        let stale_full_state_drops = self.stale_full_state_drops.clone();
        // Bug №267 (A): the apply site arms per-layer requests, the receive
        // loop takes them out to the wire.
        let resync_requests = self.resync_requests.clone();
        let resync_requests_sent = self.resync_requests_sent.clone();
        // Bug №1065: the reorder buffer the apply site drains.
        let pending_deltas = self.pending_deltas.clone();
        // Bug №698: the world description, stored as it arrives.
        let map_description = self.map_description.clone();
        // Stage III / 6.4: the match weather, stored as the server tells it.
        let weather = self.weather.clone();
        let connect_attempt = self.connect_attempt.clone();
        // Bug №700: the key state and the replay window go with the loop;
        // every datagram opens its block before any packet parsing.
        let wire_keys = self.wire_keys.clone();
        let server_replay = self.server_replay.clone();
        // The HeartbeatAck answer and the resync request go back out through
        // the same helpers, so the counter travels here too.
        let wire_seq = self.wire_seq.clone();
        let flush_send_failures = self.flush_send_failures.clone();

        let handle = tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];

            while *running.lock() {
                match socket.recv(&mut buf).await {
                    Ok(len) => {
                        let datagram = &buf[..len];

                        // Bug №700: the framing of the wire is one block in
                        // front of the packet, in every dialect. The server's
                        // sequence freshness is refused here, the same way
                        // the server refuses ours.
                        // Bug №1057: trial unsealing, because the header (and
                        // with it the packet type) is encrypted: session key
                        // first, then the handshake key, then the PSK.
                        let (seq, data, connection_key) = {
                            let keys = wire_keys.lock();
                            match keys.unseal(datagram) {
                                Some(opened) => opened,
                                None => {
                                    debug!(
                                        "unauthenticated server datagram ({} bytes)",
                                        datagram.len()
                                    );
                                    continue;
                                }
                            }
                        };
                        // Bug №1057: charge the inbound budget only for a
                        // datagram that actually opened, exactly like the
                        // server's pipeline. Charging first let a forged
                        // datagram spend the budget the real server traffic
                        // needs.
                        if !bandwidth_tracker.admit_received(len, inbound_cap) {
                            debug!("inbound bandwidth budget refused a {len}-byte datagram");
                            continue;
                        }
                        // The window is not a signed-mode luxury: the wire
                        // sequence exists in every dialect, and an unsigned
                        // datagram is exactly as replayable as a signed one
                        // (the server checks its unsigned peers the same way).
                        // Sequence 0 is the zero-block's initial value from
                        // callers that never advanced the counter; it carries
                        // no freshness and stays admitted.
                        if seq != 0 {
                            // Only a per-connection key may re-base the window
                            // in general: the PSK is shared, so its holder is
                            // not proved to be this peer (bug №1057). The one
                            // exception is a handshake answer to THIS attempt:
                            // the Challenge echoes the nonce connect() just
                            // generated, and a Reject is only believed while
                            // that attempt is live, so a replay cannot match.
                            // Either must be allowed to move a freshly reset
                            // window past the server's long-lived per-address
                            // sequence.
                            let fresh_answer = !connection_key && {
                                let attempt_live = connect_attempt.lock().is_some();
                                wire_keys
                                    .lock()
                                    .is_fresh_handshake_answer(data.as_ref(), attempt_live)
                            };
                            let mut window = server_replay.lock();
                            if !window.accept_or_resync(seq, connection_key || fresh_answer) {
                                debug!("stale server datagram (sequence {seq} already seen)");
                                continue;
                            }
                        }

                        if let Err(e) = Self::handle_received_packet(
                            &socket,
                            &connection,
                            &connection_id,
                            &config,
                            &snapshot_buffer,
                            &event_sender,
                            &latest_state,
                            &current_tick,
                            &server_tick,
                            &server_time,
                            &rtt,
                            &pending_inputs,
                            &last_ack_tick,
                            &entity_states,
                            &projectile_states,
                            &last_applied_layer,
                            // Bug №175: passed through so the apply site can
                            // count deltas without relying on the coalescing
                            // `latest_state` slot.
                            &applied_delta_count,
                            &applied_delta_count_by_layer,
                            &base_mismatch_drops,
                            &base_mismatch_drops_by_layer,
                            &stall_logged,
                            &stale_delta_drops,
                            &match_id,
                            &session_resets,
                            &stale_full_state_drops,
                            // Bug №267 (A): the arm/drain funnel.
                            &resync_requests,
                            // Bug №1065: held reordered deltas.
                            &pending_deltas,
                            &resync_requests_sent,
                            // Bug №698: the world description lands here.
                            &map_description,
                            // Stage III / 6.4: the authoritative weather.
                            &weather,
                            &running,
                            &bandwidth_tracker,
                            &limiter,
                            limit_enabled,
                            &connect_attempt,
                            // Bug №700: the auth state for the answers.
                            &wire_keys,
                            &wire_seq,
                            &flush_send_failures,
                            data.as_ref(),
                        )
                        .await
                        {
                            debug!("Error handling packet: {}", e);
                            event_sender
                                .send_critical(ClientEvent::Error {
                                    error: e.to_string(),
                                })
                                .await;
                        }

                        // The event receiver is gone, so nothing this loop
                        // produces can reach anyone. Stop reading the socket
                        // instead of decoding and discarding forever. This is
                        // the `Closed` half of `Disposition` being load-bearing:
                        // `Full` is a lagging consumer and must *not* stop us.
                        if event_sender.channel_is_closed() {
                            *running.lock() = false;
                            break;
                        }
                    }
                    Err(e) => {
                        if *running.lock() {
                            // Windows UDP: a send to a port nobody answers
                            // makes the NEXT recv_from return the ICMP
                            // verdict instead of a datagram — WSAECONNRESET
                            // (10054, port unreachable), WSAENETRESET (10052,
                            // net unreachable), WSAETIMEDOUT (10060, TTL
                            // exceeded) and WSAEHOSTUNREACH (10065) surface
                            // the same way. Linux says ECONNREFUSED (111).
                            // For the client the same class is the echo of a
                            // server that died between our send and its
                            // reply — the disconnect path reports that through
                            // its own events (timeout, session reject), so a
                            // flood of ERROR lines here would say nothing the
                            // events do not. Bug №785.
                            match e.raw_os_error() {
                                Some(10054) | Some(10052) | Some(10060) | Some(10065)
                                | Some(111) => {
                                    debug!("Receive error (peer unreachable): {}", e);
                                }
                                _ => error!("Receive error: {}", e),
                            }
                        }
                    }
                }
            }
        });

        *self.recv_handle.lock() = Some(handle);
    }
}
