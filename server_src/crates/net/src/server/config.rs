//! Server configuration and the module-level bounds the other server
//! modules share: queue capacities, handshake timers, rate-limiter shapes.

use crate::connection::ConnectionConfig;
use rfs_core::spatial::InterestConfig;
use rfs_core::time::TICK_RATE;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

/// Token bucket for inbound Connects from one source address (bug №27).
/// Burst 4, refill 4/sec: a legitimate client (1 Connect + 250 ms retries
/// while the Accept is in flight) never notices; a sprayer is capped.
pub(super) const CONNECT_BURST: f64 = 4.0;
pub(super) const CONNECT_REFILL_PER_SEC: f64 = 4.0;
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
pub(super) const FIRST_FULL_BUDGET_PER_ROUND: usize = 4;

/// Bug №216: how many un-confirmed connect challenges may be pending at once.
/// A challenge is per (claimed) address and lives until the nonce comes back
/// or the TTL expires, so the table is the one state an address sprayer can
/// grow — it must be finite.
pub(super) const PENDING_CHALLENGE_CAP: usize = 1024;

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
pub(super) const CHALLENGE_TTL: Duration = Duration::from_secs(15);
/// Bug №902: how often an unanswered challenge is repeated while its TTL is
/// still open. UDP can lose the Challenge, and the client waits for it before
/// it retries Connect; the server repeating its own answer makes the handshake
/// recover without the client having to time out first. Two seconds keeps at
/// most eight copies inside the TTL and is far below the client's retry cadence.
pub(super) const CHALLENGE_RESEND_INTERVAL: Duration = Duration::from_secs(2);
/// Bug №216: a Connect signed with a session it does not know — the spoof
/// shape. Counted, not chatty: one line per 1024 rejections keeps the flood
/// visible without turning the log into the attack's amplifier.
pub(super) const SESSION_REJECT_LOG_EVERY: u64 = 1024;

/// Bug №219: how long a Connected connection may go without its game-layer
/// player being registered. The snapshot gate (send_snapshots, №164) holds
/// every byte back until `interest_manager.has_player` is true, so an
/// unregistered player is a client that receives nothing — and, without this
/// reaper, waits forever on a silent socket. Registration in the happy path
/// happens in milliseconds (a spawn on ClientConnected), so ten seconds is
/// far beyond any legitimate stall and short enough to notice a wiring hole
/// "forgot to add the player" during one run, not a session later.
pub(super) const PLAYER_WAIT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub(super) struct ConnectLimit {
    pub(super) tokens: f64,
    pub(super) last: Instant,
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
    /// parsed. `enable_inbound_limit = false` does NOT disable the bound: it
    /// selects [`crate::limits::DEFAULT_MAX_INBOUND_BPS`] (see
    /// `limits::effective_inbound_bps`), so a config typo cannot remove the
    /// cap. `true` uses this value, still clamped to the ceiling.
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
            // Bug №878: egress was unlimited unless a caller remembered to opt
            // in, and `main.rs` used `..Default::default()`, so the server
            // path never did. 4 MiB/s per connection is well above a normal
            // client's snapshot+ack traffic and still bounds a runaway one.
            max_bandwidth_bps: 4.0 * 1024.0 * 1024.0,
            enable_bandwidth_limit: true,
            max_inbound_bps: crate::limits::DEFAULT_MAX_INBOUND_BPS,
            enable_inbound_limit: false,
            bandwidth_window: Duration::from_secs(1),
            auth_token: None,
        }
    }
}
