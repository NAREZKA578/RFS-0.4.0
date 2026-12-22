//! Wire-level helpers shared by the receive, send and handshake paths:
//! the strict postcard decode with its length cap, and the packet-type
//! classifications both directions of the wire agree on.

use rfs_core::packet::{encoding_error, PacketType};

/// Wire cap for a single postcard message (bug №732 rewords it; DoS: a
/// corrupted message framing could still OOM, so the cap keeps guarding the
/// length of the bytes we hand to a deserializer).
/// №239 addendum: an alias of the one statement in `connection` — the local
/// restatement is gone; making the alias unequal would be a compile-visible
/// act of renumbering, which is what the alias-for-number swap is for.
pub(crate) const WIRE_LIMIT: u64 = crate::connection::WIRE_LIMIT;

/// Bug №732: postcard has no Options dial, so the wire cap (№239 family)
/// keeps its job with a new shape — an explicit length check on the bytes we
/// are about to hand to a deserializer, then one decode.
///
/// Stage II: the old comment claimed "trailing bytes are refused by
/// postcard", which is false for `from_bytes` — it silently ignores whatever
/// follows the decoded value. That let a forged packet hide arbitrary bytes
/// behind a valid frame and still pass the session gate. `take_from_bytes`
/// hands back the unconsumed tail, and the tail must be empty.
pub(super) fn deserialize_limited<T: serde::de::DeserializeOwned>(
    payload: &[u8],
) -> Result<T, bincode::Error> {
    if payload.len() as u64 > WIRE_LIMIT {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(format!(
            "payload of {} bytes exceeds the {WIRE_LIMIT}-byte parse cap",
            payload.len()
        ))));
    }
    let (value, rest) = postcard::take_from_bytes::<T>(payload).map_err(encoding_error)?;
    if !rest.is_empty() {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(format!(
            "{} trailing bytes after the decoded payload",
            rest.len()
        ))));
    }
    Ok(value)
}

pub(super) fn is_critical_control_packet(packet_type: u8) -> bool {
    matches!(
        PacketType::from_u8(packet_type),
        Some(PacketType::CommandAck)
            | Some(PacketType::Heartbeat)
            | Some(PacketType::HeartbeatAck)
            | Some(PacketType::ConnectAccept)
    )
}

/// Stage I: the single allowlist of packet types a client may send after
/// admission. Handshake types are consumed before the session gate, so they
/// are deliberately absent here. Everything else on the wire is server-only
/// (snapshots, acks, events, the map, challenges) and a datagram claiming one
/// of those FROM a client is refused before it can touch connection state.
pub(super) fn is_client_to_server_packet(packet_type: PacketType) -> bool {
    matches!(
        packet_type,
        PacketType::Disconnect
            | PacketType::Heartbeat
            | PacketType::HeartbeatAck
            | PacketType::Input
            | PacketType::Command
            | PacketType::Fragment
            | PacketType::ResyncRequest
            | PacketType::LayerSync
    )
}
