//! Bug №699, recovered by SBF3 from the chat record after the worktree
//! restore burned the originals: the connected client must hear about the
//! world the server loaded, and a server that has no world must not invent
//! one.

use super::*;
use crate::{NetServer, ServerConfig};
use rfs_core::math::Vec3f;
use rfs_core::world::{MapDescription, MapObstacleDescription, ObstacleKind};
use std::time::Duration;

/// One-structure world: enough to compare name, bounds and the structure
/// itself, and small enough that no fragmentation is involved.
fn one_structure() -> MapDescription {
    MapDescription {
        name: "smoke-world".to_string(),
        bounds_min: Vec3f::new(-1000.0, -1000.0, -1000.0),
        bounds_max: Vec3f::new(1000.0, 1000.0, 1000.0),
        obstacles: vec![MapObstacleDescription {
            id: 100_001,
            kind: ObstacleKind::Structure,
            min: Vec3f::new(300.0, -20.0, -20.0),
            max: Vec3f::new(340.0, 20.0, 20.0),
        }],
    }
}

/// Bug №1057: the map is fragmented like a full state and can reach the
/// server's reassembly bound; the client must not cap it at the generic
/// 1 MiB wire limit.
#[test]
fn a_map_larger_than_the_generic_wire_limit_is_stored() {
    let packet = MapDescriptionPacket {
        name: "x".repeat(WIRE_LIMIT as usize + 1),
        bounds_min: Vec3f::ZERO,
        bounds_max: Vec3f::new(1.0, 1.0, 1.0),
        obstacles: Vec::new(),
    };
    let bytes = rfs_core::packet::encode(&packet).expect("map encodes");
    assert!(
        bytes.len() as u64 > WIRE_LIMIT,
        "the case must really be above the old cap"
    );
    let slot = Arc::new(RwLock::new(None));
    NetClient::store_map_description(&bytes, &slot).expect("the reassembly-sized cap accepts it");
    assert!(slot.read().is_some(), "the map was stored");
}

/// The map-description send sits directly behind the ConnectAccept, so the
/// same connection path as the auth pair tests is what carries it.
async fn pair(world: Option<MapDescription>) -> (NetServer, NetClient) {
    let server = NetServer::new(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    })
    .await
    .expect("server bind");
    if let Some(world) = world {
        server.set_world_description(world);
    }
    let addr = server.local_addr().expect("server local_addr");
    server.start();

    let client = NetClient::new(ClientConfig {
        server_addr: addr,
        player_name: "map-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    (server, client)
}

#[tokio::test]
async fn a_connected_client_receives_the_world_description() {
    // Held for the whole test: the server owns its sockets, so binding
    // with `_` would drop it mid-handshake.
    let (_server, client) = pair(Some(one_structure())).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let received = loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "map description: timed out, the description never arrived"
        );
        if let Some(description) = client.map_description() {
            break description;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(received.name, "smoke-world");
    assert_eq!(received.bounds_min, Vec3f::new(-1000.0, -1000.0, -1000.0));
    assert_eq!(received.bounds_max, Vec3f::new(1000.0, 1000.0, 1000.0));
    assert_eq!(received.obstacles.len(), 1, "exactly the loaded structure");
    let structure = &received.obstacles[0];
    assert_eq!(structure.id, 100_001);
    assert_eq!(structure.kind, ObstacleKind::Structure);
    assert_eq!(structure.min, Vec3f::new(300.0, -20.0, -20.0));
    assert_eq!(structure.max, Vec3f::new(340.0, 20.0, 20.0));

    client.disconnect(DisconnectReason::ClientQuit);
}

#[tokio::test]
async fn a_server_without_a_world_does_not_invent_one() {
    let (server, client) = pair(None).await;

    // The description rides behind ConnectAccept: wait for the handshake
    // marker, then a short grace for the datagrams behind it. The old
    // fixed 1.5 s sleep was both slower and weaker (№1040).
    await_connected_with_grace(&server, Duration::from_millis(200)).await;
    assert!(
        client.map_description().is_none(),
        "a server with no world must not describe one"
    );
    // No world does not mean no clients: connecting worked before №699 and
    // keeps working — the absence is only about the description.
    assert_eq!(server.connection_count(), 1);
    assert!(server.world_description().is_none());
    client.disconnect(DisconnectReason::ClientQuit);
}
