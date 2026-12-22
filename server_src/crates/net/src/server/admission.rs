//! Connection admission and retirement: the connect rate limiter, the
//! handshake's final admission, the once-a-second sweeps, and the one-shot
//! removal helper the timeout, disconnect and replacement paths share.

use super::auth::WireAuth;
use super::config::{
    ConnectLimit, ServerConfig, CHALLENGE_TTL, CONNECT_BURST, CONNECT_REFILL_PER_SEC,
    PLAYER_WAIT_TIMEOUT,
};
use super::events::{emit_event, EventSink, ServerEvent};
use super::handshake::PendingChallenge;
use super::layers::ClientLayerTrack;
use super::send::send_reject;
use super::tables::{sweep_address_table, PeerReplay};
use super::NetServer;
use crate::bandwidth::BandwidthTracker;
use crate::connection::{Connection, ConnectionConfig, ConnectionState, OutgoingPacket};
use crate::fragment::FragmentBudget;
use crate::limits::{CONNECT_TABLE_CAP, PEER_TABLE_TTL, TABLE_SWEEP_INTERVAL};
use crate::snapshot::{LayerBase, LAYER_COUNT};
use parking_lot::{Mutex, RwLock};
use rfs_core::packet::*;
use rfs_core::time::Tick;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};
use uuid::Uuid;

impl NetServer {
    /// Stage I: TTL/cap sweep for the Connect token-bucket table. Split out of
    /// `check_connect_rate` so the send loop can run it on a timer even when no
    /// Connect arrives; a table that only shrinks on arrival can stay at its
    /// cap indefinitely under a slow, continuous spray.
    pub(super) fn sweep_connect_limits(
        limits: &mut HashMap<SocketAddr, ConnectLimit>,
        swept: &mut Instant,
        now: Instant,
    ) {
        if now.saturating_duration_since(*swept) >= TABLE_SWEEP_INTERVAL
            || limits.len() >= CONNECT_TABLE_CAP
        {
            limits.retain(|_, e| now.saturating_duration_since(e.last) < PEER_TABLE_TTL);
            *swept = now;
        }
        while limits.len() >= CONNECT_TABLE_CAP {
            let oldest = limits
                .iter()
                .min_by_key(|(_, e)| e.last)
                .map(|(addr, _)| *addr);
            match oldest {
                Some(addr) => {
                    limits.remove(&addr);
                }
                None => break,
            }
        }
    }

    /// Token-bucket admission for inbound Connects (bug №27).
    /// Returns true if this Connect may proceed, false if the sender is over rate.
    pub(super) fn check_connect_rate(
        limits: &Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
        swept: &Mutex<Instant>,
        addr: SocketAddr,
    ) -> bool {
        let mut limits = limits.lock();
        let mut swept = swept.lock();
        let now = Instant::now();
        Self::sweep_connect_limits(&mut limits, &mut swept, now);
        let entry = limits.entry(addr).or_insert(ConnectLimit {
            tokens: CONNECT_BURST,
            last: now,
        });
        entry.tokens = (entry.tokens
            + now.duration_since(entry.last).as_secs_f64() * CONNECT_REFILL_PER_SEC)
            .min(CONNECT_BURST);
        entry.last = now;
        if entry.tokens >= 1.0 {
            entry.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Stage I: the static world is part of a complete handshake answer. The
    /// initial admission and a retry after a lost ConnectAccept both go
    /// through here, so a client never has to guess the map it spawned into.
    /// Stage III / 6.4: weather leaves through the same door, but on its own
    /// terms — the map's resend cooldown must never suppress it.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_world_description(
        socket: &Arc<UdpSocket>,
        conn: &Arc<Connection>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        world_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: weather rides the accept door as its own datagram.
        // Every retry sends it again; a lost copy cannot be recovered later by
        // the client, which stops retransmitting once it sees the Accept.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
    ) -> anyhow::Result<()> {
        // Snapshot first so the parking_lot guard is gone before any await:
        // the receive loop is a `tokio::spawn` future and must stay `Send`.
        let weather_snapshot = *weather.read();
        // Bug №1057: the world description follows the accept immediately and
        // may overtake it (UDP reorder). It is sealed with the handshake key,
        // which the client holds BEFORE it parses the accept; the session key
        // is only learned from the accept itself. Trial unsealing still opens
        // it after the accept, so one key covers both orders.
        let key = auth.handshake_outbound(conn.addr);
        if conn.admit_map_description(Instant::now()) {
            let description = world_description.read().clone();
            if let Some(description) = description {
                let mut delivered = false;
                for packet in conn.send_map_description(&description) {
                    delivered |= Self::send_packet_keyed(
                        socket,
                        conn,
                        &packet,
                        bandwidth,
                        limit_enabled,
                        auth,
                        event_sender,
                        dropped_events,
                        key.as_deref(),
                    )
                    .await?;
                }
                // The cooldown belongs to a map that actually went out: a
                // packet the limiter refused must be retried, not silenced
                // for the next five seconds.
                if delivered {
                    conn.note_map_description_sent();
                }
            }
        }
        // Weather goes out even when the map is on cooldown or there is no map
        // to describe: a match in open water still has one shared storm.
        if let Some(weather) = weather_snapshot {
            for packet in conn.send_weather(&weather) {
                Self::send_packet_keyed(
                    socket,
                    conn,
                    &packet,
                    bandwidth,
                    limit_enabled,
                    auth,
                    event_sender,
                    dropped_events,
                    key.as_deref(),
                )
                .await
                .map(|_| ())?;
            }
        }
        Ok(())
    }

    /// Bug №216: the admission proper, run only after ConnectConfirm proved
    /// the claimed address actually listens. Extracted from the old
    /// unknown-addr Connect path so the challenge handshake can call it; the
    /// body is the registration, the ClientConnected event, the accept
    /// (which carries the session the client will echo from now on) and the
    /// static world description.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn admit_connection(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        next_id: &Arc<Mutex<u32>>,
        config: &ServerConfig,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        current_tick: &Arc<Mutex<Tick>>,
        server_time: &Arc<Mutex<f64>>,
        match_id: Uuid,
        world_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: forwarded to the accept-time send above.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
        // Bug №749: the address claim retires whichever session the maps
        // still believed belonged here — the eviction needs the rings the
        // replaced session owned too.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        // Stage I: the shared fragment budget every admitted peer draws from.
        fragment_budget: &Arc<FragmentBudget>,
        // Bug №1057 (item 1.2): the X25519 root the matched Confirm proved.
        // The session keys are derived from it with the session number.
        root: [u8; 32],
        // The claimed identity, already version-checked at the challenge
        // stage. Kept on the signature so the admit path stays reviewable
        // as "this connect packet became this connection" — the game layer
        // consumes the player name through the `ClientConnected` event.
        connect: ConnectPacket,
        addr: SocketAddr,
    ) -> anyhow::Result<()> {
        // Bug №27: the cap check and the registration run under one
        // write lock, so a concurrent Connect cannot slip between the
        // len check and the insert (TOCTOU in the old read-then-write).
        let admitted: Option<(u32, Arc<Connection>)> = {
            let mut conns = connections.write();
            if conns.len() >= config.max_connections {
                None
            } else {
                let id = {
                    let mut id_gen = next_id.lock();
                    let id = *id_gen;
                    *id_gen = id_gen.wrapping_add(1);
                    if *id_gen == 0 {
                        *id_gen = 1;
                    }
                    id
                };

                // Bug №176: hand each connection its own send budget
                // instead of sharing one server-wide bucket.
                let conn_config = ConnectionConfig {
                    max_bandwidth_bps: config.max_bandwidth_bps,
                    bandwidth_window: config.bandwidth_window,
                    ..config.connection_config.clone()
                };
                let conn = Connection::new_with_fragment_budget(
                    id,
                    addr,
                    conn_config,
                    fragment_budget.clone(),
                );
                conn.set_state(ConnectionState::Connected);
                let conn_arc = Arc::new(conn);
                conns.insert(id, conn_arc.clone());
                Some((id, conn_arc))
            }
        };

        let Some((id, conn_arc)) = admitted else {
            let reject = ConnectRejectPacket {
                reason: ConnectRejectReason::ServerFull,
            };
            let header = PacketHeader::new(
                PacketType::ConnectReject,
                ChannelType::ReliableOrdered,
                0,
                0,
                0,
                0,
            );
            let packet_data = serialize_packet(&reject, header)?;
            send_reject(socket, addr, &packet_data, auth, bandwidth).await?;
            return Ok(());
        };

        // Bug №749: the address's honest listener answered this address's
        // challenge, so it owns the address now. Whoever the maps still
        // believed belonged here — the zombie of a client that died without a
        // disconnect — is retired with real cleanup and ONE timeout event,
        // which despawns the leftover exactly the way the sweep would have
        // once the zombie's own liveness ran out.
        let replaced = Self::claim_addr_and_evict_replaced_session(
            connections,
            connection_by_addr,
            pending_confirms,
            client_layers,
            event_sender,
            dropped_events,
            addr,
            id,
        );
        if let Some(old_id) = replaced {
            info!(
                "connection {old_id} at {addr} was replaced by a fresh handshake \
                 (the client re-bound to a port the server still believed alive)"
            );
        }

        // Bug №1057: install this connection's key generations before the
        // accept goes out. The accept itself is sealed with the handshake key
        // (see `send_packet`), the traffic after it with the session keys.
        auth.install_peer(addr, connect.client_nonce, &root, conn_arc.session());
        // Bug №993: remember the admitted attempt on the session itself; the
        // peer table above only holds it when a PSK makes it install keys.
        conn_arc.set_admitted_client_nonce(connect.client_nonce);

        let accept = {
            let tick = current_tick.lock().value();
            let time = *server_time.lock();
            conn_arc.send_connect_accept(tick, time, match_id)
        };

        emit_event(
            event_sender,
            dropped_events,
            ServerEvent::ClientConnected {
                connection_id: id,
                addr,
                player_name: connect.player_name,
            },
        );

        if let Some(accept) = accept {
            Self::send_packet(
                socket,
                &conn_arc,
                &accept,
                bandwidth,
                limit_enabled,
                auth,
                event_sender,
                dropped_events,
            )
            .await
            .map(|_| ())?;
        }

        // Bug №698: the world, right after the accept and before any
        // snapshot — the №698 order, moved here from the packet-type arm,
        // because a confirmed connect no longer travels as a Connect packet
        // and would never pass that arm again.
        Self::send_world_description(
            socket,
            &conn_arc,
            bandwidth,
            limit_enabled,
            auth,
            event_sender,
            dropped_events,
            world_description,
            weather,
        )
        .await?;

        Ok(())
    }

    /// Stage I: the once-a-second sweep for the tables that used to be cleaned
    /// only when a new entry arrived. A slow, quiet spray could keep stale rows
    /// resident indefinitely; this pass runs on wall-clock time, not on traffic.
    pub(super) fn sweep_periodic_tables(
        connect_limits: &Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
        connect_swept: &Mutex<Instant>,
        peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
        peer_replay_swept: &mut Instant,
        auth: &WireAuth,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    ) {
        let now = Instant::now();
        {
            let mut limits = connect_limits.lock();
            let mut swept = connect_swept.lock();
            Self::sweep_connect_limits(&mut limits, &mut swept, now);
        }
        {
            let mut windows = peer_replay.lock();
            sweep_address_table(&mut windows, peer_replay_swept, now);
        }
        {
            let mut out_seq = auth.out_seq.lock();
            let mut swept = auth.out_seq_swept.lock();
            sweep_address_table(&mut out_seq, &mut swept, now);
        }
        {
            // Bug №1057: the derived connection keys are an address table too;
            // an entry whose connection went away without a Disconnect must
            // not stay resident.
            let mut keys = auth.peer_keys.lock();
            let mut swept = auth.peer_keys_swept.lock();
            sweep_address_table(&mut keys, &mut swept, now);
        }
        // Half-finished client messages expire even when no further fragment
        // of them ever arrives, returning their charged bytes to the shared
        // assembler budget.
        for conn in connections.read().values() {
            conn.sweep_fragments();
        }
    }

    /// Remove every connection that stopped answering (bug №28). Removal and
    /// event emission go through one helper so each timeout is reported
    /// exactly once even if a manual disconnect races it (bug №32).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn sweep_timeouts(
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        // Bug №30 (B): the sweep deletes the rings of the connections it reaps,
        // where the delta compressor's remove_client used to sit.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        event_sender: &EventSink,
        // Bug №613: the bounded event queue drops what it cannot hold, and
        // this is where that drop is counted.
        dropped_events: &AtomicU64,
        // Bug №216: the challenge pass rides the same once-a-second sweep.
        pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
        // Bug №1057: reaped connections take their derived keys with them.
        auth: &WireAuth,
    ) {
        // Bug №216: challenges whose address never came back — expired, or
        // never honest — go with the once-a-second pass. The table only
        // grows through Connect-spam otherwise, so the sweep is what makes
        // the challenge memory bounded in reality, not just by its CAP.
        pending_challenges.write().retain(|addr, pending| {
            let keep = pending.since.elapsed() <= CHALLENGE_TTL;
            if !keep {
                debug!("challenge for {addr} expired unanswered");
            }
            keep
        });
        let timed_out: Vec<(u32, SocketAddr)> = {
            let conns = connections.read();
            conns
                .iter()
                .filter(|(_, conn)| conn.is_timed_out())
                .map(|(id, conn)| (*id, conn.addr))
                .collect()
        };
        // Bug №219: Connected, but the game layer never registered the
        // player (failed spawn, entity cap, a forgotten add_player
        // registration). The snapshot gate keeps every state byte back in
        // exactly this state, so the client sits on a silent socket for the
        // whole session unless this pass ends it.
        let unregistered: Vec<(u32, SocketAddr)> = {
            let conns = connections.read();
            let layers = client_layers.read();
            conns
                .iter()
                .filter(|(_, conn)| {
                    conn.state() == ConnectionState::Connected
                        && !layers.contains_key(&conn.id)
                        && conn.age_connected() >= PLAYER_WAIT_TIMEOUT
                })
                .map(|(id, conn)| (*id, conn.addr))
                .collect()
        };
        // Bug №786 (this pass was introduced under the canceled warnings
        // registry, which called it №272 — .DOC/BUGS.md's №272 is an unrelated
        // render defect): this sweep runs once a second, so it is also where
        // the per-connection reliable-window overflow gets reported — in bulk,
        // once per connection, instead of once per dropped entry.
        //
        // Bug №786, the two fixes on top of that shape: (1) the pass used to
        // read the CUMULATIVE counter with `since = 0`, so after the first
        // aged-out entry the same total was re-warned every second for the
        // rest of the session — 228 lines for one acceptance client; the
        // per-connection report mark makes each second's line carry only NEW
        // drops. (2) the message claimed "no retransmit layer exists, so these
        // were never recoverable" — stale since №215 (2026-10-20): the
        // reliable send ledger retransmits lost packets independently of this
        // bounded mirror queue (bug №14), which is GC bookkeeping, not the
        // delivery truth. A non-zero delta repeated every second is now the
        // signal the line is for: the peer's acks have stopped arriving.
        {
            let conns = connections.read();
            let mut dropped_total = 0u64;
            let mut worst: Option<(u32, u64)> = None;
            for (id, conn) in conns.iter() {
                let drops = conn.pending_ack_drops_unreported();
                if drops > 0 {
                    dropped_total += drops;
                    if worst.is_none_or(|(_, d)| drops > d) {
                        worst = Some((*id, drops));
                    }
                }
            }
            if let Some((id, _)) = worst {
                // Bug №967: the summary said only how MANY entries aged out.
                // The first sequence that aged out says which window overflowed,
                // which is the whole reason the accessor exists.
                let first_aged_out = conns
                    .get(&id)
                    .and_then(|conn| conn.first_pending_ack_drop());
                warn!(
                    "reliable windows: {dropped_total} pending-ack entries aged out in the \
                     last second across {} connections (worst: conn {id}, first aged-out \
                     seq: {first_aged_out:?}); the reliable send ledger retransmits \
                     independently of this mirror (bugs №14, №215)",
                    conns.len(),
                );
            }
        }
        for (id, addr) in timed_out {
            if Self::remove_connection(
                connection_by_addr,
                connections,
                pending_confirms,
                client_layers,
                auth,
                id,
                addr,
            ) {
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientDisconnected {
                        connection_id: id,
                        reason: DisconnectReason::Timeout,
                    },
                );
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientTimeout { connection_id: id },
                );
            }
        }
        for (id, addr) in unregistered {
            warn!(
                "connection {id}: player never registered within {PLAYER_WAIT_TIMEOUT:?}; \
                 disconnecting (the layer gate holds all state until has_player turns \
                 true — bug №219)"
            );
            // Same one-shot helper as the timeout sweep (bug №32): the removal
            // either happens here exactly once, or never because a manual
            // disconnect raced it.
            if Self::remove_connection(
                connection_by_addr,
                connections,
                pending_confirms,
                client_layers,
                auth,
                id,
                addr,
            ) {
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::Error {
                        connection_id: Some(id),
                        error: format!("player never registered within {PLAYER_WAIT_TIMEOUT:?}"),
                    },
                );
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientDisconnected {
                        connection_id: id,
                        reason: DisconnectReason::Timeout,
                    },
                );
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientTimeout { connection_id: id },
                );
            }
        }
    }

    /// Erase a connection from every table. Returns true if it was present —
    /// callers emit disconnect events only then, so a timeout racing a manual
    /// disconnect cannot double-report (bug №32).
    pub(super) fn remove_connection(
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        // Bug №30 (B): the pending rings die with their client — a reconnect
        // must not inherit sends queued for a predecessor. Takes the spot the
        // stateless delta compressor's remove_client used to hold.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        // Bug №1057: the connection's derived keys go with it.
        auth: &WireAuth,
        connection_id: u32,
        addr: SocketAddr,
    ) -> bool {
        let removed = connections.write().remove(&connection_id);
        // Bug №929: only remove addr mapping if it still belongs to this
        // connection. A reconnect/admit may have claimed the same addr for a
        // new connection id; unconditional remove would ghost the new session.
        // The key entry follows the same rule: a replaced session's keys are
        // already the newcomer's and must not be erased with the zombie.
        let owned = {
            let mut by_addr = connection_by_addr.write();
            let owned = by_addr.get(&addr) == Some(&connection_id);
            if owned {
                by_addr.remove(&addr);
            }
            owned
        };
        if owned {
            auth.remove_peer(addr);
        }
        pending_confirms.lock().remove(&connection_id);
        client_layers.write().remove(&connection_id);
        removed.is_some()
    }

    /// Bug №749: claim the address for a fresh connection and retire whoever
    /// the maps still believed belonged there. A client that dies without a
    /// disconnect leaves its session until the timeout sweep runs; when a
    /// re-connecting client (re-bound to the same UDP port) answers that
    /// address's challenge, its new session must not inherit the zombie's
    /// rows — and the zombie's leftover must reach the game layer through the
    /// same event the sweep itself would have raised, so `players` is
    /// despawned by one path only.
    // The shared maps and event plumbing stay explicit, like send_snapshots
    // above, keeping each lock's borrow scope narrow at its use sites.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn claim_addr_and_evict_replaced_session(
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        addr: SocketAddr,
        new_id: u32,
    ) -> Option<u32> {
        let old_id = connection_by_addr.write().insert(addr, new_id)?;
        connections.write().remove(&old_id);
        pending_confirms.lock().remove(&old_id);
        client_layers.write().remove(&old_id);
        // The same pair the timeout sweep raises, in the same order: the
        // leftover is retired by the address claim, and the game layer must
        // see the disconnect it would have seen from the sweep (the claim
        // path used to emit only the timeout, so a consumer keyed on the
        // disconnect event missed this removal path entirely).
        emit_event(
            event_sender,
            dropped_events,
            ServerEvent::ClientDisconnected {
                connection_id: old_id,
                reason: DisconnectReason::Timeout,
            },
        );
        emit_event(
            event_sender,
            dropped_events,
            ServerEvent::ClientTimeout {
                connection_id: old_id,
            },
        );
        Some(old_id)
    }

    /// Disconnect a client. Returns true if this call actually removed the
    /// connection — callers emit disconnect events only then, so running this
    /// against an already-removed id (or racing the timeout sweep) cannot
    /// double-report (bug №32, №80).
    pub fn disconnect_client(&self, connection_id: u32, reason: DisconnectReason) -> bool {
        let Some(conn) = self.get_connection(connection_id) else {
            return false;
        };

        // Bug №172: queue the farewell instead of spawning a task for it.
        let header = PacketHeader::new(
            PacketType::Disconnect,
            ChannelType::ReliableOrdered,
            conn.next_sequence(ChannelType::ReliableOrdered),
            0,
            0,
            0,
        );
        if let Some(out) = OutgoingPacket::new(
            header,
            DisconnectPacket {
                reason,
                session: conn.session(),
            },
        ) {
            self.enqueue(conn.clone(), vec![out]);
        }

        if Self::remove_connection(
            &self.connection_by_addr,
            &self.connections,
            &self.pending_confirms,
            &self.client_layers,
            &self.wire_auth,
            connection_id,
            conn.addr,
        ) {
            emit_event(
                &self.event_sender,
                &self.dropped_events,
                ServerEvent::ClientDisconnected {
                    connection_id,
                    reason,
                },
            );
            true
        } else {
            false
        }
    }

    pub fn disconnect_all(&self, reason: DisconnectReason) {
        let ids: Vec<u32> = self.connections.read().keys().copied().collect();
        for id in ids {
            self.disconnect_client(id, reason);
        }
    }

    pub fn check_timeouts(&self) {
        let mut timed_out = Vec::new();
        {
            let conns = self.connections.read();
            for (id, conn) in conns.iter() {
                if conn.is_timed_out() {
                    timed_out.push(*id);
                }
            }
        }

        for id in timed_out {
            // Bug №80: emit ClientTimeout only if we actually removed the
            // connection — the sweep loop or a manual disconnect may have
            // raced us, and double-emission breaks the №32 uniqueness contract.
            if self.disconnect_client(id, DisconnectReason::Timeout) {
                emit_event(
                    &self.event_sender,
                    &self.dropped_events,
                    ServerEvent::ClientTimeout { connection_id: id },
                );
            }
        }
    }
}
