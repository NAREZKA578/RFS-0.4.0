use super::*;
use crate::command::CommandAdmission;
use crate::fragment::make_fragments;
use rfs_core::spatial::EntityId;
use tokio::time::timeout;

struct Fixture {
    socket: Arc<UdpSocket>,
    connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    by_addr: Arc<RwLock<HashMap<SocketAddr, u32>>>,
    next_id: Arc<Mutex<u32>>,
    bandwidth: BandwidthTracker,
    connect_limits: Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
    connect_swept: Arc<Mutex<Instant>>,
    event_tx: EventSink,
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
        self.handle_seq(addr, data, 1).await;
    }

    /// As `handle`, but with the sequence the authenticated wire block
    /// would have carried. Handshake arming must use THIS number.
    async fn handle_seq(&self, addr: SocketAddr, data: &[u8], wire_seq: u64) {
        NetServer::handle_received_packet(
            &self.socket,
            &self.connections,
            &self.by_addr,
            &self.next_id,
            &ServerConfig::default(),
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
            wire_seq,
            addr,
            data,
        )
        .await
        .expect("the packet reaches the receive path");
    }

    fn commands(&self) -> Vec<ServerEvent> {
        let mut events = self.event_rx.lock().expect("the event lock is sane");
        let mut commands = Vec::new();
        while let Ok(event) = events.try_recv() {
            if matches!(event, ServerEvent::ClientCommand { .. }) {
                commands.push(event);
            }
        }
        commands
    }

    /// Complete the challenge flow and return the admitted connection.
    async fn admit(&self, addr: SocketAddr, counter: &mut u32) -> Arc<Connection> {
        self.handle(addr, &connect_bytes(counter)).await;
        let nonce = self
            .pending_challenges
            .read()
            .get(&addr)
            .expect("the Connect was challenged")
            .nonce;
        self.handle(addr, &confirm_bytes(nonce, counter)).await;
        self.connections
            .read()
            .get(&1)
            .cloned()
            .expect("the handshake admitted a connection")
    }
}

async fn fixture() -> Fixture {
    let (event_tx, event_rx) = EventSink::new(1024, 1024);
    Fixture {
        socket: Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap()),
        connections: Arc::new(RwLock::new(HashMap::new())),
        by_addr: Arc::new(RwLock::new(HashMap::new())),
        next_id: Arc::new(Mutex::new(1)),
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
        player_name: "stage-two-bot".into(),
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

fn payload(id: u64, session: u128) -> Vec<u8> {
    rfs_core::packet::encode(&CommandPacket {
        command_id: id,
        command: ServerCommand::SealBulkhead {
            bulkhead: EntityId(7),
        },
        session,
    })
    .expect("command payload serializes")
}

fn command_bytes(id: u64, session: u128, channel: ChannelType, counter: &mut u32) -> Vec<u8> {
    let header = PacketHeader::new(PacketType::Command, channel, *counter, 0, 0, 0);
    *counter += 1;
    serialize_packet(
        &CommandPacket {
            command_id: id,
            command: ServerCommand::SealBulkhead {
                bulkhead: EntityId(7),
            },
            session,
        },
        header,
    )
    .expect("command serializes")
}

fn fragment_bytes(
    id: u64,
    session: u128,
    msg_id: u32,
    channel: ChannelType,
    counter: &mut u32,
) -> Vec<Vec<u8>> {
    let pieces = make_fragments(PacketType::Command, &payload(id, session), msg_id, 64);
    assert!(
        !pieces.is_empty(),
        "the command must actually be fragmented"
    );
    pieces
        .into_iter()
        .map(|piece| {
            let mut header = PacketHeader::new(PacketType::Fragment, channel, *counter, 0, 0, 0);
            header.payload_size = piece.len() as u16;
            *counter += 1;
            let mut bytes = Vec::with_capacity(HEADER_SIZE + piece.len());
            header.encode_into(&mut bytes);
            bytes.extend_from_slice(&piece);
            bytes
        })
        .collect()
}

#[test]
fn trailing_bytes_after_a_decoded_payload_are_refused() {
    let clean = payload(11, 99);
    let mut dirty = clean.clone();
    dirty.push(0xAB);
    assert!(deserialize_limited::<CommandPacket>(&clean).is_ok());
    assert!(
        deserialize_limited::<CommandPacket>(&dirty).is_err(),
        "postcard ignores trailing bytes on its own; the strict gate must not"
    );

    let addr: SocketAddr = "127.0.0.1:4304".parse().unwrap();
    let conn = Connection::new(1, addr, ConnectionConfig::default());
    let encoded = payload(12, conn.session());
    let mut tampered = encoded.clone();
    // No fixed offset: `session` is a varint, so the encoded length moves
    // with its value. One trailing byte is the whole defect under test.
    tampered.push(0xCD);
    assert!(NetServer::session_gate_with_tick(
        &conn,
        PacketType::Command as u8,
        &encoded,
        None
    ));
    assert!(!NetServer::session_gate_with_tick(
        &conn,
        PacketType::Command as u8,
        &tampered,
        None
    ));
}

#[tokio::test]
async fn a_retransmitted_reliable_command_emits_exactly_one_event() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30510".parse().unwrap();
    let mut counter = 1;
    let conn = f.admit(addr, &mut counter).await;
    let session = conn.session();
    let bytes = command_bytes(21, session, ChannelType::ReliableOrdered, &mut counter);

    f.handle(addr, &bytes).await;
    f.handle(addr, &bytes).await;

    assert_eq!(
        f.commands().len(),
        1,
        "the reliable ledger must suppress the retransmission"
    );
}

#[tokio::test]
async fn a_second_datagram_with_the_same_command_id_is_refused_and_acked() {
    let receiver = Arc::new(UdpSocket::bind("127.0.0.1:30511").await.unwrap());
    let f = fixture().await;
    let addr = receiver.local_addr().unwrap();
    let mut counter = 1;
    let conn = f.admit(addr, &mut counter).await;
    let session = conn.session();

    // Handshake datagrams are transport acks and challenges, not command
    // acks. Drain them before the command pair so the collected set below
    // belongs to the commands alone.
    let _ = collect_command_acks(&receiver).await;

    f.handle(
        addr,
        &command_bytes(31, session, ChannelType::ReliableOrdered, &mut counter),
    )
    .await;
    f.handle(
        addr,
        &command_bytes(31, session, ChannelType::ReliableOrdered, &mut counter),
    )
    .await;

    assert_eq!(f.commands().len(), 1, "the command gate deduplicated by id");
    let acks = collect_command_acks(&receiver).await;
    assert_eq!(
        acks.len(),
        1,
        "exactly one refusal, for the rejected command"
    );
    assert_eq!(acks[0].command_id, 31);
    assert!(!acks[0].success);
    assert_eq!(acks[0].error.as_deref(), Some("duplicate command id"));
}

async fn collect_command_acks(receiver: &UdpSocket) -> Vec<CommandAckPacket> {
    let mut acks = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match timeout(Duration::from_millis(40), receiver.recv(&mut buf)).await {
            Ok(Ok(len)) if len >= crate::auth::AUTH_WIRE_LEN => {
                let body = &buf[crate::auth::AUTH_WIRE_LEN..len];
                if let Ok((header, payload)) = deserialize_packet(body) {
                    if header.packet_type == PacketType::CommandAck as u8 {
                        if let Ok(ack) = deserialize_limited::<CommandAckPacket>(payload) {
                            acks.push(ack);
                        }
                    }
                }
            }
            _ => break,
        }
    }
    acks
}

#[tokio::test]
async fn an_unreliable_fragmented_command_is_not_dispatched() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30512".parse().unwrap();
    let mut counter = 1;
    let conn = f.admit(addr, &mut counter).await;
    let session = conn.session();

    for fragment in fragment_bytes(41, session, 1, ChannelType::Unreliable, &mut counter) {
        f.handle(addr, &fragment).await;
    }
    assert!(
        f.commands().is_empty(),
        "a fragmented command on an unreliable channel has no delivery guarantee"
    );
}

#[tokio::test]
async fn two_fragmented_messages_with_one_command_id_emit_one_event() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30513".parse().unwrap();
    let mut counter = 1;
    let conn = f.admit(addr, &mut counter).await;
    let session = conn.session();

    for msg_id in 1..=2 {
        for fragment in fragment_bytes(
            42,
            session,
            msg_id,
            ChannelType::ReliableOrdered,
            &mut counter,
        ) {
            f.handle(addr, &fragment).await;
        }
    }
    assert_eq!(
        f.commands().len(),
        1,
        "the command gate sees through two different fragment message ids"
    );
}

#[test]
fn command_rejection_reasons_are_distinct() {
    assert_eq!(CommandAdmission::Accepted.rejection_reason(), None);
    assert_ne!(
        CommandAdmission::Duplicate.rejection_reason(),
        CommandAdmission::RateLimited.rejection_reason()
    );
}

fn window_accepts(
    windows: &Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
    addr: SocketAddr,
    seq: u64,
) -> bool {
    // Clone: a probe must not consume the sequence from the live window.
    let mut window = windows
        .lock()
        .get(&addr)
        .expect("the peer has a replay window")
        .1
        .connection
        .clone();
    window.accept(seq)
}

async fn fresh_challenge(f: &Fixture, addr: SocketAddr, counter: &mut u32) -> u128 {
    f.handle(addr, &connect_bytes(counter)).await;
    f.pending_challenges
        .read()
        .get(&addr)
        .expect("the Connect was challenged")
        .nonce
}

#[tokio::test]
async fn a_matched_confirm_arms_the_window_from_the_authenticated_sequence() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30521".parse().unwrap();
    let mut counter = 1;
    let seed = 9_000;
    f.peer_replay
        .lock()
        .insert(addr, (Instant::now(), PeerReplay::starting_at(seed)));

    // A bare Connect carries only a claimed source address: the stale
    // window of whoever used this UDP port before must survive it.
    let nonce = fresh_challenge(&f, addr, &mut counter).await;
    assert!(
        !window_accepts(&f.peer_replay, addr, seed),
        "the pre-existing session's sequence is still consumed"
    );
    assert!(window_accepts(&f.peer_replay, addr, seed + 1));

    // The matched Confirm proves ownership. Its AUTHENTICATED wire
    // sequence, not a value from the packet body, seeds the new window.
    let confirmed = seed + crate::limits::MAX_REPLAY_JUMP + 1;
    f.handle_seq(addr, &confirm_bytes(nonce, &mut counter), confirmed)
        .await;
    assert!(
        !window_accepts(&f.peer_replay, addr, seed + 1),
        "the old session's window must not survive a successful reconnect"
    );
    assert!(
        !window_accepts(&f.peer_replay, addr, confirmed),
        "replaying the Confirm itself must be refused"
    );
    assert!(window_accepts(&f.peer_replay, addr, confirmed + 1));
}

#[tokio::test]
async fn a_forged_connect_and_wrong_nonce_leave_the_window_alone() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30522".parse().unwrap();
    let mut counter = 1;
    let nonce = fresh_challenge(&f, addr, &mut counter).await;
    f.handle_seq(addr, &confirm_bytes(nonce, &mut counter), 40)
        .await;

    let before = f.peer_replay.lock().get(&addr).unwrap().1.clone();
    // A stranger replaying a Connect from the victim's address must not
    // hand itself a fresh window at a far-future sequence.
    f.handle_seq(addr, &connect_bytes(&mut counter), 9_000)
        .await;
    // Neither may a Confirm that did not answer our challenge.
    f.handle_seq(
        addr,
        &confirm_bytes(nonce.wrapping_add(1), &mut counter),
        9_001,
    )
    .await;

    let mut after = f.peer_replay.lock().get(&addr).unwrap().1.clone();
    let mut before = before;
    for seq in [40, 41, 9_001, 9_002] {
        assert_eq!(
            before.for_key(true).accept(seq),
            after.for_key(true).accept(seq),
            "an unproven handshake packet changed the replay window"
        );
    }
    assert!(
        !after.for_key(true).accept(9_002),
        "the window was not reset to a forgery"
    );
}

#[tokio::test]
async fn a_new_server_instance_starts_a_new_window_for_the_same_address() {
    let first = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30523".parse().unwrap();
    let mut counter = 1;
    let old_nonce = fresh_challenge(&first, addr, &mut counter).await;
    first
        .handle_seq(addr, &confirm_bytes(old_nonce, &mut counter), 800)
        .await;

    let second = fixture().await;
    assert!(
        !second.peer_replay.lock().contains_key(&addr),
        "a different server instance must not inherit a previous match's window"
    );
    let mut second_counter = 1;
    let new_nonce = fresh_challenge(&second, addr, &mut second_counter).await;
    second
        .handle_seq(addr, &confirm_bytes(new_nonce, &mut second_counter), 5)
        .await;
    assert!(!window_accepts(&second.peer_replay, addr, 5));
    assert!(window_accepts(&second.peer_replay, addr, 6));
}

#[tokio::test]
async fn a_fragment_with_a_forged_nested_session_mutates_no_connection_state() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30524".parse().unwrap();
    let mut counter = 1;
    let conn = f.admit(addr, &mut counter).await;
    let forged_session = conn.session().wrapping_add(0x1234_5678);
    let pieces = fragment_bytes(
        77,
        forged_session,
        31,
        ChannelType::ReliableOrdered,
        &mut counter,
    );
    assert!(
        !pieces.is_empty(),
        "the forged command must really be fragmented"
    );

    let before_time = *conn.last_received.lock();
    let before_ack = conn.ack_info();
    let before_budget = f.fragment_budget.used();
    tokio::time::sleep(Duration::from_millis(5)).await;

    for piece in pieces {
        f.handle(addr, &piece).await;
    }

    assert_eq!(
        *conn.last_received.lock(),
        before_time,
        "a rejected fragment kept the connection alive"
    );
    assert_eq!(
        conn.ack_info(),
        before_ack,
        "a rejected fragment moved the reliable ledger"
    );
    assert_eq!(
        f.fragment_budget.used(),
        before_budget,
        "a rejected group kept its reserved bytes"
    );
    assert!(f.commands().is_empty(), "a forged command was dispatched");
}

/// Only the FINAL fragment of a reliable message used to reach
/// `handle_packet`, so every earlier carrier left a hole in the receiver's
/// SACK state. Each carrier is a real reliable datagram and must be tracked
/// on receipt, exactly like the client does.
#[tokio::test]
async fn a_non_final_fragment_carrier_is_tracked_on_receipt() {
    let f = fixture().await;
    let addr: SocketAddr = "127.0.0.1:30513".parse().unwrap();
    let mut counter = 1;
    let conn = f.admit(addr, &mut counter).await;
    let session = conn.session();

    // A long chat command is multi-chunk on purpose: the first datagram is
    // then a non-final one.
    let data = rfs_core::packet::encode(&CommandPacket {
        command_id: 41,
        command: ServerCommand::ChatMessage {
            player: EntityId(1),
            message: "y".repeat(300),
            channel: ChatChannel::All,
        },
        session,
    })
    .expect("the command payload serializes");
    let pieces = make_fragments(PacketType::Command, &data, 1, 64);
    assert!(pieces.len() > 1, "the command must really be fragmented");

    let first_carrier_seq = counter;
    let mut header = PacketHeader::new(
        PacketType::Fragment,
        ChannelType::ReliableOrdered,
        first_carrier_seq,
        0,
        0,
        0,
    );
    header.payload_size = pieces[0].len() as u16;
    let mut bytes = Vec::new();
    header.encode_into(&mut bytes);
    bytes.extend_from_slice(&pieces[0]);

    f.handle(addr, &bytes).await;

    // The handshake datagrams are handled outside `handle_packet`, so the
    // carrier does not become the cumulative mark; it must appear in the SACK
    // bits of the reliable window instead of being unknown.
    let (_, bits) = conn.ack_info();
    assert!(
        bits & (1 << (first_carrier_seq & 31)) != 0,
        "the non-final fragment's reliable sequence was not tracked: \
         bits={bits:#x}, carrier={first_carrier_seq}"
    );
}
