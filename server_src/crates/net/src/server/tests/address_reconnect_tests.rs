use super::*;

struct Fixture {
    socket: Arc<UdpSocket>,
    connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    by_addr: Arc<RwLock<HashMap<SocketAddr, u32>>>,
    next_id: Arc<Mutex<u32>>,
    config: ServerConfig,
    bandwidth: BandwidthTracker,
    connect_limits: Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
    connect_swept: Arc<Mutex<Instant>>,
    event_tx: EventSink,
    /// Drained through a lock: `try_recv` takes `&mut`, and the fixture
    /// fields stay individually reachable without moving the receiver out.
    event_rx: std::sync::Mutex<ServerEventReceiver>,
    dropped: Arc<AtomicU64>,
    current_tick: Arc<Mutex<Tick>>,
    server_time: Arc<Mutex<f64>>,
    pending_confirms: Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
    client_layers: Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    fragment_budget: Arc<FragmentBudget>,
    auth: Arc<WireAuth>,
    world: Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
    weather: Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
    pending_challenges: Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
    session_rejects: Arc<SessionRejectCounters>,
    peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
    match_id: Uuid,
}

impl Fixture {
    async fn handle(&self, addr: SocketAddr, data: &[u8]) {
        NetServer::handle_received_packet(
            &self.socket,
            &self.connections,
            &self.by_addr,
            &self.next_id,
            &self.config,
            &self.bandwidth,
            false,
            &self.connect_limits,
            &self.connect_swept,
            &self.event_tx,
            &self.dropped,
            &self.current_tick,
            &self.server_time,
            self.match_id,
            &self.pending_confirms,
            &self.client_layers,
            &self.fragment_budget,
            &self.auth,
            &self.world,
            &self.weather,
            &self.pending_challenges,
            &self.session_rejects,
            &self.peer_replay,
            1, // fixture bypasses the wire; no authenticated sequence
            addr,
            data,
        )
        .await
        .expect("a packet the loop would have handled");
    }
}

async fn fixture() -> Fixture {
    let (event_tx, event_rx) = EventSink::new(1024, 1024);
    Fixture {
        socket: Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap()),
        connections: Arc::new(RwLock::new(HashMap::new())),
        by_addr: Arc::new(RwLock::new(HashMap::new())),
        next_id: Arc::new(Mutex::new(1)),
        config: ServerConfig::default(),
        bandwidth: BandwidthTracker::new(),
        connect_limits: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
        connect_swept: Arc::new(Mutex::new(Instant::now())),
        event_tx,
        event_rx: std::sync::Mutex::new(event_rx),
        dropped: Arc::new(AtomicU64::new(0)),
        current_tick: Arc::new(Mutex::new(Tick(0))),
        server_time: Arc::new(Mutex::new(0.0)),
        pending_confirms: Arc::new(Mutex::new(HashMap::new())),
        client_layers: Arc::new(RwLock::new(HashMap::new())),
        fragment_budget: Arc::new(FragmentBudget::new(MAX_SERVER_FRAGMENT_BYTES)),
        auth: Arc::new(WireAuth::new()),
        world: Arc::new(RwLock::new(None)),
        weather: Arc::new(RwLock::new(None)),
        pending_challenges: Arc::new(RwLock::new(HashMap::with_capacity(PENDING_CHALLENGE_CAP))),
        session_rejects: Arc::new(SessionRejectCounters::default()),
        peer_replay: Arc::new(Mutex::new(HashMap::new())),
        match_id: Uuid::new_v4(),
    }
}

fn connect_bytes(counter: &mut u32) -> Vec<u8> {
    let connect = ConnectPacket {
        client_id: Uuid::new_v4(),
        protocol_version: PROTOCOL_VERSION,
        player_name: "reconnect-bot".into(),
        build_version: "test".into(),
        client_nonce: Uuid::new_v4().as_u128(),
        client_pubkey: crate::auth::ephemeral_pair().1,
    };
    let header = PacketHeader::new(
        PacketType::Connect,
        ChannelType::ReliableOrdered,
        *counter,
        0,
        0,
        0,
    );
    *counter += 1;
    serialize_packet(&connect, header).expect("connect serializes")
}

fn confirm_bytes(nonce: u128, counter: &mut u32) -> Vec<u8> {
    let header = PacketHeader::new(
        PacketType::ConnectConfirm,
        ChannelType::ReliableOrdered,
        *counter,
        0,
        0,
        0,
    );
    *counter += 1;
    serialize_packet(&ConnectConfirmPacket { nonce }, header).expect("confirm serializes")
}

/// Stage III / 6.4: once the client sees ConnectAccept it stops retrying,
/// so a lost Weather datagram must be repaired by the accept retry itself.
/// The map is still on its resend cooldown at that moment; its cooldown
/// must not swallow the few-byte weather packet with it.
#[tokio::test]
async fn an_accept_retry_resends_weather_even_while_the_map_is_on_cooldown() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30473".parse().unwrap();
    let mut counter = 1_u32;
    *f.world.write() = Some(rfs_core::world::MapDescription {
        name: "retry-map".into(),
        bounds_min: rfs_core::math::Vec3f::ZERO,
        bounds_max: rfs_core::math::Vec3f::new(1.0, 1.0, 1.0),
        obstacles: Vec::new(),
    });
    *f.weather.write() = Some(rfs_core::weather::WeatherState::from_seed(0x5745_5448));

    f.handle(addr, &connect_bytes(&mut counter)).await;
    let nonce = f
        .pending_challenges
        .read()
        .get(&addr)
        .expect("the connect was challenged")
        .nonce;
    f.handle(addr, &confirm_bytes(nonce, &mut counter)).await;
    assert_eq!(
        f.connections.read().len(),
        1,
        "the honest handshake admitted a connection"
    );

    // Drop the first accept's telemetry. Only the retry's sends count.
    {
        let mut events = f.event_rx.lock().expect("the event lock is sane");
        while events.try_recv().is_ok() {}
    }

    // A duplicate Confirm with a fresh sequence takes the no-pending retry
    // path immediately after admission — the map cooldown is still live.
    f.handle(addr, &confirm_bytes(nonce, &mut counter)).await;

    let mut weather_sends = 0;
    let mut map_sends = 0;
    let mut events = f.event_rx.lock().expect("the event lock is sane");
    while let Ok(event) = events.try_recv() {
        if let ServerEvent::PacketSent { packet_type, .. } = event {
            match packet_type {
                PacketType::Weather => weather_sends += 1,
                PacketType::MapDescription => map_sends += 1,
                _ => {}
            }
        }
    }
    assert_eq!(map_sends, 0, "the map's retry cooldown was bypassed");
    assert_eq!(
        weather_sends, 1,
        "the accept retry did not repair a lost weather datagram"
    );
}

#[test]
fn the_claimed_address_retires_its_old_session_with_the_sweeps_event_pair() {
    let addr: SocketAddr = "127.0.0.1:30472".parse().unwrap();
    let connections = Arc::new(RwLock::new(HashMap::new()));
    let zombie = Arc::new(Connection::new(5, addr, ConnectionConfig::default()));
    zombie.set_state(ConnectionState::Connected);
    let fresh = Arc::new(Connection::new(9, addr, ConnectionConfig::default()));
    fresh.set_state(ConnectionState::Connected);
    connections.write().insert(5, zombie);
    connections.write().insert(9, fresh);
    let by_addr = Arc::new(RwLock::new(HashMap::from([(addr, 5)])));
    let pending_confirms: Arc<Mutex<HashMap<u32, ClientLayerTrack>>> =
        Arc::new(Mutex::new(HashMap::new()));
    pending_confirms
        .lock()
        .insert(5, ClientLayerTrack::default());
    let client_layers = Arc::new(RwLock::new(HashMap::new()));
    client_layers.write().insert(5, Default::default());
    let (tx, mut rx) = EventSink::new(8, 8);
    let dropped = Arc::new(AtomicU64::new(0));

    let replaced = NetServer::claim_addr_and_evict_replaced_session(
        &connections,
        &by_addr,
        &pending_confirms,
        &client_layers,
        &tx,
        &dropped,
        addr,
        9,
    );
    assert_eq!(replaced, Some(5), "the address's previous claim was named");

    let conns = connections.read();
    assert!(!conns.contains_key(&5), "the replaced session left the map");
    assert!(conns.contains_key(&9), "the claimant stays");
    drop(conns);
    assert_eq!(*by_addr.read().get(&addr).unwrap(), 9);
    assert!(!client_layers.read().contains_key(&5));
    assert!(
        matches!(
            rx.try_recv(),
            Ok(ServerEvent::ClientDisconnected {
                connection_id: 5,
                reason: DisconnectReason::Timeout
            })
        ),
        "the leftover's despawn rides the same disconnect the sweep would raise"
    );
    assert!(
        matches!(
            rx.try_recv(),
            Ok(ServerEvent::ClientTimeout { connection_id: 5 })
        ),
        "and the timeout event follows it, as in the sweep"
    );
    assert!(rx.try_recv().is_err(), "exactly the pair, not a storm");
}

#[tokio::test]
async fn a_fresh_connect_from_a_believed_dead_address_reaches_the_handshake() {
    let f = fixture().await;
    let addr_a: SocketAddr = "127.0.0.1:30471".parse().unwrap();
    let mut counter = 1_u32;

    // The first, honest handshake: Connect → Challenge → Confirm → admit.
    f.handle(addr_a, &connect_bytes(&mut counter)).await;
    let nonce = {
        let pending = f.pending_challenges.read();
        let challenge = pending.get(&addr_a).expect("the connect was challenged");
        challenge.nonce
    };
    f.handle(addr_a, &confirm_bytes(nonce, &mut counter)).await;
    assert!(
        f.connections.read().contains_key(&1),
        "the honest handshake admitted a connection"
    );
    assert_eq!(
        *f.by_addr.read().get(&addr_a).unwrap(),
        1,
        "the address claimed"
    );

    // Phase one reports itself: exactly one ClientConnected, the game
    // layer spawning quite an ordinary first join. Clearing it here makes
    // the drain below read only what the №749 replacement produced.
    // The first guard is scoped: a held lock must not ride the awaits
    // between the two drains below. PacketReceived/PacketSent are
    // diagnostic observability events (BUG #945) and may interleave.
    {
        let mut events = f.event_rx.lock().expect("the event lock is sane");
        let mut saw_connected = false;
        while let Ok(ev) = events.try_recv() {
            match ev {
                ServerEvent::ClientConnected {
                    connection_id: 1, ..
                } => {
                    assert!(!saw_connected, "duplicate ClientConnected");
                    saw_connected = true;
                }
                ServerEvent::PacketReceived { .. } | ServerEvent::PacketSent { .. } => {}
                other => {
                    panic!("unexpected game event during honest first handshake: {other:?}")
                }
            }
        }
        assert!(saw_connected, "the first admit reported the connect");
    }

    // №749: a FRESH Connect from the same address — the port was re-used
    // and the old session is a zombie — takes the challenge flow instead
    // of being swallowed into the dead session.
    f.handle(addr_a, &connect_bytes(&mut counter)).await;
    assert!(
        f.pending_challenges.read().contains_key(&addr_a),
        "a fresh Connect from a known address must be challenged again"
    );

    // The fresh listener answers; the zombie retires with real events
    // (despawn rides the timeout), the newcomer's spawn rides Connected.
    let new_nonce = {
        let pending = f.pending_challenges.read();
        pending
            .get(&addr_a)
            .expect("the re-connect was challenged")
            .nonce
    };
    assert_ne!(
        new_nonce, nonce,
        "the address's latest claim owns the nonce"
    );
    f.handle(addr_a, &confirm_bytes(new_nonce, &mut counter))
        .await;

    let conns = f.connections.read();
    assert!(
        !conns.contains_key(&1),
        "the replaced session was evicted, not left behind"
    );
    assert!(
        conns.contains_key(&2),
        "the replaced address runs the fresh session"
    );
    drop(conns);
    assert_eq!(*f.by_addr.read().get(&addr_a).unwrap(), 2);
    assert!(
        !f.client_layers.read().contains_key(&1),
        "the zombie's layer rows went with its session"
    );
    assert!(
        !f.pending_challenges.read().contains_key(&addr_a),
        "the consumed confirm leaves the table empty"
    );
    // Re-lock for the final №749 drain: the first guard was scoped above,
    // so none of its lifetime rides the awaits between the two drains.
    let mut events = f.event_rx.lock().expect("the event lock is sane");
    let mut saw_timeout = false;
    let mut saw_disconnected = false;
    let mut saw_connected = false;
    while let Ok(event) = events.try_recv() {
        match event {
            ServerEvent::ClientTimeout { connection_id: 1 } => saw_timeout = true,
            // The claim path now raises the same disconnect/timeout pair
            // the sweep does; the game layer despawns on both.
            ServerEvent::ClientDisconnected {
                connection_id: 1,
                reason: DisconnectReason::Timeout,
            } => saw_disconnected = true,
            ServerEvent::ClientConnected {
                connection_id: 2, ..
            } => saw_connected = true,
            ServerEvent::PacketReceived { .. } | ServerEvent::PacketSent { .. } => {}
            other => panic!("unexpected event on the re-handshake: {other:?}"),
        }
    }
    assert!(saw_timeout, "the game layer learned the zombie is gone");
    assert!(saw_disconnected, "the zombie's disconnect was reported too");
    assert!(saw_connected, "the game layer learned the newcomer arrived");
    assert_eq!(
        f.session_rejects.total(),
        0,
        "an honest re-handshake must not surface as session rejects"
    );
    assert_eq!(
        f.dropped.load(Ordering::Relaxed),
        0,
        "every history-critical event fit the queue"
    );
}

/// Bug №993: a retried Connect from the already-admitted client (same
/// client nonce) is not a new handshake. It must answer with the existing
/// Accept and the world behind it, and leave the live session alone,
/// instead of minting a second challenge whose Confirm would evict it.
#[tokio::test]
async fn a_connect_retry_from_the_admitted_client_keeps_the_session_and_resends_the_world() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30473".parse().unwrap();
    let mut counter = 1_u32;
    *f.world.write() = Some(rfs_core::world::MapDescription {
        name: "retry-map".into(),
        bounds_min: rfs_core::math::Vec3f::ZERO,
        bounds_max: rfs_core::math::Vec3f::new(1.0, 1.0, 1.0),
        obstacles: Vec::new(),
    });
    *f.weather.write() = Some(rfs_core::weather::WeatherState::from_seed(0x5745_5448));

    // Keep the exact bytes: the retry must carry the SAME client nonce.
    let connect = connect_bytes(&mut counter);
    f.handle(addr, &connect).await;
    let nonce = f
        .pending_challenges
        .read()
        .get(&addr)
        .expect("the Connect was challenged")
        .nonce;
    f.handle(addr, &confirm_bytes(nonce, &mut counter)).await;
    assert!(
        f.connections.read().contains_key(&1),
        "the honest handshake admitted a connection"
    );

    // Drop the first handshake's telemetry. Only the retry's sends count.
    {
        let mut events = f.event_rx.lock().expect("the event lock is sane");
        while events.try_recv().is_ok() {}
    }

    // The client missed the Accept and retries the same Connect.
    f.handle(addr, &connect).await;

    assert!(
        !f.pending_challenges.read().contains_key(&addr),
        "an admitted retry must not start a second challenge"
    );
    assert_eq!(
        *f.by_addr.read().get(&addr).unwrap(),
        1,
        "the address still claims the live session"
    );
    assert!(
        f.connections.read().contains_key(&1),
        "the live session was not replaced"
    );

    let mut accept_resends = 0;
    let mut weather_resends = 0;
    let mut events = f.event_rx.lock().expect("the event lock is sane");
    while let Ok(event) = events.try_recv() {
        if let ServerEvent::PacketSent { packet_type, .. } = event {
            match packet_type {
                PacketType::ConnectAccept => accept_resends += 1,
                PacketType::Weather => weather_resends += 1,
                _ => {}
            }
        }
    }
    assert!(
        accept_resends >= 1,
        "the retry was answered with a fresh ConnectAccept"
    );
    assert!(
        weather_resends >= 1,
        "the retry repaired the world the client missed with the Accept"
    );
}

/// Bug №902: the server repeats an unanswered Challenge on its own
/// clock. The resend keeps the nonce (a Confirm in flight stays valid)
/// and refreshes only the send stamp, so the cadence stays bounded and
/// an expired entry is left to the TTL sweep.
#[tokio::test]
async fn an_unanswered_challenge_is_repeated_only_after_the_resend_interval() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30474".parse().unwrap();
    let mut counter = 1_u32;
    f.handle(addr, &connect_bytes(&mut counter)).await;
    let nonce = f
        .pending_challenges
        .read()
        .get(&addr)
        .expect("the Connect was challenged")
        .nonce;

    // A challenge that just went out is not repeated.
    NetServer::resend_pending_challenges(&f.socket, &f.pending_challenges, &f.bandwidth, &f.auth)
        .await;
    let fresh_stamp = f.pending_challenges.read().get(&addr).unwrap().last_sent;

    // An aged one is, with the same nonce.
    {
        let mut pending = f.pending_challenges.write();
        let challenge = pending.get_mut(&addr).unwrap();
        challenge.last_sent = Instant::now() - CHALLENGE_RESEND_INTERVAL - Duration::from_millis(1);
    }
    NetServer::resend_pending_challenges(&f.socket, &f.pending_challenges, &f.bandwidth, &f.auth)
        .await;
    {
        let pending = f.pending_challenges.read();
        let challenge = pending.get(&addr).unwrap();
        assert_eq!(
            challenge.nonce, nonce,
            "a resend repeats the same challenge, not a new one"
        );
        assert!(
            challenge.last_sent > fresh_stamp,
            "the resend refreshed its send stamp"
        );
    }

    // An expired entry is the TTL sweep's business: no resend, no stamp.
    let expired_stamp = {
        let mut pending = f.pending_challenges.write();
        let challenge = pending.get_mut(&addr).unwrap();
        challenge.since = Instant::now() - CHALLENGE_TTL - Duration::from_secs(1);
        challenge.last_sent = Instant::now() - CHALLENGE_RESEND_INTERVAL - Duration::from_secs(1);
        challenge.last_sent
    };
    NetServer::resend_pending_challenges(&f.socket, &f.pending_challenges, &f.bandwidth, &f.auth)
        .await;
    assert_eq!(
        f.pending_challenges.read().get(&addr).unwrap().last_sent,
        expired_stamp,
        "an expired challenge is swept, never resent"
    );
}

/// A Ping is answered without opening a session: it is a reachability
/// question from the browser, not a client. Lives here because the Fixture
/// (a real UDP socket plus the packet entry point) is defined here.
#[tokio::test]
async fn a_ping_is_answered_without_creating_a_connection() {
    let f = fixture().await;
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = client.local_addr().unwrap();
    let nonce = 0x5151_5151_5151_5151u64;
    let header = PacketHeader::new(PacketType::ServerPing, ChannelType::Unreliable, 1, 0, 0, 0);
    let bytes = serialize_packet(&PingPacket { nonce }, header).expect("ping serializes");

    f.handle(addr, &bytes).await;

    assert!(
        f.connections.read().is_empty(),
        "a ping is not a client and must open no session"
    );
    let mut buffer = [0u8; 1500];
    let (len, from) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        client.recv_from(&mut buffer),
    )
    .await
    .expect("a pong arrives")
    .expect("the client socket reads");
    assert_eq!(from, f.socket.local_addr().unwrap());
    let (_, payload) =
        crate::auth::unseal(None, crate::auth::Direction::ServerToClient, &buffer[..len])
            .expect("the unsigned pong opens");
    let (header, payload) = deserialize_packet(&payload).expect("the pong header parses");
    assert_eq!(
        PacketType::from_u8(header.packet_type),
        Some(PacketType::ServerPong)
    );
    let pong = <PongPacket as rfs_core::packet::Serializable>::deserialize(payload)
        .expect("the pong parses");
    assert_eq!(pong.nonce, nonce, "the answer echoes the question");
}
