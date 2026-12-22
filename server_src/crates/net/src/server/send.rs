//! The low-level send paths: sealing one packet onto the socket, the
//! heartbeat and retransmit passes, and the rejection datagrams.

use super::auth::{next_out_seq, WireAuth};
use super::events::{emit_event, EventSink, ServerEvent};
use super::wire::is_critical_control_packet;
use super::NetServer;
use crate::bandwidth::{Admission, BandwidthTracker};
use crate::connection::{is_reliable_channel, Connection, ConnectionState, OutgoingPacket};
use parking_lot::RwLock;
use rfs_core::packet::*;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::net::UdpSocket;
use tracing::debug;

/// Bug №700: a rejection datagram carries the same auth block as everything
/// else — a forgeable rejection would be its own attack (spoofed ServerFull
/// rate-limits nobody but lies to the victim with no receipt left behind).
///
/// Bug №1057: this is also the Challenge path, and both stay on the PSK
/// bootstrap (MAC-only). The Challenge cannot be sealed with a derived key:
/// it is the datagram that carries the server's ephemeral public key, so the
/// client could not derive that key before reading it.
pub(super) async fn send_reject(
    socket: &Arc<UdpSocket>,
    addr: SocketAddr,
    packet_data: &[u8],
    auth: &Arc<WireAuth>,
    bandwidth: &BandwidthTracker,
) -> anyhow::Result<()> {
    let seq = next_out_seq(auth, addr);
    let psk = auth.psk_key();
    let mut wire = Vec::with_capacity(crate::auth::AUTH_WIRE_LEN + packet_data.len());
    crate::auth::seal_key(
        psk.as_deref(),
        crate::auth::Direction::ServerToClient,
        seq,
        packet_data,
        &mut wire,
    );
    socket.send_to(&wire, addr).await?;
    bandwidth.record_sent(wire.len());
    Ok(())
}

/// A stateless Pong: the answer to a reachability probe.
///
/// It has no connection to key for, so it rides the same PSK-sealed path the
/// reject does. The nonce echo keeps the answer the size of the question --
/// no amplification.
pub(super) async fn send_pong(
    socket: &Arc<UdpSocket>,
    addr: SocketAddr,
    nonce: u64,
    auth: &Arc<WireAuth>,
    bandwidth: &BandwidthTracker,
) -> anyhow::Result<()> {
    let header = PacketHeader::new(PacketType::ServerPong, ChannelType::Unreliable, 0, 0, 0, 0);
    let packet_data = serialize_packet(&PongPacket { nonce }, header)?;
    send_reject(socket, addr, &packet_data, auth, bandwidth).await
}

/// Stage II: a command refused at the net layer still owes the sender an
/// answer. Without it the client's `CommandAck` waiter hangs until its own
/// timeout and the refusal is indistinguishable from a lost ack. The session
/// echo has already been checked before this is called, so the ack goes only
/// to the peer that actually owns the connection.
#[allow(clippy::too_many_arguments)]
pub(super) async fn send_command_rejection(
    socket: &Arc<UdpSocket>,
    conn: &Arc<Connection>,
    bandwidth: &BandwidthTracker,
    limit_enabled: bool,
    auth: &Arc<WireAuth>,
    event_sender: &EventSink,
    dropped_events: &AtomicU64,
    command_id: u64,
    reason: &'static str,
) -> anyhow::Result<()> {
    let packets = conn.send_command_ack(command_id, false, Some(reason.to_string()));
    for packet in packets {
        NetServer::send_packet(
            socket,
            conn,
            &packet,
            bandwidth,
            limit_enabled,
            auth,
            event_sender,
            dropped_events,
        )
        .await
        .map(|_| ())?;
    }
    Ok(())
}

impl NetServer {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_packet(
        socket: &Arc<UdpSocket>,
        conn: &Connection,
        packet: &OutgoingPacket,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) -> anyhow::Result<bool> {
        // Bug №1057: the accept is the one server datagram whose reader does
        // not have the session key yet (the session is inside it), so it always
        // uses the handshake key. Everything else uses the session key once
        // installed, the PSK before that.
        let key = if packet.header.packet_type == PacketType::ConnectAccept as u8 {
            auth.handshake_outbound(conn.addr)
        } else {
            auth.outbound_key(conn.addr)
        };
        Self::send_packet_keyed(
            socket,
            conn,
            packet,
            bandwidth,
            limit_enabled,
            auth,
            event_sender,
            dropped_events,
            key.as_deref(),
        )
        .await
    }

    /// [`send_packet`] with an explicit key, for the accept door: the world
    /// description rides directly behind Accept and may overtake it on the
    /// way (UDP reorder), so it is sealed with the handshake key the client
    /// already holds, not the session key it learns from Accept (bug №1057).
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_packet_keyed(
        socket: &Arc<UdpSocket>,
        conn: &Connection,
        packet: &OutgoingPacket,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        key: Option<&crate::auth::WireKey>,
    ) -> anyhow::Result<bool> {
        // Bug №700: the wire now also carries the auth block on EVERY
        // datagram, so the MTU guard and the limiter both count it.
        let total_size = crate::auth::AUTH_WIRE_LEN + HEADER_SIZE + packet.payload.len();
        // Bug №30: the MTU comes from the connection's own config — the same
        // value the packet builders fragment against — not a stray constant.
        let max = conn.config.max_packet_size;
        if total_size > max {
            return Err(anyhow::anyhow!(
                "Packet too large: {} > {}",
                total_size,
                max
            ));
        }
        // Bug �39: the limiter gates the wire.
        // Bug �917: do not sleep inside send loop on Admission::Retry; that
        // stalls heartbeats/retransmits/other connections. Return Ok(false)
        // (not sent now). Ledger-tracked reliable packets are retried by the
        // retransmit pass; unreliable traffic is superseded by newer updates.
        // Bug �901: critical control packets (acks/heartbeats/accept) bypass
        // bandwidth admission so snapshot bursts cannot starve connection
        // liveness and command completion.
        if limit_enabled {
            match conn
                .bandwidth_limiter()
                .admit(total_size, is_reliable_channel(packet.header.channel))
            {
                Admission::Send => {}
                Admission::Drop | Admission::Retry(_) => {
                    if !is_critical_control_packet(packet.header.packet_type) {
                        debug!(
                            "bandwidth admit refused for conn {} channel {} ({} B)",
                            conn.id, packet.header.channel, total_size
                        );
                        return Ok(false);
                    }
                }
            }
        }

        let mut buffer = Vec::with_capacity(total_size);
        // Bug №700: the packet bytes are built first, then the auth block
        // rides in front — this is the one production seal for connected
        // sends. Stage I: the counter is shared with the handshake path, so
        // Challenge seq 1 is followed by ConnectAccept seq 2 rather than
        // another 1 that the client would reject as a replay.
        // Bug №732: the header is the hand-rolled fixed 24-byte codec
        // (`PacketHeader::to_wire`); nothing here can fail, no `?` needed.
        let mut packet_bytes = packet.header.to_wire();
        packet_bytes.extend_from_slice(&packet.payload);
        let seq = next_out_seq(auth, conn.addr);
        crate::auth::seal_key(
            key,
            crate::auth::Direction::ServerToClient,
            seq,
            &packet_bytes,
            &mut buffer,
        );

        socket.send_to(&buffer, conn.addr).await?;
        bandwidth.record_sent(total_size);
        if let Some(packet_type) = PacketType::from_u8(packet.header.packet_type) {
            emit_event(
                event_sender,
                dropped_events,
                ServerEvent::PacketSent {
                    connection_id: conn.id,
                    packet_type,
                    bytes: total_size,
                },
            );
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_heartbeats(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        flush_send_failures: &Arc<AtomicU64>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) {
        let mut pending_heartbeats: Vec<(Arc<Connection>, OutgoingPacket)> = Vec::new();

        {
            let conns = connections.read();

            for conn in conns.values() {
                if conn.state() == ConnectionState::Connected && conn.should_send_heartbeat() {
                    if let Some(packet) = conn.send_heartbeat() {
                        // Bug №176: the send stamp was never refreshed on the
                        // server, so `last_heartbeat` stayed at construction
                        // time and the measured RTT grew without bound.
                        conn.update_heartbeat();
                        pending_heartbeats.push((conn.clone(), packet));
                    }
                }
            }
        }

        for (conn, packet) in pending_heartbeats {
            match Self::send_packet(
                socket,
                &conn,
                &packet,
                bandwidth,
                limit_enabled,
                auth,
                event_sender,
                dropped_events,
            )
            .await
            {
                Ok(true) => {}
                Ok(false) => {
                    flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    debug!("heartbeat send not admitted for conn {}", conn.id);
                }
                Err(e) => {
                    flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    debug!("heartbeat send failed for conn {}: {e}", conn.id);
                }
            }
        }
    }

    /// Bug №215: drain the per-connection reliable ledgers. This runs on the
    /// send-loop cadence (tick rate, ~30 Hz), NOT behind the unchanged-tick
    /// skip: a lost CommandAck must recover even when the world stands still.
    /// The ledger clamps each pass itself (`RETRANSMIT_MAX_PER_PASS`), so a
    /// burst of stale entries throttles across rounds instead of spending a
    /// whole tick writing to one socket.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_retransmits(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        flush_send_failures: &Arc<AtomicU64>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) {
        let mut pending: Vec<(Arc<Connection>, Vec<OutgoingPacket>)> = Vec::new();

        {
            let conns = connections.read();

            for conn in conns.values() {
                if conn.state() != ConnectionState::Connected {
                    continue;
                }
                let retransmits = conn.collect_retransmits();
                if !retransmits.is_empty() {
                    pending.push((conn.clone(), retransmits));
                }
            }
        }

        for (conn, packets) in pending {
            for packet in &packets {
                match Self::send_packet(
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
                {
                    // Bug №1057: only a retransmit that really left spends a
                    // retry of its ledger entry.
                    Ok(true) => conn.note_retransmit_sent(packet.header.sequence),
                    Ok(false) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("retransmit send not admitted for conn {}", conn.id);
                    }
                    Err(e) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("retransmit send failed for conn {}: {e}", conn.id);
                    }
                }
            }
        }
    }
}
