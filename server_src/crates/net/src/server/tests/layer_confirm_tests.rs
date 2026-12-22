//! Bug №30 (B): the applied-report path — session gate, merge semantics,
//! install from the pending ring, the self-shield rule and ring hygiene.

use super::*;

fn conn() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

fn report(applied: [u32; 4], session: u128) -> Vec<u8> {
    rfs_core::packet::encode(&LayerSyncPacket { applied, session }).unwrap()
}

fn ring(entry_ticks: &[u64]) -> VecDeque<LayerBase> {
    entry_ticks
        .iter()
        .map(|&t| LayerBase {
            entities: Vec::new(),
            projectiles: Vec::new(),
            base_tick: t,
            ..LayerBase::default()
        })
        .collect()
}

fn pending_map() -> Arc<Mutex<HashMap<u32, ClientLayerTrack>>> {
    Arc::new(Mutex::new(HashMap::new()))
}

fn layers_map() -> Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>> {
    Arc::new(RwLock::new(HashMap::new()))
}

#[test]
fn a_report_gates_on_the_session_echo() {
    let conn = conn();
    let session = conn.session();
    assert!(session != 0, "test prep: the fixture has a session");
    // Bug №30 (B): the report becomes the server's confirmed diff base,
    // so it gates exactly like Input — session echo or nothing.
    let typed = PacketType::LayerSync as u8;
    let good = report([5, 5, 5, 5], session);
    assert!(
        NetServer::session_gate(&conn, typed, &good),
        "a live session echo passes the gate"
    );
    let forged = report([5, 5, 5, 5], session.wrapping_add(1));
    assert!(
        !NetServer::session_gate(&conn, typed, &forged),
        "a wrong session echo must not reach the install"
    );
    assert!(
        !NetServer::session_gate(&conn, typed, &[0xff, 0xff, 0xff]),
        "an unroutable payload is not an identity either"
    );
}

#[test]
fn a_valid_report_merges_max_per_layer() {
    let conn = conn();
    let pending = pending_map();
    let layers = layers_map();
    let session = conn.session();
    assert!(apply_layer_sync_report(
        &conn,
        &pending,
        &layers,
        1,
        &report([7, 3, 0, 0], session)
    ));
    assert_eq!(conn.reported_applied(0), 7);
    assert_eq!(conn.reported_applied(1), 3);
    // A duplicate or a reordered stale report is ignored, never rewound.
    assert!(apply_layer_sync_report(
        &conn,
        &pending,
        &layers,
        1,
        &report([2, 0, 9, 0], session)
    ));
    assert_eq!(conn.reported_applied(0), 7, "merge is max");
    assert_eq!(conn.reported_applied(1), 3, "merge is max");
    assert_eq!(conn.reported_applied(2), 9);
}

#[test]
fn a_malformed_report_merges_nothing() {
    let conn = conn();
    assert!(!apply_layer_sync_report(
        &conn,
        &pending_map(),
        &layers_map(),
        1,
        &[0xff, 0xff]
    ));
    for layer in 0..LAYER_COUNT {
        assert_eq!(conn.reported_applied(layer), 0);
    }
}

#[test]
fn an_exact_report_installs_the_confirmed_base_and_drains_the_ring() {
    let conn = conn();
    let pending = pending_map();
    pending.lock().entry(1).or_default().pending[2] = ring(&[8, 10, 12]);
    let layers = layers_map();
    let mut row: [LayerBase; LAYER_COUNT] = Default::default();
    row[2].base_tick = 6;
    layers.write().insert(1, row);

    // applied = 10: the middle entry is proof the client holds it.
    assert!(apply_layer_sync_report(
        &conn,
        &pending,
        &layers,
        1,
        &report([0, 0, 10, 0], conn.session())
    ));

    let now: [LayerBase; LAYER_COUNT] = layers.read().get(&1).cloned().unwrap();
    assert_eq!(
        now[2].base_tick, 10,
        "the entry the client applied becomes the confirmed base"
    );
    let left: Vec<u64> = pending.lock().get(&1).unwrap().pending[2]
        .iter()
        .map(|e| e.base_tick)
        .collect();
    assert_eq!(
        left,
        vec![12],
        "consumed and superseded entries are drained"
    );
}

#[test]
fn a_taken_entry_advances_the_tracks_confirmed_copy() {
    // Bug №757: the publish pass's dry-ring fallback anchors on the
    // track's confirmed copy, so the copy install shares ONE
    // `pending_confirms` window with the take. A copy left at the old
    // row hands a pass the base two sends behind the client's applied
    // clock — the "+2" stall this bug pins.
    let mut track = ClientLayerTrack::default();
    track.pending[0] = ring(&[445, 447]);

    let taken = install_confirmed_base(&mut track, 0, 447);
    let entry = taken.expect("the applied tick exactly names a ring entry");
    assert_eq!(entry.base_tick, 447);
    assert!(
        track.pending[0].is_empty(),
        "the exact match and the superseded entry are both consumed"
    );
    assert_eq!(
        track.confirmed[0].as_ref().map(|e| e.base_tick),
        Some(447),
        "the copy is advanced in the same window, not left at the old row"
    );
}

#[test]
fn a_report_without_an_exact_match_moves_nothing() {
    let conn = conn();
    let pending = pending_map();
    pending.lock().entry(1).or_default().pending[0] = ring(&[10, 12]);
    let layers = layers_map();
    let mut row: [LayerBase; LAYER_COUNT] = Default::default();
    row[0].base_tick = 4;
    layers.write().insert(1, row);

    // applied = 11: between entries — nothing installs, but the entry
    // the client has already moved past is consumed.
    assert!(apply_layer_sync_report(
        &conn,
        &pending,
        &layers,
        1,
        &report([11, 0, 0, 0], conn.session())
    ));
    let now: [LayerBase; LAYER_COUNT] = layers.read().get(&1).cloned().unwrap();
    assert_eq!(now[0].base_tick, 4, "no guess, no install");
    let left: Vec<u64> = pending.lock().get(&1).unwrap().pending[0]
        .iter()
        .map(|e| e.base_tick)
        .collect();
    assert_eq!(left, vec![12], "entries below the applied tick are drained");
}

#[test]
fn the_self_shield_arms_one_span_at_a_time() {
    // Due: a stale unconfirmed send and a cold shield.
    assert!(layer_confirm_self_resync_due(
        1,
        LAYER_CONFIRM_RESYNC_TICKS[1],
        u64::MAX
    ));
    // Cooldown hot: wait for the span.
    assert!(!layer_confirm_self_resync_due(
        1,
        LAYER_CONFIRM_RESYNC_TICKS[1],
        LAYER_CONFIRM_RESYNC_TICKS[1] - 1
    ));
    // Nothing pending: the chain is dry; the scheduled cadence owns it.
    assert!(!layer_confirm_self_resync_due(1, 0, u64::MAX));
}

#[test]
fn the_ring_caps_at_the_confirms_limit() {
    let mut track = ClientLayerTrack::default();
    let ring = &mut track.pending[3];
    let total = (MAX_PENDING_CONFIRMS * 2 + 2) as u64;
    for t in 1..=total {
        ring.push_back(LayerBase {
            entities: Vec::new(),
            projectiles: Vec::new(),
            base_tick: t,
            ..LayerBase::default()
        });
        if ring.len() > MAX_PENDING_CONFIRMS {
            ring.pop_front();
        }
    }
    let ticks: Vec<u64> = ring.iter().map(|e| e.base_tick).collect();
    let expected: Vec<u64> = ((total + 1 - MAX_PENDING_CONFIRMS as u64)..=total).collect();
    assert_eq!(ticks, expected, "the oldest give way to the newest");
}

#[test]
fn the_lag_rows_measure_only_clients_that_reported() {
    // Bug №742: two connections — №1 has reported [6,7,8,0] at tick 40
    // (its fresh state sits 34/33/32 ticks behind; the 0 is a real
    // applied-tick-0 datapoint, 40 behind), №2 silent.
    let connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>> =
        Arc::new(RwLock::new(HashMap::new()));
    let first = Arc::new(conn());
    first.report_applied([6, 7, 8, 0]);
    connections.write().insert(1, first);
    connections.write().insert(2, Arc::new(conn()));
    // A client that never reported on an empty map — the second read.
    connections.write().insert(3, Arc::new(conn()));

    let rows = applied_lag_rows(40, &connections);
    assert_eq!(rows.len(), 3, "one row per live connection");
    assert_eq!(rows[0].0, 1, "rows are ordered by client id, not map order");
    assert_eq!(rows[0].1, Some([34, 33, 32, 40]));
    assert_eq!(
        rows[1].1, None,
        "no report means no measurement, never zero lag"
    );
    assert_eq!(rows[2].0, 3);

    let empty: Arc<RwLock<HashMap<u32, Arc<Connection>>>> = Arc::new(RwLock::new(HashMap::new()));
    assert!(applied_lag_rows(40, &empty).is_empty());
}
