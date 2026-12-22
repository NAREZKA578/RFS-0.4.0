use super::*;

#[test]
fn challenge_and_first_admission_share_one_sequence_namespace() {
    let auth = WireAuth::new();
    let addr: SocketAddr = "127.0.0.1:4242".parse().unwrap();
    let challenge = next_out_seq(&auth, addr);
    let accept = next_out_seq(&auth, addr);
    assert_eq!((challenge, accept), (1, 2));

    let mut client_window = crate::auth::ReplayWindow::default();
    assert!(client_window.accept(challenge));
    assert!(
        client_window.accept(accept),
        "the first ConnectAccept follows the Challenge; it must not look like a replay"
    );
    assert!(
        !client_window.accept(accept),
        "a repeated Accept still refuses"
    );
}

#[test]
fn outbound_sequence_table_is_pruned_once_it_grows_past_the_cap() {
    let auth = WireAuth::new();
    let stale: SocketAddr = "127.0.0.1:4300".parse().unwrap();
    auth.out_seq.lock().insert(
        stale,
        (Instant::now() - PEER_TABLE_TTL - Duration::from_secs(1), 7),
    );
    for i in 0..=CONNECT_TABLE_CAP {
        let addr: SocketAddr = format!("127.0.0.1:{}", 4400 + i).parse().unwrap();
        next_out_seq(&auth, addr);
    }
    assert!(
        !auth.out_seq.lock().contains_key(&stale),
        "an idle outbound counter is bounded by the same TTL as peer_replay"
    );
}

#[test]
fn outbound_sequence_table_stays_capped_under_unique_sources() {
    // Bug №874: `WireAuth::out_seq` grew for every source address. The
    // shared bounded-table sweep evicts the oldest entry before inserting,
    // so a spray of unique addresses cannot grow it without limit.
    let auth = WireAuth::new();
    for i in 0..(CONNECT_TABLE_CAP + 16) {
        let addr: SocketAddr = format!("127.0.0.1:{}", 4600 + i).parse().unwrap();
        next_out_seq(&auth, addr);
        assert!(
            auth.out_seq.lock().len() <= CONNECT_TABLE_CAP,
            "the outbound sequence table grew past its cap"
        );
    }
}

/// Bug №1057: the derived connection keys are an address-keyed table like
/// `out_seq`; it must be TTL-swept and hard-capped, not grow per handshake.
/// The two bounds are proved apart: TTL first with the table far below the
/// cap, then the LRU cap with only live entries.
#[test]
fn peer_key_table_is_pruned_and_capped_like_the_sequence_table() {
    let auth = WireAuth::new();
    auth.set_token(Some("peer-key-sweep".to_owned()));
    let root = [9u8; 32];
    let handshake_key = |direction| {
        Arc::new(crate::auth::WireKey::derived(crate::auth::handshake_key(
            &root, direction,
        )))
    };
    let session_key = |direction| {
        Arc::new(crate::auth::WireKey::derived(crate::auth::session_key(
            &root, direction, 1,
        )))
    };
    let stale: SocketAddr = "127.0.0.1:4700".parse().unwrap();
    auth.peer_keys.lock().insert(
        stale,
        (
            Instant::now() - PEER_TABLE_TTL - Duration::from_secs(1),
            PeerKeys {
                client_nonce: 1,
                handshake_inbound: handshake_key(crate::auth::Direction::ClientToServer),
                handshake_outbound: handshake_key(crate::auth::Direction::ServerToClient),
                inbound: session_key(crate::auth::Direction::ClientToServer),
                outbound: session_key(crate::auth::Direction::ServerToClient),
            },
        ),
    );
    // Force the sweep clock to the interval boundary: the TTL pass runs
    // with a two-entry table, so this cannot pass by LRU-cap eviction.
    *auth.peer_keys_swept.lock() = Instant::now() - TABLE_SWEEP_INTERVAL - Duration::from_secs(1);
    let fresh: SocketAddr = "127.0.0.1:4701".parse().unwrap();
    auth.install_peer(fresh, 2, &root, 2);
    assert!(
        !auth.peer_keys.lock().contains_key(&stale),
        "an idle connection key is bounded by the same TTL as out_seq"
    );
    assert!(auth.peer_keys.lock().contains_key(&fresh));

    // Cap half: every entry is live, so only LRU eviction can bound it.
    for i in 0..=CONNECT_TABLE_CAP {
        let addr: SocketAddr = format!("127.0.0.1:{}", 4800 + i).parse().unwrap();
        auth.install_peer(addr, i as u128, &root, i as u128);
    }
    assert!(
        auth.peer_keys.lock().len() <= CONNECT_TABLE_CAP,
        "the connection key table grew past its cap"
    );
}

/// Bug №1057: lag-driven resync is one request per span, not one per
/// publish round.
#[test]
fn lag_resync_is_spaced_by_its_span() {
    let span = LAYER_RESYNC_TICKS[0];
    assert!(
        !layer_lag_resync_due(0, span * 2 - 1, u64::MAX),
        "below the lag threshold nothing fires"
    );
    assert!(
        !layer_lag_resync_due(0, span * 2, span - 1),
        "the cooldown holds a second request back"
    );
    assert!(layer_lag_resync_due(0, span * 2, span));
}

#[test]
fn server_only_packet_types_are_refused_at_the_session_gate() {
    let addr: SocketAddr = "127.0.0.1:4301".parse().unwrap();
    let conn = Connection::new(1, addr, ConnectionConfig::default());
    assert_ne!(conn.session(), crate::connection::SESSION_UNSET);

    for kind in [
        PacketType::ConnectAccept,
        PacketType::ConnectChallenge,
        PacketType::ConnectReject,
        PacketType::EventAck,
        PacketType::CommandAck,
        PacketType::InputAck,
        PacketType::MapDescription,
        PacketType::Weather,
        PacketType::State,
        PacketType::StateDelta,
        PacketType::StateFull,
        PacketType::Event,
        PacketType::Rpc,
        PacketType::RpcResponse,
    ] {
        assert!(
            !NetServer::session_gate(&conn, kind as u8, &[]),
            "{kind:?} is a server-only type and must never pass a client gate"
        );
    }
    assert!(!NetServer::session_gate(&conn, 0xff, &[]));

    // Stage I: a Fragment is a real client type, but only when it declares
    // a client-authored origin. The assembled message is gated again.
    fn carrier(origin: PacketType) -> Vec<u8> {
        let mut payload = vec![origin as u8];
        payload.extend_from_slice(&1u16.to_le_bytes()); // total_chunks
        payload.extend_from_slice(&0u16.to_le_bytes()); // index
        payload.extend_from_slice(&4u32.to_le_bytes()); // total_len
        payload.extend_from_slice(&1u32.to_le_bytes()); // msg_id
        payload.extend_from_slice(&[1, 2, 3, 4]);
        payload
    }
    assert!(
        NetServer::session_gate(
            &conn,
            PacketType::Fragment as u8,
            &carrier(PacketType::Input)
        ),
        "a Fragment with a client origin must pass the carrier gate"
    );
    assert!(
        !NetServer::session_gate(&conn, PacketType::Fragment as u8, &[]),
        "a headerless Fragment cannot prove its origin"
    );
    assert!(
        !NetServer::session_gate(
            &conn,
            PacketType::Fragment as u8,
            &carrier(PacketType::State)
        ),
        "a server-only payload must not ride inside a client Fragment"
    );
}

fn input_bytes(session: u128, tick: u32) -> Vec<u8> {
    rfs_core::packet::encode(&InputPacket {
        tick,
        delta_time: FIXED_DT,
        move_forward: 0.0,
        move_right: 0.0,
        move_up: 0.0,
        yaw: 0.0,
        pitch: 0.0,
        roll: 0.0,
        actions: InputActions::NONE,
        station_interaction: None,
        session,
    })
    .unwrap()
}

#[test]
fn a_poisoned_input_tick_is_refused_at_the_session_gate() {
    let addr: SocketAddr = "127.0.0.1:4302".parse().unwrap();
    let conn = Connection::new(1, addr, ConnectionConfig::default());
    let session = conn.session();
    let kind = PacketType::Input as u8;

    assert!(NetServer::session_gate_with_tick(
        &conn,
        kind,
        &input_bytes(session, 40),
        Some(41)
    ));
    assert_eq!(
        NetServer::session_gate_verdict(&conn, kind, &input_bytes(session, u32::MAX), Some(41))
            .unwrap_err(),
        SessionGateRejection::PoisonTick { claimed: u32::MAX },
        "u32::MAX would pin the connection's watermark forever"
    );
    assert_eq!(
        NetServer::session_gate_verdict(&conn, kind, &input_bytes(session, 100), Some(41))
            .unwrap_err(),
        SessionGateRejection::FutureTick {
            claimed: 100,
            server: 41
        },
        "a tick beyond the clock must be named as such, not as a session mismatch"
    );
    assert_eq!(
        NetServer::session_gate_verdict(
            &conn,
            kind,
            &input_bytes(session.wrapping_add(1), 40),
            Some(41)
        )
        .unwrap_err(),
        SessionGateRejection::SessionMismatch,
        "a wrong echo is a different cause with a different fix"
    );
}

#[test]
fn the_session_reject_counters_keep_the_causes_apart() {
    let counters = SessionRejectCounters::default();
    for reason in [
        SessionGateRejection::SessionMismatch,
        SessionGateRejection::FutureTick {
            claimed: 10,
            server: 5,
        },
        SessionGateRejection::FutureTick {
            claimed: 11,
            server: 5,
        },
        SessionGateRejection::PoisonTick { claimed: u32::MAX },
        SessionGateRejection::Malformed,
        SessionGateRejection::NotClientPacket,
    ] {
        counters.record(reason);
    }

    assert_eq!(counters.total(), 6);
    assert_eq!(
        counters.snapshot(),
        [1, 2, 1, 1, 1],
        "order is SESSION_REJECT_LABELS: mismatch, future, poison, malformed, other"
    );
    for (label, count) in SESSION_REJECT_LABELS.iter().zip(counters.snapshot()) {
        assert!(!label.is_empty());
        assert!(count > 0, "{label} was never counted");
    }
}

#[test]
fn a_far_future_layer_report_is_refused_at_the_session_gate() {
    let addr: SocketAddr = "127.0.0.1:4303".parse().unwrap();
    let conn = Connection::new(1, addr, ConnectionConfig::default());
    let session = conn.session();
    let kind = PacketType::LayerSync as u8;
    let encode_report = |applied: [u32; 4]| {
        rfs_core::packet::encode(&LayerSyncPacket { applied, session }).unwrap()
    };

    assert!(NetServer::session_gate_with_tick(
        &conn,
        kind,
        &encode_report([40, 41, 39, 0]),
        Some(41)
    ));
    assert!(!NetServer::session_gate_with_tick(
        &conn,
        kind,
        &encode_report([40, u32::MAX, 39, 0]),
        Some(41)
    ));
    assert!(!NetServer::session_gate_with_tick(
        &conn,
        kind,
        &encode_report([40, 41, 39, 9_000]),
        Some(41)
    ));
}

#[test]
fn the_replay_table_is_swept_without_a_replay_checked_datagram() {
    let windows: Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let stale: SocketAddr = "127.0.0.1:4400".parse().unwrap();
    windows.lock().insert(
        stale,
        (
            Instant::now() - PEER_TABLE_TTL - Duration::from_secs(1),
            PeerReplay::default(),
        ),
    );
    for i in 0..=CONNECT_TABLE_CAP {
        let addr: SocketAddr = format!("127.0.0.1:{}", 4500 + i).parse().unwrap();
        windows
            .lock()
            .insert(addr, (Instant::now(), PeerReplay::default()));
    }

    let mut swept = Instant::now();
    sweep_peer_replay(&windows, &mut swept);
    assert!(
        !windows.lock().contains_key(&stale),
        "a sweep must not depend on the current packet being replay-checked"
    );
}
