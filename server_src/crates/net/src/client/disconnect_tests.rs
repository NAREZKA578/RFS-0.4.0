//! Bug №68: a client that goes away must free its slot at once.
//!
//! The bug had two halves: the client sent the Disconnect in a spawned
//! task that was aborted microseconds later (so the datagram almost never
//! left), and the server dropped the Disconnect into the `_ => {}` arm —
//! refreshing only `last_received`, which EXTENDED the timeout instead of
//! ending the session. The slot was then released only by the 10 s sweep,
//! and the comment claiming an immediate release was a lie.

use super::*;
use crate::{NetServer, ServerConfig};
use std::time::Duration;

async fn connected_pair() -> (NetServer, NetClient, mpsc::Receiver<ClientEvent>) {
    let server = NetServer::new(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    })
    .await
    .expect("server bind");
    let addr = server.local_addr().expect("server local_addr");
    server.start();

    let client = NetClient::new(ClientConfig {
        server_addr: addr,
        player_name: "disconnect-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    let rx = client.get_event_receiver().expect("event receiver");
    (server, client, rx)
}

async fn wait_until_connected(rx: &mut mpsc::Receiver<ClientEvent>, client: &NetClient) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "Connected: timed out");
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ClientEvent::Connected { .. })) => return,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("Connected: event channel closed"),
            Err(_) => panic!("Connected: timed out, dropped={}", client.events_dropped()),
        }
    }
}

#[tokio::test]
async fn a_client_disconnect_frees_the_slot_without_waiting_for_the_timeout() {
    let (server, client, mut rx) = connected_pair().await;
    wait_until_connected(&mut rx, &client).await;

    // The server registers the session only after the handshake, so wait
    // for it instead of assuming it is already there.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while server.connection_count() == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server never registered the session"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(server.connection_count(), 1);

    client.disconnect(DisconnectReason::ClientQuit);

    // The 10 s connection timeout must not be the mechanism here: the
    // Disconnect has to do it, and it has to do it now.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while server.connection_count() != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the slot was not freed by the Disconnect — it is waiting for the timeout"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        server.connection_count(),
        0,
        "a disconnected client must not hold a slot"
    );
}

/// Bug №1057: when the farewell had to fall back to the outbox, the
/// writer owns the only copy and must not be aborted with it.
#[test]
fn a_queued_farewell_keeps_the_outbox_writer_alive() {
    assert!(
        !abort_writer_after_disconnect(true),
        "aborting the writer would drop the queued farewell"
    );
    assert!(abort_writer_after_disconnect(false));
}

/// A remote Disconnect leaves the old `Connection` in place (its id is still
/// useful as diagnostics). The next `connect()` is a new session, and
/// reusing that object would inherit the old reliable_hcr/gaps, pending acks
/// and fragment assembler under brand-new sequence spaces.
#[tokio::test]
async fn a_reconnect_after_a_remote_disconnect_starts_from_a_fresh_connection() {
    let (server, client, mut rx) = connected_pair().await;
    wait_until_connected(&mut rx, &client).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while server.connection_count() == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server never registered the session"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let id = client.connection_id().expect("an assigned connection id");
    assert!(server.disconnect_client(id, DisconnectReason::Banned));

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "Disconnected: timed out");
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ClientEvent::Disconnected { .. })) => break,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("Disconnected: event channel closed"),
            Err(_) => panic!("Disconnected: timed out"),
        }
    }
    assert!(
        client.connection.lock().is_some(),
        "the remote path deliberately keeps the old connection for diagnostics"
    );

    client.connect();
    assert!(
        client.connection.lock().is_none(),
        "connect() reused the previous session's Connection"
    );
    client.disconnect(DisconnectReason::ClientQuit);
}
