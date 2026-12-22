//! Snapshot publication: building one shared snapshot per tick, the
//! per-client filtered/delta pass, and the bounded first-full admission queue
//! that keeps a join storm out of one publish round.

use super::auth::WireAuth;
use super::config::FIRST_FULL_BUDGET_PER_ROUND;
use super::events::EventSink;
use super::layers::{
    layer_confirm_self_resync_due, layer_lag_resync_due, layer_needs_resync, ClientLayerTrack,
    MAX_PENDING_CONFIRMS,
};
use super::wire::is_critical_control_packet;
use super::NetServer;
use crate::bandwidth::BandwidthTracker;
use crate::connection::{Connection, ConnectionState, OutgoingPacket};
use crate::interest::InterestManager;
use crate::snapshot::{
    entity_layer, DeltaCompressor, EntitySnapshot, LayerBase, ProjectileSnapshot, Snapshot,
    LAYER_COUNT, LAYER_INTERVAL_TICKS,
};
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use rfs_core::time::Tick;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::net::UdpSocket;
use tracing::debug;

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
pub(super) struct FirstFullQueue {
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
    pub(super) const CAP: usize = 256;

    /// Discovery. Returns `false` when the client was already queued or the
    /// queue is full — both are non-events: the client either waits for a
    /// later round or is re-discovered next round.
    pub(super) fn push(&mut self, id: u32) -> bool {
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
    pub(super) fn admit(&mut self, budget: usize, ready: impl Fn(u32) -> bool) -> Vec<u32> {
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
    pub(super) fn waiting_len(&self) -> usize {
        self.queue.len()
    }

    /// MATCH-02: the admission line belongs to the old match. Clients that
    /// were queued when it ended are gone with the connection table, so
    /// keeping their ids would only make the next round re-discover them.
    pub(super) fn clear(&mut self) {
        self.queue.clear();
        self.waiting.clear();
    }
}

/// Run `f` only while `client_id` is still a live connection, holding the
/// connection map's read lock across it.
///
/// A publish pass snapshots the client list and then does expensive per-client
/// work; a disconnect or timeout can erase an id in between. The per-client
/// side tables (`pending_confirms`, `client_layers`) are cleaned by
/// `remove_connection` AFTER it takes the connection map's write lock, so
/// holding the read across the insert orders the two: either the id is already
/// gone and nothing is inserted, or the removal waits and then removes what
/// was inserted. Without this, a row for a dead id survived forever.
pub(super) fn with_live_client<R>(
    connections: &Arc<RwLock<HashMap<u32, Arc<Connection>>>>,
    client_id: u32,
    f: impl FnOnce() -> R,
) -> Option<R> {
    let conns = connections.read();
    if !conns.contains_key(&client_id) {
        return None;
    }
    Some(f())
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
pub(super) fn admit_first_fulls(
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

    // Bug №970: the round admits at most `FIRST_FULL_BUDGET_PER_ROUND`, so the
    // batch is reserved up front instead of growing from zero every round.
    let mut out: Vec<(Arc<Connection>, OutgoingPacket)> =
        Vec::with_capacity(FIRST_FULL_BUDGET_PER_ROUND);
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
        let state_packets = conn.send_state(filtered.to_state_packet());
        let bases = NetServer::split_layers(filtered, tick);
        // The admit queue named this id earlier; a disconnect may have erased
        // it since. The side-table insert is ordered against the removal by
        // the connection map's read lock (see `with_live_client`).
        let inserted = with_live_client(connections, id, || {
            let mut layers = client_layers.write();
            if layers.contains_key(&id) {
                return false;
            }
            // First contact: full state now, layer bases start from it.
            // Under bug №30 (B) the write itself stays trusted: the full
            // carries `tick`, the client applies it and its first report
            // re-confirms the very same base_tick. The ring is empty here,
            // so nothing double-books this state.
            layers.insert(id, bases);
            true
        })
        .unwrap_or(false);
        if inserted {
            out.extend(
                state_packets
                    .into_iter()
                    .map(|packet| (conn.clone(), packet)),
            );
            first_fulls_built.fetch_add(1, Ordering::Relaxed);
        }
    }
    out
}

impl NetServer {
    pub(super) fn build_snapshot(
        tick: Tick,
        time: f64,
        interest_manager: &Arc<InterestManager>,
    ) -> Snapshot {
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

        // The grids iterate HashMaps and spill lists. This snapshot becomes
        // the delta stream (created/updated order, the content hash and the
        // wire bytes), so its order must be a function of the state, not of
        // the process's hash seed.
        entities.sort_unstable_by_key(|entity| entity.entity_id);
        projectiles.sort_unstable_by_key(|projectile| projectile.entity_id);

        Snapshot {
            tick,
            time,
            entities,
            projectiles,
            events: Vec::new(),
        }
    }

    // The per-connection shared state is passed explicitly rather than
    // bundled into a context struct, to keep the borrow scopes of the
    // individual locks narrow and obvious at each use site.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_snapshots(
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
        type DeltaCacheKey = (u8, bool, u64, u64, u64, u64);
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
                    let (
                        last_sent_tick,
                        shield,
                        since_lag_resync,
                        needs_client_base,
                        has_confirmed_anchor,
                    ) = {
                        let confirms = pending_confirms.lock();
                        match confirms.get(client_id) {
                            Some(track) => {
                                let since_lag = tick.saturating_sub(track.last_lag_resync[layer]);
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
                                        since_lag,
                                        false,
                                        false,
                                    ),
                                    None => match track.confirmed.get(layer) {
                                        Some(Some(confirmed)) => {
                                            (confirmed.base_tick, None, since_lag, false, true)
                                        }
                                        _ => (base_tick, None, since_lag, true, false),
                                    },
                                }
                            }
                            None => (base_tick, None, 0, true, false),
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
                        if layer_lag_resync_due(layer, lag[layer], since_lag_resync) {
                            conn.request_resync(layer_u8);
                            // Stamp where it fired: the next chance is a full
                            // span away, exactly like the self-shield.
                            if let Some(track) = pending_confirms.lock().get_mut(client_id) {
                                track.last_lag_resync[layer] = tick;
                            }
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
                    let (base_entities, base_projectiles, last_sent_tick, base_hash) =
                        if needs_client_base {
                            let layers = client_layers.read();
                            match layers.get(client_id) {
                                Some(entry) => (
                                    entry[layer].entities.clone(),
                                    entry[layer].projectiles.clone(),
                                    entry[layer].base_tick,
                                    entry[layer].content_hash,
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
                                    confirmed.content_hash,
                                ),
                                _ => {
                                    drop(confirms);
                                    let layers = client_layers.read();
                                    match layers.get(client_id) {
                                        Some(entry) => (
                                            entry[layer].entities.clone(),
                                            entry[layer].projectiles.clone(),
                                            entry[layer].base_tick,
                                            entry[layer].content_hash,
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
                                    sent.content_hash,
                                ),
                                None => {
                                    match confirms
                                        .get(client_id)
                                        .and_then(|t| t.confirmed.get(layer))
                                    {
                                        Some(Some(confirmed)) => (
                                            confirmed.entities.clone(),
                                            confirmed.projectiles.clone(),
                                            confirmed.base_tick,
                                            confirmed.content_hash,
                                        ),
                                        _ => {
                                            drop(confirms);
                                            let layers = client_layers.read();
                                            match layers.get(client_id) {
                                                Some(entry) => (
                                                    entry[layer].entities.clone(),
                                                    entry[layer].projectiles.clone(),
                                                    entry[layer].base_tick,
                                                    entry[layer].content_hash,
                                                ),
                                                None => continue,
                                            }
                                        }
                                    }
                                }
                            }
                        };

                    // The base hash is O(1) — a LayerBase is immutable once
                    // built, so its fingerprint was computed there. Only this
                    // client's current layer content is hashed, once.
                    let current_hash =
                        crate::snapshot::hash_layer_content(&cur_entities, &cur_projectiles);
                    let key = (
                        layer_u8,
                        resync,
                        last_sent_tick,
                        tick,
                        base_hash,
                        current_hash,
                    );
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
                        // A resync is the exception: an empty one is the only
                        // way to prune a layer the client still holds ghosts
                        // in, and the client clears on the flag, not on rows.
                        if delta.is_empty() && !resync {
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
                    // The client list predates this send; a disconnect may
                    // have erased the id since. Queue only for a live one
                    // (see `with_live_client`), or the ring outlives its
                    // client forever.
                    with_live_client(connections, *client_id, || {
                        let mut confirms = pending_confirms.lock();
                        let track = confirms.entry(*client_id).or_default();
                        let ring = &mut track.pending[layer];
                        let content_hash =
                            crate::snapshot::hash_layer_content(&cur_entities, &cur_projectiles);
                        ring.push_back(LayerBase {
                            entities: cur_entities,
                            projectiles: cur_projectiles,
                            base_tick: tick,
                            content_hash,
                        });
                        if ring.len() > MAX_PENDING_CONFIRMS {
                            ring.pop_front();
                        }
                    });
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
    pub(super) fn split_layers(filtered: Snapshot, tick: u64) -> [LayerBase; LAYER_COUNT] {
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
            // The fingerprint is part of the base: computed once here, read
            // O(1) by every later delta key.
            base.content_hash =
                crate::snapshot::hash_layer_content(&base.entities, &base.projectiles);
        }
        out
    }

    pub(super) fn filter_snapshot(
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
}
