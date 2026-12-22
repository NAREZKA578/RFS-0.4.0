use super::*;
use rfs_core::entity::PlayerPosture;
use rfs_core::math::{Transform, Vec3f};

fn storm_ship(id: u64) -> ShipEntity {
    ShipEntity {
        entity_id: EntityId::new(id),
        ship_class_id: 0,
        transform: Transform::from_position(Vec3f::new(0.0, 0.0, 0.0)),
        position_exact: rfs_core::world_position::WorldPosition::ZERO,
        velocity: Vec3f::ZERO,
        angular_velocity: Vec3f::ZERO,
        health: 100.0,
        max_health: 100.0,
        flags: EntityFlags::empty(),
        fuel: 50.0,
        max_fuel: 50.0,
        speed: 0.0,
        max_speed: 10.0,
        heading: 0.0,
        rudder_angle: 0.0,
        throttle: 0.0,
        half_size: Vec3f::new(50.0, 30.0, 150.0),
        last_hit: None,
        compartments: Vec::new(),
        stations: Vec::new(),
        team: 0,
    }
}

fn storm_player(entity_id: u64, player_id: u32, ship_id: u64) -> PlayerEntity {
    PlayerEntity {
        entity_id: EntityId::new(entity_id),
        player_id,
        name: format!("storm-{player_id}"),
        team: 0,
        transform: Transform::from_position(Vec3f::new(0.0, 0.0, 0.0)),
        velocity: Vec3f::ZERO,
        posture: PlayerPosture::Standing,
        health: 100.0,
        max_health: 100.0,
        stamina: 100.0,
        max_stamina: 100.0,
        current_station: None,
        current_ship: Some(EntityId::new(ship_id)),
        input_sequence: 0,
        last_acknowledged_tick: 0,
    }
}

/// An empty world: nothing is in it, yet the first full still has to be
/// BUILT for the client to start receiving deltas against a real base.
fn snapshot() -> Snapshot {
    Snapshot {
        tick: Tick(1),
        time: 0.0,
        entities: Vec::new(),
        projectiles: Vec::new(),
        events: Vec::new(),
    }
}

fn connect(id: u32) -> Connection {
    let addr: SocketAddr = format!("127.0.0.1:{}", 41000 + id)
        .parse()
        .expect("test port");
    let conn = Connection::new(id, addr, ConnectionConfig::default());
    conn.set_state(ConnectionState::Connected);
    conn
}

struct StormFixture {
    connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    interest_manager: Arc<InterestManager>,
    client_layers: Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    first_full_queue: Arc<Mutex<FirstFullQueue>>,
    first_fulls_built: Arc<AtomicU64>,
}

fn storm_fixture(storm: usize) -> StormFixture {
    let interest_manager = Arc::new(InterestManager::new(InterestConfig::default()));
    let connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let client_layers: Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let first_full_queue = Arc::new(Mutex::new(FirstFullQueue::default()));
    let first_fulls_built = Arc::new(AtomicU64::new(0));

    for i in 1..=storm as u32 {
        let ship_id = 1_000u64 + i as u64;
        interest_manager.add_ship(storm_ship(ship_id));
        interest_manager.add_player(storm_player(ship_id, i, ship_id), EntityId::new(ship_id));
        connections.write().insert(i, Arc::new(connect(i)));
        // The per-client pass's discovery step, verbatim: a client
        // becomes ready when its player is registered.
        first_full_queue.lock().push(i);
    }

    StormFixture {
        connections,
        interest_manager,
        client_layers,
        first_full_queue,
        first_fulls_built,
    }
}

/// Bug №710: the admission stage under a join storm. Six clients became
/// ready in the same round; the stage admits the first
/// `FIRST_FULL_BUDGET_PER_ROUND`, the rest keep their place, and a second
/// pass drains the line — the burst is absorbed by the queue, not by the
/// publishing round.
#[test]
fn a_storm_of_joins_admits_only_the_budget_per_round() {
    const STORM: usize = 6;
    let fx = storm_fixture(STORM);
    let snapshot = snapshot();

    let first_batch = admit_first_fulls(
        &fx.connections,
        &fx.client_layers,
        &fx.interest_manager,
        &snapshot,
        &fx.first_full_queue,
        &fx.first_fulls_built,
    );
    // Budget: exactly the budget built this round, layers registered for
    // exactly those clients, the rest still queued — and the packets are
    // not empty, the first full is real content for the client to
    // receive.
    assert_eq!(fx.client_layers.read().len(), FIRST_FULL_BUDGET_PER_ROUND);
    assert_eq!(
        fx.first_fulls_built.load(Ordering::Relaxed),
        FIRST_FULL_BUDGET_PER_ROUND as u64
    );
    assert_eq!(
        fx.first_full_queue.lock().waiting_len(),
        STORM - FIRST_FULL_BUDGET_PER_ROUND
    );
    assert!(!first_batch.is_empty(), "an admitted first full is packets");

    // A later round admits the rest of the line in order.
    admit_first_fulls(
        &fx.connections,
        &fx.client_layers,
        &fx.interest_manager,
        &snapshot,
        &fx.first_full_queue,
        &fx.first_fulls_built,
    );
    assert_eq!(fx.client_layers.read().len(), STORM);
    assert_eq!(fx.first_fulls_built.load(Ordering::Relaxed), STORM as u64);
    assert_eq!(fx.first_full_queue.lock().waiting_len(), 0);
}

/// A client that lost its player between discovery and admission (quit,
/// despawn, rejoin) is dropped from the line instead of being admitted —
/// the same shape bug №164 locked out of the hot path, recreated here
/// faithfully if the ready re-check is dropped.
#[test]
fn a_client_who_lost_its_player_is_dropped_not_admitted() {
    const STORM: usize = 1;
    let fx = storm_fixture(STORM);
    let snapshot = snapshot();

    // The game layer despawns the player while their connection still
    // sits in the queue.
    fx.interest_manager.remove_player(1, EntityId::new(1_001));

    let batch = admit_first_fulls(
        &fx.connections,
        &fx.client_layers,
        &fx.interest_manager,
        &snapshot,
        &fx.first_full_queue,
        &fx.first_fulls_built,
    );
    // Nothing admitted, nothing built, no layer base behind an empty
    // replica — and the line is empty again instead of holding a ghost.
    assert!(batch.is_empty());
    assert!(fx.client_layers.read().get(&1).is_none());
    assert_eq!(fx.first_fulls_built.load(Ordering::Relaxed), 0);
    assert_eq!(fx.first_full_queue.lock().waiting_len(), 0);
}

/// The publish pass works from a client-list snapshot; a disconnect can
/// erase an id before the per-client side tables are written. The insert is
/// ordered against `remove_connection` (which takes the connection map's
/// write lock first and cleans the side tables after), so a row must never
/// be created for an id that is already gone.
#[test]
fn a_side_table_row_is_never_created_for_a_dead_client() {
    let connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let pending: Arc<Mutex<HashMap<u32, ClientLayerTrack>>> = Arc::default();
    let ran = std::cell::Cell::new(false);

    let inserted = with_live_client(&connections, 7, || {
        ran.set(true);
        pending.lock().insert(7, ClientLayerTrack::default());
    });
    assert!(inserted.is_none());
    assert!(!ran.get(), "the side-table work ran for a vanished client");
    assert!(
        !pending.lock().contains_key(&7),
        "a pending ring outlived its client"
    );

    connections.write().insert(7, Arc::new(connect(7)));
    let inserted = with_live_client(&connections, 7, || {
        pending.lock().insert(7, ClientLayerTrack::default());
    });
    assert!(inserted.is_some());
    assert!(
        pending.lock().contains_key(&7),
        "a live client still queues"
    );
}

/// Bug №970: the per-round batch is reserved to the admission budget up
/// front instead of growing from zero. An empty round still carries the
/// reservation, which is what makes this observable without a workload.
#[test]
fn the_batch_buffer_is_reserved_to_the_round_budget() {
    let fx = storm_fixture(0);
    let snapshot = snapshot();

    let batch = admit_first_fulls(
        &fx.connections,
        &fx.client_layers,
        &fx.interest_manager,
        &snapshot,
        &fx.first_full_queue,
        &fx.first_fulls_built,
    );
    assert!(batch.is_empty(), "no client was even queued");
    assert!(
        batch.capacity() >= FIRST_FULL_BUDGET_PER_ROUND,
        "the round buffer must be pre-reserved to its budget, got {}",
        batch.capacity()
    );
}
