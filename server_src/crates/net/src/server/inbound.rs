//! The receive half of the server: the socket loop that feeds every datagram
//! through the admission pipeline, and the packet dispatch that turns a
//! validated datagram into handshake, session and game-layer effects.

use super::auth::WireAuth;
use super::config::{ConnectLimit, ServerConfig, CHALLENGE_TTL, PENDING_CHALLENGE_CAP};
use super::events::{emit_event, EventSink, ServerEvent};
use super::gate::validate_inbound_datagram;
use super::handshake::{server_root, PendingChallenge};
use super::layers::{apply_resync_request, install_layer_sync_report, ClientLayerTrack};
use super::send::{send_command_rejection, send_pong, send_reject};
use super::session::{GatedPayload, SessionRejectCounters};
use super::tables::{arm_peer_replay, PeerReplay};
use super::wire::deserialize_limited;
use super::NetServer;
use crate::bandwidth::BandwidthTracker;
use crate::connection::{Connection, ConnectionState, ReliableArrival};
use crate::fragment::{fragment_origin, is_client_fragmentable_packet_type, FragmentBudget};
use crate::limits::{
    effective_inbound_bps, RateWindow, TokenBucket, MAX_DATAGRAM_BYTES, MAX_PACKET_BUCKET_ENTRIES,
    MAX_PREAUTH_ENTRIES,
};
use crate::snapshot::{LayerBase, LAYER_COUNT};
use parking_lot::{Mutex, RwLock};
use rfs_core::packet::*;
use rfs_core::time::Tick;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::UdpSocket;
use tracing::{debug, error, warn};
use uuid::Uuid;

impl NetServer {
    pub(super) fn start_receive_loop(&self) {
        let socket = self.socket.clone();
        let connections = self.connections.clone();
        let connection_by_addr = self.connection_by_addr.clone();
        let next_id = self.next_connection_id.clone();
        let config = self.config.clone();
        let bandwidth_tracker = self.bandwidth_tracker.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        // Stage I: always finite and clamped. "Disabled" now selects the
        // default finite budget instead of an unbounded receive path.
        let inbound_cap = effective_inbound_bps(
            self.config.max_inbound_bps,
            self.config.enable_inbound_limit,
        );
        let fragment_budget = self.fragment_budget.clone();
        let connect_limits = self.connect_limits.clone();
        let connect_swept = self.connect_swept.clone();
        let running = self.running.clone();
        let event_sender = self.event_sender.clone();
        // Bug №613: the drop counter travels with the sender into the task, or a
        // bounded queue would drop events with nothing left to report it.
        let dropped_events = self.dropped_events.clone();
        let current_tick = self.current_tick.clone();
        let server_time = self.server_time.clone();
        // MATCH-02: the id is read per handshake, not captured here: `start`
        // can outlive several matches in one process.
        let match_id = self.match_id.clone();
        // Bug №30 (B): the receive path installs confirmed bases on reports.
        let pending_confirms = self.pending_confirms.clone();
        let client_layers = self.client_layers.clone();
        // Bug №700: the auth key goes with the loop, and every datagram
        // opens its block before any packet parsing. A datagram that does
        // not open is indistinguishable from network noise: dropped with a
        // count, no state touched.
        let auth = self.wire_auth.clone();
        // Per-peer replay windows, keyed the same way the handshake rate
        // table is, bounded with the same TTL sweep shape. Shared with the
        // send loop so their TTL is swept once a second even on a quiet socket.
        let peer_replay = self.peer_replay.clone();
        let world_description = self.world_description.clone();
        let weather = self.weather.clone();
        // Bug №216: the challenge table and the spoof counter travel with the
        // loop — the handshake happens inside the receive path itself.
        let pending_challenges = self.pending_challenges.clone();
        let session_rejects = self.session_rejects.clone();

        let handle = tokio::spawn(async move {
            // One byte beyond the hard cap lets `recv_from` report an
            // oversized datagram instead of silently truncating a legal one.
            let mut buf = vec![0u8; MAX_DATAGRAM_BYTES + 1];
            // Pre-auth admission is local to the receive task by design: it
            // bounds work, never game state, and dies with the socket.
            let mut preauth: HashMap<IpAddr, (Instant, RateWindow)> =
                HashMap::with_capacity(MAX_PREAUTH_ENTRIES);
            let mut global_preauth = RateWindow::new(Instant::now());
            let mut preauth_swept = Instant::now();
            // Bug №880: keyed by full source address, bounded like the other
            // address tables, and local to the receive task.
            let mut packet_buckets: HashMap<SocketAddr, (Instant, TokenBucket)> =
                HashMap::with_capacity(MAX_PACKET_BUCKET_ENTRIES);
            let mut packet_bucket_swept = Instant::now();
            let mut peer_replay_swept = Instant::now();

            while *running.lock() {
                match socket.recv_from(&mut buf).await {
                    Ok((len, addr)) => {
                        let datagram = &buf[..len];
                        // One ordered pipeline owns every front-door gate. The
                        // old receive loop restated this order inline, which
                        // made it easy to add a new gate in the wrong place
                        // (e.g. charging a forged packet to the byte budget).
                        let validated = match validate_inbound_datagram(
                            datagram,
                            addr,
                            Instant::now(),
                            &auth,
                            &mut global_preauth,
                            &mut preauth,
                            &mut preauth_swept,
                            &mut packet_buckets,
                            &mut packet_bucket_swept,
                            &bandwidth_tracker,
                            inbound_cap,
                            &peer_replay,
                            &mut peer_replay_swept,
                            &connection_by_addr,
                            &pending_challenges,
                        ) {
                            Ok(validated) => validated,
                            Err(rejection) => {
                                // The reason is the difference between a
                                // network problem and a protocol one; it used
                                // to vanish here.
                                tracing::debug!(
                                    "inbound datagram from {addr} rejected: {rejection:?}"
                                );
                                continue;
                            }
                        };
                        let data = validated.packet;
                        let wire_seq = validated.seq;
                        // MATCH-02: copy the id out of the lock before the
                        // await. Holding the read guard in a function argument
                        // kept it alive across `handle_received_packet`, which
                        // is not `Send` and would have pinned the whole receive
                        // task to one thread.
                        let current_match_id = *match_id.read();

                        if let Err(e) = Self::handle_received_packet(
                            &socket,
                            &connections,
                            &connection_by_addr,
                            &next_id,
                            &config,
                            &bandwidth_tracker,
                            limit_enabled,
                            &connect_limits,
                            &connect_swept,
                            &event_sender,
                            &dropped_events,
                            &current_tick,
                            &server_time,
                            current_match_id,
                            &pending_confirms,
                            &client_layers,
                            &fragment_budget,
                            &auth,
                            &world_description,
                            &weather,
                            &pending_challenges,
                            &session_rejects,
                            &peer_replay,
                            wire_seq,
                            addr,
                            data.as_ref(),
                        )
                        .await
                        {
                            warn!("Error handling packet from {}: {}", addr, e);
                            emit_event(
                                &event_sender,
                                &dropped_events,
                                ServerEvent::Error {
                                    connection_id: None,
                                    error: e.to_string(),
                                },
                            );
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
                            // This is the everyday echo of a peer that died
                            // between our send and its reply — a killed
                            // client, a closed NAT mapping — not a server
                            // fault: one acceptance session logged 4088 of
                            // these at ERROR for a single client stopped
                            // mid-run. They go to the debug channel
                            // (observable when asked for, silent at the
                            // shipped INFO level); every other error keeps
                            // its level. Bug №785.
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

    // The per-connection shared state is passed explicitly rather than
    // bundled into a context struct, to keep the borrow scopes of the
    // individual locks narrow and obvious at each use site.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_received_packet(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        next_id: &Arc<Mutex<u32>>,
        config: &ServerConfig,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        connect_limits: &Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
        connect_swept: &Mutex<Instant>,
        event_sender: &EventSink,
        // Bug №613: the bounded event queue drops what it cannot hold, and
        // this is where that drop is counted.
        dropped_events: &AtomicU64,
        current_tick: &Arc<Mutex<Tick>>,
        server_time: &Arc<Mutex<f64>>,
        match_id: Uuid,
        // Bug №30 (B): the receive path installs confirmed bases on reports.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        // Stage I: the one fragment byte budget shared by every peer.
        fragment_budget: &Arc<FragmentBudget>,
        // Bug №700: unsealing happens in the receive loop; what reaches here
        // is an already-verified payload. The auth handle serves the OUTGOING
        // side (rejects) and the world reference serves the №698 connect path.
        auth: &Arc<WireAuth>,
        world_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: the weather travels with the map at the same door.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
        // Bug №216: the challenge table and the gate's counter, both part of
        // the handshake the receive path now owns.
        pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
        session_rejects: &Arc<SessionRejectCounters>,
        // Stage I: the inbound replay windows live here; the matched
        // Confirm arms them from its authenticated sequence, never a claim.
        peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
        // Sequence stripped from the authenticated wire block by the front
        // door; reused here to seed the new session's replay window.
        wire_seq: u64,
        addr: SocketAddr,
        data: &[u8],
    ) -> anyhow::Result<()> {
        if data.len() < HEADER_SIZE {
            return Err(anyhow::anyhow!(
                "Packet too small: {} < {}",
                data.len(),
                HEADER_SIZE
            ));
        }

        let (header, payload) = deserialize_packet(data)?;

        // Bug №176: the header carries a version, and a Connect carries
        // `protocol_version`, but neither was ever checked. A mismatched
        // client is admitted, and because the packet enums are positional the
        // two sides then disagree about what every subsequent field means.
        // Reject before any state is allocated.
        if header.version != PROTOCOL_VERSION {
            warn!(
                "rejecting packet from {addr}: header version {} != {PROTOCOL_VERSION}",
                header.version
            );
            return Ok(());
        }

        // Bug №749: the handshake owns the address before any session does.
        // Connect and ConnectConfirm take the challenge flow even when the
        // address already maps to a connection: a client re-connecting from a
        // port the server still believes belongs to a zombie (a client that
        // died without a disconnect; the reused UDP port of the next client)
        // must reach the handshake. The old routing swallowed that Connect
        // into the dead session — the newcomer starved on a silent socket
        // while its inputs rode the zombie's session to `accepted = false`
        // acks from an already-despawned player.
        let packet_type = PacketType::from_u8(header.packet_type);
        // A reachability probe opens no session and needs none: answer the
        // nonce under the same PSK the datagram was authenticated with, then
        // return. The admission pipeline above already bounded who can ask
        // (packet bucket, pre-auth windows, HMAC, byte budget), and the echo
        // is the size of the question, so there is nothing to amplify.
        if packet_type == Some(PacketType::ServerPing) {
            if let Ok(ping) = deserialize_limited::<PingPacket>(payload) {
                send_pong(socket, addr, ping.nonce, auth, bandwidth).await?;
            }
            return Ok(());
        }
        let existing = if matches!(
            packet_type,
            Some(PacketType::Connect) | Some(PacketType::ConnectConfirm)
        ) {
            None
        } else {
            connection_by_addr.read().get(&addr).copied()
        };
        let connection_id = {
            if let Some(id) = existing {
                id
            } else {
                // Bug №27: only a Connect opens a connection. Any other packet
                // from an unknown address is stray traffic (late duplicate,
                // scanner, spoof) — it must not allocate state or spawn a player.
                // Bug №216: except the handshake's own proof-of-life — the
                // Confirm answers a challenge we sent, and is the ONLY packet
                // that may complete the registration of an unknown address.
                if !matches!(
                    packet_type,
                    Some(PacketType::Connect) | Some(PacketType::ConnectConfirm)
                ) {
                    return Ok(());
                }
                // ...and Connects themselves are rate-limited per address, so
                // one sender cannot spray registrations at full line rate.
                // The Confirm shares the bucket: its cost is comparable, and
                // the honest path (Connect + Confirm + retries) stays far
                // below the burst.
                if !Self::check_connect_rate(connect_limits, connect_swept, addr) {
                    return Ok(());
                }
                // Stage I: a Connect does NOT touch the replay
                // window. Its UDP source address is a claim, not proof; the
                // window is armed only after a matching Confirm below.

                // Bug �216: a Confirm without a pending challenge, with the
                // wrong nonce, or long after the challenge left, is refused �
                // the address proves nothing on its own.
                // Bug �902: only consume the pending entry on a successful
                // match. A stale/wrong-nonce Confirm must not destroy a valid
                // pending challenge, otherwise a lost or reordered Confirm
                // forces the client to restart the handshake from Connect.
                if PacketType::from_u8(header.packet_type) == Some(PacketType::ConnectConfirm) {
                    match deserialize_limited::<ConnectConfirmPacket>(payload) {
                        Ok(confirm) => {
                            let (matched, no_pending) = {
                                let mut pending_map = pending_challenges.write();
                                match pending_map.get(&addr) {
                                    Some(pending)
                                        if pending.nonce == confirm.nonce
                                            && pending.since.elapsed() <= CHALLENGE_TTL =>
                                    {
                                        (pending_map.remove(&addr), false)
                                    }
                                    Some(pending) if pending.since.elapsed() > CHALLENGE_TTL => {
                                        pending_map.remove(&addr);
                                        debug!(
                                            "ignoring ConnectConfirm from {addr}: pending challenge expired; client should retry Connect"
                                        );
                                        (None, false)
                                    }
                                    Some(_) => {
                                        debug!(
                                            "ignoring ConnectConfirm with wrong nonce from {addr}; keeping pending challenge"
                                        );
                                        (None, false)
                                    }
                                    None => (None, true),
                                }
                            };
                            if let Some(pending) = matched {
                                // Stage I: the nonce matched, so this
                                // address really answered OUR challenge. Seed
                                // the window from the confirmed sequence: a
                                // reconnect that kept counting is accepted,
                                // and a replay of the Confirm itself is not.
                                arm_peer_replay(peer_replay, addr, wire_seq);
                                Self::admit_connection(
                                    socket,
                                    connections,
                                    connection_by_addr,
                                    next_id,
                                    config,
                                    bandwidth,
                                    limit_enabled,
                                    auth,
                                    event_sender,
                                    dropped_events,
                                    current_tick,
                                    server_time,
                                    match_id,
                                    world_description,
                                    weather,
                                    pending_confirms,
                                    client_layers,
                                    fragment_budget,
                                    pending.root,
                                    pending.connect,
                                    addr,
                                )
                                .await?;
                                return Ok(());
                            }
                            // Bug #902: a duplicate/retried Confirm after admission
                            // usually means the client missed ConnectAccept. Resend
                            // Accept for an already-connected address instead of
                            // silently dropping, keeping the handshake idempotent.
                            if no_pending {
                                let existing_conn = {
                                    let by_addr = connection_by_addr.read();
                                    let id = by_addr.get(&addr).copied();
                                    drop(by_addr);
                                    id.and_then(|id| connections.read().get(&id).cloned())
                                };
                                if let Some(conn) = existing_conn {
                                    if conn.state() == ConnectionState::Connected {
                                        let (tick, time) =
                                            { (current_tick.lock().value(), *server_time.lock()) };
                                        if let Some(accept) =
                                            conn.send_connect_accept(tick, time, match_id)
                                        {
                                            debug!(
                                                "resending ConnectAccept to {addr} for duplicate ConnectConfirm without pending challenge"
                                            );
                                            let _ = Self::send_packet(
                                                socket,
                                                &conn,
                                                &accept,
                                                bandwidth,
                                                limit_enabled,
                                                auth,
                                                event_sender,
                                                dropped_events,
                                            )
                                            .await;
                                        }
                                        // Stage I: a complete retry answer also
                                        // carries the map. A client that missed
                                        // the first Accept missed the map with
                                        // it; sending only the Accept left it
                                        // connected but blind to the world.
                                        let _ = Self::send_world_description(
                                            socket,
                                            &conn,
                                            bandwidth,
                                            limit_enabled,
                                            auth,
                                            event_sender,
                                            dropped_events,
                                            world_description,
                                            weather,
                                        )
                                        .await;
                                    } else {
                                        debug!(
                                            "ignoring ConnectConfirm from {addr}: no pending challenge and connection not in Connected state"
                                        );
                                    }
                                } else {
                                    debug!(
                                        "ignoring ConnectConfirm from {addr}: no pending challenge and no known connection; client should retry Connect"
                                    );
                                }
                            }
                            return Ok(());
                        }
                        Err(e) => {
                            warn!("malformed ConnectConfirm from {addr}: {e}");
                            return Ok(());
                        }
                    }
                }

                // Bug №176: check the build before allocating a slot. A
                // mismatched client must not consume a connection id, and must
                // not get as far as ClientConnected.
                let connect = match deserialize_limited::<ConnectPacket>(payload) {
                    Ok(connect) if connect.protocol_version != PROTOCOL_VERSION => {
                        warn!(
                            "rejecting Connect from {addr}: protocol {} != {PROTOCOL_VERSION}",
                            connect.protocol_version
                        );
                        let reject = ConnectRejectPacket {
                            reason: ConnectRejectReason::VersionMismatch,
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
                    }
                    Ok(connect) => connect,
                    Err(e) => {
                        // An undecodable Connect is malformed, not a version
                        // problem — drop it silently rather than allocating.
                        warn!("rejecting malformed Connect from {addr}: {e}");
                        return Ok(());
                    }
                };

                // Bug №1057: a retried Connect from the connection that is
                // already admitted is not a new handshake. The client keeps
                // its session root (it ignores a later Challenge), so starting
                // a second agreement here would admit under a root the client
                // never adopts and seal the Accept with a key it cannot open.
                // Resend the existing Accept under the stored handshake key
                // instead. A DIFFERENT client nonce is a genuinely fresh
                // client at an address the server still believes alive
                // (bug №749), so that keeps the challenge flow.
                let admitted = {
                    let id = connection_by_addr.read().get(&addr).copied();
                    match id {
                        Some(id) => connections.read().get(&id).cloned(),
                        None => None,
                    }
                };
                if let Some(conn) = admitted {
                    if conn.state() == ConnectionState::Connected
                        && (conn.admitted_client_nonce() == Some(connect.client_nonce)
                            || auth.peer_client_nonce(addr) == Some(connect.client_nonce))
                    {
                        let accept = {
                            let tick = current_tick.lock().value();
                            let time = *server_time.lock();
                            conn.send_connect_accept(tick, time, match_id)
                        };
                        if let Some(accept) = accept {
                            debug!(
                                "Connect retry from already-admitted {addr}: resending ConnectAccept"
                            );
                            Self::send_packet(
                                socket,
                                &conn,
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
                        // Bug №993: the retry answer carries the world too.
                        // A client that missed the Accept missed the map and
                        // the weather sent right behind it; the duplicate
                        // Confirm branch already resends both, and this branch
                        // must not be the poorer twin. The map keeps its own
                        // retry cooldown; the weather is repeated unconditionally
                        // (Stage III / 6.4: a lost weather datagram is otherwise
                        // permanent once the client stops retrying).
                        let _ = Self::send_world_description(
                            socket,
                            &conn,
                            bandwidth,
                            limit_enabled,
                            auth,
                            event_sender,
                            dropped_events,
                            world_description,
                            weather,
                        )
                        .await;
                        return Ok(());
                    }
                }

                // Bug №216: the address claim is NOT trusted yet. Registration
                // does not happen here — the source field of a UDP datagram is
                // raw and can be written by anyone, and a bare Connect would
                // bind the victim's address to the attacker. Instead: mint a
                // nonce, remember this Connect, and challenge the claimed
                // socket. Only the real listener of that address ever sees the
                // challenge, and only its Confirm carries the nonce.
                // Bug №216: ...challenge... (the serialized challenge leaves
                // the lock scope BEFORE the socket write: a parking_lot guard
                // is not Send, and this whole arm must stay a Send future.)
                // Bug №1057 (item 1.2): the Connect carries the client's
                // ephemeral public key. The Challenge answers with ours and a
                // nonce; from the X25519 shared secret both sides derive the
                // handshake root. The Challenge itself stays on the PSK: the
                // client cannot derive anything from the shared secret before
                // it has read our public key out of this datagram.
                let challenge: Result<(u128, [u8; 32]), ConnectRejectReason> = {
                    let mut pending = pending_challenges.write();
                    if pending.len() >= PENDING_CHALLENGE_CAP {
                        pending.retain(|_, p| p.since.elapsed() <= CHALLENGE_TTL);
                    }
                    // Bug #902: if the same address retries Connect while its
                    // challenge is still pending, resend the same nonce instead of
                    // minting a new one. This makes Connect idempotent under UDP
                    // loss and avoids invalidating an in-flight Confirm.
                    // Bug №1057: the same idempotency keeps the server's
                    // ephemeral key and root; only a restarted client (a new
                    // nonce or public key) needs a new exchange.
                    if let Some(existing) = pending.get_mut(&addr) {
                        if existing.since.elapsed() <= CHALLENGE_TTL {
                            if existing.connect.client_nonce == connect.client_nonce
                                && existing.connect.client_pubkey == connect.client_pubkey
                            {
                                existing.connect = connect.clone();
                                existing.since = Instant::now();
                                existing.last_sent = Instant::now();
                                debug!("resending existing ConnectChallenge for {addr}; Connect is idempotent while challenge pending");
                                Ok((existing.nonce, existing.server_pubkey))
                            } else {
                                // The client restarted its attempt: its
                                // ephemeral changed, so the old root is dead.
                                // Keep the address's challenge nonce and redo
                                // the exchange against the new public key.
                                match server_root(&connect, existing.nonce) {
                                    Some((server_pubkey, root)) => {
                                        existing.connect = connect.clone();
                                        existing.server_pubkey = server_pubkey;
                                        existing.root = root;
                                        existing.since = Instant::now();
                                        existing.last_sent = Instant::now();
                                        Ok((existing.nonce, server_pubkey))
                                    }
                                    None => Err(ConnectRejectReason::InvalidData),
                                }
                            }
                        } else {
                            pending.remove(&addr);
                            let nonce = Uuid::new_v4().as_u128();
                            match server_root(&connect, nonce) {
                                Some((server_pubkey, root)) => {
                                    pending.insert(
                                        addr,
                                        PendingChallenge {
                                            nonce,
                                            connect: connect.clone(),
                                            since: Instant::now(),
                                            last_sent: Instant::now(),
                                            server_pubkey,
                                            root,
                                        },
                                    );
                                    Ok((nonce, server_pubkey))
                                }
                                None => Err(ConnectRejectReason::InvalidData),
                            }
                        }
                    } else if pending.len() >= PENDING_CHALLENGE_CAP {
                        warn!(
                            "challenge table full after TTL sweep ({}), rejecting Connect from {addr}",
                            pending.len()
                        );
                        Err(ConnectRejectReason::ServerFull)
                    } else {
                        let nonce = Uuid::new_v4().as_u128();
                        match server_root(&connect, nonce) {
                            Some((server_pubkey, root)) => {
                                pending.insert(
                                    addr,
                                    PendingChallenge {
                                        nonce,
                                        connect: connect.clone(),
                                        since: Instant::now(),
                                        last_sent: Instant::now(),
                                        server_pubkey,
                                        root,
                                    },
                                );
                                Ok((nonce, server_pubkey))
                            }
                            None => Err(ConnectRejectReason::InvalidData),
                        }
                    }
                };
                let challenge_or_reject = match challenge {
                    Ok((nonce, server_pubkey)) => {
                        let challenge = ConnectChallengePacket {
                            nonce,
                            server_pubkey,
                            // Echo the attempt this answers: the client uses
                            // it to tell a fresh Challenge from a replayed one
                            // when it must re-base its window.
                            client_nonce: connect.client_nonce,
                        };
                        let header = PacketHeader::new(
                            PacketType::ConnectChallenge,
                            ChannelType::ReliableOrdered,
                            0,
                            0,
                            0,
                            0,
                        );
                        serialize_packet(&challenge, header)?
                    }
                    Err(reason) => {
                        let reject = ConnectRejectPacket { reason };
                        let header = PacketHeader::new(
                            PacketType::ConnectReject,
                            ChannelType::ReliableOrdered,
                            0,
                            0,
                            0,
                            0,
                        );
                        serialize_packet(&reject, header)?
                    }
                };
                // No window reset on a resent or freshly minted challenge:
                // only the Confirm's nonce can prove this address.
                // Bug №1057: the Challenge rides the PSK MAC, not a derived
                // key: the client needs the server public key inside it before
                // any X25519 root can exist on its side.
                send_reject(socket, addr, &challenge_or_reject, auth, bandwidth).await?;
                return Ok(());
            }
        };

        let conn = connections.read().get(&connection_id).cloned();

        if let Some(conn) = conn {
            // Bug №216: the session gate. Heartbeat, Input and Command ARE the
            // packets a spoofed source would ride — they act as someone. The
            // session echo was carried over the accept, which only the real
            // listener of the claimed address ever received, so a mismatch
            // proves the datagram did not come from that listener. Refused
            // before any state (ack bookkeeping, liveness, ledgers) is touched.
            let now_tick = current_tick.lock().0;
            let gated = match Self::session_gate_verdict(
                &conn,
                header.packet_type,
                payload,
                Some(now_tick),
            ) {
                Ok(gated) => gated,
                Err(reason) => {
                    Self::note_session_reject(reason, session_rejects, connection_id, addr);
                    return Ok(());
                }
            };

            let Some(packet_type) = PacketType::from_u8(header.packet_type) else {
                // The session gate already refused unknown values; keep the
                // invariant local so no future edit can dispatch on a raw u8.
                return Ok(());
            };
            // Stage I: the per-type PPS gate sits AFTER identity verification
            // and BEFORE any state mutation. A spoofed datagram cannot spend a
            // real client's allowance, and a legitimate burst is still bounded
            // per class instead of only by the global byte budget.
            if !conn.admit_packet_type(packet_type) {
                debug!(
                    "packet-type rate gate refused a {packet_type:?} from {addr} on connection {connection_id}"
                );
                return Ok(());
            }
            emit_event(
                event_sender,
                dropped_events,
                ServerEvent::PacketReceived {
                    connection_id,
                    packet_type,
                },
            );

            // Bug №215: the outcome carries both the reply packets and the
            // reliable-arrival verdict the dispatch below needs.
            // Stage I: a Fragment is deferred until its CARRIED message has
            // passed the session gate. The carrier is tracked in the Fragment
            // arm itself: immediately when no message can be dispatched from
            // it, and after the nested gate when one completes.
            let outcome = if packet_type == PacketType::Fragment {
                None
            } else {
                let handled = conn.handle_packet(header, payload)?;
                for packet in &handled.outgoing {
                    Self::send_packet(
                        socket,
                        &conn,
                        packet,
                        bandwidth,
                        limit_enabled,
                        auth,
                        event_sender,
                        dropped_events,
                    )
                    .await
                    .map(|_| ())?;
                }
                Some(handled)
            };

            match PacketType::from_u8(header.packet_type) {
                Some(PacketType::Input) => {
                    // Already decoded by the session gate: no second decode.
                    if let GatedPayload::Input(input) = gated {
                        emit_event(
                            event_sender,
                            dropped_events,
                            ServerEvent::ClientInput {
                                connection_id,
                                input,
                            },
                        );
                    }
                }
                Some(PacketType::Command) => {
                    // Bug №215: only a genuinely NEW reliable datagram applies.
                    // A retransmitted Command arrives because our answer ack
                    // was lost — executing it twice would be manifestly worse
                    // than the answer's delay, which the ledger (№215) now
                    // bounds instead of forever.
                    if outcome.as_ref().and_then(|o| o.reliable_arrival)
                        != Some(ReliableArrival::New)
                    {
                        return Ok(());
                    }
                    if let GatedPayload::Command(command) = gated {
                        // Stage II: the datagram-level ledger cannot see two
                        // different datagrams carrying the same `command_id`,
                        // and a flood of tiny commands was not capped by any
                        // byte budget. The per-connection gate covers both.
                        let admission = conn.admit_command(command.command_id);
                        if let Some(reason) = admission.rejection_reason() {
                            send_command_rejection(
                                socket,
                                &conn,
                                bandwidth,
                                limit_enabled,
                                auth,
                                event_sender,
                                dropped_events,
                                command.command_id,
                                reason,
                            )
                            .await?;
                        } else {
                            emit_event(
                                event_sender,
                                dropped_events,
                                ServerEvent::ClientCommand {
                                    connection_id,
                                    command,
                                },
                            );
                        }
                    }
                }
                Some(PacketType::Connect) => {
                    // Duplicate Connect: our Accept never made it back.
                    // Registration is keyed by addr, so re-sending is idempotent.
                    // Bug №176: a repeat Connect must still be version-checked —
                    // it is a fresh ConnectPacket, and accepting a mismatched
                    // build here would admit it after the first pass.
                    match deserialize_limited::<ConnectPacket>(payload) {
                        Ok(connect) if connect.protocol_version != PROTOCOL_VERSION => {
                            let reject = ConnectRejectPacket {
                                reason: ConnectRejectReason::VersionMismatch,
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
                        }
                        _ => {}
                    }
                    let accept = {
                        let tick = current_tick.lock().value();
                        let time = *server_time.lock();
                        conn.send_connect_accept(tick, time, match_id)
                    };
                    if let Some(accept) = accept {
                        Self::send_packet(
                            socket,
                            &conn,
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
                    // Bug №698: the world, right after the accept and before
                    // any snapshot. The client cannot draw a world it was
                    // never told about, and a snapshot that arrives first
                    // would put entities in a void the client has no
                    // description of.
                    // Stage I: the map keeps its retry cooldown so a reconnect
                    // storm cannot become a bandwidth amplifier. Stage III /
                    // 6.4: weather is a few bytes and MUST be repeated on this
                    // accept retry — the client stops retransmitting once it
                    // sees the Accept, so a lost weather datagram is otherwise
                    // permanent.
                    let _ = Self::send_world_description(
                        socket,
                        &conn,
                        bandwidth,
                        limit_enabled,
                        auth,
                        event_sender,
                        dropped_events,
                        world_description,
                        weather,
                    )
                    .await;
                }
                Some(PacketType::Fragment) => {
                    // Stage I: the carrier's declared type was already limited
                    // by the session gate; re-read it here to identify the
                    // group whose budget must be returned on a nested reject.
                    let Some((declared, msg_id)) = fragment_origin(payload) else {
                        return Ok(());
                    };
                    if !is_client_fragmentable_packet_type(declared) {
                        return Ok(());
                    }
                    if let Some((orig_type, bytes)) = conn.reassemble_fragment(payload) {
                        // The outer Fragment passed the gate for its own
                        // session; the carried message carries its own echo.
                        // Verify it BEFORE handle_packet mutates liveness,
                        // ack fields or the reliable ledgers.
                        let now_tick = current_tick.lock().0;
                        let nested = match Self::session_gate_verdict(
                            &conn,
                            orig_type as u8,
                            &bytes,
                            Some(now_tick),
                        ) {
                            Ok(nested) => nested,
                            Err(reason) => {
                                Self::note_session_reject(
                                    reason,
                                    session_rejects,
                                    connection_id,
                                    addr,
                                );
                                conn.discard_fragment_group(orig_type, msg_id);
                                return Ok(());
                            }
                        };
                        // The outer Fragment paid its own gate; the message it
                        // carried pays the gate of the type it actually is.
                        if !conn.admit_packet_type(orig_type) {
                            debug!(
                                "fragmented {orig_type:?} exceeded its per-type rate gate on connection {connection_id}"
                            );
                            return Ok(());
                        }
                        let fragment_outcome = conn.handle_packet(header, payload)?;
                        for packet in &fragment_outcome.outgoing {
                            Self::send_packet(
                                socket,
                                &conn,
                                packet,
                                bandwidth,
                                limit_enabled,
                                auth,
                                event_sender,
                                dropped_events,
                            )
                            .await
                            .map(|_| ())?;
                        }
                        match nested {
                            GatedPayload::Input(input) => {
                                emit_event(
                                    event_sender,
                                    dropped_events,
                                    ServerEvent::ClientInput {
                                        connection_id,
                                        input,
                                    },
                                );
                            }
                            GatedPayload::Command(command) => {
                                // Stage II: reassembly alone used to be enough
                                // to dispatch, so a retransmitted reliable
                                // fragment could apply a command twice.
                                if fragment_outcome.reliable_arrival != Some(ReliableArrival::New) {
                                    return Ok(());
                                }
                                let admission = conn.admit_command(command.command_id);
                                if let Some(reason) = admission.rejection_reason() {
                                    send_command_rejection(
                                        socket,
                                        &conn,
                                        bandwidth,
                                        limit_enabled,
                                        auth,
                                        event_sender,
                                        dropped_events,
                                        command.command_id,
                                        reason,
                                    )
                                    .await?;
                                } else {
                                    emit_event(
                                        event_sender,
                                        dropped_events,
                                        ServerEvent::ClientCommand {
                                            connection_id,
                                            command,
                                        },
                                    );
                                }
                            }
                            _ => {}
                        }
                    } else {
                        // No carried message can be dispatched from this
                        // datagram (yet), so the carrier's own reliable
                        // sequence is safe to track now. Only the FINAL
                        // fragment used to reach `handle_packet`, so every
                        // earlier carrier left a hole in the receiver's SACK
                        // state.
                        conn.handle_packet(header, payload)?;
                    }
                }
                Some(PacketType::ResyncRequest) => {
                    // Bug №267 (A): a stalled layer asks for an immediate
                    // resync. One bit per connection is enough; the snapshot
                    // pass consumes it on the next tick. Stage I: the request
                    // is quota-gated BEFORE any flag is set, so a client
                    // hammering valid packets cannot turn resync into a work
                    // amplifier.
                    if conn.admit_resync() {
                        apply_resync_request(&conn, payload);
                    } else {
                        debug!("resync request from {addr} exceeded its per-connection quota");
                    }
                }
                Some(PacketType::LayerSync) => {
                    // Bug №30 (B): the client's applied-layer report — the same
                    // numbers its own guard checked deltas against. The session
                    // echo has passed the gate; merge the report and install
                    // whatever pending send it confirms as the layer's new
                    // diff base. The gate already decoded it.
                    if let GatedPayload::LayerSync(report) = gated {
                        install_layer_sync_report(
                            &conn,
                            pending_confirms,
                            client_layers,
                            connection_id,
                            &report,
                        );
                    }
                }
                Some(PacketType::Disconnect) => {
                    // Bug №68: a client Disconnect used to fall into `_ => {}` —
                    // only `last_received` was refreshed (extending the timeout!)
                    // and the player slot stayed occupied until the 10 s sweep.
                    // Remove the connection right here, idempotently.
                    let reason = match gated {
                        GatedPayload::Disconnect(disconnect) => disconnect.reason,
                        _ => DisconnectReason::ClientQuit,
                    };
                    if Self::remove_connection(
                        connection_by_addr,
                        connections,
                        pending_confirms,
                        client_layers,
                        auth,
                        connection_id,
                        addr,
                    ) {
                        emit_event(
                            event_sender,
                            dropped_events,
                            ServerEvent::ClientDisconnected {
                                connection_id,
                                reason,
                            },
                        );
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }
}
