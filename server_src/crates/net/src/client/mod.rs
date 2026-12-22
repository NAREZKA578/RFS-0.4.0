//! Client-side networking: the UDP client, its event stream and its config.
//!
//! The implementation is split by concern rather than by size:
//!
//! - [`session`] owns the handshake and the connect/disconnect lifecycle;
//! - [`receive`] is the socket loop, [`dispatch`] turns one datagram into state;
//! - [`replication`] applies snapshots and layered deltas;
//! - [`send`] is the outbound loop and the sealed send path, [`outbox`] the
//!   ordered queue the synchronous senders feed;
//! - [`events`] carries the consumer-facing events, [`keys`] the per-connect
//!   wire keys, [`config`] the knobs and [`accessors`] the diagnostics.
//!
//! The public names (`NetClient`, `ClientConfig`, `ClientEvent`,
//! `advance_world_clock`, `WIRE_LIMIT`) are re-exported here, so
//! `client::Foo` keeps resolving exactly as it did when this was one file.

use crate::bandwidth::{BandwidthLimiter, BandwidthTracker};
use crate::connection::Connection;
use crate::snapshot::{EntitySnapshot, ProjectileSnapshot, SnapshotBuffer, LAYER_COUNT};
use parking_lot::{Mutex, RwLock};
use rfs_core::packet::*;
use rfs_core::time::Tick;
use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use uuid::Uuid;

mod accessors;
mod config;
mod dispatch;
mod events;
mod keys;
mod outbox;
mod receive;
mod replication;
mod send;
mod session;

pub use config::ClientConfig;
pub use events::ClientEvent;

use events::EventSink;
use keys::WireKeys;
use outbox::OutboxItem;
use replication::{PendingLayerDeltas, ResyncRequestChannel};

/// Bug №30 (B): the applied-layer report rides the input cadence but no more
/// often than this. The report's freshness bounds how long a lost delta's
/// changes keep flowing cumulatively (from the confirmed base) before the
/// server re-anchors the layer.
///
/// Bug №742 (замер и уменьшение): the floor is 50 ms — it was 100 ms until
/// this ход measured the report's traffic and recovery roles side by side.
/// The payload is a handful of bytes, the throttle still fires only on
/// forward progress, and halving the floor halves the worst-case window
/// during which the server keeps re-anchoring off stale confirmations —
/// **≤20 tiny datagrams/sec** remains noise next to the input stream it
/// rides.
const LAYER_REPORT_INTERVAL: Duration = Duration::from_millis(50);
// Bug №30 (B): the wire report is four layers wide (LayerSyncPacket.applied).
// Core cannot see this crate's LAYER_COUNT, so the width contract is pinned
// here where the report is built; if the replication layer count ever
// changes, this fails the build instead of the wire drifting from it.
const _: () = assert!(
    LAYER_COUNT == 4,
    "LayerSyncPacket.applied is four layers wide"
);

/// Wire cap for a single postcard message (bug №732 rewords it; DoS: a
/// corrupted message framing could still OOM, so the cap keeps guarding the
/// length of the bytes we hand to a deserializer).
/// №239 addendum: an alias of the one statement in `connection`, same as the
/// server side — two framings, one number.
pub(crate) const WIRE_LIMIT: u64 = crate::connection::WIRE_LIMIT;

/// Bug №168: a legitimately reassembled message can be as large as
/// MAX_REASSEMBLED_SIZE (4 MB). Full states are the obvious case, and layered
/// StateDeltas are cut by the server at the same ceiling (up to 4096 entities
/// per layer) — rejecting them at 1 MB dropped the resync, the base never
/// moved and the layer never healed. Everything that travels inside a
/// Fragment uses the reassembly bound; fully framed small messages keep the
/// tighter 1 MB wire cap.
const REASSEMBLED_LIMIT: u64 = crate::fragment::MAX_REASSEMBLED_SIZE as u64;

/// Floor between two redundant resends of unacked inputs (bug №922). The
/// resend exists to survive loss; repeating it on every 33 ms send tick
/// tripled the input traffic and fed the server's stale-watermark path.
const INPUT_RESEND_FLOOR: Duration = Duration::from_millis(100);

/// How far a server tick read from the wire may lead the client's world clock
/// before it is treated as poisoned. The accept sets the clock to the server's
/// current tick, and layers publish every 1-2 ticks, so an honest delta cannot
/// lead it by more than a resync span; `u32::MAX` is far beyond it.
const MAX_DELTA_TICK_LEAD: u64 = 64;

/// Bug №175: capacity of the client event queue. State updates bypass it
/// (see `latest_state`), so this only has to cover the low-rate lifecycle and
/// per-entity events; a full queue means the consumer is not keeping up, and
/// the oldest event is dropped rather than growing without bound. №755:
/// ×4 from the №175 baseline (owner order 2026-11-06).
const CLIENT_EVENT_QUEUE: usize = 16384;

/// Bug №613: capacity of the outbox. Same reasoning as the event queue — a full
/// queue means the writer is not keeping up, so the newest datagram is dropped
/// and counted rather than buffered until the process dies. Generous next to
/// `CLIENT_EVENT_QUEUE` because state updates legitimately queue in bursts.
/// №755: ×4 from the №613 baseline (owner order 2026-11-06).
const CLIENT_OUTBOX_QUEUE_LIMIT: usize = 32768;

/// Move the client's world clock forward, never backward. Bug №269.
///
/// `server_tick`/`server_time` are the client's answer to "where is the world
/// now", and they are shared by every layer — but the layers arrive at
/// different rates (`LAYER_INTERVAL_TICKS = [2, u64::MAX, 1, 1]`), so an older
/// tick from a slower layer routinely lands after a newer one from a faster
/// layer. Overwriting unconditionally rewound the clock, and the stress harness
/// counts an observed tick on every change of `server_tick()`, so each rewind
/// was counted as delivery that never happened.
///
/// Returns whether the clock moved. Note the guard is on the tick alone: the
/// time is a derived quantity, so it is only taken when the tick advances and
/// can never drift out of step with it.
pub fn advance_world_clock(
    current: &mut Tick,
    current_time: &mut f64,
    incoming: u64,
    incoming_time: f64,
) -> bool {
    if incoming > current.value() {
        *current = Tick(incoming);
        *current_time = incoming_time;
        true
    } else {
        false
    }
}

/// Whether a wire tick is plausible against the world clock the client holds.
/// Zero means "no clock yet" (bootstrap); otherwise the check is an upper
/// bound only, because stale low ticks have their own guards.
fn tick_is_plausible(incoming: u64, world: u64) -> bool {
    world == 0 || incoming <= world.saturating_add(MAX_DELTA_TICK_LEAD)
}

/// Whether disconnect may abort the outbox writer. A farewell that was
/// queued lives in that writer's queue, so aborting would lose it (bug
/// №1057); with nothing queued the writer is just an idle task.
fn abort_writer_after_disconnect(farewell_queued: bool) -> bool {
    !farewell_queued
}

/// Bug №732: the size gate keeps its job but loses its shape — postcard has
/// no Options dial, so the cap is an explicit check against the slice, then
/// one decode. The bincode deserialize cap (№239-family) guarded a corrupted
/// length prefix from an OOM allocation; the same guard belongs on the
/// length of the bytes we are about to hand to a deserializer, whatever that
/// deserializer frames.
///
/// Stage II: `postcard::from_bytes` ignores trailing bytes, so a valid frame
/// followed by arbitrary garbage used to decode successfully. The wire
/// contract is one message per payload slice; `take_from_bytes` exposes the
/// remainder, and a non-empty remainder is now a decode failure.
fn deserialize_capped<T: serde::de::DeserializeOwned>(
    payload: &[u8],
    cap: u64,
) -> Result<T, bincode::Error> {
    if payload.len() as u64 > cap {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(format!(
            "payload of {} bytes exceeds the {cap}-byte parse cap",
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

fn deserialize_limited<T: serde::de::DeserializeOwned>(
    payload: &[u8],
) -> Result<T, bincode::Error> {
    deserialize_capped(payload, WIRE_LIMIT)
}

fn deserialize_reassembled<T: serde::de::DeserializeOwned>(
    payload: &[u8],
) -> Result<T, bincode::Error> {
    deserialize_capped(payload, REASSEMBLED_LIMIT)
}

pub struct NetClient {
    socket: Arc<UdpSocket>,
    config: ClientConfig,
    connection: Arc<Mutex<Option<Connection>>>,
    connection_id: Arc<Mutex<Option<u32>>>,
    /// Set while a Connect is unanswered; cleared on Accept/Reject/timeout.
    /// The retry task watches it (bug №74).
    connect_attempt: Arc<Mutex<Option<Instant>>>,
    snapshot_buffer: Arc<SnapshotBuffer>,
    bandwidth_tracker: Arc<BandwidthTracker>,
    /// Bug №169: this limiter used to be `#[allow(dead_code)]` — constructed
    /// and never consulted, so the client's own send rate was never actually
    /// capped. Every send path now goes through `admit`.
    bandwidth_limiter: Arc<BandwidthLimiter>,
    current_tick: Arc<Mutex<Tick>>,
    server_tick: Arc<Mutex<Tick>>,
    server_time: Arc<Mutex<f64>>,
    rtt: Arc<Mutex<Duration>>,
    running: Arc<Mutex<bool>>,
    send_handle: Mutex<Option<JoinHandle<()>>>,
    recv_handle: Mutex<Option<JoinHandle<()>>>,
    /// Bug №1057: the Connect retry task, owned so a disconnect/reconnect
    /// cannot leave the old one running against the new attempt.
    connect_handle: Mutex<Option<JoinHandle<()>>>,
    event_sender: EventSink,
    event_receiver: Mutex<Option<mpsc::Receiver<ClientEvent>>>,
    /// Bug №175: the newest full snapshot, kept in a slot rather than the
    /// queue. An unbounded channel plus a 16 ms consumer drain let state
    /// updates pile up without limit and OOM the process. Only the latest
    /// snapshot matters, so a new one overwrites the pending one instead of
    /// appending — the queue stays bounded and nothing is starved.
    latest_state: Arc<Mutex<Option<ClientEvent>>>,
    /// Bug №175: how many events the bounded channel refused. Surfaced so
    /// backpressure is measurable instead of invisible.
    events_dropped: Arc<AtomicU64>,
    /// How many events were refused because the receiver was gone. Kept apart
    /// from `events_dropped` because that one is transient backpressure and
    /// this one is terminal.
    events_closed: Arc<AtomicU64>,
    /// Bug №172: single ordered outbox for the synchronous send entry points
    /// (`send_input`, `send_command`). They cannot await, so they used to spawn
    /// a task per packet — unbounded scheduler growth and no ordering
    /// guarantee between concurrent senders.
    ///
    /// Bug №1064: the sender is a slot, not a fixed handle. `disconnect()`
    /// aborts the writer, and with it the receiver; a later `connect()` must
    /// mint a fresh channel or every send lands in a closed queue and is
    /// silently lost.
    outbox: Mutex<Option<mpsc::Sender<OutboxItem>>>,
    outbox_handle: Mutex<Option<JoinHandle<()>>>,
    outbox_rx: Mutex<Option<mpsc::Receiver<OutboxItem>>>,
    /// Bug №613: outbox entries dropped because the writer fell behind.
    dropped_outbox: Arc<AtomicU64>,
    /// Bug №945: send attempts that failed or were not admitted (bandwidth/drop).
    /// Exposed for diagnostics alongside server flush_send_failures.
    flush_send_failures: Arc<AtomicU64>,
    input_sequence: Arc<Mutex<u32>>,
    pending_inputs: Arc<Mutex<HashMap<u32, InputPacket>>>,
    /// Bug №783: time of the last explicit `send_input()` call; used to
    /// suppress synthetic pump inputs while the app is actively sending,
    /// while still preserving liveness when silent.
    last_explicit_input_at: Arc<Mutex<Option<Instant>>>,
    last_acknowledged_tick: Arc<Mutex<u32>>,
    entity_states: Arc<RwLock<HashMap<EntityId, EntitySnapshot>>>,
    projectile_states: Arc<RwLock<HashMap<EntityId, ProjectileSnapshot>>>,
    /// Newest applied server tick per replication layer (plan №3.4). Layered
    /// deltas apply to the latest snapshot; stale ones are dropped.
    last_applied_layer: Arc<Mutex<[u64; LAYER_COUNT]>>,
    /// Bug №175: deltas actually applied, counted where they are applied. The
    /// `latest_state` slot cannot be used for this — it coalesces.
    applied_delta_count: Arc<AtomicU64>,
    /// Bug №175: the same, per layer, so one slow layer is distinguishable
    /// from a slow client.
    applied_delta_count_by_layer: Arc<parking_lot::Mutex<Vec<u64>>>,
    /// Bug #267: how many deltas were dropped because their base tick did not
    /// match what this client had applied. Each one stalls its layer until the
    /// next scheduled resync, so this is the closest thing to a health figure
    /// the replication layer has.
    base_mismatch_drops: Arc<AtomicU64>,
    /// Same drops as `base_mismatch_drops`, split per layer. A single total
    /// cannot distinguish "one busy layer" from "every layer briefly stalling",
    /// and those need different fixes.
    base_mismatch_drops_by_layer: Arc<parking_lot::Mutex<Vec<u64>>>,
    /// Latch so a stalled layer is logged once, not once per rejected delta.
    stall_logged: Arc<parking_lot::Mutex<Vec<bool>>>,
    /// Deltas dropped by the ordinary out-of-order/stale guard (server_tick of
    /// the delta already applied). Distinct from `base_mismatch_drops`; both
    /// were added while chasing #267 and base-mismatch measured zero, making
    /// this the path that still needs accounting.
    stale_delta_drops: Arc<AtomicU64>,
    /// Bug №636: the session this client is attached to.
    ///
    /// A reconnect to a restarted server is a *new* session whose ticks start
    /// over, and the client cannot tell that from the packets alone — a full
    /// state from a fresh server looks exactly like a very late one. Holding the
    /// previous `match_id` is what makes the difference observable.
    match_id: Arc<Mutex<Option<Uuid>>>,
    /// How many times the applied world was discarded because the session
    /// changed. Counted rather than left to a log line: a client that resets on
    /// every reconnect never accumulates a world, and that is a condition, not
    /// a one-off.
    session_resets: Arc<AtomicU64>,
    /// Bug №636: full states dropped by the stale-guard (`server_tick` at or
    /// below the newest layer clock already applied). It used to return without
    /// a word, which is why a client in a ghost world looked healthy from the
    /// outside: the one number that would have shown the stall was never
    /// taken.
    stale_full_state_drops: Arc<AtomicU64>,
    /// Bug №267 (A): armed resync requests waiting for the receive loop.
    resync_requests: ResyncRequestChannel,
    /// Bug №1065: per-layer deltas held because their base has not been applied
    /// yet (reordered on the unreliable channel). Drained as the base advances;
    /// cleared by a resync, a full state or a new session.
    pending_deltas: Arc<Mutex<PendingLayerDeltas>>,
    /// Bug №698: requests actually sent, so the harness can compare the
    /// asks with the server's resync behaviour.
    resync_requests_sent: Arc<AtomicU64>,
    /// Bug №698: the world's static description, as the server told it.
    ///
    /// The layers carry ships, players, stations, compartments and
    /// projectiles — and no structure, so without this the client could not
    /// draw the world and could not explain a shell vanishing at a rock it
    /// had never heard of.
    map_description: Arc<RwLock<Option<rfs_core::world::MapDescription>>>,
    /// Stage III / 6.4: the authoritative match weather as the server told
    /// it. Not a local preference: the drawn sea, fog and spotting horizon
    /// all read this one value.
    weather: Arc<RwLock<Option<rfs_core::weather::WeatherState>>>,
    /// Bug №700: the shared secret with the server; `None` is the unsigned
    /// dialect. Bug №1057: together with the per-connect handshake nonce and
    /// the accepted session, from which the connection's keys are derived.
    wire_keys: Arc<Mutex<WireKeys>>,
    /// Bug №700: outbound auth sequence for C2S datagrams. Starts at 0 and
    /// skips 0 on wrap: 0 is the untouched counter's value, refused by the
    /// receiver as carrying no freshness. It is not a dialect marker — the
    /// unsigned dialect advances this same counter.
    wire_seq: Arc<Mutex<u64>>,
    /// Bug №700: replay window against the server, checked before any packet
    /// parsing. A datagram with a sequence this window already saw is dropped.
    server_replay: Arc<Mutex<crate::auth::ReplayWindow>>,
}

/// Bug №1040: the "nothing arrives" tests used to sleep a fixed 1.2-1.5 s and
/// hope the handshake had finished by then. A slow handshake made the absence
/// assertion meaningless, and a fast one paid the full sleep. Wait for the
/// handshake MARKER (the server has the connection) and then give the
/// datagrams that ride behind ConnectAccept a short grace, so the absence
/// check is both meaningful and fast.
#[cfg(test)]
async fn await_connected_with_grace(server: &crate::NetServer, grace: Duration) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while server.connection_count() == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "handshake: timed out before the server saw the connection"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    tokio::time::sleep(grace).await;
}

#[cfg(test)]
mod auth_pair_tests;
#[cfg(test)]
mod buffer_expansion_tests;
#[cfg(test)]
mod command_fragmentation_tests;
#[cfg(test)]
mod disconnect_tests;
#[cfg(test)]
mod event_delivery_tests;
#[cfg(test)]
mod input_ack_tests;
#[cfg(test)]
mod input_resend_tests;
#[cfg(test)]
mod layer_report_tests;
#[cfg(test)]
mod map_description_tests;
#[cfg(test)]
mod outbox_reconnect_tests;
#[cfg(test)]
mod resync_request_tests;
#[cfg(test)]
mod stage_one_client_session_tests;
#[cfg(test)]
mod weather_sync_tests;
#[cfg(test)]
mod wire_key_selection_tests;
