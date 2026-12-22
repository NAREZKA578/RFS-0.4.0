//! The UDP server, split by concern.
//!
//! `mod.rs` owns the `NetServer` handle itself and the public re-exports; the
//! submodules own one stage each: the inbound pipeline and its gates, the
//! handshake and session checks, the outbox and send paths, snapshot
//! publication, connection admission/retirement, and the lifecycle API.

use self::auth::WireAuth;
use self::config::ConnectLimit;
use self::handshake::PendingChallenge;
use self::layers::ClientLayerTrack;
use self::outbox::OutboxItem;
use self::snapshots::FirstFullQueue;
use self::tables::PeerReplay;
use crate::bandwidth::BandwidthTracker;
use crate::connection::Connection;
use crate::fragment::FragmentBudget;
use crate::interest::InterestManager;
use crate::snapshot::{DeltaCompressor, LayerBase, SnapshotBuffer, LAYER_COUNT};
use parking_lot::{Mutex, RwLock};
use rfs_core::time::Tick;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod admission;
mod auth;
mod config;
mod events;
mod gate;
mod handshake;
mod inbound;
mod layers;
mod lifecycle;
mod outbox;
mod send;
mod session;
mod snapshots;
mod tables;
mod wire;

#[cfg(test)]
mod tests;

pub use self::config::ServerConfig;
#[allow(unused_imports)]
pub(crate) use self::config::{
    CRITICAL_EVENT_OVERFLOW_LIMIT, CRITICAL_EVENT_QUEUE_LIMIT, CRITICAL_OUTBOX_QUEUE_LIMIT,
    EVENT_QUEUE_LIMIT, OUTBOX_OVERFLOW_LIMIT, OUTBOX_QUEUE_LIMIT,
};
pub use self::events::{EventLane, EventSink, ServerEvent, ServerEventReceiver};
#[allow(unused_imports)]
pub(crate) use self::layers::MAX_PENDING_CONFIRMS;
pub use self::session::{SessionGateRejection, SessionRejectCounters, SESSION_REJECT_LABELS};
#[allow(unused_imports)]
pub(crate) use self::wire::WIRE_LIMIT;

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
    /// MATCH-02: shared, not copied, because the receive task outlives the
    /// match and must hand every newly admitted client the CURRENT id. A plain
    /// `Uuid` captured at `start` would keep accepting clients into the match
    /// the server has already left.
    match_id: Arc<RwLock<Uuid>>,
    /// Per-address Connect token buckets (bug №27).
    connect_limits: Arc<Mutex<HashMap<SocketAddr, ConnectLimit>>>,
    /// Stage I: timer for the connect table's regular TTL sweep.
    connect_swept: Arc<Mutex<Instant>>,
    /// Stage I: inbound replay windows, shared with the send loop so TTL
    /// cleanup runs on a timer even while no datagrams arrive.
    peer_replay: Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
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
    /// does not match the connection the address is bound to (or a tick the
    /// server clock cannot believe) — the spoof/poison signature. Dropped
    /// before any state is touched; the per-reason split lives beside the total.
    session_rejects: Arc<SessionRejectCounters>,
}
