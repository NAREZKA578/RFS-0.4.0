//! Stage III / 6.4: the weather is a match state, not a client effect.
//! Every client gets the same roll at the same accept door as the map,
//! and a server that never rolled one must not let a client invent it.

use super::*;
use crate::{NetServer, ServerConfig};
use rfs_core::weather::{WeatherKind, WeatherState, WEATHER_BASE_VISIBILITY};
use std::time::Duration;

fn storm() -> WeatherState {
    WeatherState {
        seed: 0x5745_5448_5253_5401,
        kind: WeatherKind::Storm,
        storm_force: 0.9,
        wind_x: 0.6,
        wind_z: -0.8,
        wind_speed: 27.0,
        precipitation: 0.9,
        fog: 0.5,
        visibility: WEATHER_BASE_VISIBILITY,
    }
    .sanitized()
}

async fn pair(weather: Option<WeatherState>) -> (NetServer, NetClient) {
    let server = NetServer::new(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    })
    .await
    .expect("server bind");
    if let Some(weather) = weather {
        server.set_weather(weather);
    }
    let addr = server.local_addr().expect("server local_addr");
    server.start();

    let client = NetClient::new(ClientConfig {
        server_addr: addr,
        player_name: "weather-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    (server, client)
}

#[tokio::test]
async fn a_connected_client_receives_the_exact_match_weather() {
    let expected = storm();
    let (_server, client) = pair(Some(expected)).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let received = loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "weather: timed out before accept");
        if let Some(weather) = client.weather() {
            break weather;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    assert_eq!(received, expected, "the client drew a different storm");
    assert_eq!(received.kind, WeatherKind::Storm);
    assert_eq!(received.seed, expected.seed);
    assert_eq!(
        received.detection_range(9000.0),
        expected.detection_range(9000.0)
    );

    client.disconnect(DisconnectReason::ClientQuit);
}

#[tokio::test]
async fn a_server_without_weather_does_not_let_the_client_invent_one() {
    let (server, client) = pair(None).await;

    // Weather rides behind ConnectAccept: wait for the handshake marker,
    // then a short grace. The old fixed 1.5 s sleep was slower and weaker
    // (№1040).
    await_connected_with_grace(&server, Duration::from_millis(200)).await;
    assert!(
        client.weather().is_none(),
        "a server with no weather must not give the client a storm"
    );
    assert_eq!(server.connection_count(), 1);
    assert!(server.weather().is_none());
    client.disconnect(DisconnectReason::ClientQuit);
}

#[test]
fn the_client_recomputes_visibility_instead_of_trusting_the_packet() {
    // A tampered packet claims infinite sight. The stored state must derive
    // its own horizon from fog/rain/storm, never from the wire's copy.
    let mut forged = storm();
    forged.visibility = 1e30;
    let bytes = encode(&WeatherPacket { weather: forged }).expect("encode");
    let storage = Arc::new(RwLock::new(None));
    NetClient::store_weather(&bytes, &storage).expect("store weather");
    let stored = *storage.read();
    let stored = stored.expect("weather was not stored");
    assert_eq!(stored.visibility, storm().visibility);
    assert!(stored.detection_range(9000.0) < 9000.0);
}
