//! The connection layer: wire budget, session state and the transport
//! bookkeeping of one peer.
//!
//! The implementation is split by concern into submodules; everything they
//! define is re-exported here, so `connection::Foo` keeps naming what it always
//! named.

use crate::bandwidth::{BandwidthLimiter, BandwidthTracker};
use crate::channel::{Channel, ChannelConfig};
use crate::command::CommandGate;
use crate::fragment::FragmentAssembler;
use crate::snapshot::LAYER_COUNT;
use parking_lot::Mutex;
use rfs_core::packet::*;
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

mod admission;
mod lifecycle;
mod outgoing;
mod receive;
mod reliable;
mod send;
mod wire;

pub use outgoing::*;
pub use wire::*;

/// Bug №239: this is a re-export of the protocol's single wire budget, not a
/// second number. The core constant is the one place the MTU is stated; a
/// restatement here would drift silently the next time someone alters either
/// copy.
pub const MAX_PACKET_SIZE: usize = rfs_core::packet::MAX_PACKET_SIZE;

/// Bug №239 (addendum): the deserialize cap for one message — the number the
/// DoS guard in `server.rs` and `client.rs` enforces before any payload is
/// believed (bug №732 reworded the guard from a bincode Option to an explicit
/// length check; the number and its authority did not move). Those two files
/// used to restate `1024 * 1024` independently, which is precisely the defect
/// an alias exists to stop: a wire number lives here, once, and the framings
/// alias it. (The fragment
/// reassembly ceiling, `MAX_REASSEMBLED_SIZE`, is a different limit by role
/// and stays its own statement — see the registry entry.)
pub const WIRE_LIMIT: u64 = 1024 * 1024;

/// Bug №167: how many out-of-order reliable sequences the SACK tracker keeps
/// before the oldest gap is forgotten. A forgotten gap simply means the peer
/// keeps that entry in its queue a little longer — it is not a correctness
/// problem, only a memory/latency trade-off.
const SACK_TRACKED_GAPS: usize = 256;

/// Round-trip samples tied to the heartbeat they belong to.
///
/// The old measurement was `last_heartbeat.elapsed()` on receipt of ANY
/// `HeartbeatAck`: a retransmitted beat made the ack look like it answered the
/// original send, so the sample included a whole RTO (up to 500 ms) and the
/// EWMA sat at hundreds of milliseconds even on loopback. Each send now carries
/// a token, the peer echoes it, and a sample is taken only when the echo names
/// a send this side actually made.
#[derive(Debug, Default)]
pub struct HeartbeatTracker {
    inner: Mutex<HeartbeatTrackerInner>,
}

#[derive(Debug, Default)]
struct HeartbeatTrackerInner {
    next: u64,
    /// Oldest first; bounded so a peer that never answers cannot grow it.
    outstanding: VecDeque<(u64, Instant)>,
}

impl HeartbeatTracker {
    /// How many unanswered sends are remembered.
    pub const MAX_OUTSTANDING: usize = 8;

    /// Stamp one send and return the wire token (an exactly representable
    /// `f64`, since tokens are small integers).
    pub fn stamp(&self) -> f64 {
        let mut inner = self.inner.lock();
        inner.next = inner.next.wrapping_add(1);
        if inner.next == 0 {
            inner.next = 1;
        }
        let token = inner.next;
        inner.outstanding.push_back((token, Instant::now()));
        while inner.outstanding.len() > Self::MAX_OUTSTANDING {
            inner.outstanding.pop_front();
        }
        token as f64
    }

    /// Resolve an echoed token into the round trip of THAT send. `None` for a
    /// token this side never sent (or one already resolved): a retransmitted
    /// ack cannot be priced twice, and a stale echo cannot move the average.
    pub fn resolve(&self, echoed: f64) -> Option<Duration> {
        if !echoed.is_finite() || echoed < 1.0 || echoed > u64::MAX as f64 {
            return None;
        }
        let token = echoed as u64;
        let mut inner = self.inner.lock();
        let index = inner
            .outstanding
            .iter()
            .position(|(outstanding, _)| *outstanding == token)?;
        let (_, sent_at) = inner.outstanding.remove(index)?;
        Some(sent_at.elapsed())
    }

    /// Re-stamp one outstanding send as "just left" when its datagram is
    /// retransmitted. The ack that finally arrives answers the RESEND, not the
    /// original: pricing it from the first transmission folds a whole RTO
    /// into the sample and inflates the EWMA the resync pacing reads.
    pub fn refresh(&self, echoed: f64) -> bool {
        if !echoed.is_finite() || echoed < 1.0 || echoed > u64::MAX as f64 {
            return false;
        }
        let token = echoed as u64;
        let mut inner = self.inner.lock();
        match inner
            .outstanding
            .iter_mut()
            .find(|(outstanding, _)| *outstanding == token)
        {
            Some((_, sent_at)) => {
                *sent_at = Instant::now();
                true
            }
            None => false,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ConnectionConfig {
    pub max_packet_size: usize,
    pub connection_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub reliable_window: u32,
    pub send_buffer_size: usize,
    pub receive_buffer_size: usize,
    pub channels: Vec<ChannelConfig>,
    /// Bug №176: the server used one process-wide limiter for every
    /// connection, so one noisy client spent everyone else's budget. Each
    /// connection now carries its own bucket.
    pub max_bandwidth_bps: f64,
    /// Bug №671: the connection's own rate tracker lives on this window.
    /// Default is one second; the server passes its configured value down.
    pub bandwidth_window: Duration,
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            max_packet_size: MAX_PACKET_SIZE,
            connection_timeout: CONNECTION_TIMEOUT,
            heartbeat_interval: HEARTBEAT_INTERVAL,
            reliable_window: MAX_RELIABLE_WINDOW,
            send_buffer_size: 1024 * 1024,
            receive_buffer_size: 1024 * 1024,
            max_bandwidth_bps: 512.0 * 1024.0,
            bandwidth_window: Duration::from_secs(1),
            channels: vec![
                ChannelConfig::new(ChannelType::UnreliableSequenced, 100),
                // Bug №215: the reliable ledgers hold retransmittable payload
                // bytes. A burst of commands must not evict a queued ack
                // answer, hence the wider buffer than the unreliable group.
                ChannelConfig::new(ChannelType::ReliableOrdered, 1000),
                ChannelConfig::new(ChannelType::ReliableUnordered, 100),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionState {
    Connecting,
    Connected,
    Disconnecting,
    Disconnected,
}

/// Bug №215: what `track_received_reliable` decided about a reliable sequence.
/// `Duplicate` is receiver-side suppression: a retransmitted payload whose
/// first delivery the peer never acked (our ack was lost) must not apply
/// twice. `None` is "not a reliable channel at all".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReliableArrival {
    New,
    Duplicate,
}

/// What `handle_packet` hands back: the reply packets for the transport plus
/// the arrival verdict the caller's dispatch needs for reliable payloads.
#[derive(Debug)]
pub struct PacketOutcome {
    /// Packets to send back (server.rs `send_packet`, client handler).
    pub outgoing: Vec<OutgoingPacket>,
    /// Reliable-arrival verdict for THIS datagram (`None` on unreliable
    /// channels). Command processing gates on `Some(New)`: a retransmitted
    /// Command must not run twice just because our ack of the first one was
    /// lost in transit.
    pub reliable_arrival: Option<ReliableArrival>,
}

pub struct Connection {
    pub id: u32,
    pub addr: SocketAddr,
    pub state: Mutex<ConnectionState>,
    pub config: ConnectionConfig,
    pub channels: Vec<Channel>,
    /// Bug №1059: one counter per sequence space. The receiver's cumulative
    /// ack is a statement about the RELIABLE stream only (`reliable_hcr`), so
    /// an unreliable datagram must never consume a reliable number: the
    /// receiver would see a hole it can never fill and the mark would freeze
    /// at the first interleaved unreliable send. Unreliable traffic keeps its
    /// own counter; nothing tracks it cumulatively.
    pub reliable_sequence: Mutex<u32>,
    pub unreliable_sequence: Mutex<u32>,
    pub remote_sequence: Mutex<u32>,
    pub remote_ack: Mutex<u32>,
    pub remote_ack_bitfield: Mutex<u32>,
    pub pending_acks: Mutex<VecDeque<u32>>,
    /// How many entries `pending_acks` has dropped to its window cap. Bug №786
    /// (the count itself was introduced under the canceled warnings registry,
    /// which called this №272 — .DOC/BUGS.md's №272 is an unrelated render
    /// defect).
    ///
    /// The drop itself is not data loss — the reliable send ledger (bug №215,
    /// 2026-10-20) holds the packet bytes and retransmits independently of
    /// this mirror; `pending_acks` is pure GC bookkeeping under the window cap
    /// (bug №14). What was costing real money was LOGGING each drop: at
    /// 200 bots one 30 s run produced 20127 of these lines, all from the tick
    /// loop, and the `sim` phase grew 5.5 -> 14.9 ms with a constant 8 ships
    /// and 200 players. Same reasoning already applied to layer stalls in
    /// client.rs: a per-occurrence log turns the recovery path into the load
    /// generator. The count stays exact and is read by the caller that reports
    /// it; the log is gone.
    pub pending_ack_drops: AtomicU64,
    /// Bug №786: the drops total the once-a-second sweep has already
    /// reported. The sweep reads NEW drops through this mark — a cumulative
    /// read repeated the same total every second for the rest of the session
    /// once any entry had aged out (228 lines for one acceptance client).
    pub drop_report_mark: AtomicU64,
    /// First dropped sequence, kept so a periodic summary can say which window
    /// overflowed rather than only how often.
    pub first_pending_ack_drop: Mutex<Option<u32>>,
    pub last_received: Mutex<Instant>,
    pub last_sent: Mutex<Instant>,
    pub last_heartbeat: Mutex<Instant>,
    pub rtt: Mutex<Duration>,
    /// Round-trip samples keyed by the heartbeat they answer (see
    /// [`HeartbeatTracker`]); the pacing stamp above stays for
    /// `should_send_heartbeat` only.
    heartbeat_tracker: HeartbeatTracker,
    pub bandwidth: BandwidthTracker,
    /// Bug №219: when this connection came into being. An in-flight handshake
    /// cannot be distinguished from a stalled one by `last_received` (a live
    /// client keeps the heartbeat moving), so the "player never registered"
    /// reaper needs its own clock anchored at connection creation.
    connected_since: Instant,
    pub client_id: Mutex<Option<u32>>,
    pub player_entity: Mutex<Option<EntityId>>,
    pub ship_entity: Mutex<Option<EntityId>>,
    /// Next Fragment msg_id, PER original packet type.
    ///
    /// One counter for the whole connection was a brick waiting to happen:
    /// the receiver's anti-poison rule drops a fragment whose msg_id jumped
    /// more than `MAX_FORWARD_JUMP` (1024) ahead of the last one seen for that
    /// type, and it never advances the mark on a rejected fragment. On a busy
    /// server the shared counter moves thousands of times per second through
    /// State/StateDelta, so a rare type (Event, MapDescription, CommandAck)
    /// could find its second message already >1024 ahead and be dropped
    /// forever. Per-type counters keep each type's own stream contiguous, so
    /// the jump guard stays exactly as strict for a lying sender.
    pub fragment_ids: Mutex<HashMap<u8, u32>>,
    pub fragment_assembler: Mutex<FragmentAssembler>,
    /// Bug №167: highest CONTIGUOUS reliable sequence received from the peer.
    /// Everything at or below it is acknowledged cumulatively.
    reliable_hcr: Mutex<u32>,
    /// Bug №167: reliable sequences received ABOVE `reliable_hcr` (out of order).
    /// These become the SACK bits, so a gap no longer pins the peer's queue.
    reliable_gaps: Mutex<BTreeSet<u32>>,
    /// Bug №176: this connection's own send budget. A single shared server-wide
    /// limiter let one chatty client starve every other connection.
    bandwidth_limiter: BandwidthLimiter,
    /// Bug №267 (A): layers this client asked to resync immediately. Consumed
    /// by the snapshot pass on the next tick, so a stalled layer heals in one
    /// round trip instead of waiting out the scheduled cadence.
    resync_requests: Mutex<[bool; LAYER_COUNT]>,
    /// Bug №30 (B): the applied ticks this client REPORTED per layer
    /// (LayerSync). Monotonic by merge: a duplicated or reordered report can
    /// only be stale, never a rewind — the confirmed base of a layer moves
    /// forward onto these numbers, never across them. This is the server's
    /// half of №30's fix: it is what replaces the old "the base is whatever
    /// we last queued" bookkeeping.
    reported_applied: Mutex<[u64; LAYER_COUNT]>,
    /// Bug №742: has ANY LayerSync report arrived yet. Applied tick 0 is a
    /// real, reportable value (the client applied a full state whose tick
    /// happened to be 0), so "no measurement yet" cannot be read off
    /// `reported_applied` itself — the applied-lag gauge needs this one bit
    /// to know it holds a datapoint and not the pre-first-report void.
    report_seen: AtomicBool,
    /// Stage I: the outbound HMAC sequence is no longer per connection.
    /// The handshake and every admitted send share one per-address counter in
    /// `WireAuth`, so a fresh connection cannot restart behind the client's
    /// replay window. See `server::next_out_seq`.
    /// Bug №216: this connection's session number. Minted once by whoever
    /// creates the connection and communicated to the client inside
    /// `ConnectAcceptPacket`; every inbound Heartbeat/Input/Command must echo
    /// it and every outbound packet of those types carries it. A value of 0
    /// means "not negotiated yet" — the client carries that only before its
    /// first accept.
    session: Mutex<u128>,
    /// Bug №993: the client nonce this address was admitted under, kept on
    /// the session itself. `WireAuth`'s peer table remembers it only when a
    /// PSK is configured (the unsigned dialect installs no keys at all), so
    /// without this a retried Connect from an already-connected client fell
    /// back into the challenge flow, and its Confirm then replaced the live
    /// session instead of the retry being answered idempotently.
    admitted_client_nonce: Mutex<Option<u128>>,
    /// Stage II: per-connection command dedup and rate limit. Kept on the
    /// connection (not in an address-keyed server table) so a reconnect gets
    /// a fresh budget and a dropped client leaves no residue behind.
    command_gate: Mutex<CommandGate>,
    /// Stage I: per-connection resync quota. An authenticated client should not
    /// be able to force repeated full-layer rebuilds by spamming requests.
    resync_gate: Mutex<crate::limits::RateWindow>,
    /// Stage I: one rolling counter PER admitted packet type. The type gate is
    /// checked after the session echo, so a spoofed source cannot spend a
    /// legitimate client's allowance.
    packet_rates: Mutex<HashMap<u8, crate::limits::RateWindow>>,
    /// Stage I: when the expensive static map was last serialized for this
    /// client. Retried Connects still get a cheap accept; they no longer rebuild
    /// the whole description on every retry.
    map_description_sent_at: Mutex<Option<Instant>>,
}

/// Bug №216: the session value meaning "no session negotiated". The accept
/// always carries a minted (non-zero) value; zero on the wire means the
/// sender never received an accept and its packets are refused.
pub const SESSION_UNSET: u128 = 0;

#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("Serialization error: {0}")]
    Serialization(#[from] bincode::Error),
    #[error("Invalid packet type: {0}")]
    InvalidPacketType(u8),
    #[error("Packet too large: {0} > {1}")]
    PacketTooLarge(usize, usize),
    #[error("Packet too small: {0} < {1}")]
    PacketTooSmall(usize, usize),
    #[error("Connection timed out")]
    Timeout,
    #[error("Connection closed")]
    Closed,
}

#[cfg(test)]
mod wire_budget_tests;

#[cfg(test)]
mod resync_request_tests;

#[cfg(test)]
mod sack_tests;

#[cfg(test)]
mod heartbeat_tests;

#[cfg(test)]
mod applied_report_tests;

#[cfg(test)]
mod ledger_tests;

#[cfg(test)]
mod quiet_client_traffic_tests;

#[cfg(test)]
mod pending_ack_report_tests;

#[cfg(test)]
mod packet_rate_gate_tests;
