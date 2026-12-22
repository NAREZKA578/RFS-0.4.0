use super::*;

/// №755: the owner ordered every buffer expanded with the resident-RAM
/// headroom to boot. These pins keep the sizes from silently creeping
/// back down: a shrink here is a failed build, not a slow regression.
#[test]
fn the_expanded_buffer_budget_is_pinned() {
    assert_eq!(ServerConfig::default().snapshot_history, 512);
    assert_eq!(EVENT_QUEUE_LIMIT, 16384);
    assert_eq!(OUTBOX_QUEUE_LIMIT, 32768);
    assert_eq!(CRITICAL_OUTBOX_QUEUE_LIMIT, 4096);
    assert_eq!(MAX_PENDING_CONFIRMS, 16);
}

#[test]
fn the_default_server_config_enables_the_egress_limiter() {
    // Bug №878: `main.rs` builds `ServerConfig { ..Default::default() }`,
    // so a disabled default meant the limiter never ran on the real
    // server path, no matter what the field was for.
    let config = ServerConfig::default();
    assert!(config.enable_bandwidth_limit);
    assert!(config.max_bandwidth_bps.is_finite());
    assert!(
        config.max_bandwidth_bps >= 4.0 * 1024.0 * 1024.0,
        "the default ceiling shrank below the agreed 4 MiB/s"
    );
}

/// Bug №879: the sizes in `ConnectionConfig` are not documentation — they
/// have to reach the OS socket the server actually receives on. The client
/// already does this; this test fails if the server keeps binding a raw
/// `UdpSocket` with the platform defaults.
#[tokio::test]
async fn the_server_socket_honours_the_configured_udp_buffer_sizes() {
    let requested = 2 * 1024 * 1024;
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        connection_config: ConnectionConfig {
            send_buffer_size: requested,
            receive_buffer_size: requested,
            ..ConnectionConfig::default()
        },
        ..ServerConfig::default()
    };
    let server = NetServer::new(config).await.expect("the server must bind");
    let socket = socket2::SockRef::from(&*server.socket);
    let send = socket.send_buffer_size().expect("SO_SNDBUF is readable");
    let recv = socket.recv_buffer_size().expect("SO_RCVBUF is readable");
    assert!(
        send >= requested,
        "SO_SNDBUF was not applied to the server socket: {send} < {requested}"
    );
    assert!(
        recv >= requested,
        "SO_RCVBUF was not applied to the server socket: {recv} < {requested}"
    );
}
