use super::*;

fn ip(value: &str) -> IpAddr {
    value.parse().unwrap()
}

#[test]
fn preauth_gate_stops_a_flood_from_one_ip_but_opens_a_new_window() {
    let now = Instant::now();
    let mut table: HashMap<IpAddr, (Instant, RateWindow)> = HashMap::new();
    let mut swept = now;
    let attacker = ip("10.0.0.1");
    for _ in 0..MAX_PREAUTH_PACKETS_PER_SECOND_PER_IP {
        assert!(admit_preauth(&mut table, &mut swept, attacker, now));
    }
    assert!(!admit_preauth(&mut table, &mut swept, attacker, now));
    // A different IP has its own budget: one attacker cannot spend it.
    assert!(admit_preauth(&mut table, &mut swept, ip("10.0.0.2"), now));
    let later = now + PREAUTH_WINDOW + Duration::from_millis(1);
    assert!(admit_preauth(&mut table, &mut swept, attacker, later));
}

#[test]
fn address_table_is_hard_capped_even_with_every_entry_active() {
    let now = Instant::now();
    let mut table: HashMap<SocketAddr, (Instant, u64)> = HashMap::new();
    let mut swept = now;
    for i in 0..(CONNECT_TABLE_CAP + 16) {
        let addr: SocketAddr = format!("127.0.0.1:{}", 20000 + i).parse().unwrap();
        table.insert(addr, (now, i as u64));
        sweep_address_table(&mut table, &mut swept, now);
        assert!(
            table.len() <= CONNECT_TABLE_CAP,
            "the table must never grow past its hard cap"
        );
    }
}

#[test]
fn a_global_preauth_window_stops_a_distributed_spray() {
    let mut window = RateWindow::new(Instant::now());
    for _ in 0..MAX_PREAUTH_PACKETS_PER_SECOND_GLOBAL {
        assert!(admit_global_preauth(&mut window, Instant::now()));
    }
    assert!(
        !admit_global_preauth(&mut window, Instant::now()),
        "the global HMAC budget must refuse the next datagram"
    );
}

#[test]
fn the_connect_rate_table_stays_capped_under_a_spoofed_spray() {
    // Bug №914: `entry().or_insert` grew the table for every fresh source
    // address. The sweep runs before the insert and evicts the oldest, so
    // the cap must hold even when every entry is new and live.
    let limits = Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP)));
    let swept = Mutex::new(Instant::now());
    for i in 0..(CONNECT_TABLE_CAP + 32) {
        let addr: SocketAddr = format!("127.0.0.1:{}", 21000 + i).parse().unwrap();
        assert!(
            NetServer::check_connect_rate(&limits, &swept, addr),
            "a fresh address must get its first Connect"
        );
        assert!(
            limits.lock().len() <= CONNECT_TABLE_CAP,
            "a spoofed spray grew the connect table past its cap"
        );
    }
}

#[test]
fn the_connect_table_is_swept_by_time_and_hard_capped_by_age() {
    let now = Instant::now();
    let mut limits = HashMap::new();
    let mut swept = now - TABLE_SWEEP_INTERVAL - Duration::from_secs(1);
    let stale: SocketAddr = "127.0.0.1:30700".parse().unwrap();
    limits.insert(
        stale,
        ConnectLimit {
            tokens: CONNECT_BURST,
            last: now - PEER_TABLE_TTL - Duration::from_secs(1),
        },
    );
    NetServer::sweep_connect_limits(&mut limits, &mut swept, now);
    assert!(
        !limits.contains_key(&stale),
        "a stale bucket survived a timer sweep"
    );

    let fresh: SocketAddr = "127.0.0.1:30701".parse().unwrap();
    limits.insert(
        fresh,
        ConnectLimit {
            tokens: CONNECT_BURST,
            last: now,
        },
    );
    NetServer::sweep_connect_limits(&mut limits, &mut swept, now);
    assert!(limits.contains_key(&fresh), "a live bucket was evicted");
}

#[test]
fn a_resync_request_burst_cannot_spend_unlimited_resync_work() {
    let addr: SocketAddr = "127.0.0.1:30601".parse().unwrap();
    let conn = Connection::new(1, addr, ConnectionConfig::default());
    assert!(conn.admit_resync());
    assert!(conn.admit_resync());
    assert!(
        !conn.admit_resync(),
        "a third request in the window must not set another resync flag"
    );
}

#[test]
fn repeated_connect_does_not_rebuild_the_world_every_time() {
    let addr: SocketAddr = "127.0.0.1:30602".parse().unwrap();
    let conn = Connection::new(2, addr, ConnectionConfig::default());
    let now = Instant::now();
    assert!(conn.admit_map_description(now));
    conn.note_map_description_sent();
    assert!(!conn.admit_map_description(now));
    assert!(conn.admit_map_description(
        now + crate::limits::MAP_DESCRIPTION_RESEND_COOLDOWN + Duration::from_millis(1)
    ));
}

#[test]
fn inbound_budget_is_never_infinite() {
    let cfg = ServerConfig::default();
    let cap = effective_inbound_bps(cfg.max_inbound_bps, cfg.enable_inbound_limit);
    assert!(cap.is_finite() && cap > 0.0);
    assert_eq!(effective_inbound_bps(f64::INFINITY, true), cap);
}

const TEST_KEY: &str = "stage-one-transport-gate-key";

fn test_server() -> ServerConfig {
    ServerConfig {
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        auth_token: Some(TEST_KEY.to_owned()),
        ..ServerConfig::default()
    }
}

/// A packet whose SEALED form is exactly the requested length. The receive
/// buffer is one byte past the cap, so the oversized case must be exactly
/// one byte past it: a larger datagram would be truncated by `recv_from`
/// and fail authentication for the wrong reason.
fn packet_for_sealed_len(total_len: usize) -> Vec<u8> {
    let target = total_len - crate::auth::AUTH_WIRE_LEN;
    let mut payload_len = target.saturating_sub(HEADER_SIZE);
    for _ in 0..8 {
        let packet = serialize_packet(
            &vec![0xA5u8; payload_len],
            PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 1, 0, 0, 0),
        )
        .expect("test packet serializes");
        match packet.len().cmp(&target) {
            std::cmp::Ordering::Equal => return packet,
            std::cmp::Ordering::Less => payload_len += target - packet.len(),
            std::cmp::Ordering::Greater => payload_len -= packet.len() - target,
        }
    }
    panic!("could not build a {total_len}-byte sealed test datagram");
}

fn sealed(seq: u64, packet: &[u8], corrupt_tag: bool) -> Vec<u8> {
    let mut datagram = Vec::with_capacity(crate::auth::AUTH_WIRE_LEN + packet.len());
    crate::auth::seal(
        Some(TEST_KEY.as_bytes()),
        crate::auth::Direction::ClientToServer,
        seq,
        packet,
        &mut datagram,
    );
    if corrupt_tag {
        datagram[0] ^= 0xFF;
    }
    datagram
}

fn marker(seq: u64) -> Vec<u8> {
    sealed(
        seq,
        &serialize_packet(
            &vec![7u8; 8],
            PacketHeader::new(
                PacketType::Input,
                ChannelType::Unreliable,
                seq as u32,
                0,
                0,
                0,
            ),
        )
        .expect("marker serializes"),
        false,
    )
}

async fn wait_for_bytes(server: &NetServer, minimum: u64) {
    for _ in 0..100 {
        if server.bandwidth_stats().received_bytes_total >= minimum {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "the receive loop never charged {minimum} bytes; it stopped at {}",
        server.bandwidth_stats().received_bytes_total
    );
}

/// The wire cap is enforced before authentication. A validly sealed
/// datagram one byte past the cap must never spend the authenticated byte
/// budget. A marker first proves the receive loop and the accounting are
/// live, so the assertion cannot pass because the server never ran.
#[tokio::test]
async fn an_oversized_datagram_is_refused_before_it_spends_any_byte_budget() {
    let server = NetServer::new(test_server()).await.expect("server binds");
    let addr = server.local_addr().expect("local address");
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("client binds");
    server.start();

    let first = marker(1);
    socket.send_to(&first, addr).await.expect("marker sent");
    wait_for_bytes(&server, first.len() as u64).await;
    let baseline = server.bandwidth_stats().received_bytes_total;

    let oversized = sealed(2, &packet_for_sealed_len(MAX_DATAGRAM_BYTES + 1), false);
    assert_eq!(oversized.len(), MAX_DATAGRAM_BYTES + 1);
    socket
        .send_to(&oversized, addr)
        .await
        .expect("oversized datagram sent");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        server.bandwidth_stats().received_bytes_total,
        baseline,
        "a datagram past the wire cap was charged to the byte budget"
    );

    // The server is still listening: a legal datagram after the refused
    // one must be charged, so "nothing arrived" cannot fake a pass.
    let last = marker(3);
    socket.send_to(&last, addr).await.expect("marker sent");
    wait_for_bytes(&server, baseline + last.len() as u64).await;
    server.stop();
}

/// Ordering is part of the guarantee: a forged tag is dropped at `unseal`,
/// BEFORE `admit_received`. Otherwise one unauthenticated sprayer could
/// consume the global budget and starve every real peer.
#[tokio::test]
async fn a_forged_datagram_cannot_spend_the_authenticated_byte_budget() {
    let server = NetServer::new(test_server()).await.expect("server binds");
    let addr = server.local_addr().expect("local address");
    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("client binds");
    server.start();

    let first = marker(1);
    socket.send_to(&first, addr).await.expect("marker sent");
    wait_for_bytes(&server, first.len() as u64).await;
    let baseline = server.bandwidth_stats().received_bytes_total;

    let forged = sealed(2, &packet_for_sealed_len(128), true);
    socket.send_to(&forged, addr).await.expect("forgery sent");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        server.bandwidth_stats().received_bytes_total,
        baseline,
        "an unauthenticated datagram was charged to the byte budget"
    );

    let last = marker(3);
    socket.send_to(&last, addr).await.expect("marker sent");
    wait_for_bytes(&server, baseline + last.len() as u64).await;
    server.stop();
}

/// The receive loop's ordered front door, without a socket. Each test can
/// name the gate that refused a datagram instead of guessing from a drop.
struct PipelineFixture {
    now: Instant,
    auth: Arc<WireAuth>,
    global_preauth: RateWindow,
    preauth: HashMap<IpAddr, (Instant, RateWindow)>,
    preauth_swept: Instant,
    packet_buckets: HashMap<SocketAddr, (Instant, TokenBucket)>,
    packet_bucket_swept: Instant,
    bandwidth: BandwidthTracker,
    peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
    peer_replay_swept: Instant,
    connections: Arc<RwLock<HashMap<SocketAddr, u32>>>,
    pending: Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
}

impl PipelineFixture {
    fn new() -> Self {
        let now = Instant::now();
        let auth = Arc::new(WireAuth::new());
        auth.set_token(Some(TEST_KEY.to_owned()));
        Self {
            now,
            auth,
            global_preauth: RateWindow::new(now),
            preauth: HashMap::new(),
            preauth_swept: now,
            packet_buckets: HashMap::new(),
            packet_bucket_swept: now,
            bandwidth: BandwidthTracker::with_window(Duration::from_secs(1)),
            peer_replay: Arc::new(Mutex::new(HashMap::new())),
            peer_replay_swept: now,
            connections: Arc::new(RwLock::new(HashMap::new())),
            pending: Arc::new(RwLock::new(HashMap::new())),
        }
    }

    fn admit<'a>(
        &mut self,
        datagram: &'a [u8],
        addr: SocketAddr,
        cap: f64,
    ) -> Result<ValidatedDatagram<'a>, InboundRejection> {
        validate_inbound_datagram(
            datagram,
            addr,
            self.now,
            &self.auth,
            &mut self.global_preauth,
            &mut self.preauth,
            &mut self.preauth_swept,
            &mut self.packet_buckets,
            &mut self.packet_bucket_swept,
            &self.bandwidth,
            cap,
            &self.peer_replay,
            &mut self.peer_replay_swept,
            &self.connections,
            &self.pending,
        )
    }
}

#[test]
fn the_pipeline_names_oversized_forged_and_valid_datagrams() {
    let addr: SocketAddr = "127.0.0.1:31701".parse().unwrap();
    let mut fixture = PipelineFixture::new();

    let oversized = sealed(1, &packet_for_sealed_len(MAX_DATAGRAM_BYTES + 1), false);
    assert_eq!(
        fixture.admit(&oversized, addr, f64::INFINITY).unwrap_err(),
        InboundRejection::Oversized
    );
    let forged = sealed(2, &packet_for_sealed_len(128), true);
    assert_eq!(
        fixture.admit(&forged, addr, f64::INFINITY).unwrap_err(),
        InboundRejection::Authentication
    );
    assert_eq!(
        fixture.bandwidth.stats().received_bytes_total,
        0,
        "a rejected datagram spent the authenticated byte budget"
    );

    let valid = marker(3);
    let opened = fixture
        .admit(&valid, addr, f64::INFINITY)
        .expect("a valid datagram must pass the one pipeline");
    assert_eq!(opened.seq, 3);
    assert_eq!(
        opened.packet.len(),
        valid.len() - crate::auth::AUTH_WIRE_LEN
    );
}

/// Bug №1057: the header is encrypted, so the pipeline tries the
/// handshake key named by the pending Connect first and the PSK after it.
/// A datagram sealed under a different handshake must open under neither:
/// each key carries its own MAC key, so the trial is unambiguous.
#[test]
fn the_pipeline_tries_the_pending_handshake_key_then_the_psk() {
    let addr: SocketAddr = "127.0.0.1:31706".parse().unwrap();
    let other: SocketAddr = "127.0.0.1:31707".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let nonce = 0x1057_u128;
    let challenge_nonce = 99_u128;
    let (_, server_public) = crate::auth::ephemeral_pair();
    let (client_secret, client_public) = crate::auth::ephemeral_pair();
    let root = crate::auth::shared_root(&client_secret, server_public, nonce, challenge_nonce)
        .expect("an honest exchange agrees");
    let pending = PendingChallenge {
        nonce: challenge_nonce,
        connect: ConnectPacket {
            client_id: Uuid::new_v4(),
            protocol_version: PROTOCOL_VERSION,
            player_name: "trial".into(),
            build_version: "test".into(),
            client_nonce: nonce,
            client_pubkey: client_public,
        },
        since: Instant::now(),
        last_sent: Instant::now(),
        server_pubkey: server_public,
        root,
    };
    fixture.pending.write().insert(addr, pending);
    let confirm = serialize_packet(
        &ConnectConfirmPacket {
            nonce: challenge_nonce,
        },
        PacketHeader::new(
            PacketType::ConnectConfirm,
            ChannelType::ReliableOrdered,
            1,
            0,
            0,
            0,
        ),
    )
    .expect("confirm serializes");

    let key = crate::auth::WireKey::derived(crate::auth::handshake_key(
        &root,
        crate::auth::Direction::ClientToServer,
    ));
    let mut datagram = Vec::new();
    crate::auth::seal_key(
        Some(&key),
        crate::auth::Direction::ClientToServer,
        1,
        &confirm,
        &mut datagram,
    );
    assert!(
        fixture.admit(&datagram, addr, f64::INFINITY).is_ok(),
        "the pending handshake names the key that opens the Confirm"
    );

    let (foreign_secret, _) = crate::auth::ephemeral_pair();
    let foreign_root =
        crate::auth::shared_root(&foreign_secret, server_public, nonce, challenge_nonce)
            .expect("an honest exchange agrees");
    assert_ne!(root, foreign_root);
    let foreign = crate::auth::WireKey::derived(crate::auth::handshake_key(
        &foreign_root,
        crate::auth::Direction::ClientToServer,
    ));
    let mut foreign_datagram = Vec::new();
    crate::auth::seal_key(
        Some(&foreign),
        crate::auth::Direction::ClientToServer,
        1,
        &confirm,
        &mut foreign_datagram,
    );
    assert_eq!(
        fixture
            .admit(&foreign_datagram, other, f64::INFINITY)
            .unwrap_err(),
        InboundRejection::Authentication,
        "a handshake key from another connection must not open it"
    );
}

/// Bug №1057: a Confirm at an address with a live session is not a
/// handshake exception any more. A replayed Confirm must be refused by the
/// connection's replay window instead of bypassing it.
#[test]
fn a_confirm_at_a_live_address_still_passes_the_replay_window() {
    let addr: SocketAddr = "127.0.0.1:31709".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let nonce = 0x1057_u128;
    let root = crate::auth::handshake_root(&[5u8; 32], nonce, 9);
    fixture.auth.install_peer(addr, nonce, &root, 77);
    fixture.connections.write().insert(addr, 1);
    fixture
        .peer_replay
        .lock()
        .insert(addr, (Instant::now(), PeerReplay::starting_at(50)));

    let confirm = serialize_packet(
        &ConnectConfirmPacket { nonce: 9 },
        PacketHeader::new(
            PacketType::ConnectConfirm,
            ChannelType::ReliableOrdered,
            1,
            0,
            0,
            0,
        ),
    )
    .expect("confirm serializes");
    let handshake = crate::auth::WireKey::derived(crate::auth::handshake_key(
        &root,
        crate::auth::Direction::ClientToServer,
    ));
    let mut replayed = Vec::new();
    crate::auth::seal_key(
        Some(&handshake),
        crate::auth::Direction::ClientToServer,
        50,
        &confirm,
        &mut replayed,
    );
    assert_eq!(
        fixture.admit(&replayed, addr, f64::INFINITY).unwrap_err(),
        InboundRejection::Replay,
        "a live address's Confirm must not bypass the replay window"
    );

    let mut fresh = Vec::new();
    crate::auth::seal_key(
        Some(&handshake),
        crate::auth::Direction::ClientToServer,
        51,
        &confirm,
        &mut fresh,
    );
    assert!(fixture.admit(&fresh, addr, f64::INFINITY).is_ok());
}

/// A client that died without a disconnect leaves its session (and the
/// address's replay window, at the old session's thousands) alive for the
/// timeout. The next client re-binds the same UDP port and restarts its
/// sequence at 1; its Confirm answers a freshly minted Challenge, so the
/// stale window must not refuse it before the matched path can re-base it.
/// `accept_or_resync` alone can only move forward and would lock it out
/// until the zombie expired (10 s) while the client gives up at 5 s.
#[test]
fn a_confirm_answering_a_fresh_challenge_rebases_a_zombie_window() {
    let addr: SocketAddr = "127.0.0.1:31713".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let nonce = 0x1057_u128;
    let challenge_nonce = 99_u128;
    let (_, server_public) = crate::auth::ephemeral_pair();
    let (client_secret, client_public) = crate::auth::ephemeral_pair();
    let root = crate::auth::shared_root(&client_secret, server_public, nonce, challenge_nonce)
        .expect("an honest exchange agrees");
    fixture.pending.write().insert(
        addr,
        PendingChallenge {
            nonce: challenge_nonce,
            connect: ConnectPacket {
                client_id: Uuid::new_v4(),
                protocol_version: PROTOCOL_VERSION,
                player_name: "zombie-retry".into(),
                build_version: "test".into(),
                client_nonce: nonce,
                client_pubkey: client_public,
            },
            since: Instant::now(),
            last_sent: Instant::now(),
            server_pubkey: server_public,
            root,
        },
    );
    // The previous client at this address left a live session and its
    // window far ahead: the newcomer's Confirm starts over at 1.
    fixture.connections.write().insert(addr, 1);
    fixture
        .peer_replay
        .lock()
        .insert(addr, (Instant::now(), PeerReplay::starting_at(9_000)));

    let confirm = serialize_packet(
        &ConnectConfirmPacket {
            nonce: challenge_nonce,
        },
        PacketHeader::new(
            PacketType::ConnectConfirm,
            ChannelType::ReliableOrdered,
            1,
            0,
            0,
            0,
        ),
    )
    .expect("confirm serializes");
    let key = crate::auth::WireKey::derived(crate::auth::handshake_key(
        &root,
        crate::auth::Direction::ClientToServer,
    ));
    let mut datagram = Vec::new();
    crate::auth::seal_key(
        Some(&key),
        crate::auth::Direction::ClientToServer,
        1,
        &confirm,
        &mut datagram,
    );

    assert!(
        fixture.admit(&datagram, addr, f64::INFINITY).is_ok(),
        "the fresh attempt's Confirm was refused by the zombie session's replay window"
    );
}

/// Bug №1057: a PSK-sealed datagram and a session-sealed one no longer
/// share a replay window. A PSK holder jumping the shared window forward
/// must not make the victim's honest session traffic look stale.
#[test]
fn a_psk_datagram_cannot_move_the_connection_replay_window() {
    let addr: SocketAddr = "127.0.0.1:31710".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let nonce = 0x1057_u128;
    let session = 77_u128;
    let root = crate::auth::handshake_root(&[5u8; 32], nonce, 9);
    fixture.auth.install_peer(addr, nonce, &root, session);
    fixture.connections.write().insert(addr, 1);
    fixture
        .peer_replay
        .lock()
        .insert(addr, (Instant::now(), PeerReplay::starting_at(10)));

    // Shared-secret datagram at the largest sequence its own window will
    // believe. Under one shared window this moved the victim's mark too.
    let packet = serialize_packet(
        &vec![7u8; 8],
        PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 1, 0, 0, 0),
    )
    .expect("packet serializes");
    let poison = sealed(crate::auth::MAX_REPLAY_JUMP, &packet, false);
    assert!(fixture.admit(&poison, addr, f64::INFINITY).is_ok());

    // The victim's next session datagram (seq 11) must still land.
    let session_key = crate::auth::WireKey::derived(crate::auth::session_key(
        &root,
        crate::auth::Direction::ClientToServer,
        session,
    ));
    let mut honest = Vec::new();
    crate::auth::seal_key(
        Some(&session_key),
        crate::auth::Direction::ClientToServer,
        11,
        &packet,
        &mut honest,
    );
    assert!(
        fixture.admit(&honest, addr, f64::INFINITY).is_ok(),
        "the PSK window poisoned the connection's window"
    );
}

/// Bug №880: a source that spends its 600-packet burst is refused at the
/// socket boundary, before HMAC and before the shared byte budget. A
/// different source must remain admissible.
#[test]
fn the_pipeline_bounds_a_flooding_source_before_authentication() {
    let addr: SocketAddr = "127.0.0.1:31711".parse().unwrap();
    let other: SocketAddr = "127.0.0.1:31712".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let datagram = marker(1);

    for _ in 0..crate::limits::PACKET_BURST {
        fixture
            .admit(&datagram, addr, f64::INFINITY)
            .expect("the configured burst must be spendable");
    }
    assert_eq!(
        fixture.admit(&datagram, addr, f64::INFINITY).unwrap_err(),
        InboundRejection::PacketRate
    );
    assert_eq!(
        fixture.bandwidth.stats().received_bytes_total,
        crate::limits::PACKET_BURST as u64 * datagram.len() as u64,
        "a packet-rate refusal reached the authenticated byte budget"
    );
    assert!(
        fixture.admit(&datagram, other, f64::INFINITY).is_ok(),
        "one flooding source must not starve a different source"
    );
}

#[test]
fn the_packet_bucket_table_is_bounded_and_sweeps_idle_sources() {
    let now = Instant::now();
    let mut table: HashMap<SocketAddr, (Instant, TokenBucket)> = HashMap::new();
    let mut swept = now;
    for offset in 0..(MAX_PACKET_BUCKET_ENTRIES + 10) {
        let addr: SocketAddr = format!("127.0.0.1:{}", 20000 + offset).parse().unwrap();
        assert!(admit_packet_bucket(&mut table, &mut swept, addr, now));
    }
    assert_eq!(table.len(), MAX_PACKET_BUCKET_ENTRIES);

    let mut idle_table: HashMap<SocketAddr, (Instant, TokenBucket)> = HashMap::new();
    let idle: SocketAddr = "127.0.0.1:31720".parse().unwrap();
    let fresh: SocketAddr = "127.0.0.1:31721".parse().unwrap();
    let old = now - (PACKET_BUCKET_TTL + Duration::from_secs(1));
    idle_table.insert(idle, (old, TokenBucket::full(old)));
    let later = now + TABLE_SWEEP_INTERVAL;
    assert!(admit_packet_bucket(
        &mut idle_table,
        &mut swept,
        fresh,
        later
    ));
    assert!(
        !idle_table.contains_key(&idle),
        "an idle bucket was never swept"
    );
    assert!(idle_table.contains_key(&fresh));
}

/// Ordering under pressure: with an exhausted byte budget a forged packet
/// must still be refused as unauthenticated. If the budget were checked
/// first, one sprayer could spend the shared allowance with garbage.
#[test]
fn the_pipeline_authenticates_before_it_charges_the_budget() {
    let addr: SocketAddr = "127.0.0.1:31704".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let forged = sealed(1, &packet_for_sealed_len(128), true);
    assert_eq!(
        fixture.admit(&forged, addr, 1.0).unwrap_err(),
        InboundRejection::Authentication,
        "a forged datagram was charged to the byte budget before it was opened"
    );
    assert_eq!(fixture.bandwidth.stats().received_bytes_total, 0);
}

#[test]
fn the_pipeline_refuses_a_replayed_sequence_after_the_byte_gate() {
    let addr: SocketAddr = "127.0.0.1:31702".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    // A high-water mark alone is not proof of a replay: sequence 5 may be
    // a legitimate reorder behind 10. Mark 5 as already seen, then move
    // the window forward to 10 — the state a genuine duplicate arrives in.
    let mut window = crate::auth::ReplayWindow::default();
    assert!(window.accept(5));
    assert!(window.accept(10));
    fixture.peer_replay.lock().insert(
        addr,
        (
            Instant::now(),
            PeerReplay {
                // `marker` is PSK-sealed: it advances the bootstrap window.
                psk: window,
                ..PeerReplay::default()
            },
        ),
    );

    let replayed = marker(5);
    assert_eq!(
        fixture.admit(&replayed, addr, f64::INFINITY).unwrap_err(),
        InboundRejection::Replay
    );
    assert_eq!(
        fixture.bandwidth.stats().received_bytes_total,
        replayed.len() as u64,
        "an authenticated replay was not charged to the byte budget"
    );
}

/// The shipped configuration is unsigned, and the replay window used to be
/// applied only when a MAC was present. The wire sequence exists in every
/// dialect (both send paths advance their counters regardless of the key),
/// so a known unsigned peer must be replay-checked too: a captured
/// heartbeat would otherwise keep the connection alive forever.
#[test]
fn the_pipeline_replay_checks_the_unsigned_dialect_too() {
    let addr: SocketAddr = "127.0.0.1:31705".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    // The unsigned dialect: no key, so the zero-block framing is used.
    fixture.auth.set_token(None);
    // A known peer, so the window is allocated for it (an unknown address
    // deliberately gets none before the session gate has decided).
    fixture.connections.write().insert(addr, 1);

    let packet = serialize_packet(
        &vec![7u8; 8],
        PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 1, 0, 0, 0),
    )
    .expect("marker serializes");
    let mut datagram = Vec::new();
    crate::auth::seal(
        None,
        crate::auth::Direction::ClientToServer,
        1,
        &packet,
        &mut datagram,
    );

    assert!(
        fixture.admit(&datagram, addr, f64::INFINITY).is_ok(),
        "the first datagram of a known peer must be admitted"
    );
    assert_eq!(
        fixture.admit(&datagram, addr, f64::INFINITY).unwrap_err(),
        InboundRejection::Replay,
        "an unsigned replay must be refused by the same window as a signed one"
    );
}

#[test]
fn the_pipeline_reports_a_budget_refusal_only_after_authentication() {
    let addr: SocketAddr = "127.0.0.1:31703".parse().unwrap();
    let mut fixture = PipelineFixture::new();
    let datagram = marker(1);
    assert_eq!(
        fixture.admit(&datagram, addr, 1.0).unwrap_err(),
        InboundRejection::Bandwidth
    );
    // One byte is not enough for a real datagram, but it IS enough to
    // prove the packet was opened before the budget was consulted.
    assert_eq!(
        fixture.bandwidth.stats().received_bytes_total,
        0,
        "a budget refusal was charged"
    );
}
