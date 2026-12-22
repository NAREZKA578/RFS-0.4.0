use super::*;
use crate::connection::ConnectionError;
use crate::snapshot::{
    entity_layer, Snapshot, LAYER_PROJECTILE, MAX_ENTITIES_PER_SNAPSHOT,
    MAX_PROJECTILES_PER_SNAPSHOT,
};
use std::collections::HashSet;
use std::sync::atomic::{AtomicU32, Ordering};
use tracing::{debug, warn};

/// Bug №267 (A): the client-side channel for "this layer is stalled, ask the
/// server for an immediate resync". The apply site arms a per-layer bit (a
/// cooldown keeps a long stall from asking once per rejected delta); the
/// receive loop drains the bitmask and puts the tiny packets on the wire.
#[derive(Clone)]
pub(super) struct ResyncRequestChannel {
    /// Bit `layer` set means: a resync request for that layer is due out.
    bitmask: Arc<AtomicU32>,
    /// Per-arm cooldown state, one slot per layer.
    last_arm: Arc<parking_lot::Mutex<Vec<Instant>>>,
}

/// A stalled layer waits half a second before it asks again — the server's
/// resync pass runs every 33 ms, so a lost request resolves on the next arm
/// long before the scheduled cadence would have healed the layer.
const RESYNC_REQUEST_COOLDOWN: Duration = Duration::from_millis(500);

/// Bug №1065: how many future-base deltas one layer may hold while it waits
/// for the missing delta in front of them. One resync cadence is ~10 ticks at
/// 30 Hz; eight entries covers a short reorder without letting a permanently
/// lost delta pin unbounded payload memory.
const MAX_PENDING_DELTAS_PER_LAYER: usize = 8;

/// Bug №1065: per-layer deltas that arrived ahead of their base.
///
/// The server diffs every layer delta from the last one it SENT for that
/// layer, so UDP reordering can put delta `base=T1` in our hands before
/// `base=B0`. Dropping the first one as a "base mismatch" threw away content
/// that the very next datagram would have made applicable, and the layer then
/// stalled until a resync. Holding it until the base catches up keeps the
/// chain intact; a gap that never fills still arms a resync request, so a
/// genuinely lost delta heals through the same path as before.
#[derive(Default)]
pub(super) struct PendingLayerDeltas {
    queues: [Vec<StateDeltaPacket>; LAYER_COUNT],
}

impl PendingLayerDeltas {
    /// Holds one future-base delta. When the cap is reached the delta furthest
    /// from the applied base is dropped: the chain starts at the base, so the
    /// nearest entries are the ones that can actually become applicable.
    pub(super) fn hold(&mut self, delta: StateDeltaPacket) {
        let layer = delta.layer as usize;
        if layer >= LAYER_COUNT {
            return;
        }
        let queue = &mut self.queues[layer];
        queue.push(delta);
        queue.sort_by_key(|held| held.base_tick);
        if queue.len() > MAX_PENDING_DELTAS_PER_LAYER {
            queue.pop();
        }
    }

    /// Removes (and returns) the held delta that sits exactly on `applied`.
    pub(super) fn take_ready(&mut self, layer: usize, applied: u64) -> Option<StateDeltaPacket> {
        if layer >= LAYER_COUNT {
            return None;
        }
        let queue = &mut self.queues[layer];
        let position = queue
            .iter()
            .position(|held| held.base_tick as u64 == applied)?;
        Some(queue.remove(position))
    }

    /// A resync replaces the whole layer, so every held delta for it is based
    /// on state that no longer exists.
    pub(super) fn clear(&mut self, layer: usize) {
        if layer < LAYER_COUNT {
            self.queues[layer].clear();
        }
    }

    pub(super) fn clear_all(&mut self) {
        for queue in &mut self.queues {
            queue.clear();
        }
    }

    #[cfg(test)]
    pub(super) fn held(&self, layer: usize) -> usize {
        self.queues.get(layer).map_or(0, |queue| queue.len())
    }
}

impl ResyncRequestChannel {
    pub(super) fn new() -> Self {
        // The minus-cooldown start makes the first arm fire immediately: a
        // fresh client with no slots should not wait half a second after the
        // very first mismatch to ask for the recovery it already needs.
        let epoch = Instant::now()
            .checked_sub(RESYNC_REQUEST_COOLDOWN)
            .unwrap_or_else(Instant::now);
        Self {
            bitmask: Arc::new(AtomicU32::new(0)),
            last_arm: Arc::new(parking_lot::Mutex::new(vec![epoch; LAYER_COUNT])),
        }
    }

    /// Arms the layer's bit if the cooldown allows; reports whether it fired.
    pub(super) fn arm(&self, layer: usize) -> bool {
        if layer >= LAYER_COUNT {
            return false;
        }
        let mut last = self.last_arm.lock();
        let now = Instant::now();
        let due = last
            .get(layer)
            .map(|t| now.duration_since(*t) >= RESYNC_REQUEST_COOLDOWN)
            .unwrap_or(true);
        if due {
            if let Some(slot) = last.get_mut(layer) {
                *slot = now;
            }
            self.bitmask.fetch_or(1u32 << layer, Ordering::Relaxed);
        }
        due
    }

    /// Drains the bitmask and lists the layers owed a request.
    pub(super) fn take_due(&self) -> Vec<usize> {
        let bits = self.bitmask.swap(0, Ordering::Relaxed);
        (0..LAYER_COUNT)
            .filter(|layer| bits & (1u32 << layer) != 0)
            .collect()
    }
}

impl NetClient {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn process_state_packet(
        packet_type: PacketType,
        payload: &[u8],
        snapshot_buffer: &Arc<SnapshotBuffer>,
        event_sender: &EventSink,
        latest_state: &Arc<Mutex<Option<ClientEvent>>>,
        current_tick: &Arc<Mutex<Tick>>,
        server_tick: &Arc<Mutex<Tick>>,
        server_time: &Arc<Mutex<f64>>,
        entity_states: &Arc<RwLock<HashMap<EntityId, EntitySnapshot>>>,
        projectile_states: &Arc<RwLock<HashMap<EntityId, ProjectileSnapshot>>>,
        last_applied_layer: &Arc<Mutex<[u64; LAYER_COUNT]>>,
        // Bug №175: counted where a delta's base advances, so the figure
        // cannot be lost to the coalescing `latest_state` slot.
        applied_delta_count: &Arc<AtomicU64>,
        applied_delta_count_by_layer: &Arc<parking_lot::Mutex<Vec<u64>>>,
        base_mismatch_drops: &Arc<AtomicU64>,
        base_mismatch_drops_by_layer: &Arc<parking_lot::Mutex<Vec<u64>>>,
        stall_logged: &Arc<parking_lot::Mutex<Vec<bool>>>,
        stale_delta_drops: &Arc<AtomicU64>,
        stale_full_state_drops: &Arc<AtomicU64>,
        // Bug №267 (A): armed here when a layer stalls on a base mismatch.
        resync_requests: &ResyncRequestChannel,
        // Bug №1065: future-base deltas are held here until their base lands.
        pending_deltas: &Arc<Mutex<PendingLayerDeltas>>,
    ) -> Result<(), ConnectionError> {
        if packet_type == PacketType::State || packet_type == PacketType::StateFull {
            // Bug №168: full states may be up to MAX_REASSEMBLED_SIZE.
            let state: StatePacket = deserialize_reassembled(payload)?;
            // Bug №20: refuse absurd states before they balloon client memory.
            if state.entities.len() > MAX_ENTITIES_PER_SNAPSHOT
                || state.projectiles.len() > MAX_PROJECTILES_PER_SNAPSHOT
            {
                warn!(
                    "dropping oversized state: {} entities, {} projectiles",
                    state.entities.len(),
                    state.projectiles.len()
                );
                return Ok(());
            }
            // Stale-guard for full states (reorder on unreliable channel):
            // an older full must not rewind layer clocks set by newer deltas.
            let incoming = state.server_tick as u64;
            // Bug №1057: a full state is the one packet that overwrites the
            // world clock outright. Bound it against the clock the accept
            // already established; `u32::MAX` would otherwise raise it and
            // every layer clock forever, dropping all later traffic.
            let world = server_tick.lock().value();
            if !tick_is_plausible(incoming, world) {
                warn!(
                    "dropping full state: server tick {incoming} is implausible against the world clock {world}"
                );
                return Ok(());
            }
            let max_applied = last_applied_layer.lock().iter().copied().max().unwrap_or(0);
            if incoming <= max_applied {
                stale_full_state_drops.fetch_add(1, Ordering::Relaxed);
                return Ok(());
            }
            *server_tick.lock() = Tick(incoming);
            *server_time.lock() = state.server_time;
            *current_tick.lock() = Tick(incoming);

            // Bug №1065: a full state re-seeds every layer, so held reordered
            // deltas are based on content that no longer exists.
            pending_deltas.lock().clear_all();

            // Bug №745: one allocation — the full-state build is wrapped once
            // and the ring, the interpolator and the coalescing slot all share it.
            let snapshot = Arc::new(Snapshot::from(&state));

            snapshot_buffer.write_arc(snapshot.clone());
            *last_applied_layer.lock() = [state.server_tick as u64; LAYER_COUNT];

            // A full state is authoritative: prune ghosts the delta stream
            // may have left behind (destroyed while we were desynced).
            //
            // Bug №170: the old code called states.retain(), which dropped the
            // entity from the map silently. Subscribers that drive their
            // renderers off EntityRemoved/ProjectileRemoved never heard about
            // the removal, so destroyed entities stayed on screen forever.
            // The removals are now reported like any other removal.
            {
                let present: HashSet<EntityId> =
                    snapshot.entities.iter().map(|e| e.entity_id).collect();
                let removed: Vec<EntityId> = {
                    let states = entity_states.read();
                    states
                        .keys()
                        .filter(|id| !present.contains(id))
                        .copied()
                        .collect()
                };
                {
                    let mut states = entity_states.write();
                    for id in &removed {
                        states.remove(id);
                    }
                    for entity in &snapshot.entities {
                        states.insert(entity.entity_id, entity.clone());
                    }
                }
                for entity_id in removed {
                    event_sender.send_delta(ClientEvent::EntityRemoved { entity_id });
                }
            }
            for entity in &snapshot.entities {
                event_sender.send_delta(ClientEvent::EntityUpdate {
                    entity_id: entity.entity_id,
                    snapshot: entity.clone(),
                });
            }

            {
                let present: HashSet<EntityId> =
                    snapshot.projectiles.iter().map(|p| p.entity_id).collect();
                let removed: Vec<EntityId> = {
                    let states = projectile_states.read();
                    states
                        .keys()
                        .filter(|id| !present.contains(id))
                        .copied()
                        .collect()
                };
                {
                    let mut states = projectile_states.write();
                    for id in &removed {
                        states.remove(id);
                    }
                    for proj in &snapshot.projectiles {
                        states.insert(proj.entity_id, proj.clone());
                    }
                }
                for projectile_id in removed {
                    event_sender.send_delta(ClientEvent::ProjectileRemoved { projectile_id });
                }
            }

            for proj in &snapshot.projectiles {
                event_sender.send_delta(ClientEvent::ProjectileUpdate {
                    projectile_id: proj.entity_id,
                    snapshot: proj.clone(),
                });
            }

            *latest_state.lock() = Some(ClientEvent::StateUpdate { snapshot });
        } else if packet_type == PacketType::StateDelta {
            // Same reassembly bound as the full states: the server legally
            // builds a layer delta up to MAX_ENTITIES_PER_SNAPSHOT entities
            // and cuts it at MAX_REASSEMBLED_SIZE, so the 1 MB wire cap here
            // discarded exactly the resyncs that were meant to heal a layer.
            let mut delta: StateDeltaPacket = deserialize_reassembled(payload)?;
            let layer = delta.layer as usize;
            if layer >= LAYER_COUNT {
                return Ok(());
            }
            // Bug №1057: the layer clock is taken from the wire and never
            // comes back down, so one poisoned tick would drop every later
            // delta and resync of that layer. Bound it against the world
            // clock the accept established.
            let incoming = delta.server_tick as u64;
            let world = server_tick.lock().value();
            if !tick_is_plausible(incoming, world) {
                warn!(
                    "dropping delta for layer {layer}: server tick {incoming} is implausible against the world clock {world}"
                );
                return Ok(());
            }
            // Bug №20: refuse absurd deltas before they balloon client memory.
            if delta.created.len() > MAX_ENTITIES_PER_SNAPSHOT
                || delta.updated.len() > MAX_ENTITIES_PER_SNAPSHOT
                || delta.destroyed.len() > MAX_ENTITIES_PER_SNAPSHOT
                || delta.projectile_created.len() > MAX_PROJECTILES_PER_SNAPSHOT
                || delta.projectile_updated.len() > MAX_PROJECTILES_PER_SNAPSHOT
                || delta.projectile_destroyed.len() > MAX_PROJECTILES_PER_SNAPSHOT
            {
                warn!("dropping oversized delta for layer {}", layer);
                return Ok(());
            }
            // Bug №1065: one layer's deltas form a chain (each target is the
            // next base). A reordered datagram is not a mismatch to throw
            // away: hold it until the chain reaches it, then drain the chain
            // in order. Each pass below handles exactly one delta.
            loop {
                // Layers are independent streams: drop stale/out-of-order deltas,
                // apply fresh ones on top of the latest snapshot.
                let applied = last_applied_layer.lock()[layer];
                if delta.server_tick as u64 <= applied {
                    // Measured while chasing #267: base-mismatch counter stayed at
                    // zero across a 30-bot run, so this ordinary reorder guard is
                    // the untraced drop path. Count it so the two paths are
                    // distinguishable from outside.
                    stale_delta_drops.fetch_add(1, Ordering::Relaxed);
                    debug!(
                        "stale delta drop: layer={} tick={} <= last_applied={}",
                        layer,
                        delta.server_tick,
                        last_applied_layer.lock()[layer]
                    );
                    return Ok(());
                }
                // Bug №25: an incremental delta is only valid on top of the exact
                // base tick the server diffed against.
                // Bug №23/№78: a resync (full layer replacement, diffed against an
                // empty base) is applied regardless — it is the healing mechanism
                // for exactly the state we may have lost.
                // Bug №1065: a base AHEAD of the applied tick is reordering, not
                // loss: hold it and let the chain fill the gap. Only a base behind
                // the applied tick is unmergeable (its content was superseded).
                if delta.is_resync {
                    // A resync replaces the layer wholesale; anything held for it
                    // is based on state this delta is about to discard.
                    pending_deltas.lock().clear(layer);
                } else if delta.base_tick as u64 != applied {
                    if delta.base_tick as u64 > applied {
                        pending_deltas.lock().hold(delta);
                        // If the gap never fills (the delta in front was lost),
                        // the resync request is the honest recovery; the arm is
                        // rate-limited per layer.
                        resync_requests.arm(layer);
                        return Ok(());
                    }
                    // This is a stall, not a hiccup. The layer rejects every later
                    // delta until the next resync, which is why a client can sit at a
                    // fraction of the server rate while reporting no errors at all.
                    //
                    // Logged once per layer, not once per drop. A single lost delta
                    // is followed by a stream of rejected deltas until the resync, so
                    // logging every drop turns the recovery path into the load
                    // generator: tens of thousands of `warn!` calls with a mutex
                    // lock and formatting each, on the thread that has to drain the
                    // queue to recover in the first place. The counter below stays
                    // exact and is what the stress report reads.
                    {
                        let mut logged = stall_logged.lock();
                        if !logged.get(layer).copied().unwrap_or(false) {
                            if let Some(slot) = logged.get_mut(layer) {
                                *slot = true;
                            }
                            warn!(
                                "layer {layer} stalled: delta base {} != applied {}; every later \
                             delta for this layer is dropped until the next resync (reported \
                             once per layer; see base_mismatch_drops for the count)",
                                delta.base_tick,
                                last_applied_layer.lock()[layer],
                            );
                        }
                    }
                    base_mismatch_drops.fetch_add(1, Ordering::Relaxed);
                    if let Some(c) = base_mismatch_drops_by_layer.lock().get_mut(layer) {
                        *c += 1;
                    }
                    // Bug №267 (A): the stalled layer asks the server for an
                    // immediate resync instead of waiting out the scheduled
                    // cadence. `arm` rate-limits itself; the receive loop drains
                    // the arm right after this handler returns.
                    resync_requests.arm(layer);
                    return Ok(());
                }
                // Bug №269: these two are the client's view of "where the world
                // is", and they are read by `server_tick()`/`server_time()` and by
                // the stress harness, which counts an observed tick whenever the
                // value changes. They used to be overwritten from ANY layer's
                // delta, and the layers publish at different rates —
                // `LAYER_INTERVAL_TICKS = [2, u64::MAX, 1, 1]` — so a layer-0 delta
                // for tick 100 arriving after a layer-2 delta for tick 104 rewound
                // the global tick to 100. The harness then counted the rewind as
                // another observed tick, inflating the very metric used to judge
                // delivery. Per-layer ordering is enforced above against
                // `last_applied_layer`; the global pair only ever moves forward.
                {
                    let mut current = server_tick.lock();
                    advance_world_clock(
                        &mut current,
                        &mut server_time.lock(),
                        delta.server_tick as u64,
                        delta.server_time,
                    );
                }

                // Bug №35: with no full state received yet (the one-time
                // State/StateFull on first contact was lost), an incremental delta
                // has nothing to sit on — wait for a layer resync instead. A
                // resync delta is a complete layer definition, so bootstrap an
                // empty snapshot and apply it (other layers heal on their own
                // resyncs).
                //
                // Bug №745: the base is the ring's SHARED snapshot (`Arc`) — the
                // interpolator and the coalescing slot may still read it, so it
                // is not moved out of. `apply_delta_on` clones the base content
                // once into the result, and the ONE merged allocation is then
                // shared by all three storage sites (`Arc` in the ring, the
                // interpolator and the slot). The old path paid three whole-world
                // deep copies per applied delta (base clone + two storage clones)
                // — the ~3k deltas/s consumption ceiling №697 measured.
                // Bug №1065: merge onto the LAST APPLIED result, not the ring's
                // max tick. `last_applied_layer` says this layer's content is at
                // `applied`, and only the apply chain holds exactly that; the
                // max-tick entry may predate it when another layer published a
                // higher tick in between.
                let base_arc = snapshot_buffer.get_merge_base();
                let target = match base_arc {
                    Some(base) => {
                        // A resync replacement must not prune the SHARED base in
                        // place (other readers hold it); `apply_delta_on` takes
                        // the resync layer as a parameter and prunes inside the
                        // being-built result instead.
                        base.apply_delta_on(&delta, delta.is_resync.then_some(layer))
                    }
                    None => {
                        if !delta.is_resync {
                            return Ok(());
                        }
                        let boot = Snapshot {
                            tick: Tick(delta.base_tick as u64),
                            time: delta.server_time,
                            entities: Vec::new(),
                            projectiles: Vec::new(),
                            events: Vec::new(),
                        };
                        snapshot_buffer.write_snapshot(boot.clone());
                        boot.apply_delta_on(&delta, delta.is_resync.then_some(layer))
                    }
                };
                // Bug №175: count the delta HERE — at the moment its base
                // advances, which is the one place that cannot be undone and
                // cannot coalesce. `latest_state` cannot serve as the counter:
                // it is a single overwrite slot, so when several layers' deltas
                // land in one server tick they overwrite each other and the
                // consumer observes one update instead of four. Measured on the
                // real harness, that made a perfectly healthy 1-bot client
                // report 6.10 Hz while its layers had reached the server's own
                // tick with zero stalls.
                let target_arc = Arc::new(target);
                snapshot_buffer.write_arc(target_arc.clone());
                last_applied_layer.lock()[layer] = delta.server_tick as u64;
                applied_delta_count.fetch_add(1, Ordering::Relaxed);
                if let Some(counts) = applied_delta_count_by_layer.lock().get_mut(layer) {
                    *counts += 1;
                }

                // Bug №36: emit events only for entities this delta actually
                // carried, never re-emit the whole buffer.
                let changed: HashSet<EntityId> = delta
                    .created
                    .iter()
                    .map(|e| e.entity_id)
                    .chain(delta.updated.iter().map(|u| u.entity_id))
                    .collect();
                let changed_projectiles: HashSet<EntityId> = delta
                    .projectile_created
                    .iter()
                    .map(|p| p.entity_id)
                    .chain(delta.projectile_updated.iter().map(|u| u.entity_id))
                    .collect();
                // Bug №810: build lookups once per applied delta to avoid O(n*m)
                // linear scans over target snapshot contents.
                let target_entities: HashMap<EntityId, &EntitySnapshot> = target_arc
                    .entities
                    .iter()
                    .map(|e| (e.entity_id, e))
                    .collect();
                let target_projectiles: HashMap<EntityId, &ProjectileSnapshot> = target_arc
                    .projectiles
                    .iter()
                    .map(|p| (p.entity_id, p))
                    .collect();

                if delta.is_resync {
                    let dead: Vec<EntityId> = {
                        let states = entity_states.read();
                        states
                            .iter()
                            .filter(|(id, ent)| {
                                entity_layer(ent.entity_type) as usize == layer
                                    && !target_entities.contains_key(*id)
                            })
                            .map(|(id, _)| *id)
                            .collect()
                    };
                    for id in dead {
                        entity_states.write().remove(&id);
                        event_sender.send_delta(ClientEvent::EntityRemoved { entity_id: id });
                    }
                }

                {
                    let mut states = entity_states.write();
                    for id in &changed {
                        if let Some(entity) = target_entities.get(id).copied() {
                            states.insert(*id, entity.clone());
                            event_sender.send_delta(ClientEvent::EntityUpdate {
                                entity_id: *id,
                                snapshot: entity.clone(),
                            });
                        }
                    }
                }
                for entity_id in &delta.destroyed {
                    entity_states.write().remove(entity_id);
                    event_sender.send_delta(ClientEvent::EntityRemoved {
                        entity_id: *entity_id,
                    });
                }

                {
                    let mut states = projectile_states.write();
                    if delta.is_resync && layer == LAYER_PROJECTILE as usize {
                        let dead: Vec<EntityId> = states
                            .keys()
                            .copied()
                            .filter(|id| !target_projectiles.contains_key(id))
                            .collect();
                        for id in dead {
                            states.remove(&id);
                            event_sender
                                .send_delta(ClientEvent::ProjectileRemoved { projectile_id: id });
                        }
                    }
                    for id in &changed_projectiles {
                        if let Some(proj) = target_projectiles.get(id).copied() {
                            states.insert(*id, proj.clone());
                            event_sender.send_delta(ClientEvent::ProjectileUpdate {
                                projectile_id: *id,
                                snapshot: proj.clone(),
                            });
                        }
                    }
                }
                for entity_id in &delta.projectile_destroyed {
                    projectile_states.write().remove(entity_id);
                    event_sender.send_delta(ClientEvent::ProjectileRemoved {
                        projectile_id: *entity_id,
                    });
                }

                *latest_state.lock() = Some(ClientEvent::StateUpdate {
                    snapshot: target_arc,
                });

                // Bug №1065: the applied tick just moved; the next held delta in
                // the chain may now be applicable. Drain it in the same call so a
                // reordered burst converges without waiting for another datagram.
                match pending_deltas
                    .lock()
                    .take_ready(layer, delta.server_tick as u64)
                {
                    Some(next) => delta = next,
                    None => break,
                }
            }
        }
        Ok(())
    }
}
