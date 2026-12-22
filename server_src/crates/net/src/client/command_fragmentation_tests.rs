//! A Command that does not fit one datagram must still reach the server.
//! It used to be registered in the reliable ledger and then refused by the
//! wire size guard forever: nothing was delivered and the entry kept
//! retransmitting. The client now fragments it over the reliable channel,
//! which the server already reassembles.

use super::*;
use crate::server::ServerEvent;
use crate::{NetServer, ServerConfig};
use rfs_core::packet::{ChatChannel, EntityId, ServerCommand};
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
async fn an_oversized_command_is_fragmented_and_delivered() {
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
        player_name: "fragmented-command-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    let mut rx = client.get_event_receiver().expect("client event receiver");
    client.connect();
    wait_for_connected(&mut rx).await;

    // Far above one datagram, and the only variable-size command payload.
    let message = "x".repeat(4_000);
    client.send_command(ServerCommand::ChatMessage {
        player: EntityId(1),
        message: message.clone(),
        channel: ChatChannel::All,
    });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "the fragmented command never arrived");
        match tokio::time::timeout(left, server_rx.recv()).await {
            Ok(Some(ServerEvent::ClientCommand { command, .. })) => {
                if let ServerCommand::ChatMessage { message: got, .. } = command.command {
                    assert_eq!(got, message, "the reassembled command was corrupted");
                    break;
                }
            }
            Ok(Some(_)) => continue,
            Ok(None) => panic!("server event channel closed"),
            Err(_) => panic!("the fragmented command never arrived"),
        }
    }

    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}
