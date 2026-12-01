use crate::bandwidth::{Admission, BandwidthStats, BandwidthTracker};
use crate::connection::{
    is_reliable_channel, Connection, ConnectionConfig, ConnectionState, OutgoingPacket,
    ReliableArrival,
};
use crate::fragment::{fragment_origin, is_client_fragmentable_packet_type, FragmentBudget};
use crate::interest::InterestManager;
use crate::limits::{
    applied_ticks_within_future, effective_inbound_bps, tick_within_future, RateWindow,
    TokenBucket, CONNECT_TABLE_CAP, MAX_DATAGRAM_BYTES, MAX_INPUT_FUTURE_TICKS,
    MAX_LAYER_SYNC_FUTURE_TICKS, MAX_PACKET_BUCKET_ENTRIES, MAX_PREAUTH_ENTRIES,
    MAX_PREAUTH_PACKETS_PER_SECOND_GLOBAL, MAX_PREAUTH_PACKETS_PER_SECOND_PER_IP,
    MAX_SERVER_FRAGMENT_BYTES, PACKET_BUCKET_TTL, PEER_TABLE_TTL, PREAUTH_ENTRY_TTL,
    PREAUTH_WINDOW, TABLE_SWEEP_INTERVAL,
};
use crate::snapshot::{
    entity_layer, DeltaCompressor, EntitySnapshot, LayerBase, ProjectileSnapshot, Snapshot,
    SnapshotBuffer, LAYER_COUNT, LAYER_INTERVAL_TICKS, LAYER_RESYNC_TICKS,
};
use crate::socket::bind_udp_socket;
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use rfs_core::entity::{PlayerEntity, ShipEntity};
use rfs_core::packet::*;
use rfs_core::spatial::InterestConfig;
#[cfg(test)]
use rfs_core::time::FIXED_DT;
use rfs_core::time::{Tick, TICK_DURATION, TICK_RATE};
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

/// Wire cap for a single postcard message (bug №732 rewords it; DoS: a
/// corrupted message framing could still OOM, so the cap keeps guarding the
/// length of the bytes we hand to a deserializer).
/// №239 addendum: an alias of the one statement in `connection` — the local
/// restatement is gone; making the alias unequal would be a compile-visible
/// act of renumbering, which is what the alias-for-number swap is for.
pub(crate) const WIRE_LIMIT: u64 = crate::connection::WIRE_LIMIT;

/// Bug №732: postcard has no Options dial, so the wire cap (№239 family)
/// keeps its job with a new shape — an explicit length check on the bytes we
/// are about to hand to a deserializer, then one decode.
///
/// Stage II: the old comment claimed "trailing bytes are refused by
/// postcard", which is false for `from_bytes` — it silently ignores whatever
/// follows the decoded value. That let a forged packet hide arbitrary bytes
/// behind a valid frame and still pass the session gate. `take_from_bytes`
/// hands back the unconsumed tail, and the tail must be empty.
fn deserialize_limited<T: serde::de::DeserializeOwned>(
    payload: &[u8],
) -> Result<T, bincode::Error> {
    if payload.len() as u64 > WIRE_LIMIT {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(format!(
            "payload of {} bytes exceeds the {WIRE_LIMIT}-byte parse cap",
            payload.len()
        ))));
    }
    let (value, rest) = postcard::take_from_bytes::<T>(payload).map_err(encoding_error)?;
    if !rest.is_empty() {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(format!(
            "{} trailing bytes after the decoded payload",
            rest.len()
        ))));
    }
    Ok(value)
}

pub struct NetServer {
    socket: Arc<UdpSocket>,
    config: ServerConfig,
    connections: Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    connection_by_addr: Arc<RwLock<HashMap<SocketAddr, u32>>>,
    next_connection_id: Arc<Mutex<u32>>,
    snapshot_buffer: Arc<SnapshotBuffer>,
    /// Bug №266: how many snapshot rounds the state loop has run, and how many
    /// packets those rounds put on the wire.
    ///
    /// The simulation runs at `tick_rate` and the loop costs far less than its
    /// budget, yet clients only learn about ticks at a lower rate than the
    /// server numbers them. The only place that gap can come from is this
    /// publication step, and until it was counted the server had no way to say
    /// which half of it was a missed round and which half was a layer that is
    /// simply not sent on this tick.
    snapshot_rounds: Arc<AtomicU64>,
    snapshot_packets: Arc<AtomicU64>,
    /// Bug #818: delta payload cache observability.
    delta_cache_hits: Arc<AtomicU64>,
    delta_cache_misses: Arc<AtomicU64>,
    flush_send_failures: Arc<AtomicU64>,
    /// Bug №710: first-full builds admitted out of the join queue so far. The
    /// storm-side counterpart of the client's resync counter: ~4 per round
    /// during a flood draining to ~0 is the queue working; a value stuck at
    /// zero while clients sit Connected and unregistered is the queue
    /// starving (or the discovery path broken) — either way it is loud.
    first_fulls_built: Arc<AtomicU64>,
    /// Bug №710: the join admission queue itself, so disconnects between
    /// rounds are pruned by the admission stage instead of being admitted
    /// into a dead base.
    first_full_queue: Arc<Mutex<FirstFullQueue>>,
    /// Bug №175: deltas actually sent, per layer. The send-side half of the
    /// delivery measurement — the client's `applied_delta_count_by_layer` is
    /// the receive half, and a per-layer shortfall means different things on
    /// each side.
    sent_deltas_by_layer: Arc<[AtomicU64; LAYER_COUNT]>,
    delta_compressor: Arc<DeltaCompressor>,
    client_layers: Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    /// Bug №30 (B): per-client queued sends awaiting the applied report, plus
    /// the self-shield's cooldown clock. The send pass queues here what went
    /// on the wire; the LayerSync dispatch installs from here the base the
    /// client actually holds — `client_layers` moves only on those installs.
    pending_confirms: Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
    interest_manager: Arc<InterestManager>,
    bandwidth_tracker: Arc<BandwidthTracker>,
    tick_rate: u32,
    /// The authoritative tick of the world, published by the simulation loop.
    ///
    /// Bug №268: this used to be a second, independent counter advanced by the
    /// send loop itself. Nothing tied it to the simulation, so every snapshot
    /// was stamped with a tick the world had not reached — and when the main
    /// loop overran its budget, `MissedTickBehavior::Skip` dropped simulation
    /// ticks silently while this counter kept climbing at a steady 30 Hz. The
    /// send loop now only reads it; `publish_tick` is the single writer.
    current_tick: Arc<Mutex<Tick>>,
    server_time: Arc<Mutex<f64>>,
    running: Arc<Mutex<bool>>,
    send_handle: Mutex<Option<JoinHandle<()>>>,
    recv_handle: Mutex<Option<JoinHandle<()>>>,
    /// Bug №613: both channels were `unbounded_channel`. An unbounded queue is
    /// an OOM waiting for a producer that outruns the consumer: every inbound
    /// datagram is turned into at least one event, and a client that floods can
    /// outpace the tick loop indefinitely. Both are bounded now, and the dropped
    /// counters say so out loud instead of the memory simply growing.
    event_sender: EventSink,
    event_receiver: Mutex<Option<ServerEventReceiver>>,
    match_id: Uuid,
    /// Per-address Connect token buckets (bug №27).
    connect_limits: Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
    /// Stage I: timer for the connect table's regular TTL sweep.
    connect_swept: Arc<Mutex<Instant>>,
    /// Stage I: inbound replay windows, shared with the send loop so TTL
    /// cleanup runs on a timer even while no datagrams arrive.
    peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
    /// Bug №172: single ordered outbox. Ack/event/disconnect packets used to
    /// spawn one task each, so the executor queue grew without bound and the
    /// UDP order between concurrently spawned tasks was never guaranteed.
    /// Everything now queues here and a single writer task drains it in order.
    /// Bug №901: critical control packets get a dedicated queue drained first so
    /// CommandAck/Heartbeat traffic is not delayed behind event bursts.
    outbox: mpsc::Sender<OutboxItem>,
    outbox_critical: mpsc::Sender<OutboxItem>,
    outbox_handle: Mutex<Option<JoinHandle<()>>>,
    /// Held until the server starts, then moved into the writer task.
    outbox_rx: Mutex<Option<mpsc::Receiver<OutboxItem>>>,
    /// Stage I: bounded recovery queues for packets offered while a channel
    /// is momentarily full. They are drained by the writer before new traffic.
    outbox_overflow: Arc<Mutex<VecDeque<OutboxItem>>>,
    outbox_critical_overflow: Arc<Mutex<VecDeque<OutboxItem>>>,
    /// Stage I: one fragment byte budget for every admitted peer, not one
    /// independent 8 MB allowance per connection.
    fragment_budget: Arc<FragmentBudget>,
    outbox_critical_rx: Mutex<Option<mpsc::Receiver<OutboxItem>>>,
    /// Events dropped because the consumer fell behind (Bug №613).
    dropped_events: Arc<AtomicU64>,
    /// Outbox entries dropped for the same reason (Bug №613).
    dropped_outbox: Arc<AtomicU64>,
    /// Bug №698: the world's static description, sent to every client when it
    /// connects. The layers carry ships, players, stations, compartments and
    /// projectiles — and no structure, so a client that never heard of the
    /// world could not draw it and could not explain a shell vanishing at an
    /// invisible rock.
    world_description: Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
    /// Stage III / 6.4: the match's one weather state. Like the map, it is
    /// not a replication layer: every client gets the same answer at accept,
    /// so no client can run a different storm from its peer.
    weather: Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
    /// Bug №700: the shared auth key plus the per-peer outbound sequence
    /// table, carried together so every send path needs one handle instead
    /// of two.
    wire_auth: Arc<WireAuth>,
    /// Bug №216: un-confirmed connect challenges, by (claimed) address.
    /// The gate between "this datagram says Connect" and "this address owns
    /// a connection": without it the address registration trusts the sender
    /// field of a UDP datagram, which anyone with a raw socket can write.
    pending_challenges: Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
    /// Bug №216: inbound packets of the gated types with a session echo that
    /// does not match the connection the address is bound to — the spoof
    /// signature. Dropped before any state is touched.
    session_rejects: Arc<AtomicU64>,
}

/// Bug №700: the shared key and its outbound sequence table live in ONE
/// struct, so no send path re-implements "empty means unsigned" on its own.
struct WireAuth {
    mac: Arc<RwLock<Option<Arc<crate::auth::KeyedMac>>>>,
    out_seq: Arc<Mutex<HashMap<SocketAddr, (Instant, u64)>>>,
    /// Stage I: when the outbound sequence table was last swept. A size-only
    /// sweep leaves stale addresses resident forever below the cap.
    out_seq_swept: Arc<Mutex<Instant>>,
}

impl WireAuth {
    fn new() -> Self {
        Self {
            mac: Arc::new(RwLock::new(None)),
            out_seq: Arc::new(Mutex::new(HashMap::new())),
            out_seq_swept: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// Bug №700: the secret every datagram is keyed with. `None` or a
    /// blank token means the unsigned dialect — the caller says so in the
    /// log; here only the wire is concerned.
    fn set_token(&self, token: Option<String>) {
        *self.mac.write() = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .map(|t| Arc::new(crate::auth::key_mac(t.as_bytes())));
    }

    fn mac(&self) -> Option<Arc<crate::auth::KeyedMac>> {
        self.mac.read().clone()
    }
}

/// Bug №700: the outbound sequence an unsigned peer's next datagram gets.
/// Wrap skips 0 — a zero sequence means "this server is unkeyed", and a
/// keyed server must never emit it.
///
/// Stage I: this is now the ONE server-to-client sequence namespace. The
/// handshake (Challenge/Reject) and every admitted connection's packets
/// consume the same per-address counter. Two counters used to restart at 1
/// on admit, so the Challenge and the very first ConnectAccept collided and
/// the client's replay window dropped the Accept as a duplicate. A single
/// continuous counter also keeps same-address reconnects ahead of the
/// client's window instead of behind it.
/// Stage I: one TTL sweep for every address-keyed table. It runs on a timer
/// even below the hard cap, and if the table is still at the cap after TTL
/// eviction it evicts the least-recently-seen entry rather than growing past
/// the bound. Previously each table had a size-only `retain`, which let a slow
/// distributed spray keep stale entries alive indefinitely.
fn sweep_address_table<V>(
    table: &mut HashMap<SocketAddr, (Instant, V)>,
    last_sweep: &mut Instant,
    now: Instant,
) {
    if now.saturating_duration_since(*last_sweep) >= TABLE_SWEEP_INTERVAL
        || table.len() >= CONNECT_TABLE_CAP
    {
        RateWindow::sweep(table, now, PEER_TABLE_TTL);
        *last_sweep = now;
    }
    while table.len() >= CONNECT_TABLE_CAP {
        let oldest = table
            .iter()
            .min_by_key(|(_, (last, _))| *last)
            .map(|(addr, _)| *addr);
        match oldest {
            Some(addr) => {
                table.remove(&addr);
            }
            None => break,
        }
    }
}

fn next_out_seq(auth: &WireAuth, addr: SocketAddr) -> u64 {
    let now = Instant::now();
    let mut table = auth.out_seq.lock();
    let mut swept = auth.out_seq_swept.lock();
    sweep_address_table(&mut table, &mut swept, now);
    let entry = table.entry(addr).or_insert((now, 0));
    entry.0 = now;
    entry.1 = entry.1.wrapping_add(1);
    if entry.1 == 0 {
        entry.1 = 1;
    }
    entry.1
}

/// Stage I: the replay window changes hands ONLY after
/// the address has proved it owns the challenge it answered. A bare Connect
/// carries an untrusted UDP source address; resetting here would let anyone
/// reopen a victim's window and replay its already-seen datagrams. A matched
/// ConnectConfirm is the proof, and its authenticated sequence seeds the new
/// window so a client that kept counting across reconnects stays ahead of it.
fn arm_peer_replay(
    peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
    addr: SocketAddr,
    confirmed_seq: u64,
) {
    let mut windows = peer_replay.lock();
    windows.insert(
        addr,
        (
            Instant::now(),
            crate::auth::ReplayWindow::starting_at(confirmed_seq),
        ),
    );
}

/// Stage I: bound the replay window table independently of whether the
/// current datagram needs a replay check. The receive loop calls this on
/// every inbound datagram, including the handshake packets that bypass the
/// window itself.
fn sweep_peer_replay(
    peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
    last_sweep: &mut Instant,
) {
    let mut windows = peer_replay.lock();
    sweep_address_table(&mut windows, last_sweep, Instant::now());
}

/// Stage I: the ordered verdict of the one inbound admission pipeline.
///
/// Every datagram walks these gates in this order. Keeping the order in one
/// function is the point: a forged packet must not spend the byte budget, an
/// oversized packet must not spend HMAC work, and a replayed packet must not
/// reach the session gate. The variants are observable so a test can say
/// WHICH gate refused a datagram instead of only "something was dropped".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InboundRejection {
    Oversized,
    PacketRate,
    PreAuth,
    Authentication,
    Bandwidth,
    Replay,
}

#[derive(Debug)]
struct ValidatedDatagram {
    seq: u64,
    packet: Vec<u8>,
}

/// The single front door of the receive loop. All stateful gates are passed in
/// explicitly so the whole ordered pipeline is callable from a socket-free
/// unit test.
#[allow(clippy::too_many_arguments)]
fn validate_inbound_datagram(
    datagram: &[u8],
    addr: SocketAddr,
    now: Instant,
    auth: &Arc<WireAuth>,
    global_preauth: &mut RateWindow,
    preauth: &mut HashMap<IpAddr, (Instant, RateWindow)>,
    preauth_swept: &mut Instant,
    packet_buckets: &mut HashMap<SocketAddr, (Instant, TokenBucket)>,
    packet_bucket_swept: &mut Instant,
    bandwidth: &BandwidthTracker,
    inbound_cap: f64,
    peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
    peer_replay_swept: &mut Instant,
    connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
    pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
) -> Result<ValidatedDatagram, InboundRejection> {
    // 1. Wire shape, before HMAC. The receive buffer is one byte over the cap
    // so an oversized datagram reports its real length here.
    if datagram.len() > MAX_DATAGRAM_BYTES {
        debug!("oversized datagram from {addr} refused before authentication");
        return Err(InboundRejection::Oversized);
    }

    // 2. Per-source packet bucket, before HMAC and before parse. Pre-auth
    // windows bound verifier work by IP and globally; this bounds how many
    // datagrams one UDP source can feed the pipeline at all, even when it
    // spreads them across source ports.
    if !admit_packet_bucket(packet_buckets, packet_bucket_swept, addr, now) {
        debug!("per-source packet bucket refused a datagram from {addr}");
        return Err(InboundRejection::PacketRate);
    }

    // 3. Cheap admission, still before HMAC. The global window bounds total
    // verifier work; the per-IP window stops one source from owning it all.
    // Neither spends anyone's game byte budget.
    if !admit_global_preauth(global_preauth, now) {
        debug!("global pre-auth packet budget refused a datagram from {addr}");
        return Err(InboundRejection::PreAuth);
    }
    if !admit_preauth(preauth, preauth_swept, addr.ip(), now) {
        debug!("pre-auth packet budget refused a datagram from {addr}");
        return Err(InboundRejection::PreAuth);
    }

    // 4. Authenticate and strip the block. Nothing after this point can be
    // reached by a forger, so the byte budget below is a protected resource.
    let mac = auth.mac();
    let (seq, packet) = match crate::auth::unseal_mac(
        mac.as_deref(),
        crate::auth::Direction::ClientToServer,
        datagram,
    ) {
        Some(opened) => opened,
        None => {
            debug!(
                "unauthenticated datagram ({} bytes) from {addr}",
                datagram.len()
            );
            return Err(InboundRejection::Authentication);
        }
    };

    // 5. Only an opened datagram spends the global inbound byte budget.
    if !bandwidth.admit_received(datagram.len(), inbound_cap) {
        debug!(
            "inbound bandwidth budget refused a verified {}-byte datagram from {addr}",
            datagram.len()
        );
        return Err(InboundRejection::Bandwidth);
    }

    // 6. Replay freshness. Handshake packets carry their own challenge proof
    // and deliberately bypass a window left by a previous client at this UDP
    // address. The table itself is swept on EVERY datagram, including those.
    sweep_peer_replay(peer_replay, peer_replay_swept);
    let handshake = matches!(
        packet.get(6).copied().and_then(PacketType::from_u8),
        Some(PacketType::Connect) | Some(PacketType::ConnectConfirm)
    );
    if mac.is_some() && !handshake {
        let known = connection_by_addr.read().contains_key(&addr)
            || pending_challenges.read().contains_key(&addr);
        let mut windows = peer_replay.lock();
        let admitted = if known {
            let entry = windows
                .entry(addr)
                .or_insert_with(|| (Instant::now(), crate::auth::ReplayWindow::default()));
            let ok = entry.1.accept(seq);
            entry.0 = Instant::now();
            ok
        } else if let Some(entry) = windows.get_mut(&addr) {
            let ok = entry.1.accept(seq);
            entry.0 = Instant::now();
            ok
        } else {
            // Unknown, un-challenged address: do not allocate a window before
            // the session gate has decided whether this peer exists.
            true
        };
        if !admitted {
            warn!("replayed datagram from {addr}: sequence {seq} is stale for its peer window");
            return Err(InboundRejection::Replay);
        }
    }

    Ok(ValidatedDatagram {
        seq,
        packet: packet.to_vec(),
    })
}

/// Stage I: a global ceiling on datagrams that reach HMAC. Per-IP admission
/// alone is not enough when a sprayer spreads its traffic over many sources.
fn admit_global_preauth(window: &mut RateWindow, now: Instant) -> bool {
    window.admit(MAX_PREAUTH_PACKETS_PER_SECOND_GLOBAL, PREAUTH_WINDOW, now)
}

/// Stage I: bound the amount of HMAC work one source IP can buy before the
/// datagram has been authenticated. This is NOT the game's byte budget: it is a
/// small, cheap per-IP packet gate. Authenticated bytes are charged only after
/// `unseal` succeeds, so a forger cannot starve legitimate peers by spending
/// somebody else's bandwidth allowance.
fn admit_preauth(
    table: &mut HashMap<IpAddr, (Instant, RateWindow)>,
    last_sweep: &mut Instant,
    ip: IpAddr,
    now: Instant,
) -> bool {
    if now.saturating_duration_since(*last_sweep) >= TABLE_SWEEP_INTERVAL
        || table.len() >= MAX_PREAUTH_ENTRIES
    {
        RateWindow::sweep(table, now, PREAUTH_ENTRY_TTL);
        *last_sweep = now;
    }
    while table.len() >= MAX_PREAUTH_ENTRIES {
        let oldest = table
            .iter()
            .min_by_key(|(_, (last, _))| *last)
            .map(|(addr, _)| *addr);
        match oldest {
            Some(addr) => {
                table.remove(&addr);
            }
            None => break,
        }
    }
    let entry = table.entry(ip).or_insert((now, RateWindow::new(now)));
    entry.0 = now;
    entry.1.admit(
        MAX_PREAUTH_PACKETS_PER_SECOND_PER_IP as usize,
        PREAUTH_WINDOW,
        now,
    )
}

/// Bug №880: the per-source packet bucket on the socket boundary. This is the
/// only gate that bounds datagram COUNT before parsing, independently of who
/// the sender claims to be. It is swept with the same bounded-table shape as
/// the connect/peer tables so a spray over many source ports cannot grow it
/// without limit.
fn admit_packet_bucket(
    table: &mut HashMap<SocketAddr, (Instant, TokenBucket)>,
    last_sweep: &mut Instant,
    addr: SocketAddr,
    now: Instant,
) -> bool {
    if now.saturating_duration_since(*last_sweep) >= TABLE_SWEEP_INTERVAL
        || table.len() >= MAX_PACKET_BUCKET_ENTRIES
    {
        RateWindow::sweep(table, now, PACKET_BUCKET_TTL);
        *last_sweep = now;
    }
    while table.len() >= MAX_PACKET_BUCKET_ENTRIES {
        let oldest = table
            .iter()
            .min_by_key(|(_, (last, _))| *last)
            .map(|(addr, _)| *addr);
        match oldest {
            Some(addr) => {
                table.remove(&addr);
            }
            None => break,
        }
    }
    let entry = table.entry(addr).or_insert((now, TokenBucket::full(now)));
    entry.0 = now;
    entry.1.admit(now)
}

/// Bug №700: a rejection datagram carries the same auth block as everything
/// else — a forgeable rejection would be its own attack (spoofed ServerFull
/// rate-limits nobody but lies to the victim with no receipt left behind).
async fn send_reject(
    socket: &Arc<UdpSocket>,
    addr: SocketAddr,
    packet_data: &[u8],
    auth: &Arc<WireAuth>,
    bandwidth: &BandwidthTracker,
) -> anyhow::Result<()> {
    let seq = next_out_seq(auth, addr);
    let mac = auth.mac();
    let mut wire = Vec::with_capacity(crate::auth::AUTH_WIRE_LEN + packet_data.len());
    crate::auth::seal_mac(
        mac.as_deref(),
        crate::auth::Direction::ServerToClient,
        seq,
        packet_data,
        &mut wire,
    );
    socket.send_to(&wire, addr).await?;
    bandwidth.record_sent(wire.len());
    Ok(())
}

/// Stage II: a command refused at the net layer still owes the sender an
/// answer. Without it the client's `CommandAck` waiter hangs until its own
/// timeout and the refusal is indistinguishable from a lost ack. The session
/// echo has already been checked before this is called, so the ack goes only
/// to the peer that actually owns the connection.
#[allow(clippy::too_many_arguments)]
async fn send_command_rejection(
    socket: &Arc<UdpSocket>,
    conn: &Arc<Connection>,
    bandwidth: &BandwidthTracker,
    limit_enabled: bool,
    auth: &Arc<WireAuth>,
    event_sender: &EventSink,
    dropped_events: &AtomicU64,
    command_id: u64,
    reason: &'static str,
) -> anyhow::Result<()> {
    let packets = conn.send_command_ack(command_id, false, Some(reason.to_string()));
    for packet in packets {
        NetServer::send_packet(
            socket,
            conn,
            &packet,
            bandwidth,
            limit_enabled,
            auth,
            event_sender,
            dropped_events,
        )
        .await
        .map(|_| ())?;
    }
    Ok(())
}

/// One queued datagram awaiting the writer task.
struct OutboxItem {
    conn: Arc<Connection>,
    packet: OutgoingPacket,
}

/// What happened to one packet offered to a bounded outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutboxAdmission {
    Queued,
    Deferred,
    Dropped,
    Closed,
}

/// Stage I: a full outbox no longer means "forget the packet". The item moves
/// to a bounded overflow deque that the writer drains before it waits for new
/// channel traffic. Only when the overflow is ALSO full is the packet counted
/// as dropped — the same measured bound as before, with a recovery path.
fn offer_outbox_item<T>(
    tx: &mpsc::Sender<T>,
    overflow: &Mutex<VecDeque<T>>,
    dropped: &AtomicU64,
    item: T,
) -> OutboxAdmission {
    match tx.try_send(item) {
        Ok(()) => OutboxAdmission::Queued,
        Err(mpsc::error::TrySendError::Full(item)) => {
            let mut queue = overflow.lock();
            if queue.len() >= OUTBOX_OVERFLOW_LIMIT {
                dropped.fetch_add(1, Ordering::Relaxed);
                return OutboxAdmission::Dropped;
            }
            queue.push_back(item);
            OutboxAdmission::Deferred
        }
        Err(mpsc::error::TrySendError::Closed(_)) => OutboxAdmission::Closed,
    }
}

/// Critical overflow is always drained first; normal overflow never delays an
/// ack. This is the deferred half of the writer's priority rule.
fn take_deferred_outbox_item<T>(
    critical: &Mutex<VecDeque<T>>,
    normal: &Mutex<VecDeque<T>>,
) -> Option<T> {
    critical
        .lock()
        .pop_front()
        .or_else(|| normal.lock().pop_front())
}

fn is_critical_control_packet(packet_type: u8) -> bool {
    matches!(
        PacketType::from_u8(packet_type),
        Some(PacketType::CommandAck)
            | Some(PacketType::Heartbeat)
            | Some(PacketType::HeartbeatAck)
            | Some(PacketType::ConnectAccept)
    )
}

/// Stage I: the single allowlist of packet types a client may send after
/// admission. Handshake types are consumed before the session gate, so they
/// are deliberately absent here. Everything else on the wire is server-only
/// (snapshots, acks, events, the map, challenges) and a datagram claiming one
/// of those FROM a client is refused before it can touch connection state.
fn is_client_to_server_packet(packet_type: PacketType) -> bool {
    matches!(
        packet_type,
        PacketType::Disconnect
            | PacketType::Heartbeat
            | PacketType::HeartbeatAck
            | PacketType::Input
            | PacketType::Command
            | PacketType::Fragment
            | PacketType::ResyncRequest
            | PacketType::LayerSync
    )
}

/// Bug №613: the event queue is bounded, so "the channel is full" is a real
/// outcome and not a hypothetical. Every send therefore goes through here: a
/// full queue drops the event and says so, instead of `let _ = …send()` which
/// made a dropped event look exactly like a delivered one. A closed channel is
/// not counted — nothing is waiting to read it any more, so the number would
/// only ever grow for a server that is already going down.
fn emit_event(tx: &EventSink, dropped: &AtomicU64, event: ServerEvent) {
    let lane = server_event_lane(&event);
    match tx.for_event(&event).try_send(event) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(event)) => {
            // Stage I: a critical event gets one bounded second chance before
            // it is counted as lost. Telemetry keeps the old drop-on-full
            // behaviour — it is replaceable by definition.
            if lane == EventLane::Critical {
                let mut overflow = tx.critical_overflow.lock();
                if overflow.len() < CRITICAL_EVENT_OVERFLOW_LIMIT {
                    overflow.push_back(event);
                    return;
                }
            }
            dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

/// Bug №267 (A): does this layer's pass have to be a full resync?
///
/// Two independent reasons produce one: the scheduled cadence (bug №173's
/// healing path — the client holds a base, so a full layer has to be sent
/// when the content is gone) and an explicit client request, which bypasses
/// the cadence because the client's base mismatch is a live stall.
///
/// Extracted from the snapshot pass so the decision is testable on its own:
/// the pass is one of the largest functions in the server, and a rule buried
/// in it is a rule nobody can check.
fn layer_needs_resync(
    layer: usize,
    since: u64,
    content_empty: bool,
    base_empty: bool,
    requested: bool,
) -> bool {
    if requested {
        return true;
    }
    since >= LAYER_RESYNC_TICKS[layer] && (!content_empty || !base_empty)
}

/// Bug №267 (A): apply an incoming resync request to the connection.
///
/// The layer index arrives from the wire, so it is bounds-checked here rather
/// than trusted. A malformed request must not be able to reach the layer
/// arrays.
fn apply_resync_request(conn: &Connection, payload: &[u8]) -> bool {
    match deserialize_limited::<ResyncRequestPacket>(payload) {
        Ok(request) => {
            if request.session != conn.session() {
                return false;
            }
            if (request.layer as usize) < LAYER_COUNT {
                conn.request_resync(request.layer);
                true
            } else {
                false
            }
        }
        Err(_) => false,
    }
}

/// Bug №30 (B): the queued sends awaiting the client's applied report, per
/// client. Each layer's ring holds one entry per send that went on the wire:
/// entry `i` says "if the client applies this send, it holds exactly this
/// content, and its applied clock reads `base_tick`". A LayerSync report
/// names exactly such a tick; the matching entry is then PROOF of what the
/// client holds and is installed into `client_layers` as that layer's
/// confirmed base — which displaces the old blind "advance the base on every
/// queue" bookkeeping, because a queued send is not a delivered send.
#[derive(Debug)]
struct ClientLayerTrack {
    /// Per layer, the queued-but-unconfirmed sends, oldest first.
    pending: [VecDeque<LayerBase>; LAYER_COUNT],
    /// Bug №757: the confirmed copy, advanced in the SAME `pending_confirms`
    /// lock window that consumes ring entries. The `client_layers` mirror is
    /// written a moment later under its own lock (№79 keeps the two maps in
    /// separate hands), and that inter-lock split is a window the publish
    /// pass could fall into: a report had just drained the ring, the row had
    /// not moved yet, and the pass anchored its next delta on the OLD row —
    /// a base two sends behind what the client had already applied. The
    /// dropped delta stalled its layer until the resync. With the copy here,
    /// the pass's fallback order is ring-back → this copy → the first-contact
    /// row, all decided under one lock, so a drained ring hands the pass the
    /// freshly confirmed base and the window is gone.
    confirmed: [Option<LayerBase>; LAYER_COUNT],
    /// Per layer, the tick of the last self-shield firing (its cooldown stamp).
    last_self_resync: [u64; LAYER_COUNT],
}

impl Default for ClientLayerTrack {
    /// №755: each layer's ring preallocates its cap — resident slots once.
    fn default() -> Self {
        Self {
            pending: std::array::from_fn(|_| VecDeque::with_capacity(MAX_PENDING_CONFIRMS)),
            confirmed: std::array::from_fn(|_| None),
            last_self_resync: [0; LAYER_COUNT],
        }
    }
}

/// Bug №30 (B): how many pending-confirmation entries one layer's ring keeps.
/// Reports travel every ~100 ms and layers queue at their own intervals, so a
/// healthy ring is a few entries deep; the cap exists for the worst case (a
/// client that never reports), where the ring would otherwise keep whatever
/// the pass queued for as long as the connection lived.
///
/// №755 (owner order 2026-11-06): 4 evicted under the measured 100-client
/// ramp bursts and cost confirmations/rounded resyncs; 16 keeps the proof
/// window across a full burst and costs a few KB per connection.
pub(crate) const MAX_PENDING_CONFIRMS: usize = 16;

/// Bug №30 (B): the self-shield spacing. When the oldest queued send has gone
/// this many ticks without the client confirming anything, arm a resync:
/// either the report path is dead and the client's base has drifted away from
/// what the send chain assumes, or the client stalled outright — a full layer
/// heals both. The same span is the cooldown, so an unreporting client
/// settles into one full resync per interval instead of a resync storm.
const LAYER_CONFIRM_RESYNC_TICKS: [u64; LAYER_COUNT] = [30; LAYER_COUNT];

/// Bug №30 (B): pure rule for the self-shield. `oldest_pending_age` is the
/// age of the oldest still-unconfirmed send (0 = nothing pending — never
/// due); `since_self_resync` is the ticks since the shield last fired for
/// this layer. Extracted from the snapshot pass so the cadence is testable
/// the way `layer_needs_resync` is.
fn layer_confirm_self_resync_due(
    layer: usize,
    oldest_pending_age: u64,
    since_self_resync: u64,
) -> bool {
    oldest_pending_age >= LAYER_CONFIRM_RESYNC_TICKS[layer]
        && since_self_resync >= LAYER_CONFIRM_RESYNC_TICKS[layer]
}

/// Bug №30 (B): match an applied report against a layer's pending ring.
///
/// The report names the tick the client applied. An exact match with a ring
/// entry is proof of the client's state: that entry is returned for install.
/// Entries BELOW the applied tick are consumed either way — a send that was
/// superseded (the client has applied something newer) or dropped outright
/// has left the client's state past them, and no future report can name them
/// again, because applied clocks only move forward. No exact match means no
/// install: the confirmed base never moves on a guess.
fn take_confirmed_base(pending: &mut VecDeque<LayerBase>, applied: u64) -> Option<LayerBase> {
    let confirmed = pending
        .iter()
        .position(|entry| entry.base_tick == applied)
        .and_then(|pos| pending.remove(pos));
    while pending
        .front()
        .is_some_and(|entry| entry.base_tick < applied)
    {
        pending.pop_front();
    }
    confirmed
}

/// Bug №757: one `pending_confirms` window does both halves of an applied
/// report — take the exact-matched ring entry out AND advance the per-track
/// confirmed copy. The publish pass reads the copy under the same lock, so
/// the two-map split (№79 keeps `client_layers` in a separate hand) can no
/// longer show a pass a drained ring with an unmoved confirmed view — the
/// window that anchored a pass on the old row and stamped its delta with a
/// base two sends behind the client's applied clock, the "+2" stall.
fn install_confirmed_base(
    track: &mut ClientLayerTrack,
    layer: usize,
    applied: u64,
) -> Option<LayerBase> {
    let confirmed = take_confirmed_base(&mut track.pending[layer], applied);
    if let Some(entry) = confirmed.as_ref() {
        track.confirmed[layer] = Some(entry.clone());
    }
    confirmed
}

/// Bug №742: the applied-lag rows behind the stats surface. One current-tick
/// stamp and one read lock: every row's lag is measured against the SAME
/// server tick, so the rows stay comparable to each other — per-connection
/// stamps would sample different NOWs and turn the table into noise.
#[cfg(test)]
fn applied_lag_rows(
    server_tick: u64,
    connections: &RwLock<HashMap<u32, Arc<Connection>>>,
) -> Vec<(u32, Option<[u64; LAYER_COUNT]>)> {
    let connections = connections.read();
    let mut rows: Vec<(u32, Option<[u64; LAYER_COUNT]>)> = connections
        .iter()
        .map(|(&id, conn)| (id, conn.applied_lag(server_tick)))
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    rows
}

/// Bug №30 (B): merge an incoming report into the connection and install
/// what it confirms.
///
/// The session echo is checked before dispatch (the №216 gate); what remains
/// is the merge — `max` per layer, so duplicates and reordering cannot rewind
/// a confirmed base — and the install: for every layer whose merged value
/// matches a pending ring entry, that entry becomes the layer's confirmed
/// base in `client_layers`. No row yet (a report racing the first full)
/// simply skips the install: the admit path writes the base the full state
/// carries, and the next report re-confirms it.
fn apply_layer_sync_report(
    conn: &Connection,
    pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
    client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    client_id: u32,
    payload: &[u8],
) -> bool {
    match deserialize_limited::<LayerSyncPacket>(payload) {
        Ok(report) => {
            conn.report_applied(report.applied);
            for layer in 0..LAYER_COUNT {
                // Read back the MERGED value, not the packet's field: a stale
                // report arriving out of order must not take an entry for a
                // tick the connection has already confirmed.
                let applied = conn.reported_applied(layer);
                // Bug №757: the take and the confirmed-copy install share ONE
                // `pending_confirms` window. №79 still keeps `client_layers`
                // in the other hand, so its mirror update happens after the
                // guard is dropped — a reader cannot use the pair of locks to
                // observe a drained ring with an unmoved row, because the
                // authoritative copy now lives inside the same lock the ring
                // itself is drained under.
                let confirmed = {
                    let mut confirms = pending_confirms.lock();
                    let confirmed = confirms
                        .get_mut(&client_id)
                        .and_then(|track| install_confirmed_base(track, layer, applied));
                    // Released before `client_layers` is touched — the two
                    // maps are never held in one hand (bug №79 discipline).
                    confirmed
                };
                if let Some(entry) = confirmed {
                    if let Some(row) = client_layers.write().get_mut(&client_id) {
                        row[layer] = entry;
                    }
                }
            }
            true
        }
        Err(_) => false,
    }
}

/// Token bucket for inbound Connects from one source address (bug №27).
/// Burst 4, refill 4/sec: a legitimate client (1 Connect + 250 ms retries
/// while the Accept is in flight) never notices; a sprayer is capped.
const CONNECT_BURST: f64 = 4.0;
const CONNECT_REFILL_PER_SEC: f64 = 4.0;
// Upper bound for the limiter table itself; oldest entries are evicted past
// it. The value now lives in `crate::limits` with the other network bounds.

/// Bug №171: how long a reliable packet may wait for bandwidth tokens before
/// the send path gives up and returns an error instead of silently discarding
/// a message that has no retransmit behind it. Bounded so one slow client
/// cannot stall the whole send loop.
///
/// Bug №710: how many clients get their FIRST full state built per publish
/// round. The first full is per client expensive work — `compute_interest`,
/// a filtered world pass, a full `to_state_packet` serialization and the
/// layer split — and the old hot path did all of it inside ONE tick round
/// for every join that had just become ready: a connect storm of 200 bots
/// turned a single publish round into 200 first-full builds (measured during
/// the №697 flood: sim+sync 126-144 ms with only 13-73 players registered).
///
/// A budget of 4 drains a 200-join storm in ~1.7 s at 30 rounds/s while a
/// LONE late join is admitted one round later than before — the cost of the
/// guarantee is one publish round for the single client, and the benefit is
/// that the round itself stays inside the tick budget.
const FIRST_FULL_BUDGET_PER_ROUND: usize = 4;

/// Bug №216: how many un-confirmed connect challenges may be pending at once.
/// A challenge is per (claimed) address and lives until the nonce comes back
/// or the TTL expires, so the table is the one state an address sprayer can
/// grow — it must be finite.
const PENDING_CHALLENGE_CAP: usize = 1024;

// №755: the event and outbox capacities moved to module scope so tests can
// pin them (they used to live as private numbers inside `new`) and were
// raised ×4 by the owner's 2026-11-06 buffer order. The №613 property is
// untouched — a flood is dropped, never buffered into OOM.
/// Stage I: authoritative lifecycle/command/error events get their own queue.
/// A telemetry flood (packets, inputs, bandwidth) can no longer evict a
/// disconnect or a refused command from the consumer's view.
pub(crate) const CRITICAL_EVENT_QUEUE_LIMIT: usize = 4096;
pub(crate) const EVENT_QUEUE_LIMIT: usize = 16384;
/// Stage I: replication, statistics and diagnostics no longer share one lane.
/// Each keeps the same hard bound; only the priority and the failure policy
/// differ. The critical second-chance buffer is smaller on purpose: it absorbs
/// a transient burst, not an endless flood.
pub(crate) const CRITICAL_EVENT_OVERFLOW_LIMIT: usize = 1024;
pub(crate) const OUTBOX_QUEUE_LIMIT: usize = 32768;
/// Bug №901: small dedicated queue for critical control packets (acks/heartbeats
/// /accept). Keeps them from waiting behind large event/disconnect bursts in the
/// normal outbox while preserving FIFO within each priority class.
pub(crate) const CRITICAL_OUTBOX_QUEUE_LIMIT: usize = 4096;
/// Stage I: when a bounded outbox is briefly full, a packet is moved here
/// instead of being discarded. The overflow is itself bounded, so the writer
/// can catch up without turning a slow consumer into an unbounded allocation.
pub(crate) const OUTBOX_OVERFLOW_LIMIT: usize = 2048;
/// Bug №216: how long a pending challenge is honored. An honest handshake
/// completes in three datagrams (Challenge, Confirm, Accept) — well under a
/// second on anything the game targets.
const CHALLENGE_TTL: Duration = Duration::from_secs(15);
/// Bug №216: a Connect signed with a session it does not know — the spoof
/// shape. Counted, not chatty: one line per 1024 rejections keeps the flood
/// visible without turning the log into the attack's amplifier.
const SESSION_REJECT_LOG_EVERY: u64 = 1024;

/// Bug №216: a Connect whose source address has not answered a challenge
/// yet. The recorded ConnectPacket is the one that carries the claimed
/// identity — when the nonce comes back, the admission proceeds with THESE
/// packets, not with the confirm's (a Confirm carries no identity at all).
struct PendingChallenge {
    nonce: u128,
    connect: ConnectPacket,
    since: Instant,
}

/// Bug №710: the join admission queue. Discovery ("this client is ready for
/// its first full") and admission ("build that first full now") are split:
/// the per-client pass in `send_snapshots` only DISCOVERS, and the admission
/// stage pops at most `FIRST_FULL_BUDGET_PER_ROUND` ready clients per round.
///
/// The queue is bounded twice over: by the dedupe set (a client discovered
/// in round N-1 and still not admitted is NOT re-added in round N+1, so the
/// storm cannot grow the queue with copies of itself) and by `CAP` (a queue
/// longer than this is a queue nobody can drain in any sane number of
/// rounds; exceptions are refused and re-discovered the next round).
struct FirstFullQueue {
    queue: VecDeque<u32>,
    waiting: HashSet<u32>,
}

impl Default for FirstFullQueue {
    /// №755: both members preallocate for the cap outright — resident slots
    /// once, no geometric regrowth under the storm the cap exists for.
    fn default() -> Self {
        Self {
            queue: VecDeque::with_capacity(Self::CAP),
            waiting: HashSet::with_capacity(Self::CAP),
        }
    }
}

impl FirstFullQueue {
    /// Bound on clients waiting for admission at once. 256 is far above any
    /// legitimate simultaneous join (the storm measured at 200) yet keeps the
    /// queue and its drain time finite even under a sprayer that never stops.
    const CAP: usize = 256;

    /// Discovery. Returns `false` when the client was already queued or the
    /// queue is full — both are non-events: the client either waits for a
    /// later round or is re-discovered next round.
    fn push(&mut self, id: u32) -> bool {
        if self.waiting.contains(&id) {
            return false;
        }
        if self.waiting.len() >= Self::CAP {
            return false;
        }
        self.waiting.insert(id);
        self.queue.push_back(id);
        true
    }

    /// Admission. Pops up to `budget` clients who are `ready`; clients that
    /// are not ready are dropped WITHOUT consuming budget slots — a queued
    /// client that disconnected (or whose player was despawned) while
    /// waiting must not stall the line's head, and a stale id must not be
    /// admitted at all (that would rebuild the №164 empty-base trap against
    /// a viewer that no longer exists). FIFO order is preserved.
    fn admit(&mut self, budget: usize, ready: impl Fn(u32) -> bool) -> Vec<u32> {
        let mut out = Vec::new();
        while out.len() < budget && !self.queue.is_empty() {
            let id = self.queue.pop_front().expect("queue checked non-empty");
            self.waiting.remove(&id);
            if ready(id) {
                out.push(id);
            }
        }
        out
    }

    /// How many clients are currently waiting for admission.
    /// Test-visible only: production reads the queue's drain state through
    /// the gateway counters, not by peeking at the line.
    #[cfg(test)]
    fn waiting_len(&self) -> usize {
        self.queue.len()
    }
}

/// Bug №710: the admission stage of a publish round.
///
/// Pops at most `FIRST_FULL_BUDGET_PER_ROUND` ids the queue marks ready —
/// Connected connection AND a registered player. Both conditions were
/// already enforced at discovery, but both can change between rounds, so
/// they are re-checked HERE: a client that disconnected while queued, or
/// lost its player, is dropped rather than admitted into an empty base
/// (the №164 shape, recreated through the queue if omitted).
///
/// For every admitted client the first full is built exactly as the hot
/// path used to do it in-line: refresh the interest sets, filter the world,
/// serialize the full state packet and split it into per-layer bases
/// registered in `client_layers`. Returns the packets to flush; called from
/// `send_snapshots` before the per-client pass, and directly from tests.
fn admit_first_fulls(
    connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    interest_manager: &Arc<InterestManager>,
    snapshot: &Snapshot,
    first_full: &Arc<Mutex<FirstFullQueue>>,
    first_fulls_built: &AtomicU64,
) -> Vec<(Arc<Connection>, OutgoingPacket)> {
    // The ready-check holds a short connection-map read only; the expensive
    // per-client work never runs under any lock (bug №79 lock discipline).
    let ready = |id: u32| -> bool {
        let connected = {
            let conns = connections.read();
            conns
                .get(&id)
                .map(|c| c.state() == ConnectionState::Connected)
                .unwrap_or(false)
        };
        connected && interest_manager.has_player(id)
    };
    let admitted = first_full.lock().admit(FIRST_FULL_BUDGET_PER_ROUND, ready);

    let mut out: Vec<(Arc<Connection>, OutgoingPacket)> = Vec::new();
    for id in admitted {
        // Released before the work below; a connection that vanished between
        // the ready-check and here is skipped and will be re-discovered next
        // round by the ordinary discovery path.
        let conn = {
            let conns = connections.read();
            conns.get(&id).cloned()
        };
        let Some(conn) = conn else {
            continue;
        };

        // Exactly the work the old in-line first-full path performed.
        interest_manager.compute_interest(id);
        let tick = snapshot.tick.value();
        if client_layers.read().contains_key(&id) {
            continue;
        }
        let filtered = NetServer::filter_snapshot(snapshot, interest_manager, id);
        let mut inserted = false;
        let mut layers = client_layers.write();
        layers.entry(id).or_insert_with(|| {
            inserted = true;
            // First contact: full state now, layer bases start from it.
            // Under bug №30 (B) the write itself stays trusted: the full
            // carries `tick`, the client applies it and its first report
            // re-confirms the very same base_tick. The ring is empty here,
            // so nothing double-books this state.
            for packet in conn.send_state(filtered.to_state_packet()) {
                out.push((conn.clone(), packet));
            }
            // Bug #869: move filtered content into layer bases; to_state_packet()
            // above only borrowed it.
            NetServer::split_layers(filtered, tick)
        });
        if inserted {
            first_fulls_built.fetch_add(1, Ordering::Relaxed);
        }
    }
    out
}

/// Bug №219: how long a Connected connection may go without its game-layer
/// player being registered. The snapshot gate (send_snapshots, №164) holds
/// every byte back until `interest_manager.has_player` is true, so an
/// unregistered player is a client that receives nothing — and, without this
/// reaper, waits forever on a silent socket. Registration in the happy path
/// happens in milliseconds (a spawn on ClientConnected), so ten seconds is
/// far beyond any legitimate stall and short enough to notice a wiring hole
/// "forgot to add the player" during one run, not a session later.
const PLAYER_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct ConnectLimit {
    tokens: f64,
    last: Instant,
}

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub bind_addr: SocketAddr,
    pub max_connections: usize,
    pub connection_config: ConnectionConfig,
    pub interest_config: InterestConfig,
    pub snapshot_history: usize,
    pub tick_rate: u32,
    pub max_bandwidth_bps: f64,
    pub enable_bandwidth_limit: bool,
    /// Stage I: global inbound datagram budget, checked before any packet is
    /// parsed. Disabled by default so existing deployments keep their wire
    /// behaviour until they opt in.
    pub max_inbound_bps: f64,
    pub enable_inbound_limit: bool,
    /// Server-side rate tracker window. Passed down to every connection's
    /// own tracker (bug №671) — before that, `with_window` had no caller at
    /// all and the trackers carried a hardcoded second.
    pub bandwidth_window: Duration,
    /// Bug №216: the shared secret the wire is keyed with, straight from the
    /// match config. `new` applies it while the server is being built —
    /// before the live receiver exists — so no datagram is ever processed in
    /// the unsigned dialect while `main` was still reading the disk. The
    /// gap is closed by construction; `set_auth_token` remains the runtime
    /// knob for callers that already hold a running server.
    pub auth_token: Option<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:7777".parse().unwrap(),
            max_connections: 256,
            connection_config: ConnectionConfig::default(),
            interest_config: InterestConfig::default(),
            // №755: 512 slots of merge-base history. The ring shares
            // allocations (№745), so the resident cost is one window of
            // recent fulls, and a deeper window the consumer can lag into
            // feeds the coalescing slot a still-valid base instead of a
            // stall-until-resync.
            snapshot_history: 512,
            tick_rate: TICK_RATE,
            max_bandwidth_bps: 1024.0 * 1024.0,
            enable_bandwidth_limit: false,
            max_inbound_bps: crate::limits::DEFAULT_MAX_INBOUND_BPS,
            enable_inbound_limit: false,
            bandwidth_window: Duration::from_secs(1),
            auth_token: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum ServerEvent {
    ClientConnected {
        connection_id: u32,
        addr: SocketAddr,
        /// PLAYER-01: the name the client put in its `ConnectPacket`. The net
        /// layer only carries it; the game layer sanitizes and labels the
        /// crew member with it instead of the hardcoded "player".
        player_name: String,
    },
    ClientDisconnected {
        connection_id: u32,
        reason: DisconnectReason,
    },
    ClientTimeout {
        connection_id: u32,
    },
    ClientInput {
        connection_id: u32,
        input: InputPacket,
    },
    ClientCommand {
        connection_id: u32,
        command: CommandPacket,
    },
    PacketReceived {
        connection_id: u32,
        packet_type: PacketType,
    },
    PacketSent {
        connection_id: u32,
        packet_type: PacketType,
        bytes: usize,
    },
    BandwidthStats {
        connection_id: u32,
        stats: BandwidthStats,
    },
    Error {
        connection_id: Option<u32>,
        error: String,
    },
}

/// Stage I: four bounded event lanes behind one producer API.
///
/// Lifecycle and command events are authoritative: losing one changes what the
/// game layer believes. Replication traffic (inputs and packet reports) is
/// high volume but tied to the simulation; bandwidth statistics and diagnostic
/// errors are replaceable. They used to share one queue, so a flood of inputs
/// could evict `ClientDisconnected`. Each class now has its own bound and its
/// own priority at the consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventLane {
    Critical,
    Replication,
    Statistics,
    Diagnostics,
}

#[derive(Clone)]
pub struct EventSink {
    critical: mpsc::Sender<ServerEvent>,
    replication: mpsc::Sender<ServerEvent>,
    statistics: mpsc::Sender<ServerEvent>,
    diagnostics: mpsc::Sender<ServerEvent>,
    /// Stage I: a critical event that finds its channel momentarily full is
    /// deferred here rather than discarded. Bounded, so a consumer that never
    /// reads still cannot turn this into unbounded growth.
    critical_overflow: Arc<Mutex<VecDeque<ServerEvent>>>,
}

impl EventSink {
    /// Compatibility constructor: every telemetry lane gets the same bound.
    pub fn new(critical_capacity: usize, telemetry_capacity: usize) -> (Self, ServerEventReceiver) {
        Self::with_lane_capacities(
            critical_capacity,
            telemetry_capacity,
            telemetry_capacity,
            telemetry_capacity,
        )
    }

    pub fn with_lane_capacities(
        critical_capacity: usize,
        replication_capacity: usize,
        statistics_capacity: usize,
        diagnostics_capacity: usize,
    ) -> (Self, ServerEventReceiver) {
        let (critical, critical_rx) = mpsc::channel(critical_capacity);
        let (replication, replication_rx) = mpsc::channel(replication_capacity);
        let (statistics, statistics_rx) = mpsc::channel(statistics_capacity);
        let (diagnostics, diagnostics_rx) = mpsc::channel(diagnostics_capacity);
        let critical_overflow = Arc::new(Mutex::new(VecDeque::with_capacity(
            CRITICAL_EVENT_OVERFLOW_LIMIT,
        )));
        (
            Self {
                critical,
                replication,
                statistics,
                diagnostics,
                critical_overflow: critical_overflow.clone(),
            },
            ServerEventReceiver {
                critical: critical_rx,
                replication: replication_rx,
                statistics: statistics_rx,
                diagnostics: diagnostics_rx,
                critical_overflow,
                critical_closed: false,
                replication_closed: false,
                statistics_closed: false,
                diagnostics_closed: false,
            },
        )
    }

    fn for_event(&self, event: &ServerEvent) -> &mpsc::Sender<ServerEvent> {
        match server_event_lane(event) {
            EventLane::Critical => &self.critical,
            EventLane::Replication => &self.replication,
            EventLane::Statistics => &self.statistics,
            EventLane::Diagnostics => &self.diagnostics,
        }
    }
}

fn server_event_lane(event: &ServerEvent) -> EventLane {
    match event {
        ServerEvent::ClientConnected { .. }
        | ServerEvent::ClientDisconnected { .. }
        | ServerEvent::ClientTimeout { .. }
        | ServerEvent::ClientCommand { .. } => EventLane::Critical,
        ServerEvent::ClientInput { .. }
        | ServerEvent::PacketReceived { .. }
        | ServerEvent::PacketSent { .. } => EventLane::Replication,
        ServerEvent::BandwidthStats { .. } => EventLane::Statistics,
        ServerEvent::Error { .. } => EventLane::Diagnostics,
    }
}

/// The consumer-facing side of all four lanes. `recv`/`try_recv` keep the
/// priority rule at the read end too: even with work waiting everywhere, a
/// deferred or queued critical event is always handed over first.
pub struct ServerEventReceiver {
    critical: mpsc::Receiver<ServerEvent>,
    replication: mpsc::Receiver<ServerEvent>,
    statistics: mpsc::Receiver<ServerEvent>,
    diagnostics: mpsc::Receiver<ServerEvent>,
    critical_overflow: Arc<Mutex<VecDeque<ServerEvent>>>,
    critical_closed: bool,
    replication_closed: bool,
    statistics_closed: bool,
    diagnostics_closed: bool,
}

impl ServerEventReceiver {
    fn take_deferred_critical(&mut self) -> Option<ServerEvent> {
        self.critical_overflow.lock().pop_front()
    }

    fn all_closed(&self) -> bool {
        self.critical_closed
            && self.replication_closed
            && self.statistics_closed
            && self.diagnostics_closed
    }

    pub async fn recv(&mut self) -> Option<ServerEvent> {
        loop {
            // FIFO probe of the critical lane: everything still in the channel
            // predates anything in the overflow, so both must be checked
            // before any other lane gets a turn.
            if !self.critical_closed {
                match self.critical.try_recv() {
                    Ok(event) => return Some(event),
                    Err(mpsc::error::TryRecvError::Empty) => {
                        if let Some(event) = self.take_deferred_critical() {
                            return Some(event);
                        }
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        self.critical_closed = true;
                    }
                }
            }
            // Deferred events outlive a closed channel: the last sender may
            // have gone away while a burst was still waiting here.
            if let Some(event) = self.take_deferred_critical() {
                return Some(event);
            }
            tokio::select! {
                biased;
                maybe = self.critical.recv(), if !self.critical_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.critical_closed = true,
                    }
                }
                maybe = self.replication.recv(), if !self.replication_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.replication_closed = true,
                    }
                }
                maybe = self.statistics.recv(), if !self.statistics_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.statistics_closed = true,
                    }
                }
                maybe = self.diagnostics.recv(), if !self.diagnostics_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.diagnostics_closed = true,
                    }
                }
                else => return None,
            }
            if self.all_closed() {
                return None;
            }
        }
    }

    pub fn try_recv(&mut self) -> Result<ServerEvent, mpsc::error::TryRecvError> {
        use mpsc::error::TryRecvError;
        if !self.critical_closed {
            match self.critical.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.critical_closed = true,
            }
        }
        if let Some(event) = self.take_deferred_critical() {
            return Ok(event);
        }
        if !self.replication_closed {
            match self.replication.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.replication_closed = true,
            }
        }
        if !self.statistics_closed {
            match self.statistics.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.statistics_closed = true,
            }
        }
        if !self.diagnostics_closed {
            match self.diagnostics.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.diagnostics_closed = true,
            }
        }
        if self.all_closed() {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }
}

impl NetServer {
    pub async fn new(config: ServerConfig) -> Result<Self, std::io::Error> {
        // Bug №879: the client and the server must apply the same configured
        // OS buffer sizes; a raw `UdpSocket::bind` silently kept platform
        // defaults and invalidated high-load delivery measurements.
        let socket = Arc::new(bind_udp_socket(
            config.bind_addr,
            config.connection_config.send_buffer_size,
            config.connection_config.receive_buffer_size,
        )?);
        // Bug №613: bounded, with a measured cap — the numbers are the
        // module-level №755 constants now; the flood property (drop rather
        // than buffer until the process dies) stays.
        let (event_sender, event_receiver) = EventSink::with_lane_capacities(
            CRITICAL_EVENT_QUEUE_LIMIT,
            EVENT_QUEUE_LIMIT,
            EVENT_QUEUE_LIMIT,
            EVENT_QUEUE_LIMIT,
        );
        // Bug №172: the outbox and the channel holding its receiving end. The
        // receiver is moved into the writer task when the server starts.
        // Bug №901: critical control queue is drained before normal outbox traffic.
        let (outbox, outbox_rx) = mpsc::channel(OUTBOX_QUEUE_LIMIT);
        let (outbox_critical, outbox_critical_rx) = mpsc::channel(CRITICAL_OUTBOX_QUEUE_LIMIT);
        let match_id = Uuid::new_v4();

        let server = Self {
            socket,
            config: config.clone(),
            // №755: the hot tables enter the world already resident — CAP
            // slots of buckets before the first connect, no regrowth sprees.
            connections: Arc::new(RwLock::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            connection_by_addr: Arc::new(RwLock::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            next_connection_id: Arc::new(Mutex::new(1)),
            snapshot_buffer: Arc::new(SnapshotBuffer::new(config.snapshot_history)),
            snapshot_rounds: Arc::new(AtomicU64::new(0)),
            snapshot_packets: Arc::new(AtomicU64::new(0)),
            delta_cache_hits: Arc::new(AtomicU64::new(0)),
            delta_cache_misses: Arc::new(AtomicU64::new(0)),
            flush_send_failures: Arc::new(AtomicU64::new(0)),
            first_fulls_built: Arc::new(AtomicU64::new(0)),
            first_full_queue: Arc::new(Mutex::new(FirstFullQueue::default())),
            // Bug №175: per-layer send counter, see the field.
            sent_deltas_by_layer: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
            delta_compressor: Arc::new(DeltaCompressor::new()),
            client_layers: Arc::new(RwLock::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            pending_confirms: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            interest_manager: Arc::new(InterestManager::new(config.interest_config)),
            bandwidth_tracker: Arc::new(BandwidthTracker::with_window(config.bandwidth_window)),
            // Bug №31: tick_rate 0 panics on 1000/0 and >1000 busy-loops the
            // send task. Clamp to the sane interval of 1..=1000 ticks/sec.
            tick_rate: config.tick_rate.clamp(1, 1000),
            current_tick: Arc::new(Mutex::new(Tick(0))),
            server_time: Arc::new(Mutex::new(0.0)),
            running: Arc::new(Mutex::new(false)),
            send_handle: Mutex::new(None),
            recv_handle: Mutex::new(None),
            event_sender,
            event_receiver: Mutex::new(Some(event_receiver)),
            match_id,
            connect_limits: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            connect_swept: Arc::new(Mutex::new(Instant::now())),
            peer_replay: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            outbox,
            outbox_critical,
            outbox_handle: Mutex::new(None),
            outbox_rx: Mutex::new(Some(outbox_rx)),
            outbox_critical_rx: Mutex::new(Some(outbox_critical_rx)),
            outbox_overflow: Arc::new(Mutex::new(VecDeque::with_capacity(OUTBOX_OVERFLOW_LIMIT))),
            outbox_critical_overflow: Arc::new(Mutex::new(VecDeque::with_capacity(
                OUTBOX_OVERFLOW_LIMIT,
            ))),
            fragment_budget: Arc::new(FragmentBudget::new(MAX_SERVER_FRAGMENT_BYTES)),
            dropped_events: Arc::new(AtomicU64::new(0)),
            dropped_outbox: Arc::new(AtomicU64::new(0)),
            world_description: Arc::new(RwLock::new(None)),
            weather: Arc::new(RwLock::new(None)),
            // Bug №216: the token is part of construction, not an afterthought
            // — the receiver that exists the moment this struct does already
            // holds the key, so the unsigned window between "bind" and "apply
            // config" is closed by ordering alone.
            wire_auth: Arc::new({
                let auth = WireAuth::new();
                auth.set_token(config.auth_token.clone());
                auth
            }),
            pending_challenges: Arc::new(RwLock::new(HashMap::with_capacity(
                PENDING_CHALLENGE_CAP,
            ))),
            session_rejects: Arc::new(AtomicU64::new(0)),
        };

        Ok(server)
    }

    pub fn match_id(&self) -> Uuid {
        self.match_id
    }

    /// Bug №698: the world this server runs, as the client is told about it.
    ///
    /// The server loads the map in the match binary; the network layer keeps
    /// the DESCRIPTION of it so it can hand it to every client that connects.
    pub fn set_world_description(&self, description: rfs_core::world::MapDescription) {
        *self.world_description.write() = Some(description);
    }

    /// The world description, if one was set.
    pub fn world_description(&self) -> Option<rfs_core::world::MapDescription> {
        self.world_description.read().clone()
    }

    /// Stage III / 6.4: publish the roll the match was started with. Called
    /// by the match binary, never by a client: weather is authoritative.
    pub fn set_weather(&self, weather: rfs_core::weather::WeatherState) {
        *self.weather.write() = Some(weather.sanitized());
    }

    /// The weather this server will tell the next client about.
    pub fn weather(&self) -> Option<rfs_core::weather::WeatherState> {
        *self.weather.read()
    }

    /// Bug №700: the shared secret the server's datagrams are keyed with.
    /// `None` or a blank string is the unsigned dialect — the caller warns
    /// the human about it; here only the wire is concerned.
    pub fn set_auth_token(&self, token: Option<String>) {
        self.wire_auth.set_token(token);
    }

    pub fn current_tick(&self) -> Tick {
        *self.current_tick.lock()
    }

    /// Publish the tick the simulation has just finished (bug №268).
    ///
    /// Called once per simulation iteration, after that tick's state has been
    /// written into the interest manager, so a snapshot stamped with this tick
    /// is built from state that is at least this tick. The send loop is the
    /// only reader and stamps every packet with what it finds here.
    ///
    /// Monotonic on purpose: a caller that reports an older tick is ignored
    /// rather than allowed to rewind the world for every connected client.
    pub fn publish_tick(&self, tick: Tick) {
        let mut current = self.current_tick.lock();
        if tick > *current {
            *current = tick;
            *self.server_time.lock() = tick.value() as f64 * TICK_DURATION.as_secs_f64();
        }
    }

    pub fn server_time(&self) -> f64 {
        *self.server_time.lock()
    }

    pub fn connection_count(&self) -> usize {
        self.connections.read().len()
    }

    /// Bug №710: first-full builds admitted out of the join queue so far.
    pub fn first_fulls_built(&self) -> u64 {
        self.first_fulls_built.load(Ordering::Relaxed)
    }

    /// Bug №216: inbound packets carrying a session echo that did not match
    /// the connection their source address is bound to. In signed mode the
    /// HMAC already proves the datagram's origin; the session gate catches
    /// the spoof shape in the unsigned dialect where the datagram itself
    /// proves nothing.
    pub fn session_rejects(&self) -> u64 {
        self.session_rejects.load(Ordering::Relaxed)
    }

    /// Bug №216: how many connects are awaiting their challenge confirmation.
    pub fn pending_challenges(&self) -> usize {
        self.pending_challenges.read().len()
    }

    pub fn get_connection(&self, connection_id: u32) -> Option<Arc<Connection>> {
        self.connections.read().get(&connection_id).cloned()
    }

    pub fn start(&self) {
        *self.running.lock() = true;
        self.start_outbox_writer();
        self.start_receive_loop();
        self.start_send_loop();
        info!("NetServer started on {}", self.config.bind_addr);
    }

    pub fn stop(&self) {
        // Bug №610: the farewells have to be queued BEFORE the task that sends
        // them is aborted. The outbox has exactly one writer, and it was
        // aborted first, so every `Disconnect(ServerShutdown)` that
        // `disconnect_all` queued afterwards went into a channel with nobody
        // left reading it — the shutdown notice was dropped on the floor and
        // clients learned about the match ending from a silent socket.
        self.disconnect_all(DisconnectReason::ServerShutdown);
        *self.running.lock() = false;
        self.abort_tasks();
        info!("NetServer stopped");
    }

    /// `stop()`, but the outbox gets a bounded window to deliver the farewells.
    ///
    /// Bug №610: ordering alone is not enough — the farewell is queued, then the
    /// only task that can send it is aborted in the same breath. On a real
    /// socket that is a lost packet, which is exactly the case this path exists
    /// for. The pause is the drain window; it is short and it is paid once, at
    /// the end of a match.
    pub async fn stop_gracefully(&self) {
        const FLUSH_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);
        self.disconnect_all(DisconnectReason::ServerShutdown);
        *self.running.lock() = false;
        tokio::time::sleep(FLUSH_WINDOW).await;
        self.abort_tasks();
        info!("NetServer stopped");
    }

    fn abort_tasks(&self) {
        if let Some(handle) = self.send_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.recv_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.outbox_handle.lock().take() {
            handle.abort();
        }
    }

    /// Bug №172: the single writer for every queued datagram.
    ///
    /// A FIFO channel plus one draining task replaces one spawned task per
    /// ack/event/disconnect. The executor queue no longer grows with traffic,
    /// and datagrams leave in the order they were queued — which the old
    /// racing tasks did not guarantee.
    fn start_outbox_writer(&self) {
        let Some(mut normal_rx) = self.outbox_rx.lock().take() else {
            return;
        };
        let Some(mut critical_rx) = self.outbox_critical_rx.lock().take() else {
            return;
        };
        let socket = self.socket.clone();
        let bandwidth = self.bandwidth_tracker.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        let auth = self.wire_auth.clone();
        let event_sender = self.event_sender.clone();
        let dropped_events = self.dropped_events.clone();
        let outbox_overflow = self.outbox_overflow.clone();
        let outbox_critical_overflow = self.outbox_critical_overflow.clone();

        let handle = tokio::spawn(async move {
            // Bug №901: critical-first drain prevents control latency, but a
            // constant critical flood must not starve normal traffic forever.
            // After a bounded critical streak, yield one normal slot if present.
            let mut critical_streak: u32 = 0;
            const CRITICAL_FAIRNESS_STREAK: u32 = 64;
            loop {
                // Stage I: a packet deferred while its channel was full goes
                // out before we block for new traffic, with the same priority
                // the two channels use (critical first).
                if let Some(item) =
                    take_deferred_outbox_item(&outbox_critical_overflow, &outbox_overflow)
                {
                    let OutboxItem { conn, packet } = item;
                    if let Err(e) = Self::send_packet(
                        &socket,
                        &conn,
                        &packet,
                        &bandwidth,
                        limit_enabled,
                        &auth,
                        &event_sender,
                        &dropped_events,
                    )
                    .await
                    {
                        warn!(
                            "deferred outbox send failed for connection {}: {e}",
                            conn.id
                        );
                    }
                    continue;
                }
                let force_normal = critical_streak >= CRITICAL_FAIRNESS_STREAK;
                let item = if force_normal {
                    tokio::select! {
                        biased;
                        maybe = normal_rx.recv() => match maybe {
                            Some(item) => {
                                critical_streak = 0;
                                Some(item)
                            }
                            None => critical_rx.recv().await,
                        },
                        maybe = critical_rx.recv() => match maybe {
                            Some(item) => {
                                critical_streak = critical_streak.saturating_add(1);
                                Some(item)
                            }
                            None => None,
                        },
                    }
                } else {
                    tokio::select! {
                        biased;
                        maybe = critical_rx.recv() => match maybe {
                            Some(item) => {
                                critical_streak = critical_streak.saturating_add(1);
                                Some(item)
                            }
                            None => normal_rx.recv().await,
                        },
                        maybe = normal_rx.recv() => match maybe {
                            Some(item) => {
                                critical_streak = 0;
                                Some(item)
                            }
                            None => critical_rx.recv().await,
                        },
                    }
                };
                let Some(OutboxItem { conn, packet }) = item else {
                    break;
                };
                if let Err(e) = Self::send_packet(
                    &socket,
                    &conn,
                    &packet,
                    &bandwidth,
                    limit_enabled,
                    &auth,
                    &event_sender,
                    &dropped_events,
                )
                .await
                {
                    // An oversize or unadmittable packet is a per-packet
                    // problem; the connection keeps running.
                    warn!("outbox send failed for connection {}: {e}", conn.id);
                }
            }
        });
        *self.outbox_handle.lock() = Some(handle);
    }

    /// Bug №172: queue instead of spawning. Returns false only if the server
    /// has been dropped, which is the one case where a send is truly lost.
    ///
    /// Bug №613: the channel is bounded now, so `send` can also fail because it
    /// is FULL — a consumer that fell behind. That is a dropped packet, and it
    /// is counted: a silently dropped farewell or ack is the kind of failure
    /// that looks like a network problem for an hour.
    fn enqueue(&self, conn: Arc<Connection>, packets: Vec<OutgoingPacket>) {
        for packet in packets {
            let critical = is_critical_control_packet(packet.header.packet_type);
            let (queue, overflow) = if critical {
                (&self.outbox_critical, &self.outbox_critical_overflow)
            } else {
                (&self.outbox, &self.outbox_overflow)
            };
            match offer_outbox_item(
                queue,
                overflow,
                &self.dropped_outbox,
                OutboxItem {
                    conn: conn.clone(),
                    packet,
                },
            ) {
                OutboxAdmission::Queued => {}
                OutboxAdmission::Deferred => {
                    debug!(
                        "outbox {} full; deferring a packet for connection {}",
                        if critical { "critical" } else { "normal" },
                        conn.id
                    );
                }
                OutboxAdmission::Dropped => {
                    // Only the overflow itself being full is a drop now; the
                    // counter keeps its old meaning for operators.
                    warn!(
                        "outbox {} and its overflow are full; dropping a packet for connection {}",
                        if critical { "critical" } else { "normal" },
                        conn.id
                    );
                }
                OutboxAdmission::Closed => {
                    warn!("outbox closed; dropping packet for connection {}", conn.id);
                    return;
                }
            }
        }
    }

    fn start_receive_loop(&self) {
        let socket = self.socket.clone();
        let connections = self.connections.clone();
        let connection_by_addr = self.connection_by_addr.clone();
        let next_id = self.next_connection_id.clone();
        let config = self.config.clone();
        let bandwidth_tracker = self.bandwidth_tracker.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        // Stage I: always finite and clamped. "Disabled" now selects the
        // default finite budget instead of an unbounded receive path.
        let inbound_cap = effective_inbound_bps(
            self.config.max_inbound_bps,
            self.config.enable_inbound_limit,
        );
        let fragment_budget = self.fragment_budget.clone();
        let connect_limits = self.connect_limits.clone();
        let connect_swept = self.connect_swept.clone();
        let running = self.running.clone();
        let event_sender = self.event_sender.clone();
        // Bug №613: the drop counter travels with the sender into the task, or a
        // bounded queue would drop events with nothing left to report it.
        let dropped_events = self.dropped_events.clone();
        let current_tick = self.current_tick.clone();
        let server_time = self.server_time.clone();
        let match_id = self.match_id;
        // Bug №30 (B): the receive path installs confirmed bases on reports.
        let pending_confirms = self.pending_confirms.clone();
        let client_layers = self.client_layers.clone();
        // Bug №700: the auth key goes with the loop, and every datagram
        // opens its block before any packet parsing. A datagram that does
        // not open is indistinguishable from network noise: dropped with a
        // count, no state touched.
        let auth = self.wire_auth.clone();
        // Per-peer replay windows, keyed the same way the handshake rate
        // table is, bounded with the same TTL sweep shape. Shared with the
        // send loop so their TTL is swept once a second even on a quiet socket.
        let peer_replay = self.peer_replay.clone();
        let world_description = self.world_description.clone();
        let weather = self.weather.clone();
        // Bug №216: the challenge table and the spoof counter travel with the
        // loop — the handshake happens inside the receive path itself.
        let pending_challenges = self.pending_challenges.clone();
        let session_rejects = self.session_rejects.clone();

        let handle = tokio::spawn(async move {
            // One byte beyond the hard cap lets `recv_from` report an
            // oversized datagram instead of silently truncating a legal one.
            let mut buf = vec![0u8; MAX_DATAGRAM_BYTES + 1];
            // Pre-auth admission is local to the receive task by design: it
            // bounds work, never game state, and dies with the socket.
            let mut preauth: HashMap<IpAddr, (Instant, RateWindow)> =
                HashMap::with_capacity(MAX_PREAUTH_ENTRIES);
            let mut global_preauth = RateWindow::new(Instant::now());
            let mut preauth_swept = Instant::now();
            // Bug №880: keyed by full source address, bounded like the other
            // address tables, and local to the receive task.
            let mut packet_buckets: HashMap<SocketAddr, (Instant, TokenBucket)> =
                HashMap::with_capacity(MAX_PACKET_BUCKET_ENTRIES);
            let mut packet_bucket_swept = Instant::now();
            let mut peer_replay_swept = Instant::now();

            while *running.lock() {
                match socket.recv_from(&mut buf).await {
                    Ok((len, addr)) => {
                        let datagram = &buf[..len];
                        // One ordered pipeline owns every front-door gate. The
                        // old receive loop restated this order inline, which
                        // made it easy to add a new gate in the wrong place
                        // (e.g. charging a forged packet to the byte budget).
                        let validated = match validate_inbound_datagram(
                            datagram,
                            addr,
                            Instant::now(),
                            &auth,
                            &mut global_preauth,
                            &mut preauth,
                            &mut preauth_swept,
                            &mut packet_buckets,
                            &mut packet_bucket_swept,
                            &bandwidth_tracker,
                            inbound_cap,
                            &peer_replay,
                            &mut peer_replay_swept,
                            &connection_by_addr,
                            &pending_challenges,
                        ) {
                            Ok(validated) => validated,
                            Err(_) => continue,
                        };
                        let data = validated.packet.as_slice();
                        let wire_seq = validated.seq;

                        if let Err(e) = Self::handle_received_packet(
                            &socket,
                            &connections,
                            &connection_by_addr,
                            &next_id,
                            &config,
                            &bandwidth_tracker,
                            limit_enabled,
                            &connect_limits,
                            &connect_swept,
                            &event_sender,
                            &dropped_events,
                            &current_tick,
                            &server_time,
                            match_id,
                            &pending_confirms,
                            &client_layers,
                            &fragment_budget,
                            &auth,
                            &world_description,
                            &weather,
                            &pending_challenges,
                            &session_rejects,
                            &peer_replay,
                            wire_seq,
                            addr,
                            data,
                        )
                        .await
                        {
                            warn!("Error handling packet from {}: {}", addr, e);
                            emit_event(
                                &event_sender,
                                &dropped_events,
                                ServerEvent::Error {
                                    connection_id: None,
                                    error: e.to_string(),
                                },
                            );
                        }
                    }
                    Err(e) => {
                        if *running.lock() {
                            // Windows UDP: a send to a port nobody answers
                            // makes the NEXT recv_from return the ICMP
                            // verdict instead of a datagram — WSAECONNRESET
                            // (10054, port unreachable), WSAENETRESET (10052,
                            // net unreachable), WSAETIMEDOUT (10060, TTL
                            // exceeded) and WSAEHOSTUNREACH (10065) surface
                            // the same way. Linux says ECONNREFUSED (111).
                            // This is the everyday echo of a peer that died
                            // between our send and its reply — a killed
                            // client, a closed NAT mapping — not a server
                            // fault: one acceptance session logged 4088 of
                            // these at ERROR for a single client stopped
                            // mid-run. They go to the debug channel
                            // (observable when asked for, silent at the
                            // shipped INFO level); every other error keeps
                            // its level. Bug №785.
                            match e.raw_os_error() {
                                Some(10054) | Some(10052) | Some(10060) | Some(10065)
                                | Some(111) => {
                                    debug!("Receive error (peer unreachable): {}", e);
                                }
                                _ => error!("Receive error: {}", e),
                            }
                        }
                    }
                }
            }
        });

        *self.recv_handle.lock() = Some(handle);
    }

    /// Stage I: TTL/cap sweep for the Connect token-bucket table. Split out of
    /// `check_connect_rate` so the send loop can run it on a timer even when no
    /// Connect arrives; a table that only shrinks on arrival can stay at its
    /// cap indefinitely under a slow, continuous spray.
    fn sweep_connect_limits(
        limits: &mut HashMap<SocketAddr, ConnectLimit>,
        swept: &mut Instant,
        now: Instant,
    ) {
        if now.saturating_duration_since(*swept) >= TABLE_SWEEP_INTERVAL
            || limits.len() >= CONNECT_TABLE_CAP
        {
            limits.retain(|_, e| now.saturating_duration_since(e.last) < PEER_TABLE_TTL);
            *swept = now;
        }
        while limits.len() >= CONNECT_TABLE_CAP {
            let oldest = limits
                .iter()
                .min_by_key(|(_, e)| e.last)
                .map(|(addr, _)| *addr);
            match oldest {
                Some(addr) => {
                    limits.remove(&addr);
                }
                None => break,
            }
        }
    }

    /// Token-bucket admission for inbound Connects (bug №27).
    /// Returns true if this Connect may proceed, false if the sender is over rate.
    fn check_connect_rate(
        limits: &Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
        swept: &Mutex<Instant>,
        addr: SocketAddr,
    ) -> bool {
        let mut limits = limits.lock();
        let mut swept = swept.lock();
        let now = Instant::now();
        Self::sweep_connect_limits(&mut limits, &mut swept, now);
        let entry = limits.entry(addr).or_insert(ConnectLimit {
            tokens: CONNECT_BURST,
            last: now,
        });
        entry.tokens = (entry.tokens
            + now.duration_since(entry.last).as_secs_f64() * CONNECT_REFILL_PER_SEC)
            .min(CONNECT_BURST);
        entry.last = now;
        if entry.tokens >= 1.0 {
            entry.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    // The per-connection shared state is passed explicitly rather than
    // bundled into a context struct, to keep the borrow scopes of the
    // individual locks narrow and obvious at each use site.
    #[allow(clippy::too_many_arguments)]
    async fn handle_received_packet(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        next_id: &Arc<Mutex<u32>>,
        config: &ServerConfig,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        connect_limits: &Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
        connect_swept: &Mutex<Instant>,
        event_sender: &EventSink,
        // Bug №613: the bounded event queue drops what it cannot hold, and
        // this is where that drop is counted.
        dropped_events: &AtomicU64,
        current_tick: &Arc<Mutex<Tick>>,
        server_time: &Arc<Mutex<f64>>,
        match_id: Uuid,
        // Bug №30 (B): the receive path installs confirmed bases on reports.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        // Stage I: the one fragment byte budget shared by every peer.
        fragment_budget: &Arc<FragmentBudget>,
        // Bug №700: unsealing happens in the receive loop; what reaches here
        // is an already-verified payload. The auth handle serves the OUTGOING
        // side (rejects) and the world reference serves the №698 connect path.
        auth: &Arc<WireAuth>,
        world_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: the weather travels with the map at the same door.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
        // Bug №216: the challenge table and the gate's counter, both part of
        // the handshake the receive path now owns.
        pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
        session_rejects: &Arc<AtomicU64>,
        // Stage I: the inbound replay windows live here; the matched
        // Confirm arms them from its authenticated sequence, never a claim.
        peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
        // Sequence stripped from the authenticated wire block by the front
        // door; reused here to seed the new session's replay window.
        wire_seq: u64,
        addr: SocketAddr,
        data: &[u8],
    ) -> anyhow::Result<()> {
        if data.len() < HEADER_SIZE {
            return Err(anyhow::anyhow!(
                "Packet too small: {} < {}",
                data.len(),
                HEADER_SIZE
            ));
        }

        let (header, payload) = deserialize_packet(data)?;

        // Bug №176: the header carries a version, and a Connect carries
        // `protocol_version`, but neither was ever checked. A mismatched
        // client is admitted, and because the packet enums are positional the
        // two sides then disagree about what every subsequent field means.
        // Reject before any state is allocated.
        if header.version != PROTOCOL_VERSION {
            warn!(
                "rejecting packet from {addr}: header version {} != {PROTOCOL_VERSION}",
                header.version
            );
            return Ok(());
        }

        // Bug №749: the handshake owns the address before any session does.
        // Connect and ConnectConfirm take the challenge flow even when the
        // address already maps to a connection: a client re-connecting from a
        // port the server still believes belongs to a zombie (a client that
        // died without a disconnect; the reused UDP port of the next client)
        // must reach the handshake. The old routing swallowed that Connect
        // into the dead session — the newcomer starved on a silent socket
        // while its inputs rode the zombie's session to `accepted = false`
        // acks from an already-despawned player.
        let packet_type = PacketType::from_u8(header.packet_type);
        let existing = if matches!(
            packet_type,
            Some(PacketType::Connect) | Some(PacketType::ConnectConfirm)
        ) {
            None
        } else {
            connection_by_addr.read().get(&addr).copied()
        };
        let connection_id = {
            if let Some(id) = existing {
                id
            } else {
                // Bug №27: only a Connect opens a connection. Any other packet
                // from an unknown address is stray traffic (late duplicate,
                // scanner, spoof) — it must not allocate state or spawn a player.
                // Bug №216: except the handshake's own proof-of-life — the
                // Confirm answers a challenge we sent, and is the ONLY packet
                // that may complete the registration of an unknown address.
                if !matches!(
                    packet_type,
                    Some(PacketType::Connect) | Some(PacketType::ConnectConfirm)
                ) {
                    return Ok(());
                }
                // ...and Connects themselves are rate-limited per address, so
                // one sender cannot spray registrations at full line rate.
                // The Confirm shares the bucket: its cost is comparable, and
                // the honest path (Connect + Confirm + retries) stays far
                // below the burst.
                if !Self::check_connect_rate(connect_limits, connect_swept, addr) {
                    return Ok(());
                }
                // Stage I: a Connect does NOT touch the replay
                // window. Its UDP source address is a claim, not proof; the
                // window is armed only after a matching Confirm below.

                // Bug �216: a Confirm without a pending challenge, with the
                // wrong nonce, or long after the challenge left, is refused �
                // the address proves nothing on its own.
                // Bug �902: only consume the pending entry on a successful
                // match. A stale/wrong-nonce Confirm must not destroy a valid
                // pending challenge, otherwise a lost or reordered Confirm
                // forces the client to restart the handshake from Connect.
                if PacketType::from_u8(header.packet_type) == Some(PacketType::ConnectConfirm) {
                    match deserialize_limited::<ConnectConfirmPacket>(payload) {
                        Ok(confirm) => {
                            let (matched, no_pending) = {
                                let mut pending_map = pending_challenges.write();
                                match pending_map.get(&addr) {
                                    Some(pending)
                                        if pending.nonce == confirm.nonce
                                            && pending.since.elapsed() <= CHALLENGE_TTL =>
                                    {
                                        (pending_map.remove(&addr), false)
                                    }
                                    Some(pending) if pending.since.elapsed() > CHALLENGE_TTL => {
                                        pending_map.remove(&addr);
                                        debug!(
                                            "ignoring ConnectConfirm from {addr}: pending challenge expired; client should retry Connect"
                                        );
                                        (None, false)
                                    }
                                    Some(_) => {
                                        debug!(
                                            "ignoring ConnectConfirm with wrong nonce from {addr}; keeping pending challenge"
                                        );
                                        (None, false)
                                    }
                                    None => (None, true),
                                }
                            };
                            if let Some(pending) = matched {
                                // Stage I: the nonce matched, so this
                                // address really answered OUR challenge. Seed
                                // the window from the confirmed sequence: a
                                // reconnect that kept counting is accepted,
                                // and a replay of the Confirm itself is not.
                                arm_peer_replay(peer_replay, addr, wire_seq);
                                Self::admit_connection(
                                    socket,
                                    connections,
                                    connection_by_addr,
                                    next_id,
                                    config,
                                    bandwidth,
                                    limit_enabled,
                                    auth,
                                    event_sender,
                                    dropped_events,
                                    current_tick,
                                    server_time,
                                    match_id,
                                    world_description,
                                    weather,
                                    pending_confirms,
                                    client_layers,
                                    fragment_budget,
                                    pending.connect,
                                    addr,
                                )
                                .await?;
                                return Ok(());
                            }
                            // Bug #902: a duplicate/retried Confirm after admission
                            // usually means the client missed ConnectAccept. Resend
                            // Accept for an already-connected address instead of
                            // silently dropping, keeping the handshake idempotent.
                            if no_pending {
                                let existing_conn = {
                                    let by_addr = connection_by_addr.read();
                                    let id = by_addr.get(&addr).copied();
                                    drop(by_addr);
                                    id.and_then(|id| connections.read().get(&id).cloned())
                                };
                                if let Some(conn) = existing_conn {
                                    if conn.state() == ConnectionState::Connected {
                                        let (tick, time) =
                                            { (current_tick.lock().value(), *server_time.lock()) };
                                        if let Some(accept) =
                                            conn.send_connect_accept(tick, time, match_id)
                                        {
                                            debug!(
                                                "resending ConnectAccept to {addr} for duplicate ConnectConfirm without pending challenge"
                                            );
                                            let _ = Self::send_packet(
                                                socket,
                                                &conn,
                                                &accept,
                                                bandwidth,
                                                limit_enabled,
                                                auth,
                                                event_sender,
                                                dropped_events,
                                            )
                                            .await;
                                        }
                                        // Stage I: a complete retry answer also
                                        // carries the map. A client that missed
                                        // the first Accept missed the map with
                                        // it; sending only the Accept left it
                                        // connected but blind to the world.
                                        let _ = Self::send_world_description(
                                            socket,
                                            &conn,
                                            bandwidth,
                                            limit_enabled,
                                            auth,
                                            event_sender,
                                            dropped_events,
                                            world_description,
                                            weather,
                                        )
                                        .await;
                                    } else {
                                        debug!(
                                            "ignoring ConnectConfirm from {addr}: no pending challenge and connection not in Connected state"
                                        );
                                    }
                                } else {
                                    debug!(
                                        "ignoring ConnectConfirm from {addr}: no pending challenge and no known connection; client should retry Connect"
                                    );
                                }
                            }
                            return Ok(());
                        }
                        Err(e) => {
                            warn!("malformed ConnectConfirm from {addr}: {e}");
                            return Ok(());
                        }
                    }
                }

                // Bug №176: check the build before allocating a slot. A
                // mismatched client must not consume a connection id, and must
                // not get as far as ClientConnected.
                let connect = match deserialize_limited::<ConnectPacket>(payload) {
                    Ok(connect) if connect.protocol_version != PROTOCOL_VERSION => {
                        warn!(
                            "rejecting Connect from {addr}: protocol {} != {PROTOCOL_VERSION}",
                            connect.protocol_version
                        );
                        let reject = ConnectRejectPacket {
                            reason: ConnectRejectReason::VersionMismatch,
                        };
                        let header = PacketHeader::new(
                            PacketType::ConnectReject,
                            ChannelType::ReliableOrdered,
                            0,
                            0,
                            0,
                            0,
                        );
                        let packet_data = serialize_packet(&reject, header)?;
                        send_reject(socket, addr, &packet_data, auth, bandwidth).await?;
                        return Ok(());
                    }
                    Ok(connect) => connect,
                    Err(e) => {
                        // An undecodable Connect is malformed, not a version
                        // problem — drop it silently rather than allocating.
                        warn!("rejecting malformed Connect from {addr}: {e}");
                        return Ok(());
                    }
                };

                // Bug №216: the address claim is NOT trusted yet. Registration
                // does not happen here — the source field of a UDP datagram is
                // raw and can be written by anyone, and a bare Connect would
                // bind the victim's address to the attacker. Instead: mint a
                // nonce, remember this Connect, and challenge the claimed
                // socket. Only the real listener of that address ever sees the
                // challenge, and only its Confirm carries the nonce.
                // Bug №216: ...challenge... (the serialized challenge leaves
                // the lock scope BEFORE the socket write: a parking_lot guard
                // is not Send, and this whole arm must stay a Send future.)
                let challenge_or_reject = {
                    let mut pending = pending_challenges.write();
                    if pending.len() >= PENDING_CHALLENGE_CAP {
                        pending.retain(|_, p| p.since.elapsed() <= CHALLENGE_TTL);
                    }
                    // Bug #902: if the same address retries Connect while its
                    // challenge is still pending, resend the same nonce instead of
                    // minting a new one. This makes Connect idempotent under UDP
                    // loss and avoids invalidating an in-flight Confirm.
                    let nonce = if let Some(existing) = pending.get_mut(&addr) {
                        if existing.since.elapsed() <= CHALLENGE_TTL {
                            existing.connect = connect.clone();
                            existing.since = Instant::now();
                            debug!("resending existing ConnectChallenge for {addr}; Connect is idempotent while challenge pending");
                            Some(existing.nonce)
                        } else {
                            pending.remove(&addr);
                            let nonce = Uuid::new_v4().as_u128();
                            pending.insert(
                                addr,
                                PendingChallenge {
                                    nonce,
                                    connect: connect.clone(),
                                    since: Instant::now(),
                                },
                            );
                            Some(nonce)
                        }
                    } else if pending.len() >= PENDING_CHALLENGE_CAP {
                        warn!(
                            "challenge table full after TTL sweep ({}), rejecting Connect from {addr}",
                            pending.len()
                        );
                        None
                    } else {
                        let nonce = Uuid::new_v4().as_u128();
                        pending.insert(
                            addr,
                            PendingChallenge {
                                nonce,
                                connect: connect.clone(),
                                since: Instant::now(),
                            },
                        );
                        Some(nonce)
                    };

                    match nonce {
                        Some(nonce) => {
                            let challenge = ConnectChallengePacket { nonce };
                            let header = PacketHeader::new(
                                PacketType::ConnectChallenge,
                                ChannelType::ReliableOrdered,
                                0,
                                0,
                                0,
                                0,
                            );
                            serialize_packet(&challenge, header)?
                        }
                        None => {
                            let reject = ConnectRejectPacket {
                                reason: ConnectRejectReason::ServerFull,
                            };
                            let header = PacketHeader::new(
                                PacketType::ConnectReject,
                                ChannelType::ReliableOrdered,
                                0,
                                0,
                                0,
                                0,
                            );
                            serialize_packet(&reject, header)?
                        }
                    }
                };
                // No window reset on a resent or freshly minted challenge:
                // only the Confirm's nonce can prove this address.
                send_reject(socket, addr, &challenge_or_reject, auth, bandwidth).await?;
                return Ok(());
            }
        };

        let conn = connections.read().get(&connection_id).cloned();

        if let Some(conn) = conn {
            // Bug №216: the session gate. Heartbeat, Input and Command ARE the
            // packets a spoofed source would ride — they act as someone. The
            // session echo was carried over the accept, which only the real
            // listener of the claimed address ever received, so a mismatch
            // proves the datagram did not come from that listener. Refused
            // before any state (ack bookkeeping, liveness, ledgers) is touched.
            let now_tick = current_tick.lock().0;
            if !Self::session_gate_with_tick(&conn, header.packet_type, payload, Some(now_tick)) {
                let rejects = session_rejects.fetch_add(1, Ordering::Relaxed);
                if rejects.is_multiple_of(SESSION_REJECT_LOG_EVERY) {
                    warn!(
                        "session echo rejected for connection {connection_id} from {addr} \
                         (rejection no. {})",
                        rejects + 1
                    );
                }
                return Ok(());
            }

            let Some(packet_type) = PacketType::from_u8(header.packet_type) else {
                // The session gate already refused unknown values; keep the
                // invariant local so no future edit can dispatch on a raw u8.
                return Ok(());
            };
            // Stage I: the per-type PPS gate sits AFTER identity verification
            // and BEFORE any state mutation. A spoofed datagram cannot spend a
            // real client's allowance, and a legitimate burst is still bounded
            // per class instead of only by the global byte budget.
            if !conn.admit_packet_type(packet_type) {
                debug!(
                    "packet-type rate gate refused a {packet_type:?} from {addr} on connection {connection_id}"
                );
                return Ok(());
            }
            emit_event(
                event_sender,
                dropped_events,
                ServerEvent::PacketReceived {
                    connection_id,
                    packet_type,
                },
            );

            // Bug №215: the outcome carries both the reply packets and the
            // reliable-arrival verdict the dispatch below needs.
            // Stage I: a Fragment is deferred until its CARRIED message has
            // passed the session gate. Calling handle_packet here used to
            // update liveness, both ack fields and the reliable ledgers from
            // a carrier whose nested session had not been checked at all.
            let outcome = if packet_type == PacketType::Fragment {
                None
            } else {
                let handled = conn.handle_packet(header, payload)?;
                for packet in &handled.outgoing {
                    Self::send_packet(
                        socket,
                        &conn,
                        packet,
                        bandwidth,
                        limit_enabled,
                        auth,
                        event_sender,
                        dropped_events,
                    )
                    .await
                    .map(|_| ())?;
                }
                Some(handled)
            };

            match PacketType::from_u8(header.packet_type) {
                Some(PacketType::Input) => {
                    if let Ok(input) = deserialize_limited::<InputPacket>(payload) {
                        emit_event(
                            event_sender,
                            dropped_events,
                            ServerEvent::ClientInput {
                                connection_id,
                                input,
                            },
                        );
                    }
                }
                Some(PacketType::Command) => {
                    // Bug №215: only a genuinely NEW reliable datagram applies.
                    // A retransmitted Command arrives because our answer ack
                    // was lost — executing it twice would be manifestly worse
                    // than the answer's delay, which the ledger (№215) now
                    // bounds instead of forever.
                    if outcome.as_ref().and_then(|o| o.reliable_arrival)
                        != Some(ReliableArrival::New)
                    {
                        return Ok(());
                    }
                    if let Ok(command) = deserialize_limited::<CommandPacket>(payload) {
                        // Stage II: the datagram-level ledger cannot see two
                        // different datagrams carrying the same `command_id`,
                        // and a flood of tiny commands was not capped by any
                        // byte budget. The per-connection gate covers both.
                        let admission = conn.admit_command(command.command_id);
                        if let Some(reason) = admission.rejection_reason() {
                            send_command_rejection(
                                socket,
                                &conn,
                                bandwidth,
                                limit_enabled,
                                auth,
                                event_sender,
                                dropped_events,
                                command.command_id,
                                reason,
                            )
                            .await?;
                        } else {
                            emit_event(
                                event_sender,
                                dropped_events,
                                ServerEvent::ClientCommand {
                                    connection_id,
                                    command,
                                },
                            );
                        }
                    }
                }
                Some(PacketType::Connect) => {
                    // Duplicate Connect: our Accept never made it back.
                    // Registration is keyed by addr, so re-sending is idempotent.
                    // Bug №176: a repeat Connect must still be version-checked —
                    // it is a fresh ConnectPacket, and accepting a mismatched
                    // build here would admit it after the first pass.
                    match deserialize_limited::<ConnectPacket>(payload) {
                        Ok(connect) if connect.protocol_version != PROTOCOL_VERSION => {
                            let reject = ConnectRejectPacket {
                                reason: ConnectRejectReason::VersionMismatch,
                            };
                            let header = PacketHeader::new(
                                PacketType::ConnectReject,
                                ChannelType::ReliableOrdered,
                                0,
                                0,
                                0,
                                0,
                            );
                            let packet_data = serialize_packet(&reject, header)?;
                            send_reject(socket, addr, &packet_data, auth, bandwidth).await?;
                            return Ok(());
                        }
                        _ => {}
                    }
                    let accept = {
                        let tick = current_tick.lock().value();
                        let time = *server_time.lock();
                        conn.send_connect_accept(tick, time, match_id)
                    };
                    if let Some(accept) = accept {
                        Self::send_packet(
                            socket,
                            &conn,
                            &accept,
                            bandwidth,
                            limit_enabled,
                            auth,
                            event_sender,
                            dropped_events,
                        )
                        .await
                        .map(|_| ())?;
                    }
                    // Bug №698: the world, right after the accept and before
                    // any snapshot. The client cannot draw a world it was
                    // never told about, and a snapshot that arrives first
                    // would put entities in a void the client has no
                    // description of.
                    // Stage I: the map keeps its retry cooldown so a reconnect
                    // storm cannot become a bandwidth amplifier. Stage III /
                    // 6.4: weather is a few bytes and MUST be repeated on this
                    // accept retry — the client stops retransmitting once it
                    // sees the Accept, so a lost weather datagram is otherwise
                    // permanent.
                    let _ = Self::send_world_description(
                        socket,
                        &conn,
                        bandwidth,
                        limit_enabled,
                        auth,
                        event_sender,
                        dropped_events,
                        world_description,
                        weather,
                    )
                    .await;
                }
                Some(PacketType::Fragment) => {
                    // Stage I: the carrier's declared type was already limited
                    // by the session gate; re-read it here to identify the
                    // group whose budget must be returned on a nested reject.
                    let Some((declared, msg_id)) = fragment_origin(payload) else {
                        return Ok(());
                    };
                    if !is_client_fragmentable_packet_type(declared) {
                        return Ok(());
                    }
                    if let Some((orig_type, bytes)) = conn.reassemble_fragment(payload) {
                        // The outer Fragment passed the gate for its own
                        // session; the carried message carries its own echo.
                        // Verify it BEFORE handle_packet mutates liveness,
                        // ack fields or the reliable ledgers.
                        let now_tick = current_tick.lock().0;
                        if !Self::session_gate_with_tick(
                            &conn,
                            orig_type as u8,
                            &bytes,
                            Some(now_tick),
                        ) {
                            session_rejects.fetch_add(1, Ordering::Relaxed);
                            conn.discard_fragment_group(orig_type, msg_id);
                            return Ok(());
                        }
                        // The outer Fragment paid its own gate; the message it
                        // carried pays the gate of the type it actually is.
                        if !conn.admit_packet_type(orig_type) {
                            debug!(
                                "fragmented {orig_type:?} exceeded its per-type rate gate on connection {connection_id}"
                            );
                            return Ok(());
                        }
                        let fragment_outcome = conn.handle_packet(header, payload)?;
                        for packet in &fragment_outcome.outgoing {
                            Self::send_packet(
                                socket,
                                &conn,
                                packet,
                                bandwidth,
                                limit_enabled,
                                auth,
                                event_sender,
                                dropped_events,
                            )
                            .await
                            .map(|_| ())?;
                        }
                        match orig_type {
                            PacketType::Input => {
                                if let Ok(input) = deserialize_limited::<InputPacket>(&bytes) {
                                    emit_event(
                                        event_sender,
                                        dropped_events,
                                        ServerEvent::ClientInput {
                                            connection_id,
                                            input,
                                        },
                                    );
                                }
                            }
                            PacketType::Command => {
                                // Stage II: reassembly alone used to be enough
                                // to dispatch, so a retransmitted reliable
                                // fragment could apply a command twice.
                                if fragment_outcome.reliable_arrival != Some(ReliableArrival::New) {
                                    return Ok(());
                                }
                                if let Ok(command) = deserialize_limited::<CommandPacket>(&bytes) {
                                    let admission = conn.admit_command(command.command_id);
                                    if let Some(reason) = admission.rejection_reason() {
                                        send_command_rejection(
                                            socket,
                                            &conn,
                                            bandwidth,
                                            limit_enabled,
                                            auth,
                                            event_sender,
                                            dropped_events,
                                            command.command_id,
                                            reason,
                                        )
                                        .await?;
                                    } else {
                                        emit_event(
                                            event_sender,
                                            dropped_events,
                                            ServerEvent::ClientCommand {
                                                connection_id,
                                                command,
                                            },
                                        );
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
                Some(PacketType::ResyncRequest) => {
                    // Bug №267 (A): a stalled layer asks for an immediate
                    // resync. One bit per connection is enough; the snapshot
                    // pass consumes it on the next tick. Stage I: the request
                    // is quota-gated BEFORE any flag is set, so a client
                    // hammering valid packets cannot turn resync into a work
                    // amplifier.
                    if conn.admit_resync() {
                        apply_resync_request(&conn, payload);
                    } else {
                        debug!("resync request from {addr} exceeded its per-connection quota");
                    }
                }
                Some(PacketType::LayerSync) => {
                    // Bug №30 (B): the client's applied-layer report — the same
                    // numbers its own guard checked deltas against. The session
                    // echo has passed the gate; merge the report and install
                    // whatever pending send it confirms as the layer's new
                    // diff base.
                    apply_layer_sync_report(
                        &conn,
                        pending_confirms,
                        client_layers,
                        connection_id,
                        payload,
                    );
                }
                Some(PacketType::Disconnect) => {
                    // Bug №68: a client Disconnect used to fall into `_ => {}` —
                    // only `last_received` was refreshed (extending the timeout!)
                    // and the player slot stayed occupied until the 10 s sweep.
                    // Remove the connection right here, idempotently.
                    let reason = deserialize_limited::<DisconnectPacket>(payload)
                        .map(|d| d.reason)
                        .unwrap_or(DisconnectReason::ClientQuit);
                    if Self::remove_connection(
                        connection_by_addr,
                        connections,
                        pending_confirms,
                        client_layers,
                        connection_id,
                        addr,
                    ) {
                        emit_event(
                            event_sender,
                            dropped_events,
                            ServerEvent::ClientDisconnected {
                                connection_id,
                                reason,
                            },
                        );
                    }
                }
                _ => {}
            }
        }

        Ok(())
    }

    /// Bug №216: whether an inbound packet's session echo matches the
    /// connection its source address is bound to. Types a spoofed source
    /// could act through (Heartbeat, HeartbeatAck, Input, Command, and — bug
    /// №30 (B) — LayerSync, whose numbers become the server's confirmed diff
    /// bases) plus session-changing controls (Disconnect, ResyncRequest)
    /// must echo the session the server minted and delivered over the
    /// accept; every other type is ungated. A payload of a gated type that
    /// fails to deserialize is refused too — an unverifiable claim of
    /// identity is not an identity.
    #[cfg(test)]
    fn session_gate(conn: &Connection, packet_type: u8, payload: &[u8]) -> bool {
        Self::session_gate_with_tick(conn, packet_type, payload, None)
    }

    /// The live gate. `server_tick` is `None` only in unit tests that exercise
    /// the echo alone; the receive path always supplies the authoritative
    /// clock so a far-future tick cannot poison a watermark or a layer report.
    fn session_gate_with_tick(
        conn: &Connection,
        packet_type: u8,
        payload: &[u8],
        server_tick: Option<u64>,
    ) -> bool {
        // Stage I, step 2 before step 4: an unknown type or a type this side
        // never receives is not "ungated", it is refused outright.
        let Some(kind) = PacketType::from_u8(packet_type) else {
            return false;
        };
        if !is_client_to_server_packet(kind) {
            return false;
        }
        let expected = conn.session();
        // Stage I: one rule for every gated packet. A connection without a
        // minted session has no echo that can prove anything, regardless of
        // the packet type.
        if expected == crate::connection::SESSION_UNSET {
            return false;
        }
        match kind {
            PacketType::Heartbeat | PacketType::HeartbeatAck => {
                deserialize_limited::<HeartbeatPacket>(payload).is_ok_and(|p| p.session == expected)
            }
            PacketType::Input => deserialize_limited::<InputPacket>(payload).is_ok_and(|p| {
                p.session == expected
                    && server_tick
                        .is_none_or(|now| tick_within_future(p.tick, now, MAX_INPUT_FUTURE_TICKS))
            }),
            PacketType::Command => {
                deserialize_limited::<CommandPacket>(payload).is_ok_and(|p| p.session == expected)
            }
            // Bug №30 (B): the applied report turns into the confirmed base
            // of every layer — it gates exactly like the rest of the set.
            PacketType::LayerSync => {
                deserialize_limited::<LayerSyncPacket>(payload).is_ok_and(|p| {
                    p.session == expected
                        && server_tick.is_none_or(|now| {
                            applied_ticks_within_future(
                                &p.applied,
                                now,
                                MAX_LAYER_SYNC_FUTURE_TICKS,
                            )
                        })
                })
            }
            // Session-changing controls must not be spoofable by source address.
            PacketType::Disconnect => deserialize_limited::<DisconnectPacket>(payload)
                .is_ok_and(|p| p.session == expected),
            PacketType::ResyncRequest => deserialize_limited::<ResyncRequestPacket>(payload)
                .is_ok_and(|p| p.session == expected),
            // Stage I: Fragment carries a client-authored payload, not a
            // blanket exemption. The declared type must be one a client may
            // actually send; the reassembled message is gated again with its
            // own session echo before it is dispatched.
            PacketType::Fragment => fragment_origin(payload)
                .is_some_and(|(origin, _)| is_client_fragmentable_packet_type(origin)),
            _ => false,
        }
    }

    /// Stage I: the static world is part of a complete handshake answer. The
    /// initial admission and a retry after a lost ConnectAccept both go
    /// through here, so a client never has to guess the map it spawned into.
    /// Stage III / 6.4: weather leaves through the same door, but on its own
    /// terms — the map's resend cooldown must never suppress it.
    #[allow(clippy::too_many_arguments)]
    async fn send_world_description(
        socket: &Arc<UdpSocket>,
        conn: &Arc<Connection>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        world_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: weather rides the accept door as its own datagram.
        // Every retry sends it again; a lost copy cannot be recovered later by
        // the client, which stops retransmitting once it sees the Accept.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
    ) -> anyhow::Result<()> {
        // Snapshot first so the parking_lot guard is gone before any await:
        // the receive loop is a `tokio::spawn` future and must stay `Send`.
        let weather_snapshot = *weather.read();
        if conn.admit_map_description(Instant::now()) {
            let description = world_description.read().clone();
            if let Some(description) = description {
                for packet in conn.send_map_description(&description) {
                    Self::send_packet(
                        socket,
                        conn,
                        &packet,
                        bandwidth,
                        limit_enabled,
                        auth,
                        event_sender,
                        dropped_events,
                    )
                    .await
                    .map(|_| ())?;
                }
                conn.note_map_description_sent();
            }
        }
        // Weather goes out even when the map is on cooldown or there is no map
        // to describe: a match in open water still has one shared storm.
        if let Some(weather) = weather_snapshot {
            for packet in conn.send_weather(&weather) {
                Self::send_packet(
                    socket,
                    conn,
                    &packet,
                    bandwidth,
                    limit_enabled,
                    auth,
                    event_sender,
                    dropped_events,
                )
                .await
                .map(|_| ())?;
            }
        }
        Ok(())
    }

    /// Bug №216: the admission proper, run only after ConnectConfirm proved
    /// the claimed address actually listens. Extracted from the old
    /// unknown-addr Connect path so the challenge handshake can call it; the
    /// body is the registration, the ClientConnected event, the accept
    /// (which carries the session the client will echo from now on) and the
    /// static world description.
    #[allow(clippy::too_many_arguments)]
    async fn admit_connection(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        next_id: &Arc<Mutex<u32>>,
        config: &ServerConfig,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        current_tick: &Arc<Mutex<Tick>>,
        server_time: &Arc<Mutex<f64>>,
        match_id: Uuid,
        world_description: &Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
        // Stage III / 6.4: forwarded to the accept-time send above.
        weather: &Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
        // Bug №749: the address claim retires whichever session the maps
        // still believed belonged here — the eviction needs the rings the
        // replaced session owned too.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        // Stage I: the shared fragment budget every admitted peer draws from.
        fragment_budget: &Arc<FragmentBudget>,
        // The claimed identity, already version-checked at the challenge
        // stage. Kept on the signature so the admit path stays reviewable
        // as "this connect packet became this connection" — the game layer
        // consumes the player name through the `ClientConnected` event.
        connect: ConnectPacket,
        addr: SocketAddr,
    ) -> anyhow::Result<()> {
        // Bug №27: the cap check and the registration run under one
        // write lock, so a concurrent Connect cannot slip between the
        // len check and the insert (TOCTOU in the old read-then-write).
        let admitted: Option<(u32, Arc<Connection>)> = {
            let mut conns = connections.write();
            if conns.len() >= config.max_connections {
                None
            } else {
                let id = {
                    let mut id_gen = next_id.lock();
                    let id = *id_gen;
                    *id_gen = id_gen.wrapping_add(1);
                    if *id_gen == 0 {
                        *id_gen = 1;
                    }
                    id
                };

                // Bug №176: hand each connection its own send budget
                // instead of sharing one server-wide bucket.
                let conn_config = ConnectionConfig {
                    max_bandwidth_bps: config.max_bandwidth_bps,
                    bandwidth_window: config.bandwidth_window,
                    ..config.connection_config.clone()
                };
                let conn = Connection::new_with_fragment_budget(
                    id,
                    addr,
                    conn_config,
                    fragment_budget.clone(),
                );
                conn.set_state(ConnectionState::Connected);
                let conn_arc = Arc::new(conn);
                conns.insert(id, conn_arc.clone());
                Some((id, conn_arc))
            }
        };

        let Some((id, conn_arc)) = admitted else {
            let reject = ConnectRejectPacket {
                reason: ConnectRejectReason::ServerFull,
            };
            let header = PacketHeader::new(
                PacketType::ConnectReject,
                ChannelType::ReliableOrdered,
                0,
                0,
                0,
                0,
            );
            let packet_data = serialize_packet(&reject, header)?;
            send_reject(socket, addr, &packet_data, auth, bandwidth).await?;
            return Ok(());
        };

        // Bug №749: the address's honest listener answered this address's
        // challenge, so it owns the address now. Whoever the maps still
        // believed belonged here — the zombie of a client that died without a
        // disconnect — is retired with real cleanup and ONE timeout event,
        // which despawns the leftover exactly the way the sweep would have
        // once the zombie's own liveness ran out.
        let replaced = Self::claim_addr_and_evict_replaced_session(
            connections,
            connection_by_addr,
            pending_confirms,
            client_layers,
            event_sender,
            dropped_events,
            addr,
            id,
        );
        if let Some(old_id) = replaced {
            info!(
                "connection {old_id} at {addr} was replaced by a fresh handshake \
                 (the client re-bound to a port the server still believed alive)"
            );
        }

        let accept = {
            let tick = current_tick.lock().value();
            let time = *server_time.lock();
            conn_arc.send_connect_accept(tick, time, match_id)
        };

        emit_event(
            event_sender,
            dropped_events,
            ServerEvent::ClientConnected {
                connection_id: id,
                addr,
                player_name: connect.player_name,
            },
        );

        if let Some(accept) = accept {
            Self::send_packet(
                socket,
                &conn_arc,
                &accept,
                bandwidth,
                limit_enabled,
                auth,
                event_sender,
                dropped_events,
            )
            .await
            .map(|_| ())?;
        }

        // Bug №698: the world, right after the accept and before any
        // snapshot — the №698 order, moved here from the packet-type arm,
        // because a confirmed connect no longer travels as a Connect packet
        // and would never pass that arm again.
        Self::send_world_description(
            socket,
            &conn_arc,
            bandwidth,
            limit_enabled,
            auth,
            event_sender,
            dropped_events,
            world_description,
            weather,
        )
        .await?;

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_packet(
        socket: &Arc<UdpSocket>,
        conn: &Connection,
        packet: &OutgoingPacket,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) -> anyhow::Result<bool> {
        // Bug №700: the wire now also carries the auth block on EVERY
        // datagram, so the MTU guard and the limiter both count it.
        let total_size = crate::auth::AUTH_WIRE_LEN + HEADER_SIZE + packet.payload.len();
        // Bug №30: the MTU comes from the connection's own config — the same
        // value the packet builders fragment against — not a stray constant.
        let max = conn.config.max_packet_size;
        if total_size > max {
            return Err(anyhow::anyhow!(
                "Packet too large: {} > {}",
                total_size,
                max
            ));
        }
        // Bug �39: the limiter gates the wire.
        // Bug �917: do not sleep inside send loop on Admission::Retry; that
        // stalls heartbeats/retransmits/other connections. Return Ok(false)
        // (not sent now). Ledger-tracked reliable packets are retried by the
        // retransmit pass; unreliable traffic is superseded by newer updates.
        // Bug �901: critical control packets (acks/heartbeats/accept) bypass
        // bandwidth admission so snapshot bursts cannot starve connection
        // liveness and command completion.
        if limit_enabled {
            match conn
                .bandwidth_limiter()
                .admit(total_size, is_reliable_channel(packet.header.channel))
            {
                Admission::Send => {}
                Admission::Drop | Admission::Retry(_) => {
                    if !is_critical_control_packet(packet.header.packet_type) {
                        debug!(
                            "bandwidth admit refused for conn {} channel {} ({} B)",
                            conn.id, packet.header.channel, total_size
                        );
                        return Ok(false);
                    }
                }
            }
        }

        let mut buffer = Vec::with_capacity(total_size);
        // Bug №700: the packet bytes are built first, then the auth block
        // rides in front — this is the one production seal for connected
        // sends. Stage I: the counter is shared with the handshake path, so
        // Challenge seq 1 is followed by ConnectAccept seq 2 rather than
        // another 1 that the client would reject as a replay.
        // Bug №732: the header is the hand-rolled fixed 24-byte codec
        // (`PacketHeader::to_wire`); nothing here can fail, no `?` needed.
        let mut packet_bytes = packet.header.to_wire();
        packet_bytes.extend_from_slice(&packet.payload);
        let seq = next_out_seq(auth, conn.addr);
        let mac = auth.mac();
        crate::auth::seal_mac(
            mac.as_deref(),
            crate::auth::Direction::ServerToClient,
            seq,
            &packet_bytes,
            &mut buffer,
        );

        socket.send_to(&buffer, conn.addr).await?;
        bandwidth.record_sent(total_size);
        if let Some(packet_type) = PacketType::from_u8(packet.header.packet_type) {
            emit_event(
                event_sender,
                dropped_events,
                ServerEvent::PacketSent {
                    connection_id: conn.id,
                    packet_type,
                    bytes: total_size,
                },
            );
        }
        Ok(true)
    }

    fn start_send_loop(&self) {
        let socket = self.socket.clone();
        let connections = self.connections.clone();
        let connection_by_addr = self.connection_by_addr.clone();
        let client_layers = self.client_layers.clone();
        // Bug №30 (B): the pass queues pending confirms and reads the live
        // diff anchor (the newest queued send) from here.
        let pending_confirms = self.pending_confirms.clone();
        let snapshot_buffer = self.snapshot_buffer.clone();
        // Bug №266: counted so the publication rate is measurable, not assumed.
        let snapshot_rounds = self.snapshot_rounds.clone();
        let snapshot_packets = self.snapshot_packets.clone();
        let delta_cache_hits = self.delta_cache_hits.clone();
        let delta_cache_misses = self.delta_cache_misses.clone();
        let flush_send_failures = self.flush_send_failures.clone();
        // Bug №175: shared per-layer send counter.
        let sent_deltas_by_layer = self.sent_deltas_by_layer.clone();
        let delta_compressor = self.delta_compressor.clone();
        let interest_manager = self.interest_manager.clone();
        let bandwidth_tracker = self.bandwidth_tracker.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        let auth = self.wire_auth.clone();
        // Stage I: the timer-driven sweep and the receive loop share these
        // handles — including the ONE connect sweep clock. The same instant is
        // advanced by whichever loop sweeps first, so the other never skips a
        // stale-table pass while it is busy.
        let connect_limits = self.connect_limits.clone();
        let connect_swept = self.connect_swept.clone();
        let peer_replay = self.peer_replay.clone();
        let event_sender = self.event_sender.clone();
        let running = self.running.clone();
        // Bug №710: the join admission queue travels with the send loop; the
        // queue is shared with nothing else, so round N+1 continues round N's
        // line instead of restarting it.
        let first_full_queue = self.first_full_queue.clone();
        let first_fulls_built = self.first_fulls_built.clone();
        // Bug №216: challenge cells expire through the same sweep pass the
        // timeouts run.
        let pending_challenges = self.pending_challenges.clone();
        // Bug №613: as in the receive loop, the drop counter goes with the
        // sender into the task.
        let dropped_events = self.dropped_events.clone();
        let current_tick = self.current_tick.clone();
        let server_time = self.server_time.clone();
        let tick_rate = self.tick_rate;

        let handle = tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(Duration::from_millis(1000 / tick_rate as u64));
            // Bug №268: this loop no longer owns a tick counter. It reads the
            // tick the simulation published and stamps every packet with it, so
            // a client is never told the world advanced past the state it was
            // actually built from.
            //
            // Snapshot work is skipped when the simulation has not reached a
            // new tick. That is the honest behaviour and it is also the cheap
            // one: the world did not move, so there is nothing new to say, and
            // re-sending the same tick would burn the tick budget saying so.
            // The wall-clock cadence is unchanged, so per-layer rates measured
            // in ticks (`LAYER_INTERVAL_TICKS`) still hold: when the simulation
            // keeps up, consecutive rounds differ by one tick and layer 0 still
            // goes out every second tick; when it falls behind, every round is
            // a fresh tick and the layers publish at whatever the simulation
            // actually achieved. Heartbeats and timeout reaping are NOT part of
            // that skip — see the notes at their call sites.
            //
            // Bug #267 follow-up (REVERTED): setting MissedTickBehavior::Delay
            // here to clamp runaway publish rounds regressed the healthy 50-bot
            // case from 18.5 to 0.82 Hz applied — the multi-round behaviour
            // (rounds_per_tick 4-5.5 under flood) is a symptom of the connect
            // storm, not its cause; throttling it starves clients even when the
            // loop can keep up. Left at the default Burst. Skipping unchanged
            // ticks is not that throttle: it removes rounds that carried no new
            // state in the first place. The real cost during the flood is
            // sim+sync 126-144ms with only 13-73 players registered: connect
            // handling / interest / event drain, not network serialization.
            // Queue: make Connect admission and the first-full per client cheap
            // and staggered so 200 joins do not dominate the tick budget.
            //
            // Bug #903: tick pacing remains Burst here by product/perf decision;
            // changing MissedTickBehavior needs measured evidence that it does
            // not regress healthy-client apply rate. Resync pacing is bounded by
            // LAYER_RESYNC_TICKS, the confirm self-shield, and lag-forced resync
            // (2x resync threshold) — any tighter pacing is a product decision.
            let mut last_published: Option<Tick> = None;
            let mut peer_replay_swept = Instant::now();
            // Timeout reaping is wall-clock work, not simulation work: it must
            // keep running at ~1 Hz even when the simulation is far behind.
            // Bug №268: this used to be derived from the tick counter, so a slow
            // simulation silently stopped reaping dead connections.
            let mut rounds: u64 = 0;

            while *running.lock() {
                interval.tick().await;
                rounds += 1;

                // Bug №28: reap silent connections once a second so dead
                // clients stop consuming snapshots, interest and ids.
                //
                // Bug №268: this runs BEFORE the unchanged-tick skip on
                // purpose. Reaping is wall-clock work — a connection that has
                // stopped answering is dead whether or not the world moved —
                // so it must not be tied to the simulation keeping up. Sitting
                // after the skip, a lagging simulation would also stop
                // reaping, and dead clients would keep consuming interest and
                // snapshot work forever, which is the exact leak the sweep
                // exists to prevent.
                if rounds.is_multiple_of(tick_rate as u64) {
                    Self::sweep_periodic_tables(
                        &connect_limits,
                        &connect_swept,
                        &peer_replay,
                        &mut peer_replay_swept,
                        &auth,
                        &connections,
                    );
                    Self::sweep_timeouts(
                        &connections,
                        &connection_by_addr,
                        &pending_confirms,
                        &client_layers,
                        &event_sender,
                        &dropped_events,
                        &pending_challenges,
                    );
                }

                // Bug №905: send urgent control traffic before heavy snapshot flush.
                // Heartbeats are liveness, not state. Bug №268: this used to
                // sit behind the snapshot work, so skipping a round also
                // skipped the heartbeat — and since the timeout sweep runs
                // unconditionally, a lagging simulation would have made every
                // connected client look dead and reaped it. The two must be
                // independent: the world can stand still while the server
                // still has to prove it is there.
                Self::send_heartbeats(
                    &socket,
                    &connections,
                    &bandwidth_tracker,
                    limit_enabled,
                    &auth,
                    &flush_send_failures,
                    &event_sender,
                    &dropped_events,
                )
                .await;

                // Bug №215: retransmit pass immediately after the heartbeat
                // pass. Wall-clock work next to wall-clock work; neither is
                // part of the unchanged-tick skip above.
                Self::send_retransmits(
                    &socket,
                    &connections,
                    &bandwidth_tracker,
                    limit_enabled,
                    &auth,
                    &flush_send_failures,
                    &event_sender,
                    &dropped_events,
                )
                .await;

                let tick = *current_tick.lock();
                if last_published != Some(tick) {
                    last_published = Some(tick);
                    let time = *server_time.lock();

                    let snapshot = Arc::new(Self::build_snapshot(tick, time, &interest_manager));
                    // Bug #868: write the shared snapshot into the ring and pass the
                    // same Arc to the send path, avoiding an extra ring read-back.
                    snapshot_buffer.write_arc(snapshot.clone());
                    snapshot_rounds.fetch_add(1, Ordering::Relaxed);

                    Self::send_snapshots(
                        &socket,
                        &connections,
                        &client_layers,
                        &pending_confirms,
                        snapshot,
                        &delta_compressor,
                        &interest_manager,
                        &bandwidth_tracker,
                        limit_enabled,
                        tick,
                        &snapshot_packets,
                        &delta_cache_hits,
                        &delta_cache_misses,
                        &flush_send_failures,
                        &sent_deltas_by_layer,
                        &auth,
                        &first_full_queue,
                        &first_fulls_built,
                        &event_sender,
                        &dropped_events,
                    )
                    .await;
                }
            }
        });

        *self.send_handle.lock() = Some(handle);
    }

    /// Stage I: the once-a-second sweep for the tables that used to be cleaned
    /// only when a new entry arrived. A slow, quiet spray could keep stale rows
    /// resident indefinitely; this pass runs on wall-clock time, not on traffic.
    fn sweep_periodic_tables(
        connect_limits: &Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
        connect_swept: &Mutex<Instant>,
        peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
        peer_replay_swept: &mut Instant,
        auth: &WireAuth,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    ) {
        let now = Instant::now();
        {
            let mut limits = connect_limits.lock();
            let mut swept = connect_swept.lock();
            Self::sweep_connect_limits(&mut limits, &mut swept, now);
        }
        {
            let mut windows = peer_replay.lock();
            sweep_address_table(&mut windows, peer_replay_swept, now);
        }
        {
            let mut out_seq = auth.out_seq.lock();
            let mut swept = auth.out_seq_swept.lock();
            sweep_address_table(&mut out_seq, &mut swept, now);
        }
        // Half-finished client messages expire even when no further fragment
        // of them ever arrives, returning their charged bytes to the shared
        // assembler budget.
        for conn in connections.read().values() {
            conn.sweep_fragments();
        }
    }

    /// Remove every connection that stopped answering (bug №28). Removal and
    /// event emission go through one helper so each timeout is reported
    /// exactly once even if a manual disconnect races it (bug №32).
    fn sweep_timeouts(
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        // Bug №30 (B): the sweep deletes the rings of the connections it reaps,
        // where the delta compressor's remove_client used to sit.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        event_sender: &EventSink,
        // Bug №613: the bounded event queue drops what it cannot hold, and
        // this is where that drop is counted.
        dropped_events: &AtomicU64,
        // Bug №216: the challenge pass rides the same once-a-second sweep.
        pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
    ) {
        // Bug №216: challenges whose address never came back — expired, or
        // never honest — go with the once-a-second pass. The table only
        // grows through Connect-spam otherwise, so the sweep is what makes
        // the challenge memory bounded in reality, not just by its CAP.
        pending_challenges.write().retain(|addr, pending| {
            let keep = pending.since.elapsed() <= CHALLENGE_TTL;
            if !keep {
                debug!("challenge for {addr} expired unanswered");
            }
            keep
        });
        let timed_out: Vec<(u32, SocketAddr)> = {
            let conns = connections.read();
            conns
                .iter()
                .filter(|(_, conn)| conn.is_timed_out())
                .map(|(id, conn)| (*id, conn.addr))
                .collect()
        };
        // Bug №219: Connected, but the game layer never registered the
        // player (failed spawn, entity cap, a forgotten add_player
        // registration). The snapshot gate keeps every state byte back in
        // exactly this state, so the client sits on a silent socket for the
        // whole session unless this pass ends it.
        let unregistered: Vec<(u32, SocketAddr)> = {
            let conns = connections.read();
            let layers = client_layers.read();
            conns
                .iter()
                .filter(|(_, conn)| {
                    conn.state() == ConnectionState::Connected
                        && !layers.contains_key(&conn.id)
                        && conn.age_connected() >= PLAYER_WAIT_TIMEOUT
                })
                .map(|(id, conn)| (*id, conn.addr))
                .collect()
        };
        // Bug №786 (this pass was introduced under the canceled warnings
        // registry, which called it №272 — .DOC/BUGS.md's №272 is an unrelated
        // render defect): this sweep runs once a second, so it is also where
        // the per-connection reliable-window overflow gets reported — in bulk,
        // once per connection, instead of once per dropped entry.
        //
        // Bug №786, the two fixes on top of that shape: (1) the pass used to
        // read the CUMULATIVE counter with `since = 0`, so after the first
        // aged-out entry the same total was re-warned every second for the
        // rest of the session — 228 lines for one acceptance client; the
        // per-connection report mark makes each second's line carry only NEW
        // drops. (2) the message claimed "no retransmit layer exists, so these
        // were never recoverable" — stale since №215 (2026-10-20): the
        // reliable send ledger retransmits lost packets independently of this
        // bounded mirror queue (bug №14), which is GC bookkeeping, not the
        // delivery truth. A non-zero delta repeated every second is now the
        // signal the line is for: the peer's acks have stopped arriving.
        {
            let conns = connections.read();
            let mut dropped_total = 0u64;
            let mut worst: Option<(u32, u64)> = None;
            for (id, conn) in conns.iter() {
                let drops = conn.pending_ack_drops_unreported();
                if drops > 0 {
                    dropped_total += drops;
                    if worst.is_none_or(|(_, d)| drops > d) {
                        worst = Some((*id, drops));
                    }
                }
            }
            if let Some((id, _)) = worst {
                warn!(
                    "reliable windows: {dropped_total} pending-ack entries aged out in the \
                     last second across {} connections (worst: conn {id}); the reliable \
                     send ledger retransmits independently of this mirror (bugs №14, №215)",
                    conns.len(),
                );
            }
        }
        for (id, addr) in timed_out {
            if Self::remove_connection(
                connection_by_addr,
                connections,
                pending_confirms,
                client_layers,
                id,
                addr,
            ) {
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientDisconnected {
                        connection_id: id,
                        reason: DisconnectReason::Timeout,
                    },
                );
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientTimeout { connection_id: id },
                );
            }
        }
        for (id, addr) in unregistered {
            warn!(
                "connection {id}: player never registered within {PLAYER_WAIT_TIMEOUT:?}; \
                 disconnecting (the layer gate holds all state until has_player turns \
                 true — bug №219)"
            );
            // Same one-shot helper as the timeout sweep (bug №32): the removal
            // either happens here exactly once, or never because a manual
            // disconnect raced it.
            if Self::remove_connection(
                connection_by_addr,
                connections,
                pending_confirms,
                client_layers,
                id,
                addr,
            ) {
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::Error {
                        connection_id: Some(id),
                        error: format!("player never registered within {PLAYER_WAIT_TIMEOUT:?}"),
                    },
                );
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientDisconnected {
                        connection_id: id,
                        reason: DisconnectReason::Timeout,
                    },
                );
                emit_event(
                    event_sender,
                    dropped_events,
                    ServerEvent::ClientTimeout { connection_id: id },
                );
            }
        }
    }

    /// Erase a connection from every table. Returns true if it was present —
    /// callers emit disconnect events only then, so a timeout racing a manual
    /// disconnect cannot double-report (bug №32).
    fn remove_connection(
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        // Bug №30 (B): the pending rings die with their client — a reconnect
        // must not inherit sends queued for a predecessor. Takes the spot the
        // stateless delta compressor's remove_client used to hold.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        connection_id: u32,
        addr: SocketAddr,
    ) -> bool {
        let removed = connections.write().remove(&connection_id);
        // Bug №929: only remove addr mapping if it still belongs to this
        // connection. A reconnect/admit may have claimed the same addr for a
        // new connection id; unconditional remove would ghost the new session.
        {
            let mut by_addr = connection_by_addr.write();
            if by_addr.get(&addr) == Some(&connection_id) {
                by_addr.remove(&addr);
            }
        }
        pending_confirms.lock().remove(&connection_id);
        client_layers.write().remove(&connection_id);
        removed.is_some()
    }

    /// Bug №749: claim the address for a fresh connection and retire whoever
    /// the maps still believed belonged there. A client that dies without a
    /// disconnect leaves its session until the timeout sweep runs; when a
    /// re-connecting client (re-bound to the same UDP port) answers that
    /// address's challenge, its new session must not inherit the zombie's
    /// rows — and the zombie's leftover must reach the game layer through the
    /// same event the sweep itself would have raised, so `players` is
    /// despawned by one path only.
    // The shared maps and event plumbing stay explicit, like send_snapshots
    // above, keeping each lock's borrow scope narrow at its use sites.
    #[allow(clippy::too_many_arguments)]
    fn claim_addr_and_evict_replaced_session(
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
        addr: SocketAddr,
        new_id: u32,
    ) -> Option<u32> {
        let old_id = connection_by_addr.write().insert(addr, new_id)?;
        connections.write().remove(&old_id);
        pending_confirms.lock().remove(&old_id);
        client_layers.write().remove(&old_id);
        emit_event(
            event_sender,
            dropped_events,
            ServerEvent::ClientTimeout {
                connection_id: old_id,
            },
        );
        Some(old_id)
    }

    fn build_snapshot(tick: Tick, time: f64, interest_manager: &Arc<InterestManager>) -> Snapshot {
        // Bug #868: build snapshot records directly from grid refs under read
        // locks, avoiding intermediate Vec<Entity> clones from get_* methods.
        // The snapshot content is still rebuilt every tick; this removes the
        // extra domain-entity clone+allocation pass per entity type.
        let (ship_count, station_count, player_count, compartment_count, projectile_count) =
            interest_manager.snapshot_entity_counts();
        let mut entities =
            Vec::with_capacity(ship_count + station_count + player_count + compartment_count);
        let mut projectiles = Vec::with_capacity(projectile_count);

        interest_manager.for_each_ship(|ship| {
            entities.push(EntitySnapshot::from(ship));
        });
        interest_manager.for_each_station(|station| {
            entities.push(EntitySnapshot::from(station));
        });
        interest_manager.for_each_player(|player| {
            entities.push(EntitySnapshot::from(player));
        });
        interest_manager.for_each_compartment(|compartment| {
            entities.push(EntitySnapshot::from(compartment));
        });
        interest_manager.for_each_projectile(|projectile| {
            projectiles.push(ProjectileSnapshot::from(projectile));
        });

        Snapshot {
            tick,
            time,
            entities,
            projectiles,
            events: Vec::new(),
        }
    }

    // Bug #818: strong content fingerprint for per-round delta cache key.
    // Hashes fields that affect delta serialization; avoids storing/comparing snapshot vecs.
    fn hash_delta_content(
        base_entities: &[EntitySnapshot],
        base_projectiles: &[ProjectileSnapshot],
        cur_entities: &[EntitySnapshot],
        cur_projectiles: &[ProjectileSnapshot],
    ) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        fn hash_vec3(h: &mut impl Hasher, v: &rfs_core::math::Vec3f) {
            v.x.to_bits().hash(h);
            v.y.to_bits().hash(h);
            v.z.to_bits().hash(h);
        }
        fn hash_transform(h: &mut impl Hasher, t: &rfs_core::math::Transform) {
            hash_vec3(h, &t.position);
            t.rotation.x.to_bits().hash(h);
            t.rotation.y.to_bits().hash(h);
            t.rotation.z.to_bits().hash(h);
            t.rotation.w.to_bits().hash(h);
            hash_vec3(h, &t.scale);
        }
        fn hash_entity(h: &mut impl Hasher, e: &EntitySnapshot) {
            e.entity_id.hash(h);
            std::mem::discriminant(&e.entity_type).hash(h);
            hash_transform(h, &e.transform);
            hash_vec3(h, &e.velocity);
            hash_vec3(h, &e.angular_velocity);
            e.health.to_bits().hash(h);
            e.max_health.to_bits().hash(h);
            e.flags.bits().hash(h);
            if let Some(s) = &e.ship_data {
                1u8.hash(h);
                s.ship_class_id.hash(h);
                s.compartments.len().hash(h);
                for c in &s.compartments {
                    c.compartment_id.hash(h);
                    c.water_level.to_bits().hash(h);
                    c.max_water_level.to_bits().hash(h);
                    c.is_sealed.hash(h);
                    c.is_breached.hash(h);
                    c.fire_intensity.to_bits().hash(h);
                    c.pump_active.hash(h);
                    c.connected_compartments.len().hash(h);
                    for id in c.connected_compartments.iter() {
                        id.hash(h);
                    }
                }
                s.stations.len().hash(h);
                for id in &s.stations {
                    id.hash(h);
                }
                s.fuel.to_bits().hash(h);
                s.max_fuel.to_bits().hash(h);
                s.speed.to_bits().hash(h);
                s.max_speed.to_bits().hash(h);
                s.heading.to_bits().hash(h);
                s.rudder_angle.to_bits().hash(h);
                s.throttle.to_bits().hash(h);
                if let Some(hit) = &s.last_hit {
                    1u8.hash(h);
                    hit.hit_tick.hash(h);
                    hash_vec3(h, &hit.position);
                    hash_vec3(h, &hit.normal);
                    hit.compartment.hash(h);
                    hit.damage.to_bits().hash(h);
                } else {
                    0u8.hash(h);
                }
            } else {
                0u8.hash(h);
            }
            if let Some(s) = &e.station_data {
                1u8.hash(h);
                std::mem::discriminant(&s.station_type).hash(h);
                s.occupant.hash(h);
                s.yaw.to_bits().hash(h);
                s.pitch.to_bits().hash(h);
                s.reload_progress.to_bits().hash(h);
                s.ammo_type.hash(h);
                s.ammo_count.hash(h);
                s.max_ammo.hash(h);
                s.health.to_bits().hash(h);
                s.max_health.to_bits().hash(h);
                s.cooldown.to_bits().hash(h);
                s.max_cooldown.to_bits().hash(h);
                s.is_operational.hash(h);
            } else {
                0u8.hash(h);
            }
            if let Some(p) = &e.player_data {
                1u8.hash(h);
                p.player_id.hash(h);
                p.name.hash(h);
                p.team.hash(h);
                p.current_station.hash(h);
                p.current_ship.hash(h);
                std::mem::discriminant(&p.posture).hash(h);
                p.health.to_bits().hash(h);
                p.stamina.to_bits().hash(h);
            } else {
                0u8.hash(h);
            }
        }
        fn hash_projectile(h: &mut impl Hasher, p: &ProjectileSnapshot) {
            p.entity_id.hash(h);
            std::mem::discriminant(&p.projectile_type).hash(h);
            hash_vec3(h, &p.position);
            hash_vec3(h, &p.velocity);
            p.spawn_tick.hash(h);
            p.lifetime.to_bits().hash(h);
            p.owner.hash(h);
            p.damage.to_bits().hash(h);
            p.penetration.to_bits().hash(h);
        }

        base_entities.len().hash(&mut h);
        for e in base_entities {
            hash_entity(&mut h, e);
        }
        base_projectiles.len().hash(&mut h);
        for p in base_projectiles {
            hash_projectile(&mut h, p);
        }
        cur_entities.len().hash(&mut h);
        for e in cur_entities {
            hash_entity(&mut h, e);
        }
        cur_projectiles.len().hash(&mut h);
        for p in cur_projectiles {
            hash_projectile(&mut h, p);
        }
        h.finish()
    }

    // The per-connection shared state is passed explicitly rather than
    // bundled into a context struct, to keep the borrow scopes of the
    // individual locks narrow and obvious at each use site.
    #[allow(clippy::too_many_arguments)]
    async fn send_snapshots(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
        // Bug №30 (B): the rings the pass queues into and reads the live diff
        // anchor (the newest queued send) from, plus the self-shield clocks.
        pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
        snapshot: Arc<Snapshot>,
        delta_compressor: &Arc<DeltaCompressor>,
        interest_manager: &Arc<InterestManager>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        current_tick: Tick,
        snapshot_packets: &Arc<AtomicU64>,
        delta_cache_hits: &Arc<AtomicU64>,
        delta_cache_misses: &Arc<AtomicU64>,
        flush_send_failures: &Arc<AtomicU64>,
        // Bug №175: passed so the send path can record what it actually put on
        // the wire, per layer.
        sent_deltas_by_layer: &Arc<[AtomicU64; LAYER_COUNT]>,
        // Bug №700: the last hop of the seal, from the send loop.
        auth: &Arc<WireAuth>,
        // Bug №710: the join admission queue and its counter. Discovery and
        // first-full building are split; the queue is the contract between
        // the per-client pass (discovery only) and `admit_first_fulls`
        // (at most `FIRST_FULL_BUDGET_PER_ROUND` builds per round).
        first_full_queue: &Arc<Mutex<FirstFullQueue>>,
        first_fulls_built: &Arc<AtomicU64>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) {
        // Bug #868: snapshot is already built/written to the ring by the caller;
        // pass the same Arc through to avoid a buffer read-back/clone per tick.
        let _ = current_tick;

        // Bug #267: at 50+ clients the per-client filter+diff+serialize inside
        // the tick budget is the wall (applied rate collapsed to 0.86 Hz at 200
        // bots; the payload cache alone only reached 3.76 Hz). Two levers land
        // here: a layer-delta payload cache across clients sharing a base tick,
        // and running the per-client work across CPU cores with rayon. The
        // cache is mutex-wrapped — content-equal hits are short and only the
        // shared layers hit, so contention is minimal and the interest-varying
        // player layer runs in parallel. The final UDP flush stays sequential:
        // socket sends are cheap; the CPU work was the bottleneck.
        //
        // Optimization: cache serialized payloads by content hash, not by
        // client ID. Clients on the same ship see identical layer content, so
        // this allows payload reuse across clients. The cache key is now
        // Bug #818: (layer, resync, base_tick, target_tick, content_hash). Value is only
        // payload bytes; content_hash is a strong fingerprint of base+current content so
        // we avoid cloning/comparing 4 snapshot vectors on cache hit/miss. Cache is per-round.
        type DeltaCacheKey = (u8, bool, u64, u64, u64);
        type DeltaCacheValue = Arc<Vec<u8>>;
        // Bug №714: parking_lot — a poisoned std lock (a panic in another
        // handler) used to surface as a panicking unwrap on the snapshot
        // path; parking_lot reports the plain state instead.
        let delta_cache: Mutex<HashMap<DeltaCacheKey, DeltaCacheValue>> =
            Mutex::new(HashMap::new());

        // Bug №29: snapshot the client list first, then take the layers lock        // per client and only for map access. Serialization, fragmentation
        // and delta diffing (the expensive parts at 200 clients) run without
        // any global lock held, so disconnects/timeouts never stall behind them.
        let clients: Vec<(u32, Arc<Connection>)> = {
            let conns = connections.read();
            conns.iter().map(|(id, conn)| (*id, conn.clone())).collect()
        };

        // Bug №710: admission BEFORE the per-client pass. Every client the
        // queue pop marks ready gets its first full now; the storms' rest
        // stay queued for later rounds. The packets ride in the same flush
        // as everything else the round produced.
        let admitted_batch = admit_first_fulls(
            connections,
            client_layers,
            interest_manager,
            &snapshot,
            first_full_queue,
            first_fulls_built,
        );

        let parallel_batches: Vec<Vec<(Arc<Connection>, OutgoingPacket)>> = clients
            .par_iter()
            .map(|(client_id, conn)| {
                // Bug #869/#938: small initial capacity; most rounds send few packets per client.
                let mut out: Vec<(Arc<Connection>, OutgoingPacket)> = Vec::with_capacity(4);
                if conn.state() != ConnectionState::Connected {
                    return out;
                }

                // Bug №164: the first full used to be built the moment the
                // connection appeared, which is before the game layer has
                // registered the new player. `should_replicate_entity` answers
                // `false` for an unknown viewer, so the client was locked into an
                // empty base and saw nothing until the first resync (up to 5 s).
                // Hold the first full back until the player is tracked. Since
                // №710 the ready client is not BUILT here either: the expensive
                // first full (compute_interest + filtered world pass + full
                // serialize + layer split) is the admission stage's job, at most
                // FIRST_FULL_BUDGET_PER_ROUND builds per round — a storm of 200
                // joins cannot turn one publish round into 200 of those. This
                // path DISCOVERS only: queue the ready client and send it
                // nothing this round; the next rounds find it in `client_layers`
                // once the admission stage has run.
                let initialized = client_layers.read().contains_key(client_id);
                if !initialized {
                    if interest_manager.has_player(*client_id) {
                        first_full_queue.lock().push(*client_id);
                    }
                    return out;
                }

                let tick = snapshot.tick.value();
                let filtered_time = snapshot.time;
                let filtered_tick = snapshot.tick;
                // Bug #869: filter+partition in one pass per client to avoid an
                // intermediate filtered Snapshot and extra entity Vec allocations.
                let mut layer_entities: [Vec<EntitySnapshot>; LAYER_COUNT] = Default::default();
                for entity in &snapshot.entities {
                    if interest_manager.should_replicate_entity(*client_id, entity.entity_id) {
                        let l = entity_layer(entity.entity_type) as usize;
                        if l < LAYER_COUNT {
                            layer_entities[l].push(entity.clone());
                        }
                    }
                }
                let mut layer_projectiles: [Vec<ProjectileSnapshot>; LAYER_COUNT] =
                    Default::default();
                for proj in &snapshot.projectiles {
                    if interest_manager.should_replicate_entity(*client_id, proj.entity_id) {
                        layer_projectiles[crate::snapshot::LAYER_PROJECTILE as usize]
                            .push(proj.clone());
                    }
                }

                for layer in 0..LAYER_COUNT {
                    let layer_u8 = layer as u8;
                    // Bug №30 (B): the CONFIRMED base — what the client has
                    // reported applied — lives in `client_layers` and moves
                    // only on a report install (or the first full). It is what
                    // the pass knows the client once held. The live diff
                    // anchor, though, is the newest QUEUED send: the client's
                    // applied clock advances with every send it applies, so
                    // until the next report re-anchors, the next delta must
                    // diff from the last send — exactly the ring's newest
                    // entry, content and tick. `base_empty` (the cadence's
                    // "does the client hold anything to heal") stays pinned
                    // to the confirmed copy.
                    // Bug #868: read only tick/empty from client_layers first; defer
                    // cloning entity/projectile Vecs until we know the layer will send.
                    // Bug #869/#938: ship/compartment layers are often skipped (cadence,
                    // no-change on_change), so cloning base anchors before the send
                    // decision wasted two Vec<EntitySnapshot/ProjectileSnapshot> clones
                    // per skipped client-layer.
                    let (base_tick, base_empty) = {
                        let layers = client_layers.read();
                        match layers.get(client_id) {
                            Some(entry) => (entry[layer].base_tick, entry[layer].is_empty()),
                            None => continue,
                        }
                    };
                    // Second map read on its own — `client_layers` and
                    // `pending_confirms` are never held in one hand (№79).
                    // Capture anchor metadata without cloning content: last_sent_tick,
                    // shield, and whether we must fall back to client_layers.confirmed.
                    let (last_sent_tick, shield, needs_client_base, has_confirmed_anchor) = {
                        let confirms = pending_confirms.lock();
                        match confirms.get(client_id) {
                            Some(track) => {
                                let ring = &track.pending[layer];
                                match ring.back() {
                                    Some(sent) => (
                                        sent.base_tick,
                                        Some((
                                            tick.saturating_sub(
                                                ring.front()
                                                    .map_or(sent.base_tick, |e| e.base_tick),
                                            ),
                                            tick.saturating_sub(track.last_self_resync[layer]),
                                        )),
                                        false,
                                        false,
                                    ),
                                    None => match track.confirmed.get(layer) {
                                        Some(Some(confirmed)) => {
                                            (confirmed.base_tick, None, false, true)
                                        }
                                        _ => (base_tick, None, true, false),
                                    },
                                }
                            }
                            None => (base_tick, None, true, false),
                        }
                    };
                    let since = tick.saturating_sub(last_sent_tick);

                    // Current content of this layer (pre-partitioned, Bug #869).
                    let mut cur_entities = std::mem::take(&mut layer_entities[layer]);
                    let mut cur_projectiles = std::mem::take(&mut layer_projectiles[layer]);
                    let content_empty = cur_entities.is_empty() && cur_projectiles.is_empty();

                    // Layer 1 has no fixed rate: it goes out on change, plus resync.
                    let scheduled = since >= LAYER_INTERVAL_TICKS[layer];
                    // Bug №173: resync used to require `!content_empty`, so a layer
                    // that had emptied out could never be resynced again. Its
                    // destroy deltas were then rejected by the client for a base
                    // mismatch and the destroyed entities lingered as ghosts
                    // forever. A resync is exactly the mechanism that prunes an
                    // emptied layer, so allow it whenever the client still holds
                    // base content for the layer — only skip it when both sides
                    // are already empty, where there is nothing to heal.
                    //
                    // Bug №267 (A): an explicit ResyncRequest bypasses the
                    // cadence — the client's base mismatch is a live stall, and
                    // waiting out 15 ticks on a known-stalled layer is the delay
                    // the packet exists to remove. Consumed here, so one request
                    // drives exactly one pass.
                    // Bug №30 (B): the self-shield. A queued send that has
                    // gone unconfirmed for a full span means the client's
                    // applied clock and the send chain have parted ways —
                    // reports lost, or the client stalled mid-chain. Arm the
                    // same resync lane the client's own packet uses; the
                    // cooldown stamp keeps one unreporting client at one full
                    // layer per span instead of a storm.
                    if let Some((oldest_pending_age, since_self_resync)) = shield {
                        if layer_confirm_self_resync_due(
                            layer,
                            oldest_pending_age,
                            since_self_resync,
                        ) {
                            conn.request_resync(layer_u8);
                            // Stamp where it fired; the next chance is a full
                            // span away.
                            if let Some(track) = pending_confirms.lock().get_mut(client_id) {
                                track.last_self_resync[layer] = tick;
                            }
                        }
                    }
                    // Bug №915: lag-driven forced resync. If client reports applied
                    // ticks far behind current server tick, force resync instead of
                    // waiting for normal cadence. Threshold: 2x LAYER_RESYNC_TICKS.
                    if let Some(lag) = conn.applied_lag(tick) {
                        if lag[layer] >= LAYER_RESYNC_TICKS[layer].saturating_mul(2) {
                            conn.request_resync(layer_u8);
                        }
                    }
                    let requested = conn.take_resync_request(layer);
                    let resync =
                        layer_needs_resync(layer, since, content_empty, base_empty, requested);
                    let on_change = LAYER_INTERVAL_TICKS[layer] == u64::MAX;
                    if !scheduled && !resync && !on_change {
                        continue;
                    }

                    // Clone base content only for layers we actually send (Bug #869/#938).
                    // Capture the actual anchor tick with the content to keep delta base_tick
                    // consistent if a concurrent confirmation/report changed anchors.
                    let (base_entities, base_projectiles, last_sent_tick) = if needs_client_base {
                        let layers = client_layers.read();
                        match layers.get(client_id) {
                            Some(entry) => (
                                entry[layer].entities.clone(),
                                entry[layer].projectiles.clone(),
                                entry[layer].base_tick,
                            ),
                            None => continue,
                        }
                    } else if has_confirmed_anchor {
                        let confirms = pending_confirms.lock();
                        match confirms.get(client_id).and_then(|t| t.confirmed.get(layer)) {
                            Some(Some(confirmed)) => (
                                confirmed.entities.clone(),
                                confirmed.projectiles.clone(),
                                confirmed.base_tick,
                            ),
                            _ => {
                                drop(confirms);
                                let layers = client_layers.read();
                                match layers.get(client_id) {
                                    Some(entry) => (
                                        entry[layer].entities.clone(),
                                        entry[layer].projectiles.clone(),
                                        entry[layer].base_tick,
                                    ),
                                    None => continue,
                                }
                            }
                        }
                    } else {
                        let confirms = pending_confirms.lock();
                        match confirms
                            .get(client_id)
                            .and_then(|t| t.pending[layer].back())
                        {
                            Some(sent) => (
                                sent.entities.clone(),
                                sent.projectiles.clone(),
                                sent.base_tick,
                            ),
                            None => {
                                match confirms.get(client_id).and_then(|t| t.confirmed.get(layer)) {
                                    Some(Some(confirmed)) => (
                                        confirmed.entities.clone(),
                                        confirmed.projectiles.clone(),
                                        confirmed.base_tick,
                                    ),
                                    _ => {
                                        drop(confirms);
                                        let layers = client_layers.read();
                                        match layers.get(client_id) {
                                            Some(entry) => (
                                                entry[layer].entities.clone(),
                                                entry[layer].projectiles.clone(),
                                                entry[layer].base_tick,
                                            ),
                                            None => continue,
                                        }
                                    }
                                }
                            }
                        }
                    };

                    // Bug #818: strong fingerprint keys the per-round payload cache; value is
                    // only Arc<Vec<u8>>, avoiding 4 snapshot-vector clones/compares per lookup.
                    let content_hash = Self::hash_delta_content(
                        &base_entities,
                        &base_projectiles,
                        &cur_entities,
                        &cur_projectiles,
                    );
                    let key = (layer_u8, resync, last_sent_tick, tick, content_hash);
                    let cached = delta_cache.lock().get(&key).map(Arc::clone);
                    if let Some(bytes) = cached {
                        delta_cache_hits.fetch_add(1, Ordering::Relaxed);
                        // Bug #818: send shared payload Arc; no content clone on hit.
                        for packet in conn.send_state_delta_bytes(bytes) {
                            out.push((conn.clone(), packet));
                        }
                        // Bug №30 (B): the cached payload was serialized for
                        // another client, but confirmation is per client: what
                        // THIS send owes THIS client is "content as of `tick`".
                        // The unified queue below records it in this client's
                        // ring exactly like the fresh branch. (The compressor's
                        // private ring advance is gone: queued is not applied,
                        // and only the client's report moves a base.)
                        // Bug №175: a cached payload is still a delta that went on
                        // the wire to THIS client. It was left uncounted at first,
                        // which made the send-side figure disagree with the
                        // client's apply count by 4-8x on the layers that hit the
                        // cache most (1 and 2 — the ones whose interest sets differ
                        // per client), and a disagreement like that looks like loss
                        // on the wire when it is really a counter that missed the
                        // fast path. Counted here, next to the send, so both
                        // branches are covered by construction.
                        sent_deltas_by_layer[layer_u8 as usize].fetch_add(1, Ordering::Relaxed);
                    } else {
                        delta_cache_misses.fetch_add(1, Ordering::Relaxed);
                        let base_snapshot = Snapshot {
                            tick: Tick(last_sent_tick),
                            time: filtered_time,
                            entities: if resync { Vec::new() } else { base_entities },
                            projectiles: if resync { Vec::new() } else { base_projectiles },
                            events: Vec::new(),
                        };
                        let target_snapshot = Snapshot {
                            tick: filtered_tick,
                            time: filtered_time,
                            entities: cur_entities,
                            projectiles: cur_projectiles,
                            events: Vec::new(),
                        };
                        let delta = delta_compressor.create_delta(
                            *client_id,
                            layer_u8,
                            &base_snapshot,
                            &target_snapshot,
                        );
                        // Bug #869: recover content moved into target_snapshot for the
                        // pending-confirm ring; create_delta only borrows snapshots.
                        cur_entities = target_snapshot.entities;
                        cur_projectiles = target_snapshot.projectiles;
                        // Bug №30 (B): nothing on the wire buys nothing in the
                        // ring — the client's base stays exactly where it is.
                        if delta.is_empty() {
                            continue;
                        }
                        // Bug №23/№78: a resync diffed against an empty base is a full
                        // layer replacement. Flag it so the client applies it even after
                        // a lost delta left its base behind, and prunes the old layer.
                        let mut state_delta = delta.to_state_delta();
                        state_delta.is_resync = resync;
                        let bytes = match conn.serialize_state_delta(state_delta) {
                            Some(b) => b,
                            None => continue,
                        };
                        // Bug #818: cache only payload bytes; key fingerprint guards correctness.
                        // Share Arc to avoid cloning content on insert+send.
                        let shared = Arc::new(bytes);
                        delta_cache.lock().insert(key, Arc::clone(&shared));
                        for packet in conn.send_state_delta_bytes(shared) {
                            out.push((conn.clone(), packet));
                        }
                        // Bug №175: count deltas actually put on the wire, per
                        // layer. The client's `applied_delta_count_by_layer` is the
                        // matching receive-side number, and the two are only
                        // comparable as a pair. Without the send side, a per-layer
                        // shortfall reads as "the client dropped it" when the truth
                        // can be "the server never sent it" — measured: layer 2 at
                        // 96 deltas where its 1-tick interval implies 900, and
                        // that turned out to be the server diffing an unchanged
                        // layer to nothing, not a client-side loss.
                        sent_deltas_by_layer[layer_u8 as usize].fetch_add(1, Ordering::Relaxed);
                    }
                    // Bug №30 (B): replace the old blind base write ("queued
                    // ⇒ applied") with the pending-confirmation queue: the
                    // send went on the wire, so if the client applies it, it
                    // will hold exactly this content and its report will name
                    // `tick`; that report installs the entry as the confirmed
                    // base. The cap bounds a client that never reports (old
                    // binary worst case): oldest entries give way, and the
                    // self-shield covers the stall.
                    {
                        let mut confirms = pending_confirms.lock();
                        let track = confirms.entry(*client_id).or_default();
                        let ring = &mut track.pending[layer];
                        ring.push_back(LayerBase {
                            entities: cur_entities,
                            projectiles: cur_projectiles,
                            base_tick: tick,
                        });
                        if ring.len() > MAX_PENDING_CONFIRMS {
                            ring.pop_front();
                        }
                    }
                }
                out
            })
            .collect();
        // Bug №266: packets actually put on the wire for this round. Counted
        // before the sends so a round that emits nothing is still visible — an
        // empty round and a missing round look identical from the client side,
        // which is exactly the ambiguity this counter removes.
        let admitted_len = admitted_batch.len() as u64;
        let parallel_len: u64 = parallel_batches.iter().map(|b| b.len() as u64).sum();
        snapshot_packets.fetch_add(admitted_len + parallel_len, Ordering::Relaxed);
        for batch in std::iter::once(admitted_batch).chain(parallel_batches) {
            // Bug #901: flush critical control packets before snapshot/delta traffic
            // in the same round to reduce control latency under snapshot bursts.
            let (critical, rest): (Vec<_>, Vec<_>) = batch
                .into_iter()
                .partition(|(_, p)| is_critical_control_packet(p.header.packet_type));
            for (conn, packet) in critical.into_iter().chain(rest) {
                match Self::send_packet(
                    socket,
                    &conn,
                    &packet,
                    bandwidth,
                    limit_enabled,
                    auth,
                    event_sender,
                    dropped_events,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("flush send not admitted for conn {}", conn.id);
                    }
                    Err(e) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("flush send failed for conn {}: {e}", conn.id);
                    }
                }
            }
        }
    }

    /// Split a filtered snapshot into per-layer base content.
    fn split_layers(filtered: Snapshot, tick: u64) -> [LayerBase; LAYER_COUNT] {
        let mut out: [LayerBase; LAYER_COUNT] = Default::default();
        for entity in filtered.entities {
            let layer = entity_layer(entity.entity_type) as usize;
            if layer < LAYER_COUNT {
                out[layer].entities.push(entity);
            }
        }
        out[crate::snapshot::LAYER_PROJECTILE as usize].projectiles = filtered.projectiles;
        for base in out.iter_mut() {
            // Bug №30 (B): the tick names the state the client holds once it
            // applies THIS full — its first report re-confirms it.
            base.base_tick = tick;
        }
        out
    }

    fn filter_snapshot(
        snapshot: &Snapshot,
        interest_manager: &InterestManager,
        player_id: u32,
    ) -> Snapshot {
        // Bug #868: events are not consumed by replication/filter paths;
        // cloning them per client per tick is wasted allocation.
        // Bug #869/#938: reserve upper bound to avoid collect/filter reallocations.
        let mut entities = Vec::with_capacity(snapshot.entities.len());
        entities.extend(
            snapshot
                .entities
                .iter()
                .filter(|e| interest_manager.should_replicate_entity(player_id, e.entity_id))
                .cloned(),
        );
        let mut projectiles = Vec::with_capacity(snapshot.projectiles.len());
        projectiles.extend(
            snapshot
                .projectiles
                .iter()
                .filter(|p| interest_manager.should_replicate_entity(player_id, p.entity_id))
                .cloned(),
        );
        Snapshot {
            tick: snapshot.tick,
            time: snapshot.time,
            entities,
            projectiles,
            events: Vec::new(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn send_heartbeats(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        flush_send_failures: &Arc<AtomicU64>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) {
        let mut pending_heartbeats: Vec<(Arc<Connection>, OutgoingPacket)> = Vec::new();

        {
            let conns = connections.read();

            for conn in conns.values() {
                if conn.state() == ConnectionState::Connected && conn.should_send_heartbeat() {
                    if let Some(packet) = conn.send_heartbeat() {
                        // Bug №176: the send stamp was never refreshed on the
                        // server, so `last_heartbeat` stayed at construction
                        // time and the measured RTT grew without bound.
                        conn.update_heartbeat();
                        pending_heartbeats.push((conn.clone(), packet));
                    }
                }
            }
        }

        for (conn, packet) in pending_heartbeats {
            match Self::send_packet(
                socket,
                &conn,
                &packet,
                bandwidth,
                limit_enabled,
                auth,
                event_sender,
                dropped_events,
            )
            .await
            {
                Ok(true) => {}
                Ok(false) => {
                    flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    debug!("heartbeat send not admitted for conn {}", conn.id);
                }
                Err(e) => {
                    flush_send_failures.fetch_add(1, Ordering::Relaxed);
                    debug!("heartbeat send failed for conn {}: {e}", conn.id);
                }
            }
        }
    }

    /// Bug №215: drain the per-connection reliable ledgers. This runs on the
    /// send-loop cadence (tick rate, ~30 Hz), NOT behind the unchanged-tick
    /// skip: a lost CommandAck must recover even when the world stands still.
    /// The ledger clamps each pass itself (`RETRANSMIT_MAX_PER_PASS`), so a
    /// burst of stale entries throttles across rounds instead of spending a
    /// whole tick writing to one socket.
    #[allow(clippy::too_many_arguments)]
    async fn send_retransmits(
        socket: &Arc<UdpSocket>,
        connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
        bandwidth: &BandwidthTracker,
        limit_enabled: bool,
        auth: &Arc<WireAuth>,
        flush_send_failures: &Arc<AtomicU64>,
        event_sender: &EventSink,
        dropped_events: &AtomicU64,
    ) {
        let mut pending: Vec<(Arc<Connection>, Vec<OutgoingPacket>)> = Vec::new();

        {
            let conns = connections.read();

            for conn in conns.values() {
                if conn.state() != ConnectionState::Connected {
                    continue;
                }
                let retransmits = conn.collect_retransmits();
                if !retransmits.is_empty() {
                    pending.push((conn.clone(), retransmits));
                }
            }
        }

        for (conn, packets) in pending {
            for packet in &packets {
                match Self::send_packet(
                    socket,
                    &conn,
                    packet,
                    bandwidth,
                    limit_enabled,
                    auth,
                    event_sender,
                    dropped_events,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("retransmit send not admitted for conn {}", conn.id);
                    }
                    Err(e) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("retransmit send failed for conn {}: {e}", conn.id);
                    }
                }
            }
        }
    }

    pub fn add_entity_to_interest(&self, entity: ShipEntity) {
        self.interest_manager.add_ship(entity);
    }

    /// Bug №605: until now this had zero callers, so a hull the sim had
    /// dropped was never taken out of the interest grids. `main` calls it the
    /// moment the simulation no longer knows the ship, passing the interior
    /// that hung off it so the wreck does not keep replicating as orphaned
    /// compartments and stations.
    pub fn remove_entity_from_interest(
        &self,
        entity_id: EntityId,
        compartment_ids: &[EntityId],
        station_ids: &[EntityId],
    ) {
        self.interest_manager
            .retire_ship(entity_id, compartment_ids, station_ids);
    }

    pub fn update_entity_interest(&self, entity: ShipEntity) {
        self.interest_manager.update_ship(entity);
    }

    pub fn add_player(&self, player: PlayerEntity, ship_id: EntityId) {
        self.interest_manager.add_player(player, ship_id);
    }

    pub fn remove_player(&self, player_id: u32, entity_id: EntityId) {
        self.interest_manager.remove_player(player_id, entity_id);
    }

    pub fn update_player(&self, player: PlayerEntity) {
        self.interest_manager.update_player(player);
    }

    /// The entities an event is about, for interest filtering.
    ///
    /// Every variant of `GameEvent` names the entity it happened to, and an
    /// event about a subject the viewer cannot see is exactly the leak Bug №635
    /// describes. The two global variants — team score and match state — name no
    /// entity at all; an empty list means "everyone", which is the only sensible
    /// answer for something that has no position in the world.
    fn event_subjects(event: &GameEvent) -> SmallVec<[EntityId; 2]> {
        let mut subjects: SmallVec<[EntityId; 2]> = SmallVec::new();
        match event {
            GameEvent::ShipHit {
                target,
                projectile,
                hit_compartment,
                ..
            } => {
                subjects.push(*target);
                subjects.push(*projectile);
                if let Some(compartment) = hit_compartment {
                    subjects.push(*compartment);
                }
            }
            GameEvent::ShipSunk { ship, .. } => subjects.push(*ship),
            // Bug №701: the hull's loss is world-visible to exactly the same
            // viewers as the eventual removal is; the crew's own deaths ride
            // `PlayerDied` and need no ship subject of their own.
            GameEvent::ShipSinkingStarted { ship } => subjects.push(*ship),
            GameEvent::ShipRam { rammer, target, .. } => {
                subjects.push(*rammer);
                subjects.push(*target);
            }
            GameEvent::CompartmentFlooded { compartment, .. }
            | GameEvent::CompartmentSealed { compartment }
            | GameEvent::CompartmentBreached { compartment }
            | GameEvent::FireStarted { compartment, .. }
            | GameEvent::FireExtinguished { compartment } => subjects.push(*compartment),
            GameEvent::StationOccupied { station, player }
            | GameEvent::StationVacated { station, player } => {
                subjects.push(*station);
                subjects.push(*player);
            }
            GameEvent::PlayerSpawned { player, ship, .. } => {
                subjects.push(*player);
                subjects.push(*ship);
            }
            GameEvent::PlayerDied { player, killer } => {
                subjects.push(*player);
                if let Some(killer) = killer {
                    subjects.push(*killer);
                }
            }
            GameEvent::ProjectileFired { projectile, .. }
            | GameEvent::ProjectileImpact { projectile, .. } => subjects.push(*projectile),
            GameEvent::BulkheadStateChanged { bulkhead, .. } => subjects.push(*bulkhead),
            GameEvent::PumpStateChanged { pump, .. } => subjects.push(*pump),
            GameEvent::TeamScoreChanged { .. } | GameEvent::MatchStateChanged { .. } => {}
            GameEvent::ChatReceived {
                player, channel, ..
            } => {
                // Bug №634: "All" names no subject — everyone on the server is
                // in the chat. The narrower channels are about the sender, so
                // interest decides: the same-ship viewers can always see the
                // player, far-away viewers cannot. (Team/Whisper never reach
                // the wire as broadcasts — the command path refuses them.)
                match channel {
                    ChatChannel::All => {}
                    _ => subjects.push(*player),
                }
            }
            GameEvent::Announcement { .. } => {
                // Stage 2 (`say`): the operator's text names no entity, so it
                // takes the same no-subject rule as TeamScore/MatchState —
                // an empty list means every Connected viewer sees it.
            }
        }
        subjects
    }

    /// Fan an event out to the connections that can actually see what it is
    /// about.
    ///
    /// Bug №635: this used to send to every Connected connection while
    /// snapshots were built per interest. Two costs, both real. The fan-out ran
    /// as O(connections x events) whatever a client could physically see, and
    /// the event itself leaked the state of ships the snapshot deliberately
    /// omitted — a hull at the far end of the map was invisible to the client
    /// and fully described by its events.
    ///
    /// The rule now is the one the snapshot path already keeps: a client is told
    /// about an entity exactly when that entity would be in its snapshot. An
    /// untracked id is not a free pass; it must first be bound to a tracked
    /// owner through `InterestManager::register_subject_owner`, and an event
    /// with no subject goes to everyone.
    ///
    /// A viewer that is not tracked yet gets nothing, by the same rule that
    /// holds its first full state back (Bug №164): an event describes a world,
    /// and a client with no world yet should not be handed pieces of one.
    ///
    /// Whether a viewer should receive `event` at all.
    ///
    /// Kept separate from the fan-out so the policy is testable without a
    /// socket: `broadcast_event` decides *who* to write to, this decides *what*
    /// each of them is allowed to learn. One visible subject is enough — a
    /// player who can see the ship that was hit needs the hit even if the shell
    /// that made it has already flown out of range, and a player who can see
    /// the shell needs the impact. Requiring *all* subjects would fail both.
    fn event_reaches(interest: &InterestManager, viewer_player_id: u32, event: &GameEvent) -> bool {
        if !interest.has_player(viewer_player_id) {
            return false;
        }
        let subjects = Self::event_subjects(event);
        if subjects.is_empty() {
            // Nothing is named: match and team state describes the world, not
            // an entity, so every tracked viewer hears it (Bug №635).
            return true;
        }
        subjects
            .iter()
            .any(|s| interest.should_replicate_subject(viewer_player_id, *s))
    }

    pub fn broadcast_event(&self, event: GameEvent) {
        // Bug №172: queue instead of spawning. A mass event to 256 conns is
        // now N queue pushes drained by the single writer task, not a task per
        // connection racing each other onto the wire.
        let conns: Vec<(u32, Arc<Connection>)> = {
            let conns = self.connections.read();
            conns
                .iter()
                .filter(|(_, c)| c.state() == ConnectionState::Connected)
                .map(|(client_id, conn)| (*client_id, conn.clone()))
                .collect()
        };
        for (client_id, conn) in conns {
            if !Self::event_reaches(&self.interest_manager, client_id, &event) {
                continue;
            }
            let packets = conn.send_event(EventPacket {
                events: vec![event.clone()],
            });
            if !packets.is_empty() {
                self.enqueue(conn, packets);
            }
        }
    }

    /// One event to exactly one connection — the stage-2 `kick` carries the
    /// operator's reason to the player it dismisses, and a fan-out is the
    /// wrong shape for one addressee.
    ///
    /// The guards are `broadcast_event`'s, applied to the single receiver:
    /// Connected state (a connection still handshaking gets nothing), the
    /// interest rule, and the same enqueue path, so the announcement and any
    /// `Disconnect` leave this socket in enqueue order. The delivery itself
    /// rides the unreliable event channel (bug №272 — canceled warnings registry: notifications, not
    /// state), so "the player read why" is best effort — the reason also
    /// lives in the journal where it cannot be lost.
    ///
    /// `false` means nothing reached the wire: a gone or unconnected id (the
    /// caller journals that) or an unrepresentable payload.
    pub fn send_event_to(&self, connection_id: u32, event: GameEvent) -> bool {
        let Some(conn) = self.get_connection(connection_id) else {
            return false;
        };
        if conn.state() != ConnectionState::Connected {
            return false;
        }
        if !Self::event_reaches(&self.interest_manager, connection_id, &event) {
            return false;
        }
        let packets = conn.send_event(EventPacket {
            events: vec![event],
        });
        if packets.is_empty() {
            return false;
        }
        self.enqueue(conn, packets);
        true
    }

    pub fn send_command_ack(
        &self,
        connection_id: u32,
        command_id: u64,
        success: bool,
        error: Option<String>,
    ) {
        if let Some(conn) = self.get_connection(connection_id) {
            let packets = conn.send_command_ack(command_id, success, error);
            if !packets.is_empty() {
                self.enqueue(conn, packets);
            }
        }
    }

    pub fn send_input_ack(&self, connection_id: u32, ack: InputAckPacket) {
        if let Some(conn) = self.get_connection(connection_id) {
            let packets = conn.send_input_ack(ack);
            if !packets.is_empty() {
                self.enqueue(conn, packets);
            }
        }
    }

    /// Disconnect a client. Returns true if this call actually removed the
    /// connection — callers emit disconnect events only then, so running this
    /// against an already-removed id (or racing the timeout sweep) cannot
    /// double-report (bug №32, №80).
    pub fn disconnect_client(&self, connection_id: u32, reason: DisconnectReason) -> bool {
        let Some(conn) = self.get_connection(connection_id) else {
            return false;
        };

        // Bug №172: queue the farewell instead of spawning a task for it.
        let header = PacketHeader::new(
            PacketType::Disconnect,
            ChannelType::ReliableOrdered,
            conn.next_sequence(),
            0,
            0,
            0,
        );
        if let Some(out) = OutgoingPacket::new(
            header,
            DisconnectPacket {
                reason,
                session: conn.session(),
            },
        ) {
            self.enqueue(conn.clone(), vec![out]);
        }

        if Self::remove_connection(
            &self.connection_by_addr,
            &self.connections,
            &self.pending_confirms,
            &self.client_layers,
            connection_id,
            conn.addr,
        ) {
            emit_event(
                &self.event_sender,
                &self.dropped_events,
                ServerEvent::ClientDisconnected {
                    connection_id,
                    reason,
                },
            );
            true
        } else {
            false
        }
    }

    pub fn disconnect_all(&self, reason: DisconnectReason) {
        let ids: Vec<u32> = self.connections.read().keys().copied().collect();
        for id in ids {
            self.disconnect_client(id, reason);
        }
    }

    pub fn check_timeouts(&self) {
        let mut timed_out = Vec::new();
        {
            let conns = self.connections.read();
            for (id, conn) in conns.iter() {
                if conn.is_timed_out() {
                    timed_out.push(*id);
                }
            }
        }

        for id in timed_out {
            // Bug №80: emit ClientTimeout only if we actually removed the
            // connection — the sweep loop or a manual disconnect may have
            // raced us, and double-emission breaks the №32 uniqueness contract.
            if self.disconnect_client(id, DisconnectReason::Timeout) {
                emit_event(
                    &self.event_sender,
                    &self.dropped_events,
                    ServerEvent::ClientTimeout { connection_id: id },
                );
            }
        }
    }

    pub fn get_event_receiver(&self) -> Option<ServerEventReceiver> {
        self.event_receiver.lock().take()
    }

    /// Events dropped because the consumer fell behind (Bug №613).
    ///
    /// Exists so a bounded channel is not a new silent failure: the whole point
    /// of bounding the queue is that something has to be dropped, and a drop
    /// nobody can see has simply traded an OOM for a mystery.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Outbox entries dropped for the same reason (Bug №613).
    pub fn dropped_outbox(&self) -> u64 {
        self.dropped_outbox.load(Ordering::Relaxed)
    }

    pub fn bandwidth_stats(&self) -> BandwidthStats {
        self.bandwidth_tracker.stats()
    }

    /// Snapshot rounds run and packets emitted, for the publication-rate metric.
    ///
    /// Bug №266. Monotonic totals, so the caller differences them over a window
    /// to get a rate — an absolute count says nothing about rate.
    pub fn snapshot_totals(&self) -> (u64, u64) {
        (
            self.snapshot_rounds.load(Ordering::Relaxed),
            self.snapshot_packets.load(Ordering::Relaxed),
        )
    }

    /// Bug №927: flush/send failures (oversize/unadmitted/send errors).
    pub fn flush_send_failures(&self) -> u64 {
        self.flush_send_failures.load(Ordering::Relaxed)
    }

    /// Bug #818: delta cache observability counters (hits/misses).
    pub fn delta_cache_hits(&self) -> u64 {
        self.delta_cache_hits.load(Ordering::Relaxed)
    }

    /// Bug #818: delta cache observability counters (hits/misses).
    pub fn delta_cache_misses(&self) -> u64 {
        self.delta_cache_misses.load(Ordering::Relaxed)
    }

    /// Bug №175: deltas actually sent, per layer. Read together with the
    /// client's `applied_delta_count_by_layer`: sent-vs-applied separates "the
    /// server had nothing new to send" from "the client dropped it".
    pub fn sent_deltas_by_layer(&self) -> Vec<u64> {
        self.sent_deltas_by_layer
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .collect()
    }

    // Bug №742's applied-lag gauge used to be exposed here; the metric moved
    // into `snapshot_totals`/the control status snapshot, so this accessor is
    // only the manager itself.
    pub fn interest_manager(&self) -> Arc<InterestManager> {
        self.interest_manager.clone()
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }
}

#[cfg(test)]
mod intro_timeout_tests {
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
        let pending: Arc<Mutex<HashMap<u32, ClientLayerTrack>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let layers = Arc::new(RwLock::new(HashMap::new()));
        let pending_challenges = Arc::new(RwLock::new(HashMap::new()));
        let (tx, mut rx) = EventSink::new(64, 64);
        let dropped = AtomicU64::new(0);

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
}

#[cfg(test)]
mod resync_request_tests {
    //! Bug №267 (A): the client's resync ask must reach the layer, and it must
    //! bypass the cadence — the whole point of the packet is that a stalled
    //! layer is healed now, not in 15 ticks.

    use super::*;

    fn conn() -> Connection {
        let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
        Connection::new(1, addr, ConnectionConfig::default())
    }

    #[test]
    fn an_explicit_request_resyncs_immediately_regardless_of_the_cadence() {
        // The cadence has not elapsed at all: without the request the layer
        // would sit and wait.
        assert!(
            !layer_needs_resync(0, 0, false, false, false),
            "without a request the cadence decides"
        );
        assert!(
            layer_needs_resync(0, 0, false, false, true),
            "an explicit request must resync the layer at once"
        );
    }

    #[test]
    fn the_cadence_still_heals_an_emptied_layer_that_holds_a_base() {
        // Bug №173's path: the content is gone, the client still holds a base.
        assert!(layer_needs_resync(
            0,
            LAYER_RESYNC_TICKS[0],
            true,
            false,
            false
        ));
        // Nothing to heal: both sides are empty.
        assert!(!layer_needs_resync(
            0,
            LAYER_RESYNC_TICKS[0],
            true,
            true,
            false
        ));
        // Not due yet.
        assert!(!layer_needs_resync(0, 0, false, false, false));
    }

    #[test]
    fn an_incoming_request_arms_the_asked_layer() {
        let conn = conn();
        let payload = rfs_core::packet::encode(&ResyncRequestPacket {
            layer: 2,
            session: conn.session(),
        })
        .unwrap();
        assert!(apply_resync_request(&conn, &payload));
        assert!(conn.take_resync_request(2), "layer 2 must be armed");
        assert!(!conn.take_resync_request(0), "no other layer may be armed");
    }

    #[test]
    fn a_forged_session_cannot_arm_resync() {
        let conn = conn();
        conn.set_session(1);
        let payload = rfs_core::packet::encode(&ResyncRequestPacket {
            layer: 2,
            session: 2,
        })
        .unwrap();
        assert!(!apply_resync_request(&conn, &payload));
        for layer in 0..LAYER_COUNT {
            assert!(!conn.take_resync_request(layer));
        }
    }

    #[test]
    fn spoofed_disconnect_and_resync_without_matching_session_are_refused() {
        let conn = conn();
        conn.set_session(1);
        let disconnect = rfs_core::packet::encode(&DisconnectPacket {
            reason: DisconnectReason::ClientQuit,
            session: 999,
        })
        .unwrap();
        assert!(!NetServer::session_gate(
            &conn,
            PacketType::Disconnect as u8,
            &disconnect
        ));
        let resync = rfs_core::packet::encode(&ResyncRequestPacket {
            layer: 0,
            session: 999,
        })
        .unwrap();
        assert!(!NetServer::session_gate(
            &conn,
            PacketType::ResyncRequest as u8,
            &resync
        ));
    }

    #[test]
    fn a_request_for_a_layer_outside_the_range_is_refused() {
        let conn = conn();
        let payload = rfs_core::packet::encode(&ResyncRequestPacket {
            layer: LAYER_COUNT as u8,
            session: conn.session(),
        })
        .unwrap();
        assert!(
            !apply_resync_request(&conn, &payload),
            "a layer index from the wire must be bounds-checked"
        );
        for layer in 0..LAYER_COUNT {
            assert!(!conn.take_resync_request(layer));
        }
    }

    #[test]
    fn a_malformed_request_arms_nothing() {
        let conn = conn();
        assert!(!apply_resync_request(&conn, &[0xff, 0xff, 0xff, 0xff]));
        for layer in 0..LAYER_COUNT {
            assert!(!conn.take_resync_request(layer));
        }
    }
}

#[cfg(test)]
mod layer_confirm_tests {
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

        let empty: Arc<RwLock<HashMap<u32, Arc<Connection>>>> =
            Arc::new(RwLock::new(HashMap::new()));
        assert!(applied_lag_rows(40, &empty).is_empty());
    }
}

#[cfg(test)]
mod bounded_queue_tests {
    use super::*;

    /// Bug №613: the event queue was an `unbounded_channel`, so a producer
    /// outrunning the tick loop grew memory without limit — the failure mode is
    /// an OOM, not a slowdown. Bounding it introduces a new one: a full queue
    /// drops an event. That drop is counted here, because a bounded queue whose
    /// drops are invisible has merely traded an OOM for a mystery.
    #[test]
    fn a_full_event_queue_drops_and_counts() {
        let dropped = AtomicU64::new(0);
        let (tx, rx) = EventSink::new(2, 2);

        // Two fit; the third has nowhere to go.
        for id in 1..=3 {
            emit_event(
                &tx,
                &dropped,
                ServerEvent::Error {
                    connection_id: Some(id),
                    error: format!("flood {id}"),
                },
            );
        }
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            1,
            "the event the full queue dropped was not counted"
        );

        // A closed channel is NOT counted: nothing is waiting to read it any
        // more, so the number would only grow for a server already going down.
        drop(rx);
        emit_event(
            &tx,
            &dropped,
            ServerEvent::Error {
                connection_id: Some(4),
                error: "after close".into(),
            },
        );
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            1,
            "a closed channel must not inflate the backpressure counter"
        );
    }

    /// The two queues are bounded for the same reason, so the cap has to be a
    /// number rather than a default: a test that cannot fill the queue cannot
    /// tell a bound from no bound.
    #[test]
    fn the_queues_really_are_bounded() {
        let (tx, _rx) = mpsc::channel::<u8>(1);
        assert!(tx.try_send(1).is_ok());
        assert!(
            matches!(tx.try_send(2), Err(mpsc::error::TrySendError::Full(_))),
            "a channel of capacity 1 accepted a second item, so it is not bounded"
        );
    }
}

/// Stage I: replication, statistics and diagnostics are high-volume and
/// replaceable; a lifecycle event is neither. All four lanes stay independent
/// all the way to the consumer, with the critical lane drained first.
#[cfg(test)]
mod event_lane_separation_tests {
    use super::*;

    fn telemetry(id: u32) -> ServerEvent {
        ServerEvent::PacketSent {
            connection_id: id,
            packet_type: PacketType::Input,
            bytes: 64,
        }
    }

    #[test]
    fn a_telemetry_flood_cannot_drop_a_critical_event() {
        let (sink, mut rx) = EventSink::new(1, 1);
        let dropped = AtomicU64::new(0);

        emit_event(&sink, &dropped, telemetry(1));
        emit_event(&sink, &dropped, telemetry(2));
        let after_flood = dropped.load(Ordering::Relaxed);
        assert_eq!(after_flood, 1, "the telemetry lane was not actually full");

        emit_event(
            &sink,
            &dropped,
            ServerEvent::ClientConnected {
                connection_id: 9,
                addr: "127.0.0.1:31801".parse().unwrap(),
                player_name: "tester".into(),
            },
        );
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            after_flood,
            "a telemetry flood evicted a critical event"
        );
        assert!(
            matches!(rx.try_recv().unwrap(), ServerEvent::ClientConnected { .. }),
            "the critical lane did not win at the consumer"
        );
    }

    #[test]
    fn the_consumer_drains_critical_before_telemetry() {
        let (sink, mut rx) = EventSink::new(4, 4);
        let dropped = AtomicU64::new(0);
        emit_event(&sink, &dropped, telemetry(1));
        emit_event(
            &sink,
            &dropped,
            ServerEvent::ClientTimeout { connection_id: 7 },
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::ClientTimeout { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::PacketSent { .. }
        ));
    }

    #[test]
    fn each_event_class_has_its_own_lane_and_bound() {
        let (sink, mut rx) = EventSink::with_lane_capacities(1, 1, 1, 1);
        let dropped = AtomicU64::new(0);
        let classes = [
            ServerEvent::ClientTimeout { connection_id: 1 }, // critical
            ServerEvent::ClientInput {
                connection_id: 1,
                input: rfs_core::packet::InputPacket {
                    tick: 1,
                    delta_time: 0.0,
                    move_forward: 0.0,
                    move_right: 0.0,
                    move_up: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    roll: 0.0,
                    actions: rfs_core::packet::InputActions::NONE,
                    station_interaction: None,
                    session: 7,
                },
            }, // replication
            ServerEvent::BandwidthStats {
                connection_id: 1,
                stats: BandwidthStats::default(),
            }, // statistics
            ServerEvent::Error {
                connection_id: None,
                error: "diagnostic".into(),
            }, // diagnostics
        ];
        for event in classes {
            emit_event(&sink, &dropped, event);
        }
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            0,
            "a full class stole another class's slot"
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::ClientTimeout { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::ClientInput { .. }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::BandwidthStats { .. }
        ));
        assert!(matches!(rx.try_recv().unwrap(), ServerEvent::Error { .. }));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn a_critical_burst_is_deferred_before_it_is_dropped() {
        let (sink, mut rx) = EventSink::new(1, 1);
        let dropped = AtomicU64::new(0);
        for id in 1..=2 {
            emit_event(
                &sink,
                &dropped,
                ServerEvent::ClientTimeout { connection_id: id },
            );
        }
        assert_eq!(
            dropped.load(Ordering::Relaxed),
            0,
            "a momentarily full critical lane dropped instead of deferring"
        );
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::ClientTimeout { connection_id: 1 }
        ));
        assert!(matches!(
            rx.try_recv().unwrap(),
            ServerEvent::ClientTimeout { connection_id: 2 }
        ));

        // The second chance is bounded: a sustained flood is still counted.
        for id in 3..=(CRITICAL_EVENT_OVERFLOW_LIMIT + 4) as u32 {
            emit_event(
                &sink,
                &dropped,
                ServerEvent::ClientTimeout { connection_id: id },
            );
        }
        assert!(
            dropped.load(Ordering::Relaxed) > 0,
            "the critical overflow is unbounded"
        );
    }
}

/// Bug №635: `broadcast_event` sent every event to every connection while
/// snapshots were built per interest.
///
/// These test the policy, not the fan-out. `event_reaches` is the whole decision
/// and is deliberately callable without a socket; the loop that applies it is
/// three lines of plumbing around it.
#[cfg(test)]
mod first_full_queue_tests {
    use super::*;

    // Bug №710: the queue's own contract — dedupe, cap, FIFO admission with
    // a budget, and the pruning of dead ids — tested on the bare type. The
    // admission stage that consumes it is tested in
    // `first_full_admission_tests`.

    #[test]
    fn discovery_of_one_client_queues_it_exactly_once() {
        let mut q = FirstFullQueue::default();
        assert!(q.push(7));
        // The same client is discovered again next round while still waiting:
        // a second copy would double its place in the line.
        assert!(!q.push(7));
        assert_eq!(q.waiting_len(), 1);
        assert_eq!(q.admit(1, |_| true), vec![7]);
        assert_eq!(q.waiting_len(), 0);
    }

    #[test]
    fn the_queue_is_finite_even_under_a_never_ending_storm() {
        let mut q = FirstFullQueue::default();
        for id in 0..FirstFullQueue::CAP as u32 {
            assert!(q.push(id));
        }
        // The 257th simultaneously waiting client is refused instead of
        // growing the line: it will be re-discovered the next round, when
        // earlier clients have been admitted and the queue has room again.
        assert!(!q.push(FirstFullQueue::CAP as u32));
        assert_eq!(q.waiting_len(), FirstFullQueue::CAP);
    }

    #[test]
    fn admission_respects_the_budget_and_keeps_the_line() {
        let mut q = FirstFullQueue::default();
        for id in 1..=6u32 {
            q.push(id);
        }
        assert_eq!(q.admit(4, |_| true), vec![1, 2, 3, 4]);
        assert_eq!(q.waiting_len(), 2);
        // FIFO order is preserved for the rest of the line.
        assert_eq!(q.admit(4, |_| true), vec![5, 6]);
        assert_eq!(q.waiting_len(), 0);
    }

    #[test]
    fn a_dead_queued_client_is_pruned_without_costing_a_slot() {
        let mut q = FirstFullQueue::default();
        for id in 1..=4u32 {
            q.push(id);
        }
        // Client 1 disconnected while queued. It must neither be admitted
        // (an unready base is the №164 shape) nor consume a budget slot —
        // the budget belongs to the clients who can actually start.
        let alive = |id: u32| id != 1;
        assert_eq!(q.admit(2, alive), vec![2, 3]);
        assert_eq!(q.waiting_len(), 1);
        assert_eq!(q.admit(2, alive), vec![4]);
        assert_eq!(q.waiting_len(), 0);
    }
}

#[cfg(test)]
mod first_full_admission_tests {
    use super::*;
    use rfs_core::entity::PlayerPosture;
    use rfs_core::math::{Transform, Vec3f};

    fn storm_ship(id: u64) -> ShipEntity {
        ShipEntity {
            entity_id: EntityId::new(id),
            ship_class_id: 0,
            transform: Transform::from_position(Vec3f::new(0.0, 0.0, 0.0)),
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
}

#[cfg(test)]
mod event_interest_tests {
    use super::*;
    use rfs_core::entity::PlayerPosture;
    use rfs_core::math::{Transform, Vec3f};

    const VIEWER: u32 = 1;
    const VIEWER_SHIP: u64 = 10;
    const VIEWER_PLAYER_ENTITY: u64 = 20;
    const FAR_SHIP: u64 = 30;
    const FAR_PLAYER_ENTITY: u64 = 40;
    const BULKHEAD: u64 = 50;

    fn ship(id: u64, x: f32) -> ShipEntity {
        ShipEntity {
            entity_id: EntityId::new(id),
            ship_class_id: 0,
            transform: Transform::from_position(Vec3f::new(x, 0.0, 0.0)),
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

    fn player(entity_id: u64, player_id: u32, ship_id: u64, name: &str) -> PlayerEntity {
        PlayerEntity {
            entity_id: EntityId::new(entity_id),
            player_id,
            name: name.to_string(),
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

    /// The viewer at the origin on its own ship, plus a second hull and crewman
    /// parked far beyond `ship_radius` (5000 by default), so anything about them
    /// is invisible by construction.
    fn world() -> InterestManager {
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(ship(VIEWER_SHIP, 0.0));
        mgr.add_player(
            player(VIEWER_PLAYER_ENTITY, VIEWER, VIEWER_SHIP, "viewer"),
            EntityId::new(VIEWER_SHIP),
        );
        mgr.add_ship(ship(FAR_SHIP, 20_000.0));
        mgr.add_player(
            player(FAR_PLAYER_ENTITY, 2, FAR_SHIP, "far"),
            EntityId::new(FAR_SHIP),
        );
        mgr.compute_interest(VIEWER);
        mgr
    }

    fn ship_sunk(ship_id: u64) -> GameEvent {
        GameEvent::ShipSunk {
            ship: EntityId::new(ship_id),
            position: Vec3f::ZERO,
        }
    }

    /// Every variant has to name the entity it happened to, or the filter has
    /// nothing to filter on and the leak comes straight back. The two global
    /// variants name none — they cannot be filtered, and they are not meant to
    /// be.
    #[test]
    fn every_event_variant_names_its_subject() {
        let id = EntityId::new(1);
        let empty = |e: GameEvent| NetServer::event_subjects(&e).is_empty();

        assert!(empty(GameEvent::TeamScoreChanged { team: 0, score: 1 }));
        assert!(empty(GameEvent::MatchStateChanged {
            state: MatchState::Waiting
        }));
        // Stage 2: the operator's announcement names no entity, deliberately —
        // filtering it would mean dropping the text for viewers whose interest
        // does not cover the whole match, and the words have no subject.
        assert!(empty(GameEvent::Announcement {
            text: "test".into()
        }));

        let named = [
            GameEvent::ShipHit {
                target: id,
                projectile: id,
                position: Vec3f::ZERO,
                normal: Vec3f::ZERO,
                damage: 1.0,
                penetration: 1.0,
                hit_compartment: None,
            },
            ship_sunk(1),
            // Bug №701: the manifest pin must not rot when a variant smells
            // future — a subjectless variant would mirror the no-leak test
            // here.
            GameEvent::ShipSinkingStarted { ship: id },
            GameEvent::CompartmentFlooded {
                compartment: id,
                water_level: 1.0,
            },
            GameEvent::CompartmentSealed { compartment: id },
            GameEvent::CompartmentBreached { compartment: id },
            GameEvent::StationOccupied {
                station: id,
                player: id,
            },
            GameEvent::StationVacated {
                station: id,
                player: id,
            },
            GameEvent::PlayerSpawned {
                player: id,
                ship: id,
                position: Vec3f::ZERO,
            },
            GameEvent::PlayerDied {
                player: id,
                killer: None,
            },
            GameEvent::ProjectileFired {
                projectile: id,
                position: Vec3f::ZERO,
                velocity: Vec3f::ZERO,
                weapon: id,
            },
            GameEvent::ProjectileImpact {
                projectile: id,
                position: Vec3f::ZERO,
                normal: Vec3f::ZERO,
            },
            GameEvent::BulkheadStateChanged {
                bulkhead: id,
                is_sealed: true,
            },
            GameEvent::PumpStateChanged {
                pump: id,
                is_active: true,
            },
            GameEvent::FireStarted {
                compartment: id,
                intensity: 1.0,
            },
            GameEvent::FireExtinguished { compartment: id },
        ];
        for event in named {
            assert!(
                !NetServer::event_subjects(&event).is_empty(),
                "{event:?} named no subject, so it could never be filtered"
            );
        }
    }

    /// The defect itself: a hull the client's snapshot does not contain must not
    /// be described by its events. Before №635 this reached the viewer.
    #[test]
    fn an_event_about_a_ship_outside_the_viewer_interest_is_not_sent() {
        let mgr = world();
        assert!(
            !mgr.should_replicate_entity(VIEWER, EntityId::new(FAR_SHIP)),
            "the fixture is not actually invisible, so this proves nothing"
        );
        assert!(
            !NetServer::event_reaches(&mgr, VIEWER, &ship_sunk(FAR_SHIP)),
            "a ship beyond interest leaked to the viewer through its events"
        );
    }

    /// The other half: the same event about a hull the viewer can see still
    /// arrives. Without this the filter could be made to pass by dropping
    /// everything.
    #[test]
    fn an_event_about_a_ship_the_viewer_can_see_is_sent() {
        let mgr = world();
        assert!(
            mgr.should_replicate_entity(VIEWER, EntityId::new(VIEWER_SHIP)),
            "the fixture's own ship is not visible, so this proves nothing"
        );
        assert!(
            NetServer::event_reaches(&mgr, VIEWER, &ship_sunk(VIEWER_SHIP)),
            "an event about a visible ship was dropped"
        );
    }

    /// Bug №634: chat is routed by its channel, not by the entity in it.
    /// `All` names no subject — everyone on the server is in the chat. A
    /// narrower channel is about the sender: the crew that can see the
    /// player hears them, interest decides; a far player's narrow chat must
    /// not reach a viewer who cannot see them. (The command path refuses
    /// Team/Whisper outright, so Ship is the only narrow channel that
    /// reaches the wire as an event.)
    #[test]
    fn chat_events_are_routed_by_their_channel() {
        let mgr = world();
        let author = EntityId::new(VIEWER_PLAYER_ENTITY);
        let all_chat = GameEvent::ChatReceived {
            player: author,
            message: "hello all".into(),
            channel: ChatChannel::All,
        };
        let ship_chat = GameEvent::ChatReceived {
            player: author,
            message: "hello ship".into(),
            channel: ChatChannel::Ship,
        };
        let far_chat = GameEvent::ChatReceived {
            player: EntityId::new(FAR_PLAYER_ENTITY),
            message: "hello ship".into(),
            channel: ChatChannel::Ship,
        };

        assert!(
            NetServer::event_subjects(&all_chat).is_empty(),
            "all-chat named a subject, so interest would filter what cannot be filtered"
        );
        assert!(
            NetServer::event_subjects(&ship_chat).contains(&author),
            "ship-chat named no subject, so it would broadcast to the whole server"
        );
        assert!(
            NetServer::event_reaches(&mgr, VIEWER, &all_chat),
            "a viewer must receive all-chat"
        );
        assert!(
            NetServer::event_reaches(&mgr, VIEWER, &ship_chat),
            "a crewmate must receive the ship channel of a player they can see"
        );
        assert!(
            !NetServer::event_reaches(&mgr, VIEWER, &far_chat),
            "a far player's narrow chat leaked through the event path"
        );
    }

    /// Stage 2 (`say`): the announcement reaches every viewer wherever their
    /// interest sits — the words have no subject to filter on, so a viewer
    /// whose snapshot shares nothing with the event still gets them (the
    /// same rule all-chat reads).
    #[test]
    fn an_announcement_reaches_every_viewer_wherever_their_interest_sits() {
        let mgr = world();
        assert!(
            !mgr.should_replicate_entity(VIEWER, EntityId::new(FAR_SHIP)),
            "the fixture is not actually invisible, so this proves nothing"
        );
        let announcement = GameEvent::Announcement {
            text: "server stops in 10 s".into(),
        };
        assert!(
            NetServer::event_subjects(&announcement).is_empty(),
            "the announcement named a subject, so its fan-out would be filtered"
        );
        assert!(
            NetServer::event_reaches(&mgr, VIEWER, &announcement),
            "an operator's announcement was dropped on a viewer without overlapping interest"
        );
    }

    /// `entity_layers` never holds bulkheads or pumps. They reach a viewer only
    /// after the emitter registers the hull they hang off — the explicit rule
    /// that replaces the old "untracked means visible" broadcast.
    #[test]
    fn a_registered_bulkhead_inherits_its_owners_interest() {
        let mgr = world();
        mgr.register_subject_owner(EntityId::new(BULKHEAD), EntityId::new(VIEWER_SHIP));
        let event = GameEvent::BulkheadStateChanged {
            bulkhead: EntityId::new(BULKHEAD),
            is_sealed: true,
        };
        assert!(
            NetServer::event_reaches(&mgr, VIEWER, &event),
            "a registered bulkhead on a visible hull was silently dropped"
        );
    }

    /// The defect itself: an id nobody registered used to reach every viewer,
    /// because `should_replicate_subject` treated "unknown" as "visible".
    #[test]
    fn an_unregistered_subject_is_not_reported_as_visible() {
        let mgr = world();
        assert!(
            !mgr.should_replicate_subject(VIEWER, EntityId::new(BULKHEAD)),
            "an id the manager has never seen was treated as visible"
        );
        let event = GameEvent::PumpStateChanged {
            pump: EntityId::new(BULKHEAD),
            is_active: true,
        };
        assert!(
            !NetServer::event_reaches(&mgr, VIEWER, &event),
            "an unregistered pump reached a viewer"
        );
        assert!(
            !mgr.should_replicate_subject(VIEWER, EntityId::new(FAR_SHIP)),
            "a tracked ship outside interest was treated as visible"
        );
    }

    /// One visible subject is enough. A player who can see the hull that was
    /// hit needs the hit even when the shell has already flown out of range.
    #[test]
    fn one_visible_subject_is_enough() {
        let mgr = world();
        let event = GameEvent::PlayerSpawned {
            // Own crewman (visible) aboard a hull nobody can see.
            player: EntityId::new(VIEWER_PLAYER_ENTITY),
            ship: EntityId::new(FAR_SHIP),
            position: Vec3f::ZERO,
        };
        assert!(
            NetServer::event_reaches(&mgr, VIEWER, &event),
            "an event was dropped although one of its subjects was visible"
        );

        // Neither subject visible ⇒ dropped.
        let event = GameEvent::PlayerSpawned {
            player: EntityId::new(FAR_PLAYER_ENTITY),
            ship: EntityId::new(FAR_SHIP),
            position: Vec3f::ZERO,
        };
        assert!(
            !NetServer::event_reaches(&mgr, VIEWER, &event),
            "an event about two invisible subjects reached the viewer"
        );
    }

    /// Match and team state name no entity and go to everyone who has a world.
    #[test]
    fn an_event_with_no_subject_reaches_a_tracked_viewer() {
        let mgr = world();
        let event = GameEvent::MatchStateChanged {
            state: MatchState::Starting,
        };
        assert!(NetServer::event_reaches(&mgr, VIEWER, &event));
        assert!(NetServer::event_reaches(
            &mgr,
            VIEWER,
            &GameEvent::TeamScoreChanged { team: 0, score: 3 }
        ));
    }

    /// A connection the game layer has not registered yet has no world, and
    /// Bug №164 already holds its first full state back for that reason. Events
    /// follow the same rule instead of describing a world it has not been given.
    #[test]
    fn a_viewer_the_game_layer_has_not_registered_yet_hears_nothing() {
        let mgr = world();
        let unregistered = 99;
        assert!(!mgr.has_player(unregistered));
        assert!(!NetServer::event_reaches(
            &mgr,
            unregistered,
            &ship_sunk(VIEWER_SHIP)
        ));
        assert!(
            !NetServer::event_reaches(
                &mgr,
                unregistered,
                &GameEvent::MatchStateChanged {
                    state: MatchState::Starting,
                }
            ),
            "an untracked viewer was handed a match event"
        );
    }
}

/// Bug №749: a client that dies without a disconnect leaves its session in
/// the maps until the timeout sweep runs. A live client re-connecting over
/// that same UDP port — the OS hands fresh sockets the dead one's port —
/// must reach the handshake instead of being swallowed by the zombie's
/// session: the swallowed newcomer starves forever (no first full), while
/// every input it sends rides the zombie's session and is answered
/// `accepted = false` from the despawned player it can never see.
#[cfg(test)]
mod address_reconnect_tests {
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
        session_rejects: Arc<AtomicU64>,
        peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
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
            pending_challenges: Arc::new(RwLock::new(HashMap::with_capacity(
                PENDING_CHALLENGE_CAP,
            ))),
            session_rejects: Arc::new(AtomicU64::new(0)),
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
    fn the_claimed_address_retires_its_old_session_with_one_timeout_event() {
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
                Ok(ServerEvent::ClientTimeout { connection_id: 5 })
            ),
            "the leftover's despawn rides the same event the sweep would raise"
        );
        assert!(rx.try_recv().is_err(), "exactly one event, not a storm");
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
        let mut saw_connected = false;
        while let Ok(event) = events.try_recv() {
            match event {
                ServerEvent::ClientTimeout { connection_id: 1 } => saw_timeout = true,
                ServerEvent::ClientConnected {
                    connection_id: 2, ..
                } => saw_connected = true,
                ServerEvent::PacketReceived { .. } | ServerEvent::PacketSent { .. } => {}
                other => panic!("unexpected event on the re-handshake: {other:?}"),
            }
        }
        assert!(saw_timeout, "the game layer learned the zombie is gone");
        assert!(saw_connected, "the game layer learned the newcomer arrived");
        assert_eq!(
            f.session_rejects.load(Ordering::Relaxed),
            0,
            "an honest re-handshake must not surface as session rejects"
        );
        assert_eq!(
            f.dropped.load(Ordering::Relaxed),
            0,
            "every history-critical event fit the queue"
        );
    }
}

#[cfg(test)]
mod buffer_expansion_tests {
    use super::*;

    /// №755: the owner ordered every buffer expanded with the resident-RAM
    /// headroom to boot. These pins keep the sizes from silently creeping
    /// back down: a shrink here is a failed build, not a slow regression.
    #[test]
    fn the_expanded_buffer_budget_is_pinned() {
        assert_eq!(ServerConfig::default().snapshot_history, 512);
        assert_eq!(EVENT_QUEUE_LIMIT, 16384);
        assert_eq!(OUTBOX_QUEUE_LIMIT, 32768);
        assert_eq!(CRITICAL_OUTBOX_QUEUE_LIMIT, 4096);
        assert_eq!(MAX_PENDING_CONFIRMS, 16);
    }

    /// Bug №879: the sizes in `ConnectionConfig` are not documentation — they
    /// have to reach the OS socket the server actually receives on. The client
    /// already does this; this test fails if the server keeps binding a raw
    /// `UdpSocket` with the platform defaults.
    #[tokio::test]
    async fn the_server_socket_honours_the_configured_udp_buffer_sizes() {
        let requested = 2 * 1024 * 1024;
        let config = ServerConfig {
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            connection_config: ConnectionConfig {
                send_buffer_size: requested,
                receive_buffer_size: requested,
                ..ConnectionConfig::default()
            },
            ..ServerConfig::default()
        };
        let server = NetServer::new(config).await.expect("the server must bind");
        let socket = socket2::SockRef::from(&*server.socket);
        let send = socket.send_buffer_size().expect("SO_SNDBUF is readable");
        let recv = socket.recv_buffer_size().expect("SO_RCVBUF is readable");
        assert!(
            send >= requested,
            "SO_SNDBUF was not applied to the server socket: {send} < {requested}"
        );
        assert!(
            recv >= requested,
            "SO_RCVBUF was not applied to the server socket: {recv} < {requested}"
        );
    }
}

#[cfg(test)]
mod stage_one_sequence_tests {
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
        assert!(
            !NetServer::session_gate_with_tick(
                &conn,
                kind,
                &input_bytes(session, u32::MAX),
                Some(41)
            ),
            "u32::MAX would pin the connection's watermark forever"
        );
        assert!(!NetServer::session_gate_with_tick(
            &conn,
            kind,
            &input_bytes(session, 100),
            Some(41)
        ));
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
        let windows: Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let stale: SocketAddr = "127.0.0.1:4400".parse().unwrap();
        windows.lock().insert(
            stale,
            (
                Instant::now() - PEER_TABLE_TTL - Duration::from_secs(1),
                crate::auth::ReplayWindow::default(),
            ),
        );
        for i in 0..=CONNECT_TABLE_CAP {
            let addr: SocketAddr = format!("127.0.0.1:{}", 4500 + i).parse().unwrap();
            windows
                .lock()
                .insert(addr, (Instant::now(), crate::auth::ReplayWindow::default()));
        }

        let mut swept = Instant::now();
        sweep_peer_replay(&windows, &mut swept);
        assert!(
            !windows.lock().contains_key(&stale),
            "a sweep must not depend on the current packet being replay-checked"
        );
    }
}

#[cfg(test)]
mod stage_two_command_tests {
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
        session_rejects: Arc<AtomicU64>,
        peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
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
            pending_challenges: Arc::new(RwLock::new(HashMap::with_capacity(
                PENDING_CHALLENGE_CAP,
            ))),
            session_rejects: Arc::new(AtomicU64::new(0)),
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
                let mut header =
                    PacketHeader::new(PacketType::Fragment, channel, *counter, 0, 0, 0);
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
        windows: &Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
        addr: SocketAddr,
        seq: u64,
    ) -> bool {
        // Clone: a probe must not consume the sequence from the live window.
        let mut window = windows
            .lock()
            .get(&addr)
            .expect("the peer has a replay window")
            .1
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
        f.peer_replay.lock().insert(
            addr,
            (Instant::now(), crate::auth::ReplayWindow::starting_at(seed)),
        );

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
                before.accept(seq),
                after.accept(seq),
                "an unproven handshake packet changed the replay window"
            );
        }
        assert!(
            !after.accept(9_002),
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
}

#[cfg(test)]
mod stage_one_transport_gate_tests {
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
        peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, crate::auth::ReplayWindow)>>>,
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

        fn admit(
            &mut self,
            datagram: &[u8],
            addr: SocketAddr,
            cap: f64,
        ) -> Result<ValidatedDatagram, InboundRejection> {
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
        fixture
            .peer_replay
            .lock()
            .insert(addr, (Instant::now(), window));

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
}

/// Stage I: a bounded outbox is allowed to say "not right now", but it is not
/// allowed to lose a packet just because the writer was briefly behind.
#[cfg(test)]
mod outbox_overflow_recovery_tests {
    use super::*;

    #[test]
    fn a_full_channel_defers_the_packet_instead_of_dropping_it() {
        let (tx, mut rx) = mpsc::channel::<u8>(1);
        let overflow = Mutex::new(VecDeque::new());
        let dropped = AtomicU64::new(0);

        assert_eq!(
            offer_outbox_item(&tx, &overflow, &dropped, 1),
            OutboxAdmission::Queued
        );
        assert_eq!(
            offer_outbox_item(&tx, &overflow, &dropped, 2),
            OutboxAdmission::Deferred,
            "a full outbox discarded a packet instead of recovering it"
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 0);
        assert_eq!(
            take_deferred_outbox_item(&overflow, &Mutex::new(VecDeque::new())),
            Some(2)
        );
        assert_eq!(rx.try_recv().unwrap(), 1);
    }

    #[test]
    fn critical_overflow_is_drained_before_normal_overflow() {
        let critical = Mutex::new(VecDeque::from(vec![10u8, 11]));
        let normal = Mutex::new(VecDeque::from(vec![20u8]));
        assert_eq!(take_deferred_outbox_item(&critical, &normal), Some(10));
        assert_eq!(take_deferred_outbox_item(&critical, &normal), Some(11));
        assert_eq!(take_deferred_outbox_item(&critical, &normal), Some(20));
        assert_eq!(take_deferred_outbox_item(&critical, &normal), None);
    }

    #[test]
    fn the_recovery_queue_is_itself_bounded() {
        let (tx, _rx) = mpsc::channel::<u8>(1);
        let overflow = Mutex::new(VecDeque::new());
        let dropped = AtomicU64::new(0);
        assert_eq!(
            offer_outbox_item(&tx, &overflow, &dropped, 0),
            OutboxAdmission::Queued
        );
        for _ in 0..OUTBOX_OVERFLOW_LIMIT {
            assert_eq!(
                offer_outbox_item(&tx, &overflow, &dropped, 7u8),
                OutboxAdmission::Deferred
            );
        }
        assert_eq!(
            offer_outbox_item(&tx, &overflow, &dropped, 255),
            OutboxAdmission::Dropped,
            "the overflow grew without a bound"
        );
        assert_eq!(dropped.load(Ordering::Relaxed), 1);
    }
}
