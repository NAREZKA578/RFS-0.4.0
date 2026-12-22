//! A reachability probe for the server browser.
//!
//! The browser has no master server to ask, so the only way to know whether a
//! configured address is live is to ask the server itself. `Ping`/`Pong` is
//! the smallest exchange that does: the request is authenticated like every
//! other datagram (the PSK, or the zero block in the unsigned dialect),
//! carries an opaque nonce, and opens no session on the server.
//!
//! The probe is blocking on purpose: it runs on the browser's refresh path
//! with a short timeout, and an async reactor for one datagram would be more
//! machinery than the question deserves.

use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use rfs_core::packet::{
    deserialize_packet, serialize_packet, ChannelType, PacketHeader, PacketType, PingPacket,
    PongPacket, Serializable,
};

use crate::auth::{seal_key, unseal_key, Direction, WireKey};

/// The default probe timeout: long enough for a distant server, short enough
/// that a dead address does not stall the menu.
pub const PROBE_TIMEOUT: Duration = Duration::from_millis(400);

/// Ask `addr` whether it is there. `token` is the same shared secret a join
/// would use (`None` = the unsigned dialect).
///
/// Returns the round-trip time when a matching Pong arrives, `None` when the
/// address is silent, unreachable, or answered something else. Never panics
/// and never blocks longer than `timeout` (plus one local send).
pub fn probe_server(addr: SocketAddr, token: Option<&str>, timeout: Duration) -> Option<Duration> {
    // The probe socket must belong to the target's address family: an IPv4
    // socket cannot send to an IPv6 address, so every v6 server looked dead.
    let socket = if addr.is_ipv6() {
        UdpSocket::bind(("[::]", 0)).ok()?
    } else {
        UdpSocket::bind(("0.0.0.0", 0)).ok()?
    };
    socket.set_read_timeout(Some(timeout)).ok()?;

    let nonce = probe_nonce();
    let header = PacketHeader::new(PacketType::ServerPing, ChannelType::Unreliable, 1, 0, 0, 0);
    let packet = serialize_packet(&PingPacket { nonce }, header).ok()?;
    let key = token.map(|token| WireKey::from_secret(token.as_bytes()));
    let mut wire = Vec::with_capacity(crate::auth::AUTH_WIRE_LEN + packet.len());
    seal_key(
        key.as_ref(),
        Direction::ClientToServer,
        1,
        &packet,
        &mut wire,
    );

    let started = Instant::now();
    socket.send_to(&wire, addr).ok()?;

    let mut buffer = [0u8; 1500];
    let (len, from) = socket.recv_from(&mut buffer).ok()?;
    if from != addr {
        return None;
    }
    let (_, payload) = unseal_key(key.as_ref(), Direction::ServerToClient, &buffer[..len])?;
    let (header, payload) = deserialize_packet(&payload).ok()?;
    if PacketType::from_u8(header.packet_type) != Some(PacketType::ServerPong) {
        return None;
    }
    let pong = <PongPacket as Serializable>::deserialize(payload).ok()?;
    if pong.nonce != nonce {
        return None;
    }
    Some(started.elapsed())
}

/// An echo tag, not a secret: the server never interprets it, it only has to
/// come back unchanged. The OS CSPRNG is used when available so two probes in
/// the same nanosecond cannot match each other's answer.
fn probe_nonce() -> u64 {
    let mut bytes = [0u8; 8];
    if getrandom::getrandom(&mut bytes).is_ok() {
        return u64::from_le_bytes(bytes);
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    /// A fake server: it opens the ping, checks the nonce, and answers with a
    /// Pong sealed under the same key the request used. Returns `None` when
    /// the host cannot bind the requested family (the IPv6 test skips there).
    fn responder_on(bind: &str, token: Option<&'static str>) -> Option<SocketAddr> {
        let socket = UdpSocket::bind(bind).ok()?;
        let addr = socket.local_addr().expect("a local address");
        thread::spawn(move || {
            let _ = socket.set_read_timeout(Some(Duration::from_millis(500)));
            let mut buffer = [0u8; 1500];
            while let Ok((len, from)) = socket.recv_from(&mut buffer) {
                let key = token.map(|token| WireKey::from_secret(token.as_bytes()));
                let Some((_, payload)) =
                    unseal_key(key.as_ref(), Direction::ClientToServer, &buffer[..len])
                else {
                    continue;
                };
                let Ok((_, payload)) = deserialize_packet(&payload) else {
                    continue;
                };
                let Ok(ping) = <PingPacket as Serializable>::deserialize(payload) else {
                    continue;
                };
                let header =
                    PacketHeader::new(PacketType::ServerPong, ChannelType::Unreliable, 1, 0, 0, 0);
                let packet = serialize_packet(&PongPacket { nonce: ping.nonce }, header)
                    .expect("a pong encodes");
                let mut wire = Vec::new();
                seal_key(
                    key.as_ref(),
                    Direction::ServerToClient,
                    1,
                    &packet,
                    &mut wire,
                );
                let _ = socket.send_to(&wire, from);
            }
        });
        Some(addr)
    }

    fn responder(token: Option<&'static str>) -> SocketAddr {
        responder_on("127.0.0.1:0", token).expect("responder binds")
    }

    #[test]
    fn an_answer_proves_the_server_is_there() {
        let addr = responder(None);
        assert!(probe_server(addr, None, PROBE_TIMEOUT).is_some());
    }

    #[test]
    fn a_keyed_answer_opens_under_the_same_secret() {
        let addr = responder(Some("probe-secret"));
        assert!(probe_server(addr, Some("probe-secret"), PROBE_TIMEOUT).is_some());
        assert!(
            probe_server(addr, None, PROBE_TIMEOUT).is_none(),
            "without the secret the request cannot be authenticated"
        );
    }

    #[test]
    fn silence_is_reported_as_no_server() {
        // A bound socket that never answers: the probe waits out its timeout.
        let silent = UdpSocket::bind(("127.0.0.1", 0)).expect("binds");
        let addr = silent.local_addr().expect("a local address");
        assert!(probe_server(addr, None, Duration::from_millis(50)).is_none());
    }

    /// An IPv6 target used to be probed from an IPv4 socket, which cannot
    /// send to it: every v6 server in the browser looked dead.
    #[test]
    fn an_ipv6_answer_proves_the_server_is_there() {
        let Some(addr) = responder_on("[::1]:0", None) else {
            return; // no IPv6 loopback on this host
        };
        assert!(probe_server(addr, None, PROBE_TIMEOUT).is_some());
    }
}
