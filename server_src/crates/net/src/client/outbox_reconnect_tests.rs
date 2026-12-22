//! Bug №1064: `disconnect()` aborted the outbox writer and the receiver
//! went with it; `connect()` only called `start_outbox_writer`, which found
//! an already-taken receiver slot and returned. Every later
//! `send_input`/`send_command` was pushed into a closed queue and lost.
//! This drives the real pair over loopback and proves a command sent AFTER
//! a reconnect reaches the server (a synthetic send-loop input would not
//! prove it: that path bypasses the outbox).

use super::*;
use crate::server::ServerEvent;
use crate::{NetServer, ServerConfig};
use std::time::Duration;

async fn wait_for_connected(rx: &mut mpsc::Receiver<ClientEvent>) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "Connected: timed out");
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ClientEvent::Connected { .. })) => return,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("Connected: event channel closed"),
            Err(_) => panic!("Connected: timed out"),
        }
    }
}

#[tokio::test]
async fn an_input_sent_after_a_reconnect_reaches_the_server() {
    let server = NetServer::new(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    })
    .await
    .expect("server bind");
    let addr = server.local_addr().expect("server local_addr");
    server.start();
    let mut server_rx = server.get_event_receiver().expect("server event receiver");

    let client = NetClient::new(ClientConfig {
        server_addr: addr,
        player_name: "outbox-reconnect-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    let mut rx = client.get_event_receiver().expect("client event receiver");

    client.connect();
    wait_for_connected(&mut rx).await;

    client.disconnect(DisconnectReason::ClientQuit);
    // The server has to drop the old slot before the next Connect from the
    // same address is treated as a fresh one.
    tokio::time::sleep(Duration::from_millis(100)).await;

    client.connect();
    wait_for_connected(&mut rx).await;

    // Bug №1064: the decisive check. The send loop resends pending inputs
    // on its own, so delivery alone can pass even with a dead outbox; the
    // queue and its writer existing again is what the reconnect must
    // restore for `send_input`/`send_command` to have a path at all.
    assert!(
        client.outbox.lock().is_some(),
        "the outbox sender was not recreated by connect()"
    );
    assert!(
        client.outbox_handle.lock().is_some(),
        "the outbox writer was not restarted by connect()"
    );

    // A distinctive action, not just a tick: the send loop's synthetic
    // inputs are always neutral and bypass the outbox entirely, so only a
    // marker they never carry proves the queued path.
    let mut input = NetClient::build_input_packet(Tick(client.server_tick().0), 0);
    input.actions = InputActions::JUMP;
    client.send_input(input);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "the input queued after the reconnect never reached the server (dropped_outbox={})",
            client.dropped_outbox()
        );
        match tokio::time::timeout(left, server_rx.recv()).await {
            Ok(Some(ServerEvent::ClientInput { input, .. }))
                if input.actions.contains(InputActions::JUMP) =>
            {
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => panic!("server event channel closed"),
            Err(_) => panic!(
                "timed out waiting for the reconnected input (dropped_outbox={})",
                client.dropped_outbox()
            ),
        }
    }
    assert_eq!(
        client.dropped_outbox(),
        0,
        "the queued send must not be dropped by a dead or full outbox"
    );

    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}
