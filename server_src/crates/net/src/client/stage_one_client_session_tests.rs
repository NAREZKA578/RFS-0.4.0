/// Stage I: the identity pre-check runs before ACK/liveness/reliable
/// bookkeeping. These cases are the ones that used to slip through and move
/// the client's ledger even though their own branch later ignored them.
use super::*;

fn disconnect(session: u128) -> Vec<u8> {
    encode(&DisconnectPacket {
        reason: DisconnectReason::ClientQuit,
        session,
    })
    .unwrap()
}

fn heartbeat(session: u128) -> Vec<u8> {
    encode(&HeartbeatPacket {
        client_time: 0.0,
        server_time: 0.0,
        session,
    })
    .unwrap()
}

#[test]
fn a_stale_session_echo_is_refused_before_bookkeeping() {
    let session = 0x1234_5678_u128;
    assert!(!NetClient::session_echo_matches(
        PacketType::Disconnect,
        &disconnect(session.wrapping_add(1)),
        Some(session)
    ));
    for kind in [PacketType::Heartbeat, PacketType::HeartbeatAck] {
        assert!(
            !NetClient::session_echo_matches(
                kind,
                &heartbeat(session.wrapping_add(1)),
                Some(session)
            ),
            "{kind:?} with a stranger's session passed the identity gate"
        );
    }
    assert!(
        !NetClient::session_echo_matches(PacketType::Disconnect, &[0u8; 2], Some(session)),
        "an undecodable echo must not be treated as a valid identity"
    );
}

#[test]
fn a_matching_echo_and_ungated_types_still_pass() {
    let session = 42_u128;
    assert!(NetClient::session_echo_matches(
        PacketType::Disconnect,
        &disconnect(session),
        Some(session)
    ));
    for kind in [PacketType::Heartbeat, PacketType::HeartbeatAck] {
        assert!(NetClient::session_echo_matches(
            kind,
            &heartbeat(session),
            Some(session)
        ));
    }
    assert!(NetClient::session_echo_matches(
        PacketType::Input,
        &[],
        Some(session)
    ));
}
