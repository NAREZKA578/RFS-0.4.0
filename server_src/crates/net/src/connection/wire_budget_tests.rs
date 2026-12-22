/// Bug №239: the net side of the MTU must be the core constant itself —
/// an alias, not a restated number. A change of the core budget that the
/// net side failed to follow would silently split the truth about the
/// wire again, which is what this guards against by construction.
///
/// №239 addendum: the deserialize cap is under the same rule —
/// the two framing files alias the one statement in this file, and the
/// value stays what the builders fragment against. (Bug №732 turned the
/// guard into an explicit length check; the number is the one here still.)
#[test]
fn the_wire_budget_is_not_a_second_number() {
    assert_eq!(
        super::MAX_PACKET_SIZE,
        rfs_core::packet::MAX_PACKET_SIZE,
        "connection::MAX_PACKET_SIZE must alias the core constant"
    );
    assert_eq!(
        super::WIRE_LIMIT,
        crate::server::WIRE_LIMIT,
        "server::WIRE_LIMIT must alias connection::WIRE_LIMIT"
    );
    assert_eq!(
        super::WIRE_LIMIT,
        crate::client::WIRE_LIMIT,
        "client::WIRE_LIMIT must alias connection::WIRE_LIMIT"
    );
    assert_eq!(
        super::WIRE_LIMIT,
        1024 * 1024,
        "the wire budget stays the number the framings fragment against"
    );
}

/// Bug №1057: a config above the wire budget would build datagrams the
/// peer refuses as oversized; the MTU is clamped at both ends.
#[test]
fn an_oversized_max_packet_size_is_clamped_to_the_wire_budget() {
    let addr: std::net::SocketAddr = "127.0.0.1:1".parse().unwrap();
    let conn = super::Connection::new(
        1,
        addr,
        super::ConnectionConfig {
            max_packet_size: super::MAX_PACKET_SIZE + 500,
            ..Default::default()
        },
    );
    assert_eq!(conn.config.max_packet_size, super::MAX_PACKET_SIZE);
}
