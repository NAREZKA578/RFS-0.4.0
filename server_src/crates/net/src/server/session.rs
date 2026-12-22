//! The session gate: the echo check between "this datagram names a session"
//! and "this datagram may act as it", plus the per-reason reject counters.

use super::config::SESSION_REJECT_LOG_EVERY;
use super::wire::{deserialize_limited, is_client_to_server_packet};
use super::NetServer;
use crate::connection::Connection;
use crate::fragment::{fragment_origin, is_client_fragmentable_packet_type};
use crate::limits::{
    applied_ticks_within_future, tick_within_future, MAX_INPUT_FUTURE_TICKS,
    MAX_LAYER_SYNC_FUTURE_TICKS,
};
use rfs_core::packet::*;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::warn;

/// Why the session gate refused a datagram.
///
/// The gate used to answer a bare `bool`, so one log line said "session echo
/// rejected" for a wrong session, an input claiming a future tick and the
/// `u32::MAX` poison value alike. A live 10-bot run counted ~3000 of those
/// with no way to tell which cause dominated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionGateRejection {
    /// Unknown packet type, or a type only the server ever sends.
    NotClientPacket,
    /// The connection has no negotiated session yet.
    SessionUnset,
    /// The payload's session echo does not match this connection.
    SessionMismatch,
    /// Input/LayerSync claimed a tick beyond the server clock. Carries both
    /// numbers: the cause cannot be fixed from "future" alone.
    FutureTick { claimed: u32, server: u64 },
    /// Input claimed `u32::MAX`, which would poison the watermark.
    PoisonTick { claimed: u32 },
    /// The payload of a gated type did not decode.
    Malformed,
}

impl SessionGateRejection {
    /// Index into [`SessionRejectCounters::snapshot`].
    pub const fn index(self) -> usize {
        match self {
            Self::SessionMismatch => 0,
            Self::FutureTick { .. } => 1,
            Self::PoisonTick { .. } => 2,
            Self::Malformed => 3,
            Self::NotClientPacket | Self::SessionUnset => 4,
        }
    }
}

/// The field order of [`SessionRejectCounters::snapshot`] and of every log
/// line that prints it.
pub const SESSION_REJECT_LABELS: [&str; 5] = [
    "session_mismatch",
    "future_tick",
    "poison_tick",
    "malformed",
    "other",
];

/// The decoded payload of a datagram that passed the session gate, handed to
/// the dispatch so it does not decode the same bytes a second time.
#[derive(Debug)]
pub(super) enum GatedPayload {
    Heartbeat,
    HeartbeatAck,
    Input(InputPacket),
    Command(CommandPacket),
    LayerSync(LayerSyncPacket),
    Disconnect(DisconnectPacket),
    Resync,
    Fragment,
}

/// The per-reason split behind the total `session_rejects` counter. Atomic
/// because the receive loop and the control-plane snapshot read it from
/// different tasks.
#[derive(Debug, Default)]
pub struct SessionRejectCounters {
    total: AtomicU64,
    by_reason: [AtomicU64; 5],
}

impl SessionRejectCounters {
    pub fn record(&self, reason: SessionGateRejection) {
        self.total.fetch_add(1, Ordering::Relaxed);
        self.by_reason[reason.index()].fetch_add(1, Ordering::Relaxed);
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    /// Counts in [`SESSION_REJECT_LABELS`] order.
    pub fn snapshot(&self) -> [u64; 5] {
        std::array::from_fn(|i| self.by_reason[i].load(Ordering::Relaxed))
    }
}

impl NetServer {
    /// Bug №216: whether an inbound packet's session echo matches the
    /// connection its source address is bound to. Types a spoofed source
    /// could act through (Heartbeat, HeartbeatAck, Input, Command, and — bug
    /// №30 (B) — LayerSync, whose numbers become the server's confirmed diff
    /// bases) plus session-changing controls (Disconnect, ResyncRequest)
    /// must echo the session the server minted and delivered over the
    /// accept; every other type is ungated. A payload of a gated type that
    /// fails to deserialize is refused too — an unverifiable claim of
    /// identity is not an identity.
    #[cfg(test)]
    pub(super) fn session_gate(conn: &Connection, packet_type: u8, payload: &[u8]) -> bool {
        Self::session_gate_with_tick(conn, packet_type, payload, None)
    }

    /// The live gate. `server_tick` is `None` only in unit tests that exercise
    /// the echo alone; the receive path always supplies the authoritative
    /// clock so a far-future tick cannot poison a watermark or a layer report.
    ///
    /// The verdict names WHY a datagram was refused; the bool wrapper below
    /// keeps the old contract for callers that only branch.
    pub(super) fn session_gate_verdict(
        conn: &Connection,
        packet_type: u8,
        payload: &[u8],
        server_tick: Option<u64>,
    ) -> Result<GatedPayload, SessionGateRejection> {
        // Stage I, step 2 before step 4: an unknown type or a type this side
        // never receives is not "ungated", it is refused outright.
        let Some(kind) = PacketType::from_u8(packet_type) else {
            return Err(SessionGateRejection::NotClientPacket);
        };
        if !is_client_to_server_packet(kind) {
            return Err(SessionGateRejection::NotClientPacket);
        }
        let expected = conn.session();
        // Stage I: one rule for every gated packet. A connection without a
        // minted session has no echo that can prove anything, regardless of
        // the packet type.
        if expected == crate::connection::SESSION_UNSET {
            return Err(SessionGateRejection::SessionUnset);
        }
        match kind {
            PacketType::Heartbeat => {
                let packet = deserialize_limited::<HeartbeatPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                Ok(GatedPayload::Heartbeat)
            }
            PacketType::HeartbeatAck => {
                let packet = deserialize_limited::<HeartbeatPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                Ok(GatedPayload::HeartbeatAck)
            }
            PacketType::Input => {
                let packet = deserialize_limited::<InputPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                // Poison before future: `tick_within_future` refuses both, and
                // the two have different causes and different fixes.
                if packet.tick == u32::MAX {
                    return Err(SessionGateRejection::PoisonTick {
                        claimed: packet.tick,
                    });
                }
                if let Some(now) = server_tick {
                    if !tick_within_future(packet.tick, now, MAX_INPUT_FUTURE_TICKS) {
                        return Err(SessionGateRejection::FutureTick {
                            claimed: packet.tick,
                            server: now,
                        });
                    }
                }
                Ok(GatedPayload::Input(packet))
            }
            PacketType::Command => {
                let packet = deserialize_limited::<CommandPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                Ok(GatedPayload::Command(packet))
            }
            // Bug №30 (B): the applied report turns into the confirmed base
            // of every layer — it gates exactly like the rest of the set.
            PacketType::LayerSync => {
                let packet = deserialize_limited::<LayerSyncPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                if let Some(now) = server_tick {
                    if !applied_ticks_within_future(
                        &packet.applied,
                        now,
                        MAX_LAYER_SYNC_FUTURE_TICKS,
                    ) {
                        return Err(SessionGateRejection::FutureTick {
                            claimed: packet.applied.iter().copied().max().unwrap_or(0),
                            server: now,
                        });
                    }
                }
                Ok(GatedPayload::LayerSync(packet))
            }
            // Session-changing controls must not be spoofable by source address.
            PacketType::Disconnect => {
                let packet = deserialize_limited::<DisconnectPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                Ok(GatedPayload::Disconnect(packet))
            }
            PacketType::ResyncRequest => {
                let packet = deserialize_limited::<ResyncRequestPacket>(payload)
                    .map_err(|_| SessionGateRejection::Malformed)?;
                if packet.session != expected {
                    return Err(SessionGateRejection::SessionMismatch);
                }
                Ok(GatedPayload::Resync)
            }
            // Stage I: Fragment carries a client-authored payload, not a
            // blanket exemption. The declared type must be one a client may
            // actually send; the reassembled message is gated again with its
            // own session echo before it is dispatched.
            PacketType::Fragment => match fragment_origin(payload) {
                Some((origin, _)) if is_client_fragmentable_packet_type(origin) => {
                    Ok(GatedPayload::Fragment)
                }
                Some(_) => Err(SessionGateRejection::NotClientPacket),
                None => Err(SessionGateRejection::Malformed),
            },
            _ => Err(SessionGateRejection::NotClientPacket),
        }
    }

    #[cfg(test)]
    pub(super) fn session_gate_with_tick(
        conn: &Connection,
        packet_type: u8,
        payload: &[u8],
        server_tick: Option<u64>,
    ) -> bool {
        Self::session_gate_verdict(conn, packet_type, payload, server_tick).is_ok()
    }

    /// Count one gate refusal and, at the old one-per-1024 cadence, say WHY.
    pub(super) fn note_session_reject(
        reason: SessionGateRejection,
        counters: &SessionRejectCounters,
        connection_id: u32,
        addr: SocketAddr,
    ) {
        let rejects = counters.total();
        counters.record(reason);
        if rejects.is_multiple_of(SESSION_REJECT_LOG_EVERY) {
            warn!(
                "session gate rejected a datagram for connection {connection_id} from {addr} \
                 (reason: {:?}, rejection no. {}); totals {:?} = {:?}",
                reason,
                rejects + 1,
                SESSION_REJECT_LABELS,
                counters.snapshot()
            );
        }
    }
}
