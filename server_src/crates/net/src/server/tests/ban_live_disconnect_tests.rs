use super::*;

/// Bug №975: the loop needs to resolve a ban target (an address string)
/// to a live connection id, and a banned disconnect must clear both maps.
#[tokio::test]
async fn an_address_ban_finds_the_live_connection_and_disconnect_clears_it() {
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    };
    let server = NetServer::new(config).await.expect("the test server binds");
    let addr: SocketAddr = "127.0.0.1:45551".parse().unwrap();
    let connection = Connection::new(41, addr, ConnectionConfig::default());
    connection.set_state(ConnectionState::Connected);
    server.connections.write().insert(41, Arc::new(connection));
    server.connection_by_addr.write().insert(addr, 41);

    assert_eq!(
        server.connection_id_by_addr(addr),
        Some(41),
        "a live session must be found by the address the ban targets"
    );
    assert!(server.disconnect_client(41, DisconnectReason::Banned));
    assert_eq!(
        server.connection_id_by_addr(addr),
        None,
        "a disconnected session must not keep its address mapped"
    );
}
