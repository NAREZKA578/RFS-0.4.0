//! Bug №700: the whole datagram path, keyed. The unit tests of `auth.rs`
//! prove the block arithmetic; these prove the loop — a signed client
//! reaches a signed server, and nobody else does.

use super::*;
use crate::{NetServer, ServerConfig};
use std::net::SocketAddr;
use std::time::Duration;

async fn signed_pair(
    server_token: Option<String>,
    client_token: Option<String>,
) -> (NetServer, NetClient, mpsc::Receiver<ClientEvent>) {
    let server = NetServer::new(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    })
    .await
    .expect("server bind");
    server.set_auth_token(server_token.clone());
    let addr = server.local_addr().expect("server local_addr");
    server.start();

    let client = NetClient::new(ClientConfig {
        server_addr: addr,
        player_name: "auth-test".to_string(),
        auth_token: client_token,
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    let rx = client.get_event_receiver().expect("event receiver");
    (server, client, rx)
}

#[tokio::test]
async fn a_client_with_the_configured_secret_connects() {
    let (server, client, mut rx) = signed_pair(
        Some("the shared secret".into()),
        Some("the shared secret".into()),
    )
    .await;

    // A signed handshake means every datagram grew by 24 bytes and now
    // travels through seal/unseal on both sides; if any of that framing
    // is off, no Connected ever arrives and the pull below says so.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "Connected: timed out — the signed handshake broke the wire, dropped={}",
            client.events_dropped()
        );
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ClientEvent::Connected { .. })) => break,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("Connected: event channel closed"),
            Err(_) => panic!("Connected: timed out, dropped={}", client.events_dropped()),
        }
    }
    assert_eq!(
        server.connection_count(),
        1,
        "a signed client reaches a signed server"
    );
    client.disconnect(DisconnectReason::ClientQuit);
}

#[tokio::test]
async fn a_client_with_a_foreign_secret_never_connects() {
    let (server, client, mut rx) =
        signed_pair(Some("secret-a".into()), Some("secret-b".into())).await;

    // No reject is sent for an unverifiable datagram: that would turn the
    // authentication itself into a tool for flooding honest peers. The
    // client keeps retransmitting; the server keeps dropping.
    //
    // Bug №1040: a fixed sleep could pass while the datagram was still in
    // flight and prove nothing. Wait for the positive fact first - several
    // Connect attempts really left the client - and only then assert the
    // negative: none of them opened a connection.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let first = client.bandwidth_stats().sent_packets_total;
    loop {
        let sent = client.bandwidth_stats().sent_packets_total;
        if sent >= first + 3 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the connect retries never went out (sent {sent}); a silent socket would fake the negative"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        server.connection_count(),
        0,
        "a datagram signed with a different secret must not open a connection"
    );
    match rx.try_recv() {
        Ok(ClientEvent::Connected { .. }) | Ok(ClientEvent::ConnectionFailed { .. }) => {
            panic!("a foreign secretary must neither connect nor close the handshake")
        }
        _ => {}
    }
    client.disconnect(DisconnectReason::ClientQuit);
}

#[tokio::test]
async fn an_unsigned_client_connects_to_an_unsigned_server() {
    let (server, client, mut rx) = signed_pair(None, None).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "Connected: timed out — the framing change broke the unsigned dialect, dropped={}",
            client.events_dropped()
        );
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ClientEvent::Connected { .. })) => break,
            Ok(Some(_)) => continue,
            Ok(None) => panic!("Connected: event channel closed"),
            Err(_) => panic!("Connected: timed out, dropped={}", client.events_dropped()),
        }
    }
    assert_eq!(
        server.connection_count(),
        1,
        "an unsigned client and server must still talk: the block is framing now, not a switch"
    );
    assert!(
        client.server_replay.lock().highest() > 0,
        "the unsigned dialect must pass through the replay window too"
    );
    client.disconnect(DisconnectReason::ClientQuit);
}

const SHARED_SECRET: &str = "the shared secret";

async fn signed_server() -> NetServer {
    let server = NetServer::new(ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        ..ServerConfig::default()
    })
    .await
    .expect("server bind");
    server.set_auth_token(Some(SHARED_SECRET.to_string()));
    server.start();
    server
}

async fn signed_client(addr: SocketAddr) -> (NetClient, mpsc::Receiver<ClientEvent>) {
    let client = NetClient::new(ClientConfig {
        server_addr: addr,
        player_name: "stage-i-test".to_string(),
        auth_token: Some(SHARED_SECRET.to_string()),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    let rx = client.get_event_receiver().expect("event receiver");
    (client, rx)
}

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

/// Stage I, acceptance: the first ConnectAccept is not a replay of the
/// Challenge even though both are the first datagram of their old,
/// separate counters. The handshake must complete without relying on a
/// later retransmit happening to advance the sequence.
#[tokio::test]
async fn a_signed_handshake_completes_without_a_resend_being_needed() {
    let server = signed_server().await;
    let (client, mut rx) = signed_client(server.local_addr().unwrap()).await;
    client.connect();
    wait_for_connected(&mut rx).await;
    assert_eq!(server.connection_count(), 1);
    // Bug №1057: the Accept is the first reliable packet and it arrives
    // before the client's Connection exists; its sequence must still enter
    // the reliable tracker, or hcr stays 0 and everything after is a hole.
    let hcr = client
        .connection
        .lock()
        .as_ref()
        .expect("the accept built a connection")
        .ack_info()
        .0;
    assert!(hcr > 0, "the Accept's reliable sequence was never tracked");
    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}

/// Stage I: reconnecting from the same UDP address used to restart the
/// per-connection HMAC counter behind the client's replay window.
#[tokio::test]
async fn a_signed_client_can_reconnect_from_the_same_address() {
    let server = signed_server().await;
    let (client, mut rx) = signed_client(server.local_addr().unwrap()).await;

    client.connect();
    wait_for_connected(&mut rx).await;
    client.disconnect(DisconnectReason::ClientQuit);
    tokio::time::sleep(Duration::from_millis(50)).await;

    client.connect();
    wait_for_connected(&mut rx).await;
    assert_eq!(
        server.connection_count(),
        1,
        "a second connect on the same socket must be admitted, not replayed away"
    );
    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}

/// Stage I: moving to a different server instance with the same token
/// starts that instance's counter at 1 again. A window carried over from
/// the previous instance must not reject the new handshake.
#[tokio::test]
async fn a_signed_client_can_handshake_with_a_new_server_instance() {
    let first = signed_server().await;
    let (client, mut rx) = signed_client(first.local_addr().unwrap()).await;
    client.connect();
    wait_for_connected(&mut rx).await;
    client.disconnect(DisconnectReason::ClientQuit);
    first.stop();

    let second = signed_server().await;
    let (next_client, mut next_rx) = signed_client(second.local_addr().unwrap()).await;
    next_client.connect();
    wait_for_connected(&mut next_rx).await;
    assert_eq!(second.connection_count(), 1);
    next_client.disconnect(DisconnectReason::ClientQuit);
    second.stop();
}

/// Bug №1057: two clients share one token and start their wire counters
/// from the same values, so under the old single match key their first
/// datagrams were sealed with the same (key, nonce) and revealed their
/// XOR. With per-connection keys both must complete the handshake and
/// have their traffic accepted by the one server.
#[tokio::test]
async fn two_signed_clients_at_the_same_sequences_exchange_packets() {
    use crate::server::ServerEvent;
    use std::collections::HashSet;

    let server = signed_server().await;
    let addr = server.local_addr().unwrap();
    let mut server_rx = server.get_event_receiver().expect("server events");

    let (first, mut first_rx) = signed_client(addr).await;
    let (second, mut second_rx) = signed_client(addr).await;
    first.connect();
    second.connect();
    wait_for_connected(&mut first_rx).await;
    wait_for_connected(&mut second_rx).await;
    assert_eq!(server.connection_count(), 2, "both signed clients admitted");

    // The discriminating part: both live key states, then one sequence
    // fed to both. Under the old single match key the two seals would be
    // byte-identical (same key, same nonce, same plaintext); the test
    // would then fail on the ciphertext comparison below.
    let (first_send, second_send) = {
        let first_keys = first.wire_keys.lock();
        let second_keys = second.wire_keys.lock();
        assert_ne!(
            first_keys.client_nonce, second_keys.client_nonce,
            "each connect attempt owns its handshake nonce"
        );
        let first_session = first_keys.session.expect("the accept installed a session");
        let second_session = second_keys.session.expect("the accept installed a session");
        assert_ne!(
            first_session, second_session,
            "the server mints one session per connection"
        );
        (
            first_keys
                .send
                .clone()
                .expect("signed client has a send key"),
            second_keys
                .send
                .clone()
                .expect("signed client has a send key"),
        )
    };
    let seq = 1;
    let mut wire_first = Vec::new();
    let mut wire_second = Vec::new();
    crate::auth::seal_key(
        Some(&first_send),
        crate::auth::Direction::ClientToServer,
        seq,
        b"same bytes",
        &mut wire_first,
    );
    crate::auth::seal_key(
        Some(&second_send),
        crate::auth::Direction::ClientToServer,
        seq,
        b"same bytes",
        &mut wire_second,
    );
    assert_ne!(
        &wire_first[crate::auth::AUTH_WIRE_LEN..],
        &wire_second[crate::auth::AUTH_WIRE_LEN..],
        "two connections at the same seq must not share a keystream"
    );

    // And the live path: both clients send at their own counters, which
    // start from the same values, and the server must accept both.
    let input = NetClient::build_input_packet(Tick(1), 0);
    first.send_input(input);
    second.send_input(input);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let mut senders = HashSet::new();
    while senders.len() < 2 {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(!left.is_zero(), "the server never saw both clients' inputs");
        match tokio::time::timeout(left, server_rx.recv()).await {
            Ok(Some(ServerEvent::ClientInput { connection_id, .. })) => {
                senders.insert(connection_id);
            }
            Ok(Some(_)) => {}
            Ok(None) => panic!("server event channel closed"),
            Err(_) => panic!("timed out waiting for both inputs"),
        }
    }
    assert_eq!(
        senders.len(),
        2,
        "each connection's input must open under its own key"
    );

    first.disconnect(DisconnectReason::ClientQuit);
    second.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}

/// Bug №1057 (reconnect): the server's per-address sequence is not reset
/// between sessions, so after a long one its Challenge is more than
/// `MAX_REPLAY_JUMP` ahead of the client's freshly reset window. The
/// Challenge echoes the new client nonce, so it is allowed to re-base the
/// window; the reconnect must complete instead of hanging on a dropped
/// Challenge.
#[tokio::test]
async fn a_reconnect_after_a_long_session_resyncs_on_its_fresh_challenge() {
    let server = signed_server().await;
    let addr = server.local_addr().unwrap();
    let (client, mut rx) = signed_client(addr).await;
    client.connect();
    wait_for_connected(&mut rx).await;

    // Drive the server's S2C sequence past the window's jump bound with
    // real datagrams. The client's window is the witness that the
    // server's counter really moved.
    let count = crate::auth::MAX_REPLAY_JUMP as u32 + 64;
    for tick in 0..count {
        server.send_input_ack(
            1,
            InputAckPacket {
                tick,
                accepted: true,
            },
        );
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while client.server_replay.lock().highest() <= crate::auth::MAX_REPLAY_JUMP {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server sequence never passed the replay jump bound"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    client.disconnect(DisconnectReason::ClientQuit);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while server.connection_count() != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the Disconnect never freed the slot"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    client.connect();
    wait_for_connected(&mut rx).await;
    assert_eq!(server.connection_count(), 1);
    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}

/// A `ConnectReject` is sealed with the PSK and carries no nonce, so after a
/// long session its sequence is beyond the freshly reset replay window's jump
/// bound. It answers the attempt in flight and must be allowed to re-base the
/// window; otherwise the client waits out its connect timeout instead of
/// reporting the refusal.
#[tokio::test]
async fn a_reject_after_a_long_session_reaches_the_client() {
    let server = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("dummy server binds");
    let client = NetClient::new(ClientConfig {
        server_addr: server.local_addr().unwrap(),
        auth_token: Some(SHARED_SECRET.to_string()),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    let mut rx = client.get_event_receiver().expect("event receiver");
    let mut buf = vec![0u8; 65536];

    client.connect();
    let (len, from) = tokio::time::timeout(Duration::from_secs(2), server.recv_from(&mut buf))
        .await
        .expect("the Connect arrives")
        .expect("datagram");
    assert!(len >= crate::auth::AUTH_WIRE_LEN);

    // The server's per-address sequence did not reset with the client's
    // window: this answer is far beyond MAX_REPLAY_JUMP.
    let seq = crate::auth::MAX_REPLAY_JUMP + 100;
    let header = PacketHeader::new(
        PacketType::ConnectReject,
        ChannelType::ReliableOrdered,
        0,
        0,
        0,
        0,
    );
    let packet = serialize_packet(
        &ConnectRejectPacket {
            reason: ConnectRejectReason::ServerFull,
        },
        header,
    )
    .expect("reject serializes");
    let key = crate::auth::WireKey::from_secret(SHARED_SECRET.as_bytes());
    let mut wire = Vec::new();
    crate::auth::seal_key(
        Some(&key),
        crate::auth::Direction::ServerToClient,
        seq,
        &packet,
        &mut wire,
    );
    server.send_to(&wire, from).await.expect("reject sent");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "the reject was dropped by the replay window"
        );
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ClientEvent::ConnectionFailed { reason })) => {
                assert_eq!(reason, ConnectRejectReason::ServerFull);
                break;
            }
            Ok(Some(_)) => continue,
            Ok(None) => panic!("event channel closed"),
            Err(_) => panic!("the reject was dropped by the replay window"),
        }
    }
    client.disconnect(DisconnectReason::ClientQuit);
}

/// Bug №1057: the Connect retry task is owned by the client. Without the
/// abort, a disconnect/reconnect leaves the old task sleeping; it wakes
/// when the new attempt sets `running`/`connect_attempt` again and sends
/// its OLD nonce and public key under the new key state.
#[tokio::test]
async fn a_reconnect_does_not_resume_the_old_connect_retry_task() {
    let server = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("dummy server binds");
    let client = NetClient::new(ClientConfig {
        server_addr: server.local_addr().unwrap(),
        auth_token: Some(SHARED_SECRET.to_string()),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");

    let mut buf = vec![0u8; 65536];
    let read_nonce = |buf: &[u8]| -> u128 {
        let (header, payload) =
            deserialize_packet(&buf[crate::auth::AUTH_WIRE_LEN..]).expect("connect parses");
        assert_eq!(header.packet_type, PacketType::Connect as u8);
        deserialize_limited::<ConnectPacket>(payload)
            .expect("connect payload")
            .client_nonce
    };

    client.connect();
    let (len, _) = tokio::time::timeout(Duration::from_secs(2), server.recv_from(&mut buf))
        .await
        .expect("the first Connect arrives")
        .expect("datagram");
    let first_nonce = read_nonce(&buf[..len]);

    client.disconnect(DisconnectReason::ClientQuit);
    client.connect();

    // Every Connect after the reconnect must carry the new nonce.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(800);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            break;
        }
        match tokio::time::timeout(left, server.recv_from(&mut buf)).await {
            Ok(Ok((len, _))) if len >= crate::auth::AUTH_WIRE_LEN => {
                let (header, _) = deserialize_packet(&buf[crate::auth::AUTH_WIRE_LEN..len])
                    .expect("datagram parses");
                if header.packet_type == PacketType::Connect as u8 {
                    assert_ne!(
                        read_nonce(&buf[..len]),
                        first_nonce,
                        "the old retry task sent with its old nonce"
                    );
                }
            }
            _ => break,
        }
    }
    client.disconnect(DisconnectReason::ClientQuit);
}

/// A handshake that timed out (or was Rejected) clears `connect_attempt`
/// but leaves `running` set. connect() must then start a fresh attempt
/// instead of refusing until an explicit disconnect.
#[tokio::test]
async fn connect_after_a_finished_attempt_restarts_instead_of_refusing() {
    let server = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("dummy server binds");
    let client = NetClient::new(ClientConfig {
        server_addr: server.local_addr().unwrap(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");

    client.connect();
    // The retry task's timeout/Reject state: the attempt is over, the
    // running flag it was started with is not.
    *client.connect_attempt.lock() = None;
    assert!(
        *client.running.lock(),
        "precondition: a timed-out attempt leaves running set"
    );

    client.connect();
    assert!(
        client.connect_attempt.lock().is_some(),
        "connect() refused to start a new attempt after the previous one ended"
    );

    client.disconnect(DisconnectReason::ClientQuit);
}

/// Bug №1057: the client charges its inbound budget only after a datagram
/// authenticates, exactly like the server. A forged datagram must not
/// spend the budget the real server traffic needs.
#[tokio::test]
async fn a_forged_datagram_cannot_spend_the_client_inbound_budget() {
    let server = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("dummy server binds");
    let client = NetClient::new(ClientConfig {
        server_addr: server.local_addr().unwrap(),
        auth_token: Some(SHARED_SECRET.to_string()),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    let client_addr = client.socket.local_addr().unwrap();

    let packet = serialize_packet(
        &vec![7u8; 8],
        PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 1, 0, 0, 0),
    )
    .expect("packet serializes");
    let mut valid = Vec::new();
    crate::auth::seal(
        Some(SHARED_SECRET.as_bytes()),
        crate::auth::Direction::ServerToClient,
        1,
        &packet,
        &mut valid,
    );
    let mut forged = valid.clone();
    let last = forged.len() - 1;
    forged[last] ^= 1;

    server
        .send_to(&forged, client_addr)
        .await
        .expect("forgery sent");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        client.bandwidth_tracker.stats().received_bytes_total,
        0,
        "an unauthenticated datagram spent the client's inbound budget"
    );

    server
        .send_to(&valid, client_addr)
        .await
        .expect("valid datagram sent");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while client.bandwidth_tracker.stats().received_bytes_total == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the authenticated datagram was never charged"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    client.disconnect(DisconnectReason::ClientQuit);
}

/// Bug №1057: a Connect retry after admission must not start a second key
/// agreement. The client keeps its session root (it ignores a later
/// Challenge), so a second agreement would seal the Accept with a key it
/// never adopts and the connection would die.
#[tokio::test]
async fn a_connect_retry_after_admission_keeps_the_connection() {
    use crate::server::ServerEvent;

    let server = signed_server().await;
    let addr = server.local_addr().unwrap();
    let mut server_rx = server.get_event_receiver().expect("server events");
    let (client, mut rx) = signed_client(addr).await;
    client.connect();
    wait_for_connected(&mut rx).await;
    assert_eq!(server.connection_count(), 1);

    // The retry the connect loop could still have in flight: same client
    // nonce and public key, sealed on the PSK like every Connect.
    let (client_nonce, client_pubkey) = {
        let keys = client.wire_keys.lock();
        (keys.client_nonce, keys.public)
    };
    let connect = ConnectPacket {
        client_id: Uuid::new_v4(),
        protocol_version: PROTOCOL_VERSION,
        player_name: "retry".into(),
        build_version: "test".into(),
        client_nonce,
        client_pubkey,
    };
    let header = PacketHeader::new(
        PacketType::Connect,
        ChannelType::ReliableOrdered,
        0,
        0,
        0,
        0,
    );
    let packet = serialize_packet(&connect, header).expect("connect serializes");
    let mut wire = Vec::new();
    crate::auth::seal(
        Some(SHARED_SECRET.as_bytes()),
        crate::auth::Direction::ClientToServer,
        1,
        &packet,
        &mut wire,
    );
    client.socket.send(&wire).await.expect("retry sent");

    // The server answers with the stored Accept; it must not replace the
    // admitted connection with a second agreement.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        server.get_connection(1).is_some(),
        "the Connect retry replaced the admitted connection"
    );

    // And the live path still works: an input sealed with the client's
    // current session key reaches the same connection.
    client.send_input(NetClient::build_input_packet(Tick(1), 0));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "the retried connection stopped carrying input"
        );
        match tokio::time::timeout(left, server_rx.recv()).await {
            Ok(Some(ServerEvent::ClientInput {
                connection_id: 1, ..
            })) => break,
            Ok(Some(_)) => {}
            Ok(None) => panic!("server event channel closed"),
            Err(_) => panic!("timed out waiting for the input"),
        }
    }

    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}

/// Stage I: `connect()` resets the client's inbound window at the session
/// boundary, so a high-water mark inherited from an earlier instance
/// cannot make the new server's low sequences look stale.
#[tokio::test]
async fn a_stale_client_window_does_not_block_a_fresh_connect() {
    let server = signed_server().await;
    let (client, mut rx) = signed_client(server.local_addr().unwrap()).await;

    {
        let mut window = client.server_replay.lock();
        assert!(window.accept(900));
    }
    client.connect();
    wait_for_connected(&mut rx).await;
    assert_eq!(server.connection_count(), 1);
    client.disconnect(DisconnectReason::ClientQuit);
    server.stop();
}

/// Stage I: the boundary is one-way. After the Accept has been consumed,
/// another datagram with that same sequence is a genuine replay and is
/// refused by the very window that admitted the original.
#[test]
fn a_delivered_connect_accept_cannot_be_delivered_twice() {
    let mut window = crate::auth::ReplayWindow::default();
    assert!(window.accept(1), "ConnectChallenge at seq 1 arrives first");
    assert!(window.accept(2), "ConnectAccept consumes the next sequence");
    assert!(
        !window.accept(2),
        "a second datagram with the Accept's sequence is a replay"
    );
}
