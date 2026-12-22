/// Stage I: a byte budget bounds volume and `CommandGate` bounds command
/// identity, but neither bounds a flood of DISTINCT packets of one harmless
/// type. Every admitted type gets its own per-connection window.
use super::*;

#[test]
fn each_packet_type_has_its_own_budget() {
    let addr: SocketAddr = "127.0.0.1:30731".parse().unwrap();
    let conn = Connection::new(1, addr, ConnectionConfig::default());
    let limit = crate::limits::max_packets_per_second(PacketType::Input);
    for _ in 0..limit {
        assert!(conn.admit_packet_type(PacketType::Input));
    }
    assert!(
        !conn.admit_packet_type(PacketType::Input),
        "an input flood was never capped"
    );
    // Heartbeat traffic has a separate window: one type cannot spend it.
    assert!(
        conn.admit_packet_type(PacketType::Heartbeat),
        "one packet type starved a different type's budget"
    );
}

#[test]
fn resync_shares_the_existing_two_per_second_rule() {
    let addr: SocketAddr = "127.0.0.1:30732".parse().unwrap();
    let conn = Connection::new(2, addr, ConnectionConfig::default());
    assert!(conn.admit_packet_type(PacketType::ResyncRequest));
    assert!(conn.admit_packet_type(PacketType::ResyncRequest));
    assert!(!conn.admit_packet_type(PacketType::ResyncRequest));
}
