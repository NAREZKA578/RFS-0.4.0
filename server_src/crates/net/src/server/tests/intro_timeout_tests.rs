use super::*;

fn conn(id: u32, addr: SocketAddr, age: Option<Duration>) -> Connection {
    let c = match age {
        Some(a) => Connection::new_backdated(id, addr, ConnectionConfig::default(), a),
        None => Connection::new(id, addr, ConnectionConfig::default()),
    };
    c.set_state(ConnectionState::Connected);
    c
}

/// Bug №219: a Connected client whose game-layer player was never
/// registered receives no state bytes at all — the snapshot gate waits
/// for `has_player` forever. The sweep must end that session after
/// `PLAYER_WAIT_TIMEOUT` and report it, while fresh connections and
/// registered ones stay untouched.
#[test]
fn a_userless_connected_client_is_reaped_after_the_wait() {
    let connections = Arc::new(RwLock::new(HashMap::new()));
    let by_addr = Arc::new(RwLock::new(HashMap::new()));
    // Bug №30 (B): the sweep reaps pending rings, not compressor state.
    let pending: Arc<Mutex<HashMap<u32, ClientLayerTrack>>> = Arc::new(Mutex::new(HashMap::new()));
    let layers = Arc::new(RwLock::new(HashMap::new()));
    let pending_challenges = Arc::new(RwLock::new(HashMap::new()));
    let (tx, mut rx) = EventSink::new(64, 64);
    let dropped = AtomicU64::new(0);
    let auth = WireAuth::new();

    let fresh_addr: SocketAddr = "127.0.0.1:40001".parse().unwrap();
    let stale_addr: SocketAddr = "127.0.0.1:40002".parse().unwrap();
    let registered_addr: SocketAddr = "127.0.0.1:40003".parse().unwrap();

    let fresh = Arc::new(conn(9, fresh_addr, None));
    let stale = Arc::new(conn(
        5,
        stale_addr,
        Some(PLAYER_WAIT_TIMEOUT + Duration::from_secs(1)),
    ));
    let registered = Arc::new(conn(
        7,
        registered_addr,
        Some(PLAYER_WAIT_TIMEOUT + Duration::from_secs(1)),
    ));
    // The registered one has its layer base initialized: even though it
    // is old, the gate opened long ago, so it is not a candidate.
    layers.write().insert(7, Default::default());

    connections.write().insert(9, fresh.clone());
    connections.write().insert(5, stale.clone());
    connections.write().insert(7, registered.clone());
    by_addr.write().insert(fresh_addr, 9);
    by_addr.write().insert(stale_addr, 5);
    by_addr.write().insert(registered_addr, 7);

    NetServer::sweep_timeouts(
        &connections,
        &by_addr,
        &pending,
        &layers,
        &tx,
        &dropped,
        &pending_challenges,
        &auth,
    );

    assert_eq!(
        dropped.load(Ordering::Relaxed),
        0,
        "queue of 64 must hold all events"
    );

    // The unregistered stale one is gone; the other two remain.
    assert!(
        !connections.read().contains_key(&5),
        "stale userless conn reaped"
    );
    assert!(
        connections.read().contains_key(&9),
        "a fresh waiting conn stays"
    );
    assert!(
        connections.read().contains_key(&7),
        "a registered conn stays"
    );

    // The report names the cause and the formal pair of lifecycle events
    // — three events for the reaped connection exactly. Stage I puts the
    // diagnostic report in its own lane, so the authoritative lifecycle
    // pair is delivered first.
    let mut kinds: Vec<String> = Vec::new();
    while let Ok(ev) = rx.try_recv() {
        match ev {
            ServerEvent::Error {
                connection_id: Some(5),
                error,
            } => {
                assert!(
                    error.contains("player never registered"),
                    "the error must name the cause, got: {error}"
                );
                kinds.push("Error".into());
            }
            ServerEvent::ClientDisconnected {
                connection_id: 5, ..
            } => {
                kinds.push("Disconnected".into());
            }
            ServerEvent::ClientTimeout { connection_id: 5 } => {
                kinds.push("Timeout".into());
            }
            _ => {} // events for 9/7 would also be a failure below
        }
    }
    assert_eq!(
        kinds,
        ["Disconnected", "Timeout", "Error"],
        "exactly the reaped session's lifecycle must be reported, got {kinds:?}"
    );
}
