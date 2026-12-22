//! End-to-end coverage for the client event path.
//!
//! Regression guard: `EventSink::send` is `async`, so a call site that
//! forgets `.await` still compiles — it just drops the future, and the
//! event is lost with no error anywhere. Every test below drives real UDP
//! traffic and then asserts the event actually arrived at the receiver, so
//! a missing `await` fails the build rather than passing silently.

use super::events::Disposition;
use super::*;
use crate::{NetServer, ServerConfig};
use rfs_core::math::{Transform, Vec3f};
use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::time::Duration;

/// A real client/server pair over loopback UDP, plus the event receiver.
///
/// `get_event_receiver` *takes* the receiver, so it can only be called
/// once per client — the caller keeps it for the whole test.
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
        player_name: "event-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    let rx = client.get_event_receiver().expect("event receiver");
    (server, client, rx)
}

/// Wait for the first event satisfying `want`, skipping the rest.
///
/// Panics on timeout rather than returning `None`, so a lost event fails
/// the test instead of being silently skipped.
async fn wait_for<F>(
    rx: &mut mpsc::Receiver<ClientEvent>,
    client: &NetClient,
    what: &str,
    mut want: F,
) -> ClientEvent
where
    F: FnMut(&ClientEvent) -> bool,
{
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        assert!(
            !left.is_zero(),
            "{what}: timed out, dropped={}",
            client.events_dropped()
        );
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(ev)) => {
                if want(&ev) {
                    return ev;
                }
            }
            Ok(None) => panic!(
                "{what}: event channel closed, dropped={}",
                client.events_dropped()
            ),
            Err(_) => panic!("{what}: timed out, dropped={}", client.events_dropped()),
        }
    }
}

fn is_connected(ev: &ClientEvent) -> bool {
    matches!(ev, ClientEvent::Connected { .. })
}

fn is_disconnected(ev: &ClientEvent) -> bool {
    matches!(ev, ClientEvent::Disconnected { .. })
}

#[tokio::test]
async fn a_connected_event_reaches_the_receiver() {
    let (server, client, mut rx) = connected_pair().await;
    let ev = wait_for(&mut rx, &client, "Connected", is_connected).await;
    match ev {
        ClientEvent::Connected { connection_id, .. } => {
            assert_ne!(connection_id, 0, "the server must assign a real id");
        }
        other => panic!("expected Connected, got {other:?}"),
    }
    assert_eq!(
        client.events_dropped(),
        0,
        "nothing should be dropped on a clean connect"
    );
    server.stop();
}

/// A **server-initiated** disconnect. This drives the `send(...).await` in
/// the receive loop, which is the exact call site whose missing `.await`
/// silently swallowed every event.
///
/// A locally requested `client.disconnect()` is deliberately *not* used
/// here: it is silent by design (the caller asked for it), so it cannot
/// prove anything about the receive-loop path.
#[tokio::test]
async fn a_server_initiated_disconnect_reaches_the_receiver() {
    let (server, client, mut rx) = connected_pair().await;
    let connection_id = match wait_for(&mut rx, &client, "Connected", is_connected).await {
        ClientEvent::Connected { connection_id, .. } => connection_id,
        other => panic!("expected Connected, got {other:?}"),
    };

    assert!(
        server.disconnect_client(connection_id, DisconnectReason::Kicked),
        "the server must have had that connection to drop"
    );

    match wait_for(&mut rx, &client, "Disconnected", is_disconnected).await {
        ClientEvent::Disconnected { reason } => {
            assert_eq!(
                reason,
                DisconnectReason::Kicked,
                "the reason must survive the wire"
            );
        }
        other => panic!("expected Disconnected, got {other:?}"),
    }
    server.stop();
}

/// Bug №610: stopping the server has to be something the client *learns*.
/// `stop()` used to abort the outbox writer first and queue the farewell
/// `Disconnect(ServerShutdown)` afterwards, into a channel with no reader
/// left — so the one packet that says "the match is over" was the one packet
/// guaranteed not to arrive, and the client saw a silent socket instead.
/// This is the whole point of wiring Ctrl-C to `stop()` in the first place,
/// so it is pinned end to end rather than through a mock.
#[tokio::test]
async fn a_stopping_server_tells_the_client_why() {
    let (server, client, mut rx) = connected_pair().await;
    wait_for(&mut rx, &client, "Connected", is_connected).await;

    server.stop_gracefully().await;

    match wait_for(&mut rx, &client, "Disconnected", is_disconnected).await {
        ClientEvent::Disconnected { reason } => {
            assert_eq!(
                reason,
                DisconnectReason::ServerShutdown,
                "the client must be told the match ended by the server, not by a dead socket"
            );
        }
        other => panic!("expected Disconnected after a server shutdown, got {other:?}"),
    }
}

/// `Full` and `Closed` must not be conflated.
///
/// The two demand opposite responses: `Full` means a lagging consumer that
/// is still there (keep going, the next state packet supersedes it), while
/// `Closed` means nobody is listening (stop). A sink that reported both as
/// one value would let a dead client look like a slow one forever.
#[tokio::test]
async fn a_full_queue_is_not_reported_as_a_closed_channel() {
    let dropped = Arc::new(AtomicU64::new(0));
    let (tx, mut rx) = mpsc::channel(1);
    let sink = EventSink::new(tx, dropped.clone());

    // One event fits.
    assert_eq!(
        sink.try_send(ClientEvent::Error {
            error: "first".into()
        }),
        Disposition::Delivered
    );
    // The next has nowhere to go: transient backpressure.
    assert_eq!(
        sink.try_send(ClientEvent::Error {
            error: "second".into()
        }),
        Disposition::Full
    );
    assert!(
        !sink.channel_is_closed(),
        "a full queue is not a closed channel"
    );
    assert_eq!(sink.closed.load(Ordering::Relaxed), 0);
    assert_eq!(dropped.load(Ordering::Relaxed), 1);

    // Draining proves the consumer was alive all along.
    assert!(matches!(rx.recv().await, Some(ClientEvent::Error { .. })));
    assert_eq!(
        sink.try_send(ClientEvent::Error {
            error: "third".into()
        }),
        Disposition::Delivered
    );

    // Drop the consumer: now, and only now, it is terminal.
    drop(rx);
    assert_eq!(
        sink.try_send(ClientEvent::Error {
            error: "fourth".into()
        }),
        Disposition::Closed
    );
    assert!(
        sink.channel_is_closed(),
        "a dropped receiver must be reported as closed"
    );
}

/// Bug №636 harness: a client driven by hand-crafted packets from a fake
/// UDP "server" socket. Unlike `connected_pair`, the session identity
/// (`match_id`) is fully under test control — that identity is exactly what
/// the session-reset decision in the accept handler keys off, so a real
/// server would hide the one thing being tested.
type CraftedSession = (
    NetClient,
    UdpSocket,
    mpsc::Receiver<ClientEvent>,
    SocketAddr,
);

async fn crafted_session() -> CraftedSession {
    let server = UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("fake server bind");
    let server_addr = server.local_addr().expect("fake server addr");
    let client = NetClient::new(ClientConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        server_addr,
        player_name: "session-reset-test".to_string(),
        ..ClientConfig::default()
    })
    .await
    .expect("client create");
    client.connect();
    let rx = client.get_event_receiver().expect("event receiver");

    // The first datagram the fake server sees is the client's
    // ConnectRequest; answering it is both the handshake and how the test
    // learns the client's address — the same two jobs a real server does.
    let mut buf = [0u8; 2048];
    let (_, client_addr) = server.recv_from(&mut buf).await.expect("connect request");
    (client, server, rx, client_addr)
}

/// Hand-crafted UDP datagram in the exact wire format `deserialize_packet`
/// expects (bug №732): the hand-rolled 24-byte header (with payload_size),
/// then the postcard body.
fn craft<T: Serializable>(
    packet_type: PacketType,
    channel: ChannelType,
    sequence: u32,
    packet: &T,
) -> Vec<u8> {
    serialize_packet(
        packet,
        PacketHeader::new(packet_type, channel, sequence, 0, 0, 0),
    )
    .expect("serialize crafted packet")
}

/// One entity, enough for the state path: a full state is authoritative,
/// so whatever the test sends is what the mirror holds.
fn craft_entity(id: u64) -> EntityState {
    EntityState {
        entity_id: EntityId(id),
        entity_type: EntityType::Ship,
        transform: Transform::from_position(Vec3f::new(1.0, 0.0, 0.0)).into(),
        velocity: Vec3f::ZERO,
        angular_velocity: Vec3f::ZERO,
        health: 100.0,
        max_health: 100.0,
        flags: EntityFlags::NONE,
        ship_data: None,
        station_data: None,
        player_data: None,
    }
}

fn craft_full_state(tick: u32, ids: &[u64]) -> StatePacket {
    StatePacket {
        server_tick: tick,
        server_time: f64::from(tick) / 30.0,
        entities: ids.iter().copied().map(craft_entity).collect(),
        projectiles: Vec::new(),
    }
}

/// Poll for a state that no event announces (counters, layer clocks).
async fn wait_until<F: FnMut() -> bool>(what: &str, mut check: F) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if check() {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{what}: client never reached the expected state"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn send_to(server: &UdpSocket, client_addr: SocketAddr, bytes: &[u8]) {
    // Bug №700: the wire frames EVERY datagram with the 24-byte auth
    // block in front, and the tests run the unsigned dialect: a zero
    // block with no MAC, exactly what `unseal(None, ...)` strips.
    let mut framed = vec![0u8; crate::auth::AUTH_WIRE_LEN];
    framed.extend_from_slice(bytes);
    server
        .send_to(&framed, client_addr)
        .await
        .expect("send crafted packet");
}

/// Bug №636: a reconnect to a *different* session must throw the previous
/// session's applied world away. Pre-fix, the new session's full state
/// (ticks near zero) lost to the stale-guard (`incoming <= max_applied`)
/// forever, and the client listened to a ghost world with no warning.
///
/// Also pins the counter-behaviour of the reset: the first session counts
/// as a reset, a *duplicate* Accept for the same session must NOT count —
/// a retransmitted handshake would otherwise wipe a healthy world.
#[tokio::test]
async fn a_connect_accept_for_a_new_session_discards_the_previous_world() {
    let (client, server, mut rx, client_addr) = crafted_session().await;
    let seq = Arc::new(AtomicU64::new(2));
    let next_seq = |seq: &AtomicU64| seq.fetch_add(1, Ordering::Relaxed) as u32;

    // Session 1: accept, then a full state that pins every layer clock.
    let m1 = Uuid::new_v4();
    let accept1 = ConnectAcceptPacket {
        server_tick: 12,
        server_time: 0.4,
        assigned_client_id: 7,
        match_id: m1,
        tick_rate: 30,
        // Bug №216: the session was not the test subject here.
        session: 1,
    };
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(&seq),
            &accept1,
        ),
    )
    .await;
    let connected = wait_for(&mut rx, &client, "Connected(session1)", is_connected).await;
    match connected {
        ClientEvent::Connected { match_id, .. } => {
            assert_eq!(match_id, m1, "the client must be attached to session 1");
        }
        other => panic!("expected Connected, got {other:?}"),
    }
    assert_eq!(client.get_match_id(), Some(m1));

    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateFull,
            ChannelType::Unreliable,
            next_seq(&seq),
            &craft_full_state(12, &[777]),
        ),
    )
    .await;
    wait_until("full state 12 applied", || {
        client.applied_layer_ticks().iter().all(|&t| t == 12)
    })
    .await;
    assert_eq!(
        client.get_session_resets(),
        1,
        "the first session counts as one reset"
    );

    // A retransmitted Accept for the SAME session must not wipe the world.
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(&seq),
            &accept1,
        ),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        client.applied_layer_ticks().iter().all(|&t| t == 12),
        "a duplicate Accept for the same session must preserve the applied world"
    );
    assert_eq!(
        client.get_session_resets(),
        1,
        "a duplicate Accept must not count as a reset"
    );

    // Session 2: a *new* match id. The accept carries no world of its own —
    // the old world (ticks pinned at 12) must be discarded here, not by the
    // next full state.
    let m2 = Uuid::new_v4();
    let accept2 = ConnectAcceptPacket {
        server_tick: 5,
        server_time: 0.1,
        assigned_client_id: 7,
        match_id: m2,
        tick_rate: 30,
        // Bug №216: the session was not the test subject here.
        session: 2,
    };
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(&seq),
            &accept2,
        ),
    )
    .await;
    wait_until("session 2 accepted", || client.get_match_id() == Some(m2)).await;
    wait_until("layer clocks reset to zero", || {
        client.applied_layer_ticks().iter().all(|&t| t == 0)
    })
    .await;
    assert_eq!(
        client.get_session_resets(),
        2,
        "accepting a second session resets the world once"
    );

    // The proof that the world really moved: session 2's low-tick full
    // state now applies. Pre-fix this is a ghost: tick 8 loses to the
    // session-1 clock (12), every state is dropped, stale_full_state_drops
    // climbs, and the client listens to the dead session forever.
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateFull,
            ChannelType::Unreliable,
            next_seq(&seq),
            &craft_full_state(8, &[888]),
        ),
    )
    .await;
    wait_until("session 2 full state 8 applied", || {
        client.applied_layer_ticks().iter().all(|&t| t == 8)
    })
    .await;
    assert_eq!(
        client.get_stale_full_state_drops(),
        0,
        "session 2 states must not be dropped as stale"
    );
}

/// Bug №636: the stale-guard for full states used to `return Ok(())` in
/// silence — the drop path №267's counter work could never cover, and the
/// reason shadow №№571-636: "a client that resets on every reconnect never
/// accumulates a world" could only be found by luck.
#[tokio::test]
async fn a_stale_full_state_is_counted_not_dropped_in_silence() {
    let (client, server, mut rx, client_addr) = crafted_session().await;
    let seq = Arc::new(AtomicU64::new(2));
    let next_seq = |seq: &AtomicU64| seq.fetch_add(1, Ordering::Relaxed) as u32;

    let accept = ConnectAcceptPacket {
        server_tick: 500,
        server_time: 16.0,
        assigned_client_id: 9,
        match_id: Uuid::new_v4(),
        tick_rate: 30,
        // Bug №216: the session was not the test subject here.
        session: 3,
    };
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(&seq),
            &accept,
        ),
    )
    .await;
    wait_for(&mut rx, &client, "Connected", is_connected).await;

    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateFull,
            ChannelType::Unreliable,
            next_seq(&seq),
            &craft_full_state(500, &[77]),
        ),
    )
    .await;
    wait_until("full state 500 applied", || {
        client.applied_layer_ticks().iter().all(|&t| t == 500)
    })
    .await;

    // Tick 100 arrived after 500 was applied: genuinely stale, must be
    // refused — but every other drop path on this stream counts its
    // refusals, and so does this one.
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::StateFull,
            ChannelType::Unreliable,
            next_seq(&seq),
            &craft_full_state(100, &[78]),
        ),
    )
    .await;
    wait_until("stale full state counted", || {
        client.get_stale_full_state_drops() == 1
    })
    .await;
    assert!(
        client.applied_layer_ticks().iter().all(|&t| t == 500),
        "a stale full state must not rewind the applied world"
    );
}

/// Bug №944: a duplicate ConnectAccept for the same session must not
/// rewind the world clock. The accept is retransmitted legitimately, but
/// an older tick/time in it must not move `server_tick`/`server_time`
/// backwards; a new session still resets the world and takes its own clock.
#[tokio::test]
async fn a_duplicate_connect_accept_for_the_same_session_does_not_rewind_the_clock() {
    let (client, server, mut rx, client_addr) = crafted_session().await;
    let seq = Arc::new(AtomicU64::new(2));
    let next_seq = |seq: &AtomicU64| seq.fetch_add(1, Ordering::Relaxed) as u32;

    let m1 = Uuid::new_v4();
    let accept = ConnectAcceptPacket {
        server_tick: 500,
        server_time: 16.0,
        assigned_client_id: 9,
        match_id: m1,
        tick_rate: 30,
        session: 11,
    };
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(&seq),
            &accept,
        ),
    )
    .await;
    wait_for(&mut rx, &client, "Connected", is_connected).await;
    assert_eq!(client.server_tick(), Tick(500));
    assert_eq!(client.server_time(), 16.0);

    let duplicate = ConnectAcceptPacket {
        server_tick: 100,
        server_time: 3.0,
        assigned_client_id: 9,
        match_id: m1,
        tick_rate: 30,
        session: 11,
    };
    send_to(
        &server,
        client_addr,
        &craft(
            PacketType::ConnectAccept,
            ChannelType::ReliableOrdered,
            next_seq(&seq),
            &duplicate,
        ),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(150)).await;

    assert_eq!(
        client.server_tick(),
        Tick(500),
        "duplicate Accept for the same session must not rewind server_tick"
    );
    assert_eq!(
        client.server_time(),
        16.0,
        "duplicate Accept for the same session must not rewind server_time"
    );
    assert_eq!(
        client.get_session_resets(),
        1,
        "a duplicate Accept for the same session must not count as a reset"
    );
}

/// Bug №34 residual, closed by №269's `advance_world_clock`: an older
/// tick from a slower layer arriving after a newer one must not rewind
/// the shared clock — neither the tick nor the derived time.
#[test]
fn an_older_tick_never_rewinds_the_world_clock() {
    let mut tick = Tick(100);
    let mut time = 100.5;

    assert!(
        !advance_world_clock(&mut tick, &mut time, 90, 90.25),
        "an older tick is refused, not applied"
    );
    assert_eq!(tick, Tick(100), "the tick stays put");
    assert_eq!(time, 100.5, "the derived time must not drift either");

    // Equal ticks are also refused: the guard is strictly-greater.
    assert!(!advance_world_clock(&mut tick, &mut time, 100, 100.5));
    assert_eq!(tick, Tick(100));
    assert_eq!(time, 100.5);
}

#[test]
fn a_newer_tick_moves_the_clock_and_its_time_together() {
    let mut tick = Tick(0);
    let mut time = 0.0;

    assert!(advance_world_clock(&mut tick, &mut time, 12, 41.0));
    assert_eq!(tick, Tick(12));
    assert_eq!(time, 41.0);
}

mod reordered_deltas;
