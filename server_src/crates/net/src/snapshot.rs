use parking_lot::RwLock;
use rfs_core::entity::{
    CompartmentEntity, HitMark, PlayerEntity, ProjectileEntity, ShipEntity, StationEntity,
};
use rfs_core::math::{Transform, Vec3f};
use rfs_core::packet::*;
use rfs_core::time::Tick;
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use tracing::warn;

// Bug №877: dead constant; the live window is 512 in server.rs. Kept per the
// dead-is-not-removed policy.
#[allow(dead_code)]
pub const MAX_SNAPSHOT_HISTORY: usize = 128;
pub const SNAPSHOT_INTERVAL_TICKS: u32 = 1;
/// Bug №24: per-delta budget. `created` beats `updated` beats projectiles;
/// `destroyed` is never cut (it is tiny and dropping it resurrects ghosts).
/// The layer base still advances to the full content, so anything cut here
/// converges on the next change or periodic resync.
pub const MAX_DELTA_CREATED: usize = 512;
pub const MAX_DELTA_UPDATED: usize = 512;
pub const MAX_DELTA_PROJECTILES: usize = 512;
/// Bug №20: hard caps so a corrupt/malicious snapshot cannot balloon client
/// memory through the interpolator. Normal snapshots are hundreds of entries.
pub const MAX_ENTITIES_PER_SNAPSHOT: usize = 4096;
pub const MAX_PROJECTILES_PER_SNAPSHOT: usize = 2048;

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub tick: Tick,
    pub time: f64,
    pub entities: Vec<EntitySnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub events: Vec<GameEvent>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntitySnapshot {
    pub entity_id: EntityId,
    pub entity_type: EntityType,
    pub transform: Transform,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub health: f32,
    pub max_health: f32,
    pub flags: EntityFlags,
    pub ship_data: Option<ShipSnapshotData>,
    pub station_data: Option<StationSnapshotData>,
    pub player_data: Option<PlayerSnapshotData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShipSnapshotData {
    pub ship_class_id: u32,
    pub compartments: Vec<CompartmentSnapshot>,
    pub stations: Vec<EntityId>,
    pub fuel: f32,
    pub max_fuel: f32,
    pub speed: f32,
    pub max_speed: f32,
    pub heading: f32,
    pub rudder_angle: f32,
    pub throttle: f32,
    /// Bug №272 (canceled warnings registry): the most recent hit this ship took, so the hit effect does
    /// not depend on the `ShipHit` EVENT arriving.
    ///
    /// This exists because variant A of bug №272 (canceled warnings registry) makes events unreliable, and
    /// the impact normal plus the struck compartment were the ONLY parts of an
    /// event that no layer carried. Everything else an event reports — health,
    /// flooding, occupancy, projectile position — was already in a layer, so
    /// the loss was cosmetic. This makes the last one recoverable too.
    ///
    /// Deliberately "most recent", not "this tick": two shells can strike in
    /// one tick, and a layer delta is built by diffing two snapshots, so a
    /// per-tick hit list would have to accumulate a list to stay correct.
    /// Carrying one entry per ship keeps the layer a true diffable state and
    /// still guarantees the effect has something to draw.
    pub last_hit: Option<HitMark>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompartmentSnapshot {
    pub compartment_id: EntityId,
    pub water_level: f32,
    pub max_water_level: f32,
    pub is_sealed: bool,
    pub is_breached: bool,
    pub fire_intensity: f32,
    /// Bug №61: mirrors `CompartmentState.pump_active` instead of dropping it.
    pub pump_active: bool,
    pub connected_compartments: SmallVec<[EntityId; 4]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StationSnapshotData {
    pub station_type: StationType,
    pub occupant: Option<EntityId>,
    pub yaw: f32,
    pub pitch: f32,
    pub reload_progress: f32,
    pub ammo_type: u8,
    // Bug №61: the station's full live suite makes it onto the wire now.
    pub ammo_count: u32,
    pub max_ammo: u32,
    pub health: f32,
    pub max_health: f32,
    pub cooldown: f32,
    pub max_cooldown: f32,
    pub is_operational: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSnapshotData {
    pub player_id: u32,
    pub name: String,
    pub team: u8,
    pub current_station: Option<EntityId>,
    /// Which ship this player is on.
    ///
    /// The player's position is derived from the ship's transform
    /// (`local_to_world`), so without this a client cannot tell which ship it
    /// is riding — it has to guess by matching station lists. A bot that wants
    /// to occupy a gun or aim at an enemy needs it directly, and so does any
    /// real client drawing a HUD.
    pub current_ship: Option<EntityId>,
    pub posture: PlayerPosture,
    pub health: f32,
    pub stamina: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectileSnapshot {
    pub entity_id: EntityId,
    pub projectile_type: ProjectileType,
    pub position: Vec3f,
    pub velocity: Vec3f,
    pub spawn_tick: u32,
    pub lifetime: f32,
    pub owner: EntityId,
    pub damage: f32,
    pub penetration: f32,
}

// Replication layers (see plan §3.2/§3.4): each layer is an independent delta
// stream with its own send schedule and its own base snapshot per client.
pub const LAYER_SHIP: u8 = 0;
pub const LAYER_COMPARTMENT: u8 = 1;
pub const LAYER_PLAYER: u8 = 2;
pub const LAYER_PROJECTILE: u8 = 3;
pub const LAYER_COUNT: usize = 4;

/// How often each layer is sent, in 30 Hz ticks. Layer 1 has no fixed rate:
/// it goes out on change plus a periodic full resync (see below).
pub const LAYER_INTERVAL_TICKS: [u64; LAYER_COUNT] = [2, u64::MAX, 1, 1];
/// Force a full layer state this often (repairs state lost on the unreliable
/// channel). Layer 1 resyncs more often per the plan ("full check every few seconds").
/// Bug �903: slightly tighter resync cadence reduces worst-case stale-layer
/// recovery on lossy/high-latency links while keeping bandwidth bounded.
pub const LAYER_RESYNC_TICKS: [u64; LAYER_COUNT] = [10, 8, 10, 10];

pub fn entity_layer(entity_type: EntityType) -> u8 {
    match entity_type {
        EntityType::Ship => LAYER_SHIP,
        EntityType::Station | EntityType::Compartment => LAYER_COMPARTMENT,
        EntityType::Player => LAYER_PLAYER,
        EntityType::Projectile => LAYER_PROJECTILE,
    }
}

/// The base a layer diff is built against: the layer content plus the tick it
/// belongs to. Layers never interfere with each other: the next delta for a
/// layer diffs against this content only.
///
/// Bug №30 (B): when a `LayerBase` sits in the server's `client_layers` map,
/// the content is what that client has CONFIRMED applied for the layer and
/// `base_tick` is the tick it belongs to — and the pair moves only on the
/// client's LayerSync report, never on queueing a send. (The pending-confirm
/// ring owns its own `LayerBase`s, each keyed by the tick one queued delta
/// targeted; a confirmed install moves its entry out of the ring.)
#[derive(Debug, Clone, Default)]
pub struct LayerBase {
    pub entities: Vec<EntitySnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub base_tick: u64,
}

impl LayerBase {
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty() && self.projectiles.is_empty()
    }
}

pub struct SnapshotBuffer {
    // Bug №21: this used to be three separate locks (snapshots/base/index)
    // taken in different orders by readers and writers — a lock-inversion
    // deadlock. One lock, one order, no cycle possible.
    inner: RwLock<SnapshotBufferInner>,
    max_history: usize,
}

struct SnapshotBufferInner {
    // Bug №745: the ring stores shared allocations (`Arc<Snapshot>`), not
    // owned snapshots. The client's apply path reads the newest entry as a
    // merge base and re-stores the merged result here, in the interpolator
    // and in the coalescing `StateUpdate` slot — the same allocation all
    // three. The old owned-storage form forced a deep clone at every one of
    // those hand-offs (№697 measured 3–4 full-world copies per applied
    // delta and a consumption ceiling of ~3k deltas/s per process).
    snapshots: Vec<Option<Arc<Snapshot>>>,
    current_index: usize,
    base_tick: Tick,
    latest_tick: Option<Tick>,
}

impl SnapshotBuffer {
    pub fn new(max_history: usize) -> Self {
        // Bug №20: a zero window would `% 0` panic on every write/get. Clamp
        // to at least one slot so no valid call site can divide by zero.
        let max_history = max_history.max(1);
        let mut snapshots = Vec::with_capacity(max_history);
        snapshots.resize_with(max_history, || None);

        Self {
            inner: RwLock::new(SnapshotBufferInner {
                snapshots,
                current_index: 0,
                base_tick: Tick(0),
                latest_tick: None,
            }),
            max_history,
        }
    }

    pub fn write_snapshot(&self, snapshot: Snapshot) {
        self.write_arc(Arc::new(snapshot));
    }

    /// Bug №745: store an allocation the caller (the client apply path) has
    /// already wrapped, so the ring can share it with the interpolator and
    /// the coalescing slot instead of taking a deep copy of the whole world.
    /// Bug №870: cap server-side ring snapshots to the same hard limits the
    /// client interpolator enforces, so entity/projectile explosions cannot
    /// make ring history exceed the wire/client bounds.
    pub fn write_arc(&self, mut snapshot: Arc<Snapshot>) {
        if snapshot.entities.len() > MAX_ENTITIES_PER_SNAPSHOT
            || snapshot.projectiles.len() > MAX_PROJECTILES_PER_SNAPSHOT
        {
            let owned = Arc::make_mut(&mut snapshot);
            if owned.entities.len() > MAX_ENTITIES_PER_SNAPSHOT {
                warn!(
                    "server snapshot ring: truncating entities {} -> {} at tick {}",
                    owned.entities.len(),
                    MAX_ENTITIES_PER_SNAPSHOT,
                    owned.tick.0
                );
                owned.entities.truncate(MAX_ENTITIES_PER_SNAPSHOT);
            }
            if owned.projectiles.len() > MAX_PROJECTILES_PER_SNAPSHOT {
                warn!(
                    "server snapshot ring: truncating projectiles {} -> {} at tick {}",
                    owned.projectiles.len(),
                    MAX_PROJECTILES_PER_SNAPSHOT,
                    owned.tick.0
                );
                owned.projectiles.truncate(MAX_PROJECTILES_PER_SNAPSHOT);
            }
        }

        let mut inner = self.inner.write();

        let tick = snapshot.tick;

        if tick < inner.base_tick {
            return;
        }

        let diff = (tick - inner.base_tick) as usize;
        if diff >= self.max_history {
            let advance = diff - self.max_history + 1;
            // Clear the slots that will fall out of the window.
            for i in 0..advance.min(self.max_history) {
                let clear_idx = (inner.current_index + i) % self.max_history;
                inner.snapshots[clear_idx] = None;
            }
            inner.base_tick = inner.base_tick + advance as u64;
            inner.current_index = (inner.current_index + advance) % self.max_history;
        }

        // Recompute diff against the (possibly) advanced base.
        let diff2 = (tick - inner.base_tick) as usize;
        let idx = (inner.current_index + diff2) % self.max_history;
        inner.snapshots[idx] = Some(snapshot);
        if inner.latest_tick.map_or(true, |latest| tick >= latest) {
            inner.latest_tick = Some(tick);
        } else if inner
            .latest_tick
            .map_or(false, |latest| latest < inner.base_tick)
        {
            inner.latest_tick = None;
        }
    }

    /// Bug №636: a restarted server is a new session with a fresh tick space.
    /// The old session's frames would keep the stale-guard alive forever (every
    /// low tick from the new session loses to the high ticks of the old one),
    /// so a new `match_id` must be able to empty this buffer.
    pub fn reset(&self) {
        let mut inner = self.inner.write();
        for slot in inner.snapshots.iter_mut() {
            *slot = None;
        }
        inner.current_index = 0;
        inner.base_tick = Tick(0);
        inner.latest_tick = None;
    }

    /// Bug #882: currently no production caller; kept as a diagnostic/test-wired
    /// SnapshotBuffer lookup path. Do not remove blindly without a replacement.
    pub fn get_snapshot(&self, tick: Tick) -> Option<Arc<Snapshot>> {
        let inner = self.inner.read();

        if tick < inner.base_tick {
            return None;
        }

        let diff = (tick - inner.base_tick) as usize;
        if diff >= self.max_history {
            return None;
        }

        let idx = (inner.current_index + diff) % self.max_history;
        inner.snapshots[idx].clone()
    }

    /// Bug №745: the newest snapshot is shared, not deep-copied. Two
    /// consecutive reads hand out the exact same allocation (`Arc::ptr_eq`)
    /// — the whole-world clone that used to sit at every read was one of the
    /// three copies №697 traced to the apply path's consumption ceiling.
    ///
    /// Bug №810: track the newest tick instead of scanning the whole ring on
    /// every read (the apply path calls this for each applied delta).
    pub fn get_latest(&self) -> Option<Arc<Snapshot>> {
        let inner = self.inner.read();
        let latest_tick = inner.latest_tick?;
        if latest_tick >= inner.base_tick {
            let diff = (latest_tick - inner.base_tick) as usize;
            if diff < self.max_history {
                let idx = (inner.current_index + diff) % self.max_history;
                if let Some(snap) = inner.snapshots[idx].as_ref() {
                    if snap.tick == latest_tick {
                        return Some(snap.clone());
                    }
                }
            }
        }
        let mut best: Option<Arc<Snapshot>> = None;
        let mut best_tick = Tick(0);
        for slot in inner.snapshots.iter().flatten() {
            if best.is_none() || slot.tick > best_tick {
                best_tick = slot.tick;
                best = Some(slot.clone());
            }
        }
        best
    }
}

#[derive(Debug, Clone)]
pub struct DeltaSnapshot {
    pub layer: u8,
    pub base_tick: Tick,
    pub target_tick: Tick,
    pub target_time: f64,
    pub created: Vec<EntitySnapshot>,
    pub updated: Vec<EntityUpdate>,
    pub destroyed: Vec<EntityId>,
    pub projectile_created: Vec<ProjectileSnapshot>,
    pub projectile_updated: Vec<ProjectileUpdate>,
    pub projectile_destroyed: Vec<EntityId>,
}

impl DeltaSnapshot {
    pub fn is_empty(&self) -> bool {
        self.created.is_empty()
            && self.updated.is_empty()
            && self.destroyed.is_empty()
            && self.projectile_created.is_empty()
            && self.projectile_updated.is_empty()
            && self.projectile_destroyed.is_empty()
    }
}

#[derive(Debug, Clone)]
pub struct EntityUpdate {
    pub entity_id: EntityId,
    pub transform: Option<Transform>,
    pub velocity: Option<Vec3f>,
    pub angular_velocity: Option<Vec3f>,
    pub health: Option<f32>,
    pub flags: Option<EntityFlags>,
    pub ship_data: Option<ShipSnapshotData>,
    pub station_data: Option<StationSnapshotData>,
    pub player_data: Option<PlayerSnapshotData>,
}

#[derive(Debug, Clone)]
pub struct ProjectileUpdate {
    pub entity_id: EntityId,
    pub position: Option<Vec3f>,
    pub velocity: Option<Vec3f>,
    pub lifetime: Option<f32>,
}

pub struct DeltaCompressor {
    // Bug №30 (B): stateless by design. The diff base is whatever the caller
    // declares in `base_snapshot`, and under the applied-report scheme that
    // is the client's confirmed base content — a fact the client itself
    // asserted, not an assumption this struct maintained. The old
    // per-(client, layer) tick ring that used to live here advanced on
    // every built send and could declare a base the client had never
    // applied (the №22/№78 story); a base passed in the caller's snapshot
    // cannot lie, because the pass fills it from the confirmed base — which
    // moves only on the client's report.
}

impl Default for DeltaCompressor {
    fn default() -> Self {
        Self::new()
    }
}

impl DeltaCompressor {
    pub fn new() -> Self {
        Self {}
    }

    pub fn create_delta(
        &self,
        _client_id: u32,
        layer: u8,
        base_snapshot: &Snapshot,
        target_snapshot: &Snapshot,
    ) -> DeltaSnapshot {
        // Bug №30 (B): the base tick is exactly the tick of the snapshot the
        // caller diffed from. The caller fills that from the confirmed base,
        // which is the tick whose content the client holds — so the delta's
        // declared `base_tick` matches the client's guard by construction
        // (that match is what the old ring-based advance could break).
        let base_tick = base_snapshot.tick;

        // Bug №22/№78: do not diff backwards. The belt-and-braces form of the
        // same rule: the caller under the confirmed-base scheme (bug №30)
        // passes a base the client holds, so an equal-or-older target is
        // either world-restart weirdness or a caller bug — return an empty
        // step rather than fabricate numbers below the base.
        if target_snapshot.tick <= base_tick {
            return DeltaSnapshot {
                layer,
                base_tick: target_snapshot.tick,
                target_tick: target_snapshot.tick,
                target_time: target_snapshot.time,
                created: Vec::new(),
                updated: Vec::new(),
                destroyed: Vec::new(),
                projectile_created: Vec::new(),
                projectile_updated: Vec::new(),
                projectile_destroyed: Vec::new(),
            };
        }

        // Bug #809: static/no-change world - avoid HashMap build and field-by-field
        // diff when base and target content are identical. PartialEq is exact; a
        // true result implies an empty delta. A false result falls through to the
        // normal threshold diff, which may still produce an empty delta.
        //
        // Split the checks so a static entity half or projectile half skips its
        // own diff work even when the other half changed.
        let entities_equal = base_snapshot.entities == target_snapshot.entities;
        let projectiles_equal = base_snapshot.projectiles == target_snapshot.projectiles;
        if entities_equal && projectiles_equal {
            return DeltaSnapshot {
                layer,
                base_tick,
                target_tick: target_snapshot.tick,
                target_time: target_snapshot.time,
                created: Vec::new(),
                updated: Vec::new(),
                destroyed: Vec::new(),
                projectile_created: Vec::new(),
                projectile_updated: Vec::new(),
                projectile_destroyed: Vec::new(),
            };
        }

        let (created, updated, destroyed) = if entities_equal {
            (Vec::new(), Vec::new(), Vec::new())
        } else if base_snapshot.entities.is_empty() && target_snapshot.entities.is_empty() {
            (Vec::new(), Vec::new(), Vec::new())
        } else if base_snapshot.entities.is_empty() {
            // Bug #809: avoid HashMap build when all entities are new.
            let mut created = Vec::with_capacity(target_snapshot.entities.len());
            for entity in &target_snapshot.entities {
                if created.len() >= MAX_DELTA_CREATED {
                    warn!(
                        "create_delta: created exceeds {}; withholding the delta for this tick",
                        MAX_DELTA_CREATED
                    );
                    return Self::withheld_delta(layer, base_tick, target_snapshot);
                }
                created.push(entity.clone());
            }
            (created, Vec::new(), Vec::new())
        } else if target_snapshot.entities.is_empty() {
            // Bug #809: avoid HashMap build when all entities are destroyed.
            let destroyed = base_snapshot.entities.iter().map(|e| e.entity_id).collect();
            (Vec::new(), Vec::new(), destroyed)
        } else {
            let same_order = base_snapshot.entities.len() == target_snapshot.entities.len()
                && base_snapshot
                    .entities
                    .iter()
                    .zip(target_snapshot.entities.iter())
                    .all(|(b, t)| b.entity_id == t.entity_id);
            if same_order {
                // Bug #809: common changed case - stable entity ids/order, avoid HashMap build
                // and destroyed-key collection. Fall through to normal threshold diff per pair.
                let mut updated = Vec::new();
                for (base_entity, entity) in base_snapshot
                    .entities
                    .iter()
                    .zip(target_snapshot.entities.iter())
                {
                    // Bug #809: exact-equal pair is cheaper than field-by-field diff and
                    // semantically identical (exact equality => no threshold changes).
                    if base_entity == entity {
                        continue;
                    }
                    let update = self.compute_entity_update(base_entity, entity);
                    if update.has_changes() {
                        // Bug #887/#809: bail out before building more when the
                        // delta will be withheld, avoiding wasted work/clones.
                        if updated.len() >= MAX_DELTA_UPDATED {
                            warn!(
                                "create_delta: updated exceeds {}; withholding the delta for this tick",
                                MAX_DELTA_UPDATED
                            );
                            return Self::withheld_delta(layer, base_tick, target_snapshot);
                        }
                        updated.push(update);
                    }
                }
                (Vec::new(), updated, Vec::new())
            } else {
                // Bug #809: keep base lookup map, but avoid a second HashMap/HashSet for target.
                // Iterate target slice directly (deterministic order) and remove seen ids from
                // the base map; remaining keys are destroyed. This avoids target_ids HashSet.
                let mut base_entities: HashMap<_, _> = base_snapshot
                    .entities
                    .iter()
                    .map(|e| (e.entity_id, e))
                    .collect();

                let mut created = Vec::new();
                let mut updated = Vec::new();

                for entity in &target_snapshot.entities {
                    let id = entity.entity_id;
                    if let Some(base_entity) = base_entities.remove(&id) {
                        // Bug #809: exact-equal pair is cheaper than field-by-field diff and
                        // semantically identical (exact equality => no threshold changes).
                        if base_entity == entity {
                            continue;
                        }
                        let update = self.compute_entity_update(base_entity, entity);
                        if update.has_changes() {
                            // Bug #887/#809: bail out before building more when the
                            // delta will be withheld, avoiding wasted work/clones.
                            if updated.len() >= MAX_DELTA_UPDATED {
                                warn!(
                                    "create_delta: updated exceeds {}; withholding the delta for this tick",
                                    MAX_DELTA_UPDATED
                                );
                                return Self::withheld_delta(layer, base_tick, target_snapshot);
                            }
                            updated.push(update);
                        }
                    } else {
                        if created.len() >= MAX_DELTA_CREATED {
                            warn!(
                                "create_delta: created exceeds {}; withholding the delta for this tick",
                                MAX_DELTA_CREATED
                            );
                            return Self::withheld_delta(layer, base_tick, target_snapshot);
                        }
                        created.push(entity.clone());
                    }
                }

                let destroyed: Vec<EntityId> = base_entities.keys().copied().collect();
                (created, updated, destroyed)
            }
        };

        let (projectile_created, projectile_updated, projectile_destroyed) = if projectiles_equal {
            (Vec::new(), Vec::new(), Vec::new())
        } else if base_snapshot.projectiles.is_empty() && target_snapshot.projectiles.is_empty() {
            (Vec::new(), Vec::new(), Vec::new())
        } else if base_snapshot.projectiles.is_empty() {
            // Bug #809: avoid HashMap build when all projectiles are new.
            let mut projectile_created = Vec::with_capacity(target_snapshot.projectiles.len());
            for proj in &target_snapshot.projectiles {
                if projectile_created.len() >= MAX_DELTA_PROJECTILES {
                    warn!("create_delta: projectile changes exceed {}; withholding the delta for this tick", MAX_DELTA_PROJECTILES);
                    return Self::withheld_delta(layer, base_tick, target_snapshot);
                }
                projectile_created.push(proj.clone());
            }
            (projectile_created, Vec::new(), Vec::new())
        } else if target_snapshot.projectiles.is_empty() {
            // Bug #809: avoid HashMap build when all projectiles are destroyed.
            let projectile_destroyed = base_snapshot
                .projectiles
                .iter()
                .map(|p| p.entity_id)
                .collect();
            (Vec::new(), Vec::new(), projectile_destroyed)
        } else {
            let same_order = base_snapshot.projectiles.len() == target_snapshot.projectiles.len()
                && base_snapshot
                    .projectiles
                    .iter()
                    .zip(target_snapshot.projectiles.iter())
                    .all(|(b, t)| b.entity_id == t.entity_id);
            if same_order {
                // Bug #809: common changed case - stable projectile ids/order, avoid HashMap build.
                let mut projectile_updated = Vec::new();
                for (base_proj, proj) in base_snapshot
                    .projectiles
                    .iter()
                    .zip(target_snapshot.projectiles.iter())
                {
                    // Bug #809: exact-equal pair is cheaper than field-by-field diff and
                    // semantically identical (exact equality => no threshold changes).
                    if base_proj == proj {
                        continue;
                    }
                    let update = self.compute_projectile_update(base_proj, proj);
                    if update.has_changes() {
                        if projectile_updated.len() >= MAX_DELTA_PROJECTILES {
                            warn!("create_delta: projectile changes exceed {}; withholding the delta for this tick", MAX_DELTA_PROJECTILES);
                            return Self::withheld_delta(layer, base_tick, target_snapshot);
                        }
                        projectile_updated.push(update);
                    }
                }
                (Vec::new(), projectile_updated, Vec::new())
            } else {
                // Bug #809: same optimization as entities - avoid second HashMap/HashSet, iterate
                // target slice directly and remove seen ids from base map; remaining keys are destroyed.
                let mut base_projectiles: HashMap<_, _> = base_snapshot
                    .projectiles
                    .iter()
                    .map(|p| (p.entity_id, p))
                    .collect();

                let mut projectile_created = Vec::new();
                let mut projectile_updated = Vec::new();

                for proj in &target_snapshot.projectiles {
                    let id = proj.entity_id;
                    if let Some(base_proj) = base_projectiles.remove(&id) {
                        // Bug #809: exact-equal pair is cheaper than field-by-field diff and
                        // semantically identical (exact equality => no threshold changes).
                        if base_proj == proj {
                            continue;
                        }
                        let update = self.compute_projectile_update(base_proj, proj);
                        if update.has_changes() {
                            if projectile_created.len() + projectile_updated.len()
                                >= MAX_DELTA_PROJECTILES
                            {
                                warn!("create_delta: projectile changes exceed {}; withholding the delta for this tick", MAX_DELTA_PROJECTILES);
                                return Self::withheld_delta(layer, base_tick, target_snapshot);
                            }
                            projectile_updated.push(update);
                        }
                    } else {
                        if projectile_created.len() + projectile_updated.len()
                            >= MAX_DELTA_PROJECTILES
                        {
                            warn!("create_delta: projectile changes exceed {}; withholding the delta for this tick", MAX_DELTA_PROJECTILES);
                            return Self::withheld_delta(layer, base_tick, target_snapshot);
                        }
                        projectile_created.push(proj.clone());
                    }
                }

                let projectile_destroyed: Vec<EntityId> =
                    base_projectiles.keys().copied().collect();
                (projectile_created, projectile_updated, projectile_destroyed)
            }
        };

        // Bug №24: bound the delta even if the world explodes in one tick.
        //
        // Bug №271: bounding is only safe as long as the client's base is NOT
        // advanced past what it received. Everything cut here would otherwise
        // be dropped on the floor for good: the delta still goes out, the base
        // still moves to `target_snapshot.tick`, and the entities behind the cut
        // are then diffed against a base the client never saw — which either
        // stalls the layer on a base mismatch (№267) or applies on top of wrong
        // state. There is no client-side trace of the loss: the warn below is
        // the only record. So a truncated delta is not sent at all, and the
        // next tick re-diffs from the same base and carries the full content.
        let mut truncated = false;
        if created.len() > MAX_DELTA_CREATED {
            warn!(
                "create_delta: {} created exceeds {}; withholding the delta for this tick",
                created.len(),
                MAX_DELTA_CREATED
            );
            truncated = true;
        }
        if updated.len() > MAX_DELTA_UPDATED {
            warn!(
                "create_delta: {} updated exceeds {}; withholding the delta for this tick",
                updated.len(),
                MAX_DELTA_UPDATED
            );
            truncated = true;
        }
        if projectile_created.len() + projectile_updated.len() > MAX_DELTA_PROJECTILES {
            warn!("create_delta: {} projectile changes exceed {}; withholding the delta for this tick", projectile_created.len() + projectile_updated.len(), MAX_DELTA_PROJECTILES);
            truncated = true;
        }
        if truncated {
            return Self::withheld_delta(layer, base_tick, target_snapshot);
        }

        let is_empty = created.is_empty()
            && updated.is_empty()
            && destroyed.is_empty()
            && projectile_created.is_empty()
            && projectile_updated.is_empty()
            && projectile_destroyed.is_empty();

        // Bug №22/№78: an empty delta is never sent, so nothing waits for
        // confirmation and nothing may pretend otherwise. Advancing the old
        // ring here used to desync it from the base the client actually
        // applied and froze replication for every client; under the
        // confirmed-base scheme (bug №30) the pass simply queues no pending
        // confirm, so the client's base stays exactly where it is.
        if is_empty {
            return DeltaSnapshot {
                layer,
                base_tick,
                target_tick: target_snapshot.tick,
                target_time: target_snapshot.time,
                created: Vec::new(),
                updated: Vec::new(),
                destroyed: Vec::new(),
                projectile_created: Vec::new(),
                projectile_updated: Vec::new(),
                projectile_destroyed: Vec::new(),
            };
        }

        // Bug №30 (B): the ring's last act — with the confirmed-base scheme the
        // compressor keeps no per-client state, so nothing advances here. The
        // delta declares `base_tick = base_snapshot.tick`; the pass queues a
        // pending confirm for exactly that target, and the base moves only
        // when the client reports it applied.

        DeltaSnapshot {
            layer,
            base_tick,
            target_tick: target_snapshot.tick,
            target_time: target_snapshot.time,
            created,
            updated,
            destroyed,
            projectile_created,
            projectile_updated,
            projectile_destroyed,
        }
    }

    /// An empty delta that is deliberately not sent, leaving the client's base
    /// where it is.
    ///
    /// Bug №271: the caller sends nothing and queues no pending confirm, so
    /// the next tick diffs the same confirmed base again and the withheld
    /// content goes out in full. `base_tick` is the client's confirmed base —
    /// using the target tick here (as the early return in `create_delta`
    /// does) would declare a base the client never applied, which is the
    /// same class of error this exists to avoid. It is never observed on the
    /// wire: the send path drops empty deltas, so the value exists only to
    /// be unambiguous if that changes.
    fn withheld_delta(layer: u8, base_tick: Tick, target: &Snapshot) -> DeltaSnapshot {
        DeltaSnapshot {
            layer,
            base_tick,
            target_tick: target.tick,
            target_time: target.time,
            created: Vec::new(),
            updated: Vec::new(),
            destroyed: Vec::new(),
            projectile_created: Vec::new(),
            projectile_updated: Vec::new(),
            projectile_destroyed: Vec::new(),
        }
    }

    fn compute_entity_update(
        &self,
        base: &EntitySnapshot,
        target: &EntitySnapshot,
    ) -> EntityUpdate {
        let mut update = EntityUpdate {
            entity_id: base.entity_id,
            transform: None,
            velocity: None,
            angular_velocity: None,
            health: None,
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        };

        if base.transform.position.distance(target.transform.position) > 0.01
            || (base.transform.rotation.x - target.transform.rotation.x).abs() > 0.001
            || (base.transform.rotation.y - target.transform.rotation.y).abs() > 0.001
            || (base.transform.rotation.z - target.transform.rotation.z).abs() > 0.001
            || (base.transform.rotation.w - target.transform.rotation.w).abs() > 0.001
        {
            update.transform = Some(target.transform);
        }

        if (base.velocity - target.velocity).length_squared() > 0.0001 {
            update.velocity = Some(target.velocity);
        }

        if (base.angular_velocity - target.angular_velocity).length_squared() > 0.0001 {
            update.angular_velocity = Some(target.angular_velocity);
        }

        if (base.health - target.health).abs() > 0.01 {
            update.health = Some(target.health);
        }

        if base.flags != target.flags {
            update.flags = Some(target.flags);
        }

        if base.ship_data != target.ship_data {
            update.ship_data = target.ship_data.clone();
        }

        if base.station_data != target.station_data {
            update.station_data = target.station_data.clone();
        }

        if base.player_data != target.player_data {
            update.player_data = target.player_data.clone();
        }

        update
    }

    fn compute_projectile_update(
        &self,
        base: &ProjectileSnapshot,
        target: &ProjectileSnapshot,
    ) -> ProjectileUpdate {
        let mut update = ProjectileUpdate {
            entity_id: base.entity_id,
            position: None,
            velocity: None,
            lifetime: None,
        };

        if (base.position - target.position).length_squared() > 0.01 {
            update.position = Some(target.position);
        }

        if (base.velocity - target.velocity).length_squared() > 0.001 {
            update.velocity = Some(target.velocity);
        }

        if (base.lifetime - target.lifetime).abs() > 0.01 {
            update.lifetime = Some(target.lifetime);
        }

        update
    }
}

impl EntityUpdate {
    pub fn has_changes(&self) -> bool {
        self.transform.is_some()
            || self.velocity.is_some()
            || self.angular_velocity.is_some()
            || self.health.is_some()
            || self.flags.is_some()
            || self.ship_data.is_some()
            || self.station_data.is_some()
            || self.player_data.is_some()
    }
}

impl ProjectileUpdate {
    pub fn has_changes(&self) -> bool {
        self.position.is_some() || self.velocity.is_some() || self.lifetime.is_some()
    }
}

pub struct SnapshotInterpolator {
    // Bug №745: samples are shared allocations, same one the ring and the
    // coalescing slot hold. Deep-copying a whole world per sample was part
    // of the №697 consumption ceiling.
    snapshots: VecDeque<Arc<Snapshot>>,
    max_snapshots: usize,
}

impl SnapshotInterpolator {
    pub fn new(max_snapshots: usize) -> Self {
        Self {
            snapshots: VecDeque::with_capacity(max_snapshots),
            max_snapshots,
        }
    }

    /// Bug №636: a restarted server is a new session — old-session frames must
    /// not feed an interpolation between a dead world and the new one, so a
    /// new `match_id` clears the frame ring the same way the buffer resets
    /// (`SnapshotBuffer::reset`, Bug №636).
    pub fn reset(&mut self) {
        self.snapshots.clear();
    }

    pub fn add_snapshot(&mut self, mut snapshot: Snapshot) {
        // Bug №20: truncate oversized snapshots instead of buffering them whole.
        if snapshot.entities.len() > MAX_ENTITIES_PER_SNAPSHOT {
            warn!(
                "add_snapshot: truncating {} entities to {}",
                snapshot.entities.len(),
                MAX_ENTITIES_PER_SNAPSHOT
            );
            snapshot.entities.truncate(MAX_ENTITIES_PER_SNAPSHOT);
        }
        if snapshot.projectiles.len() > MAX_PROJECTILES_PER_SNAPSHOT {
            warn!(
                "add_snapshot: truncating {} projectiles to {}",
                snapshot.projectiles.len(),
                MAX_PROJECTILES_PER_SNAPSHOT
            );
            snapshot.projectiles.truncate(MAX_PROJECTILES_PER_SNAPSHOT);
        }
        self.snapshots.push_back(Arc::new(snapshot));
        // Bug №819: VecDeque avoids O(n) front removal when evicting oldest sample.
        if self.snapshots.len() > self.max_snapshots {
            self.snapshots.pop_front();
        }
    }

    /// Bug №745: store a snapshot the apply path has already wrapped — no
    /// deep copy per sample. The Bug №20 truncation guard still applies, but
    /// an `Arc` cannot be truncated in place, so the oversized case pays the
    /// old deep-copy-then-truncate price rather than silently skipping the
    /// guard. Normal traffic is never oversized, so the hot path stays free
    /// of full-world copies.
    pub fn add_arc(&mut self, snapshot: Arc<Snapshot>) {
        if snapshot.entities.len() > MAX_ENTITIES_PER_SNAPSHOT
            || snapshot.projectiles.len() > MAX_PROJECTILES_PER_SNAPSHOT
        {
            warn!(
                "add_arc: truncating {} entities / {} projectiles to the caps",
                snapshot.entities.len(),
                snapshot.projectiles.len()
            );
            let mut owned = (*snapshot).clone();
            owned.entities.truncate(MAX_ENTITIES_PER_SNAPSHOT);
            owned.projectiles.truncate(MAX_PROJECTILES_PER_SNAPSHOT);
            self.add_snapshot(owned);
            return;
        }
        self.snapshots.push_back(snapshot);
        // Bug №819: VecDeque avoids O(n) front removal when evicting oldest sample.
        if self.snapshots.len() > self.max_snapshots {
            self.snapshots.pop_front();
        }
    }

    pub fn interpolate(&self, target_time: f64) -> Option<Snapshot> {
        if self.snapshots.len() < 2 {
            return self.snapshots.back().map(|snap| (**snap).clone());
        }

        let mut before = None;
        let mut after = None;

        for snap in &self.snapshots {
            if snap.time <= target_time {
                before = Some(snap);
            } else {
                after = Some(snap);
                break;
            }
        }

        match (before, after) {
            (Some(b), Some(a)) => {
                // Bug №22: unclamped alpha extrapolated wildly past the
                // interval on unordered/duplicate timestamps.
                let alpha = if a.time > b.time {
                    ((target_time - b.time) / (a.time - b.time)).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                Some(self.interpolate_snapshots(&**b, &**a, alpha))
            }
            (Some(b), None) => {
                // Bug №921: bounded extrapolation past latest snapshot to reduce
                // visible 1-tick stall. Cap to 100ms / alpha 1.25 to avoid runaway.
                if self.snapshots.len() >= 2 {
                    let len = self.snapshots.len();
                    let b2 = &self.snapshots[len - 2];
                    let a2 = &self.snapshots[len - 1];
                    if a2.time > b2.time {
                        let dt = a2.time - b2.time;
                        let max_extra = dt.min(0.1);
                        let alpha = ((target_time - b2.time) / dt)
                            .clamp(0.0, 1.0 + (max_extra / dt))
                            as f32;
                        if alpha > 1.0 {
                            return Some(self.interpolate_snapshots(&**b2, &**a2, alpha));
                        }
                    }
                }
                Some((**b).clone())
            }
            (None, Some(a)) => Some((**a).clone()),
            _ => None,
        }
    }

    fn interpolate_snapshots(&self, before: &Snapshot, after: &Snapshot, alpha: f32) -> Snapshot {
        let mut result = before.clone();
        result.time = before.time + (after.time - before.time) * alpha as f64;

        let before_entities: HashMap<_, _> =
            before.entities.iter().map(|e| (e.entity_id, e)).collect();
        let after_entities: HashMap<_, _> =
            after.entities.iter().map(|e| (e.entity_id, e)).collect();

        result.entities = before_entities
            .iter()
            .map(|(id, b_entity)| match after_entities.get(id) {
                Some(a_entity) => self.interpolate_entity(b_entity, a_entity, alpha),
                None => (*b_entity).clone(),
            })
            .chain(
                // Bug №22: entities created in `after` used to be invisible
                // until the NEXT snapshot. Take them as-is.
                after_entities
                    .iter()
                    .filter(|(id, _)| !before_entities.contains_key(id))
                    .map(|(_, a_entity)| (*a_entity).clone()),
            )
            .collect();

        let before_projs: HashMap<_, _> = before
            .projectiles
            .iter()
            .map(|p| (p.entity_id, p))
            .collect();
        let after_projs: HashMap<_, _> =
            after.projectiles.iter().map(|p| (p.entity_id, p)).collect();

        result.projectiles = before_projs
            .iter()
            .map(|(id, b_proj)| match after_projs.get(id) {
                Some(a_proj) => self.interpolate_projectile(b_proj, a_proj, alpha),
                None => (*b_proj).clone(),
            })
            .chain(
                after_projs
                    .iter()
                    .filter(|(id, _)| !before_projs.contains_key(id))
                    .map(|(_, a_proj)| (*a_proj).clone()),
            )
            .collect();

        if result.entities.len() > MAX_ENTITIES_PER_SNAPSHOT {
            result.entities.truncate(MAX_ENTITIES_PER_SNAPSHOT);
        }
        if result.projectiles.len() > MAX_PROJECTILES_PER_SNAPSHOT {
            result.projectiles.truncate(MAX_PROJECTILES_PER_SNAPSHOT);
        }

        result
    }

    fn finite_rotation(q: rfs_core::math::Quatf) -> bool {
        (q.x + q.y + q.z + q.w).is_finite()
    }

    fn interpolate_entity(
        &self,
        before: &EntitySnapshot,
        after: &EntitySnapshot,
        alpha: f32,
    ) -> EntitySnapshot {
        // Bug №22: slerp with a non-finite endpoint yields NaN rotations
        // that poison everything downstream. Fall back to the finite side.
        let rotation = if Self::finite_rotation(before.transform.rotation)
            && Self::finite_rotation(after.transform.rotation)
        {
            before
                .transform
                .rotation
                .slerp(after.transform.rotation, alpha)
        } else if Self::finite_rotation(before.transform.rotation) {
            before.transform.rotation
        } else {
            after.transform.rotation
        };
        EntitySnapshot {
            entity_id: before.entity_id,
            entity_type: before.entity_type,
            transform: Transform {
                position: before
                    .transform
                    .position
                    .lerp(after.transform.position, alpha),
                rotation,
                scale: before.transform.scale.lerp(after.transform.scale, alpha),
            },
            velocity: before.velocity.lerp(after.velocity, alpha),
            angular_velocity: before.angular_velocity.lerp(after.angular_velocity, alpha),
            health: before.health + (after.health - before.health) * alpha,
            max_health: after.max_health,
            flags: after.flags,
            ship_data: after.ship_data.clone(),
            station_data: after.station_data.clone(),
            player_data: after.player_data.clone(),
        }
    }

    fn interpolate_projectile(
        &self,
        before: &ProjectileSnapshot,
        after: &ProjectileSnapshot,
        alpha: f32,
    ) -> ProjectileSnapshot {
        ProjectileSnapshot {
            entity_id: before.entity_id,
            projectile_type: after.projectile_type,
            position: before.position.lerp(after.position, alpha),
            velocity: before.velocity.lerp(after.velocity, alpha),
            spawn_tick: after.spawn_tick,
            lifetime: before.lifetime + (after.lifetime - before.lifetime) * alpha,
            owner: after.owner,
            damage: after.damage,
            penetration: after.penetration,
        }
    }
}

impl From<&ShipEntity> for EntitySnapshot {
    fn from(ship: &ShipEntity) -> Self {
        EntitySnapshot {
            entity_id: ship.entity_id,
            entity_type: EntityType::Ship,
            transform: ship.transform,
            velocity: ship.velocity,
            angular_velocity: ship.angular_velocity,
            health: ship.health,
            max_health: ship.max_health,
            flags: ship.flags,
            ship_data: Some(ShipSnapshotData {
                ship_class_id: ship.ship_class_id,
                compartments: ship
                    .compartments
                    .iter()
                    .map(|c| CompartmentSnapshot {
                        compartment_id: c.entity_id,
                        water_level: c.water_level,
                        max_water_level: c.max_water_level,
                        is_sealed: c.is_sealed,
                        is_breached: c.is_breached,
                        fire_intensity: c.fire_intensity,
                        pump_active: c.pump_active,
                        connected_compartments: c.connected_compartments.clone(),
                    })
                    .collect(),
                stations: ship.stations.iter().map(|s| s.entity_id).collect(),
                fuel: ship.fuel,
                max_fuel: ship.max_fuel,
                speed: ship.speed,
                max_speed: ship.max_speed,
                heading: ship.heading,
                rudder_angle: ship.rudder_angle,
                throttle: ship.throttle,
                last_hit: ship.last_hit,
            }),
            station_data: None,
            player_data: None,
        }
    }
}

impl From<&PlayerEntity> for EntitySnapshot {
    fn from(player: &PlayerEntity) -> Self {
        EntitySnapshot {
            entity_id: player.entity_id,
            entity_type: EntityType::Player,
            transform: player.transform,
            velocity: player.velocity,
            angular_velocity: Vec3f::ZERO,
            health: player.health,
            max_health: player.max_health,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: Some(PlayerSnapshotData {
                player_id: player.player_id,
                name: player.name.clone(),
                team: player.team,
                current_station: player.current_station,
                // The ship this player rides, so a client can tell
                // which ship it is on without reverse-engineering station lists.
                current_ship: player.current_ship,
                posture: player.posture,
                health: player.health,
                stamina: player.stamina,
            }),
        }
    }
}

impl From<&StationEntity> for EntitySnapshot {
    fn from(station: &StationEntity) -> Self {
        EntitySnapshot {
            entity_id: station.entity_id,
            entity_type: EntityType::Station,
            transform: station.world_transform,
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: station.health,
            max_health: station.max_health,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: Some(StationSnapshotData {
                station_type: station.station_type,
                occupant: station.occupant,
                yaw: station.yaw,
                pitch: station.pitch,
                reload_progress: station.reload_progress,
                ammo_type: station.ammo_type,
                is_operational: station.is_operational,
                // Bug №61: carry the full station state the entity exposes.
                ammo_count: station.ammo_count,
                max_ammo: station.max_ammo,
                health: station.health,
                max_health: station.max_health,
                cooldown: station.cooldown,
                max_cooldown: station.max_cooldown,
            }),
            player_data: None,
        }
    }
}

impl From<&CompartmentEntity> for EntitySnapshot {
    fn from(compartment: &CompartmentEntity) -> Self {
        EntitySnapshot {
            entity_id: compartment.entity_id,
            entity_type: EntityType::Compartment,
            transform: Transform::from_position(compartment.world_bounds.center()),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            // Bug №606: a constant `100.0` claimed every compartment was at
            // full health no matter what layer 0 said, so layer 1 contradicted
            // the truth it is supposed to mirror. Compartments have no HP
            // model anywhere (no field in `CompartmentTemplate`, none in
            // `CompartmentState`), and the wire type carries a mandatory
            // `f32`, so the honest mapping is structural: intact = full,
            // breached = destroyed. Flood and fire stay layer 0's job —
            // this field no longer asserts anything those two contradict.
            health: if compartment.is_breached { 0.0 } else { 100.0 },
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }
}

impl From<&ProjectileEntity> for ProjectileSnapshot {
    fn from(projectile: &ProjectileEntity) -> Self {
        ProjectileSnapshot {
            entity_id: projectile.entity_id,
            projectile_type: projectile.projectile_type,
            position: projectile.position,
            velocity: projectile.velocity,
            spawn_tick: projectile.spawn_tick,
            lifetime: projectile.lifetime,
            owner: projectile.owner,
            damage: projectile.damage,
            penetration: projectile.penetration,
        }
    }
}

impl From<&EntityState> for EntitySnapshot {
    fn from(s: &EntityState) -> Self {
        EntitySnapshot {
            entity_id: s.entity_id,
            entity_type: s.entity_type,
            transform: s.transform.into_transform(),
            velocity: s.velocity,
            angular_velocity: s.angular_velocity,
            health: s.health,
            max_health: s.max_health,
            flags: s.flags,
            ship_data: s.ship_data.as_ref().map(ShipSnapshotData::from),
            station_data: s.station_data.as_ref().map(StationSnapshotData::from),
            player_data: s.player_data.as_ref().map(PlayerSnapshotData::from),
        }
    }
}

impl From<&ShipStateData> for ShipSnapshotData {
    fn from(s: &ShipStateData) -> Self {
        ShipSnapshotData {
            ship_class_id: s.ship_class_id,
            compartments: s
                .compartments
                .iter()
                .map(CompartmentSnapshot::from)
                .collect(),
            stations: s.stations.clone(),
            fuel: s.fuel,
            max_fuel: s.max_fuel,
            speed: s.speed,
            max_speed: s.max_speed,
            heading: s.heading,
            rudder_angle: s.rudder_angle,
            throttle: s.throttle,
            // Bug №272 (canceled warnings registry): the wire type carries the hit, so it MUST survive the
            // conversion in both directions. Dropping it here broke the
            // `updated` path: `apply_state_update` rebuilds `ShipSnapshotData`
            // through this `From`, so a hit arriving in an update was silently
            // erased before the client could see it — which is the exact loss
            // the field exists to prevent. The regression test that caught it
            // is `a_client_recovers_the_hit_from_the_layer_alone`.
            last_hit: s.last_hit,
        }
    }
}

impl From<&CompartmentState> for CompartmentSnapshot {
    fn from(s: &CompartmentState) -> Self {
        CompartmentSnapshot {
            compartment_id: s.compartment_id,
            water_level: s.water_level,
            max_water_level: s.max_water_level,
            is_sealed: s.is_sealed,
            is_breached: s.is_breached,
            fire_intensity: s.fire_intensity,
            pump_active: s.pump_active,
            connected_compartments: s.connected_compartments.clone(),
        }
    }
}

impl From<&StationStateData> for StationSnapshotData {
    fn from(s: &StationStateData) -> Self {
        StationSnapshotData {
            station_type: s.station_type,
            occupant: s.occupant,
            yaw: s.yaw,
            pitch: s.pitch,
            reload_progress: s.reload_progress,
            ammo_type: s.ammo_type,
            is_operational: s.is_operational,
            ammo_count: s.ammo_count,
            max_ammo: s.max_ammo,
            health: s.health,
            max_health: s.max_health,
            cooldown: s.cooldown,
            max_cooldown: s.max_cooldown,
        }
    }
}

impl From<&PlayerStateData> for PlayerSnapshotData {
    fn from(s: &PlayerStateData) -> Self {
        PlayerSnapshotData {
            player_id: s.player_id,
            name: s.name.clone(),
            team: s.team,
            current_station: s.current_station,
            // Symmetric with `From<&PlayerEntity>` (wire ↔ snapshot).
            current_ship: s.current_ship,
            posture: s.posture,
            health: s.health,
            stamina: s.stamina,
        }
    }
}

impl From<&ProjectileState> for ProjectileSnapshot {
    fn from(s: &ProjectileState) -> Self {
        ProjectileSnapshot {
            entity_id: s.entity_id,
            projectile_type: s.projectile_type,
            position: s.position,
            velocity: s.velocity,
            spawn_tick: s.spawn_tick,
            lifetime: s.lifetime,
            owner: s.owner,
            damage: s.damage,
            penetration: s.penetration,
        }
    }
}

impl From<&StatePacket> for Snapshot {
    fn from(s: &StatePacket) -> Self {
        Snapshot {
            tick: Tick(s.server_tick as u64),
            time: s.server_time,
            entities: s.entities.iter().map(EntitySnapshot::from).collect(),
            projectiles: s.projectiles.iter().map(ProjectileSnapshot::from).collect(),
            events: Vec::new(),
        }
    }
}

impl Snapshot {
    /// Bug №745: the one merge implementation, two ownership forms.
    ///
    /// `merge_delta` takes the base content by value (moved, or cloned by the
    /// caller for the shared-base case), applies the wire delta's
    /// created/updated/destroyed records exactly as before (the index-based
    /// merge of Bug №637, the upsert semantics of the layered deltas, the
    /// retained-fields rule for partial updates), and stamps the result with
    /// the delta's tick/time.
    ///
    /// `resync_layer` carries the merge-block's resync rule: a layer resync
    /// replaces the whole layer's content, so entities of that layer are
    /// dropped from the base before the records apply (destroyed entities
    /// must not linger as ghosts), and a projectile-layer resync clears the
    /// projectile list. The reference twin (`apply_delta_on`) needs this as
    /// a parameter because it must not mutate the shared base the ring, the
    /// interpolator and the consumer slot still hold; the by-value twin
    /// (`apply_delta`) passes `None` to keep its own historical contract —
    /// the client used to prune the layer on an owned base before calling.
    fn merge_delta(
        entities: Vec<EntitySnapshot>,
        projectiles: Vec<ProjectileSnapshot>,
        delta: &StateDeltaPacket,
        resync_layer: Option<usize>,
    ) -> Snapshot {
        // Layered deltas carry only their own layer, so `created` is an upsert:
        // the entity may already be present from an earlier full state or resync.
        let mut entities = match resync_layer {
            Some(layer) => {
                if entities
                    .iter()
                    .any(|e| entity_layer(e.entity_type) as usize == layer)
                {
                    entities
                        .into_iter()
                        .filter(|e| entity_layer(e.entity_type) as usize != layer)
                        .collect::<Vec<_>>()
                } else {
                    entities
                }
            }
            None => entities,
        };
        let mut projectiles = if resync_layer == Some(LAYER_PROJECTILE as usize) {
            if projectiles.is_empty() {
                projectiles
            } else {
                Vec::new()
            }
        } else {
            projectiles
        };
        // Bug №637: the four `find` scans looked the whole vector up per
        // created/updated record — O(records × entities) each frame. One index
        // pass up front makes it O(entities + records); updated/created lookups
        // go through the index and pushes extend it, so the merge order of
        // records is preserved exactly as before.
        //
        // Bug #939: skip the index when the delta only carries destroys (or is
        // empty on this half) — building a full HashMap over the world for a
        // destroy-only merge is wasted work on the hot apply path. For tiny
        // created/updated sets, a linear scan avoids the HashMap allocation
        // while keeping the same upsert/update semantics.
        let change_count = delta.created.len() + delta.updated.len();
        if change_count > 0 {
            if change_count <= 8 {
                for created in &delta.created {
                    let snapshot = EntitySnapshot::from(created);
                    if let Some(slot) = entities
                        .iter()
                        .position(|e| e.entity_id == snapshot.entity_id)
                    {
                        entities[slot] = snapshot;
                    } else {
                        entities.push(snapshot);
                    }
                }
                for update in &delta.updated {
                    if let Some(slot) = entities
                        .iter()
                        .position(|e| e.entity_id == update.entity_id)
                    {
                        entities[slot].apply_state_update(update);
                    }
                }
            } else {
                let mut index: HashMap<EntityId, usize> = entities
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.entity_id, i))
                    .collect();
                for created in &delta.created {
                    let snapshot = EntitySnapshot::from(created);
                    if let Some(slot) = index.get(&snapshot.entity_id).copied() {
                        entities[slot] = snapshot;
                    } else {
                        index.insert(snapshot.entity_id, entities.len());
                        entities.push(snapshot);
                    }
                }
                for update in &delta.updated {
                    if let Some(&slot) = index.get(&update.entity_id) {
                        entities[slot].apply_state_update(update);
                    }
                }
            }
        }
        // Bug №820: avoid O(n*m) membership scans on destroyed lists.
        // Bug #939: for tiny destroy lists, a linear scan avoids HashSet alloc.
        if !delta.destroyed.is_empty() {
            if delta.destroyed.len() <= 8 {
                entities.retain(|e| !delta.destroyed.iter().any(|id| *id == e.entity_id));
            } else {
                let destroyed: HashSet<EntityId> = delta.destroyed.iter().copied().collect();
                entities.retain(|e| !destroyed.contains(&e.entity_id));
            }
        }

        // Bug №637: same index rewrite for the projectile half.
        // Bug #939: skip the index when only projectile destroys are present.
        // For tiny created/updated sets, linear scan avoids HashMap allocation.
        let pchange_count = delta.projectile_created.len() + delta.projectile_updated.len();
        if pchange_count > 0 {
            if pchange_count <= 8 {
                for created in &delta.projectile_created {
                    let snapshot = ProjectileSnapshot::from(created);
                    if let Some(slot) = projectiles
                        .iter()
                        .position(|p| p.entity_id == snapshot.entity_id)
                    {
                        projectiles[slot] = snapshot;
                    } else {
                        projectiles.push(snapshot);
                    }
                }
                for update in &delta.projectile_updated {
                    if let Some(slot) = projectiles
                        .iter()
                        .position(|p| p.entity_id == update.entity_id)
                    {
                        projectiles[slot].apply_state_update(update);
                    }
                }
            } else {
                let mut pindex: HashMap<EntityId, usize> = projectiles
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.entity_id, i))
                    .collect();
                for created in &delta.projectile_created {
                    let snapshot = ProjectileSnapshot::from(created);
                    if let Some(slot) = pindex.get(&snapshot.entity_id).copied() {
                        projectiles[slot] = snapshot;
                    } else {
                        pindex.insert(snapshot.entity_id, projectiles.len());
                        projectiles.push(snapshot);
                    }
                }
                for update in &delta.projectile_updated {
                    if let Some(&slot) = pindex.get(&update.entity_id) {
                        projectiles[slot].apply_state_update(update);
                    }
                }
            }
        }
        // Bug №820: avoid O(n*m) membership scans on destroyed projectile lists.
        // Bug #939: for tiny destroy lists, a linear scan avoids HashSet alloc.
        if !delta.projectile_destroyed.is_empty() {
            if delta.projectile_destroyed.len() <= 8 {
                projectiles.retain(|p| {
                    !delta
                        .projectile_destroyed
                        .iter()
                        .any(|id| *id == p.entity_id)
                });
            } else {
                let destroyed: HashSet<EntityId> =
                    delta.projectile_destroyed.iter().copied().collect();
                projectiles.retain(|p| !destroyed.contains(&p.entity_id));
            }
        }

        Snapshot {
            tick: Tick(delta.server_tick as u64),
            time: delta.server_time,
            entities,
            projectiles,
            // The merged snapshot carries no events — same contract as before
            // №637 (`Vec::new()`), events travel via the event stream.
            events: Vec::new(),
        }
    }

    /// Bug №637: this used to take `&self` and deep-copy both vectors
    /// (`iter().cloned().collect()`) into the result, on top of the caller
    /// already owning a base copy — four full entity/projectile copies per
    /// applied delta, each frame, layered. Taking `self` by value moves the
    /// vectors for free; the caller's base is a private clone or a boot
    /// snapshot, so nothing outside the call referenced it.
    ///
    /// Bug №745: kept as the ownership-move form for callers that own their
    /// base outright (the hot client path moved to the shared-base
    /// `apply_delta_on` twin — one whole-world clone per applied delta beats
    /// three at the old hand-off sites, and the merge logic is shared).
    pub fn apply_delta(self, delta: &StateDeltaPacket) -> Snapshot {
        Self::merge_delta(self.entities, self.projectiles, delta, None)
    }

    /// Bug №745: merge against a base the caller does NOT own — the buffer's
    /// newest snapshot is shared (`Arc`) with the ring, the interpolator and
    /// the coalescing slot, so it cannot be moved out of. The base vectors
    /// are cloned once into the result (one full-world allocation per
    /// applied delta instead of the three hand-off copies the owned form
    /// forced at call sites), and the exact same `merge_delta` keeps the
    /// created/updated/destroyed semantics identical to the by-value twin.
    ///
    /// `resync_layer`: a resync replaces the whole layer's content (see
    /// `merge_delta`), and the shared base stays untouched — the old code
    /// pruned an owned base in the caller; that mutation must not reach the
    /// snapshot other consumers still read.
    pub fn apply_delta_on(
        &self,
        delta: &StateDeltaPacket,
        resync_layer: Option<usize>,
    ) -> Snapshot {
        Self::merge_delta(
            self.entities.clone(),
            self.projectiles.clone(),
            delta,
            resync_layer,
        )
    }

    pub fn to_state_packet(&self) -> StatePacket {
        StatePacket {
            server_tick: self.tick.value() as u32,
            server_time: self.time,
            entities: self.entities.iter().map(EntitySnapshot::to_state).collect(),
            projectiles: self
                .projectiles
                .iter()
                .map(ProjectileSnapshot::to_state)
                .collect(),
        }
    }
}

impl ShipSnapshotData {
    pub fn to_state(&self) -> ShipStateData {
        ShipStateData {
            ship_class_id: self.ship_class_id,
            compartments: self
                .compartments
                .iter()
                .map(CompartmentSnapshot::to_state)
                .collect(),
            stations: self.stations.clone(),
            fuel: self.fuel,
            max_fuel: self.max_fuel,
            speed: self.speed,
            max_speed: self.max_speed,
            heading: self.heading,
            rudder_angle: self.rudder_angle,
            throttle: self.throttle,
            last_hit: self.last_hit,
        }
    }
}

impl CompartmentSnapshot {
    pub fn to_state(&self) -> CompartmentState {
        CompartmentState {
            compartment_id: self.compartment_id,
            water_level: self.water_level,
            max_water_level: self.max_water_level,
            is_sealed: self.is_sealed,
            is_breached: self.is_breached,
            fire_intensity: self.fire_intensity,
            pump_active: self.pump_active,
            connected_compartments: self.connected_compartments.clone(),
        }
    }
}

impl StationSnapshotData {
    pub fn to_state(&self) -> StationStateData {
        StationStateData {
            station_type: self.station_type,
            occupant: self.occupant,
            yaw: self.yaw,
            pitch: self.pitch,
            reload_progress: self.reload_progress,
            ammo_type: self.ammo_type,
            is_operational: self.is_operational,
            ammo_count: self.ammo_count,
            max_ammo: self.max_ammo,
            health: self.health,
            max_health: self.max_health,
            cooldown: self.cooldown,
            max_cooldown: self.max_cooldown,
        }
    }
}

impl PlayerSnapshotData {
    pub fn to_state(&self) -> PlayerStateData {
        PlayerStateData {
            player_id: self.player_id,
            name: self.name.clone(),
            team: self.team,
            current_station: self.current_station,
            // Symmetric with `From<&PlayerEntity>` — a field dropped
            // here would silently vanish on a full-state rebuild.
            current_ship: self.current_ship,
            posture: self.posture,
            health: self.health,
            stamina: self.stamina,
        }
    }
}

impl ProjectileSnapshot {
    pub fn to_state(&self) -> ProjectileState {
        ProjectileState {
            entity_id: self.entity_id,
            projectile_type: self.projectile_type,
            position: self.position,
            velocity: self.velocity,
            spawn_tick: self.spawn_tick,
            lifetime: self.lifetime,
            owner: self.owner,
            damage: self.damage,
            penetration: self.penetration,
        }
    }

    pub fn apply_state_update(&mut self, update: &ProjectileStateUpdate) {
        // Bug №24: only overwrite fields the delta actually carried; None
        // means "unchanged", mirroring EntityStateUpdate semantics.
        if let Some(p) = update.position {
            self.position = p;
        }
        if let Some(v) = update.velocity {
            self.velocity = v;
        }
        if let Some(l) = update.lifetime {
            self.lifetime = l;
        }
    }
}

impl EntitySnapshot {
    pub fn to_state(&self) -> EntityState {
        EntityState {
            entity_id: self.entity_id,
            entity_type: self.entity_type,
            transform: WireTransform::from_transform(&self.transform),
            velocity: self.velocity,
            angular_velocity: self.angular_velocity,
            health: self.health,
            max_health: self.max_health,
            flags: self.flags,
            ship_data: self.ship_data.as_ref().map(ShipSnapshotData::to_state),
            station_data: self
                .station_data
                .as_ref()
                .map(StationSnapshotData::to_state),
            player_data: self.player_data.as_ref().map(PlayerSnapshotData::to_state),
        }
    }

    pub fn apply_state_update(&mut self, update: &EntityStateUpdate) {
        if let Some(t) = update.transform {
            self.transform = t.into_transform();
        }
        if let Some(v) = update.velocity {
            self.velocity = v;
        }
        if let Some(av) = update.angular_velocity {
            self.angular_velocity = av;
        }
        if let Some(h) = update.health {
            self.health = h;
        }
        if let Some(f) = update.flags {
            self.flags = f;
        }
        if let Some(sd) = &update.ship_data {
            self.ship_data = Some(ShipSnapshotData::from(sd));
        }
        if let Some(sd) = &update.station_data {
            self.station_data = Some(StationSnapshotData::from(sd));
        }
        if let Some(pd) = &update.player_data {
            self.player_data = Some(PlayerSnapshotData::from(pd));
        }
    }
}

impl EntityUpdate {
    pub fn to_state_update(&self) -> EntityStateUpdate {
        EntityStateUpdate {
            entity_id: self.entity_id,
            transform: self.transform.map(|t| WireTransform::from_transform(&t)),
            velocity: self.velocity,
            angular_velocity: self.angular_velocity,
            health: self.health,
            flags: self.flags,
            ship_data: self.ship_data.as_ref().map(ShipSnapshotData::to_state),
            station_data: self
                .station_data
                .as_ref()
                .map(StationSnapshotData::to_state),
            player_data: self.player_data.as_ref().map(PlayerSnapshotData::to_state),
        }
    }
}

impl ProjectileUpdate {
    pub fn to_state_update(&self) -> ProjectileStateUpdate {
        ProjectileStateUpdate {
            entity_id: self.entity_id,
            // Bug №24: keep None as None — no zeroing of unchanged fields.
            position: self.position,
            velocity: self.velocity,
            lifetime: self.lifetime,
        }
    }
}

impl DeltaSnapshot {
    pub fn to_state_delta(&self) -> StateDeltaPacket {
        StateDeltaPacket {
            layer: self.layer,
            base_tick: self.base_tick.value() as u32,
            server_tick: self.target_tick.value() as u32,
            server_time: self.target_time,
            is_resync: false,
            created: self.created.iter().map(EntitySnapshot::to_state).collect(),
            updated: self
                .updated
                .iter()
                .map(EntityUpdate::to_state_update)
                .collect(),
            destroyed: self.destroyed.clone(),
            projectile_created: self
                .projectile_created
                .iter()
                .map(ProjectileSnapshot::to_state)
                .collect(),
            projectile_updated: self
                .projectile_updated
                .iter()
                .map(ProjectileUpdate::to_state_update)
                .collect(),
            projectile_destroyed: self.projectile_destroyed.clone(),
        }
    }
}

#[cfg(test)]
mod compartment_entity_snapshot_tests {
    use super::*;
    use rfs_core::entity::{Bounds, CompartmentEntity, EntityId};

    fn compartment(is_breached: bool) -> CompartmentEntity {
        let local = Bounds::new(Vec3f::new(-10.0, -5.0, -20.0), Vec3f::new(10.0, 5.0, 20.0));
        CompartmentEntity {
            entity_id: EntityId::new(7),
            ship_id: EntityId::new(1),
            name: "bow".into(),
            local_bounds: local,
            world_bounds: local,
            water_level: 0.0,
            max_water_level: 100.0,
            is_sealed: !is_breached,
            is_breached,
            fire_intensity: 0.0,
            pump_active: false,
            connected_compartments: SmallVec::new(),
            stations: SmallVec::new(),
            pump_capacity: 0.0,
            bulkheads: SmallVec::new(),
        }
    }

    #[test]
    fn an_intact_compartment_reports_full_health() {
        let snapshot = EntitySnapshot::from(&compartment(false));
        assert_eq!(snapshot.health, 100.0);
        assert_eq!(snapshot.max_health, 100.0);
    }

    /// Bug №606, negative control: with the old constant this passes 100.0 and
    /// the assertion below goes red, so the test measures the fix and not the
    /// fixture.
    #[test]
    fn a_breached_compartment_does_not_claim_full_health() {
        let snapshot = EntitySnapshot::from(&compartment(true));
        assert_eq!(
            snapshot.health, 0.0,
            "layer 1 reports full health for a compartment layer 0 marks breached"
        );
        assert_eq!(
            snapshot.max_health, 100.0,
            "the ceiling must stay for ratio math"
        );
    }
}

#[cfg(test)]
mod resync_cadence_tests {
    //! Bug №220: the record analysed a recovery ceiling of up to 5 s before
    //! destroyed entities are pruned from a client's layer. The resync
    //! cadence is the actual ceiling for how long a ghost can linger when a
    //! layer delta was itself lost on the unreliable channel, so it must
    //! never drift back to a seconds-scale value without an explicit
    //! "layer empty" signal in the protocol.

    use super::*;
    use rfs_core::time::TICK_DURATION;
    use std::time::Duration;

    #[test]
    fn the_resync_cadence_is_the_ghost_ceiling_and_stays_short() {
        let ceiling_ticks = *LAYER_RESYNC_TICKS.iter().max().unwrap();
        let ceiling = Duration::from_secs_f64(ceiling_ticks as f64 * TICK_DURATION.as_secs_f64());
        assert!(
            ceiling < Duration::from_millis(750),
            "resync ceiling {} ticks = {:.2} s — ghost recovery must stay sub-second",
            ceiling_ticks,
            ceiling.as_secs_f64()
        );
        assert!(
            LAYER_RESYNC_TICKS.iter().all(|&t| t > 0),
            "a zero tick cadence would resync every tick and swallow the delta stream"
        );
    }
}

#[cfg(test)]
mod apply_delta_tests {
    //! Behavioral coverage for the merge rewrite (Bug №637). The old code
    //! answered every created/updated record with a linear scan of the whole
    //! vector; the rewrite answers through an index. Same semantics must be
    //! pinned, because the index rewrite is exactly the kind of change that
    //! silently breaks record ordering or upsert handling.

    use super::*;
    use rfs_core::entity::EntityId;
    use rfs_core::math::Quatf;

    fn entity(id: u64, health: f32) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(1.0, 2.0, 3.0), Quatf::IDENTITY, Vec3f::ONE),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn wire_entity(id: u64, health: f32) -> EntityState {
        EntityState {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(9.0, 0.0, 0.0), Quatf::IDENTITY, Vec3f::ONE)
                .into(),
            velocity: Vec3f::new(5.0, 0.0, 0.0),
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn projectile(id: u64, lifetime: f32) -> ProjectileSnapshot {
        ProjectileSnapshot {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(1.0, 1.0, 1.0),
            velocity: Vec3f::new(10.0, 0.0, 0.0),
            spawn_tick: 1,
            lifetime,
            owner: EntityId::new(1),
            damage: 5.0,
            penetration: 0.0,
        }
    }

    fn wire_projectile(id: u64) -> ProjectileState {
        ProjectileState {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(2.0, 2.0, 2.0),
            velocity: Vec3f::new(3.0, 0.0, 0.0),
            spawn_tick: 2,
            lifetime: 7.0,
            owner: EntityId::new(1),
            damage: 9.0,
            penetration: 0.0,
        }
    }

    fn base_snapshot() -> Snapshot {
        Snapshot {
            tick: Tick(10),
            time: 10.0 / 30.0,
            entities: vec![entity(1, 100.0), entity(2, 90.0)],
            projectiles: vec![projectile(500, 4.0)],
            events: Vec::new(),
        }
    }

    fn delta() -> StateDeltaPacket {
        StateDeltaPacket {
            layer: LAYER_SHIP,
            base_tick: 10,
            server_tick: 12,
            server_time: 12.0 / 30.0,
            is_resync: false,
            created: Vec::new(),
            updated: Vec::new(),
            destroyed: Vec::new(),
            projectile_created: Vec::new(),
            projectile_updated: Vec::new(),
            projectile_destroyed: Vec::new(),
        }
    }

    /// Layered deltas carry `created` as an upsert: an id already present from
    /// a full state or another layer's resync must be replaced in place, not
    /// duplicated — and the records not named by the delta must all survive.
    ///
    /// The `updated` record for 3 (arriving *created* in this very delta) is
    /// the index-regression guard: the lookup must see entities created by the
    /// same delta, not only those that came with the base.
    #[test]
    fn a_created_record_upserts_in_place_instead_of_duplicating() {
        let mut d = delta();
        d.created = vec![wire_entity(2, 80.0), wire_entity(3, 70.0)];
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(3),
            transform: None,
            velocity: None,
            angular_velocity: None,
            health: Some(42.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });
        d.destroyed = vec![EntityId::new(1)];

        let merged = base_snapshot().apply_delta(&d);

        let ids: Vec<u64> = merged.entities.iter().map(|e| e.entity_id.0).collect();
        assert_eq!(
            ids,
            vec![2, 3],
            "existing id replaced in place, new id appended, destroyed dropped"
        );
        assert_eq!(
            merged.entities[0].health, 80.0,
            "the upsert replaces the stored record"
        );
        let created = merged
            .entities
            .iter()
            .find(|e| e.entity_id == EntityId::new(3))
            .expect("the created entity stays in the merged snapshot");
        assert_eq!(
            created.health, 42.0,
            "an update for an entity created by the same delta must reach it, not fall through the index"
        );
        assert_eq!(
            merged.tick,
            Tick(12),
            "the merged snapshot carries the delta's tick"
        );
    }

    /// A partial update name-touches only its fields: everything left None
    /// keeps the stored value.
    #[test]
    fn a_partial_update_touches_only_its_fields() {
        let mut d = delta();
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(1),
            transform: None,
            velocity: Some(Vec3f::new(2.0, 0.0, 0.0)),
            angular_velocity: None,
            health: Some(50.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });

        let merged = base_snapshot().apply_delta(&d);

        let updated = &merged.entities[0];
        assert_eq!(updated.health, 50.0);
        assert_eq!(updated.velocity, Vec3f::new(2.0, 0.0, 0.0));
        assert_eq!(
            updated.transform.position,
            Vec3f::new(1.0, 2.0, 3.0),
            "fields the delta left None keep the stored value"
        );
        assert_eq!(
            merged.entities[1].health, 90.0,
            "records outside the delta stay untouched"
        );
    }

    /// Projectile side has its own three branches (upsert, partial update,
    /// destroy). None-fields of a partial update keep the stored values, so
    /// the update names only velocity/lifetime and the position must survive.
    #[test]
    fn a_projectile_delta_upserts_and_partially_updates() {
        let mut d = delta();
        d.projectile_created = vec![wire_projectile(600)];
        d.projectile_updated.push(ProjectileStateUpdate {
            entity_id: EntityId::new(500),
            position: None,
            velocity: Some(Vec3f::new(1.0, 1.0, 1.0)),
            lifetime: Some(2.0),
        });

        let merged = base_snapshot().apply_delta(&d);

        assert_eq!(
            merged.projectiles.len(),
            2,
            "created arrives alongside the base shell"
        );
        let updated = &merged.projectiles[0];
        assert_eq!(updated.entity_id, EntityId::new(500));
        // Bug №24 semantics: None keeps the stored value in place.
        assert_eq!(
            updated.position,
            Vec3f::new(1.0, 1.0, 1.0),
            "position the delta left None keeps the stored value"
        );
        assert_eq!(updated.velocity, Vec3f::new(1.0, 1.0, 1.0));
        assert_eq!(updated.lifetime, 2.0);
        assert_eq!(merged.projectiles[1].entity_id, EntityId::new(600));
        assert_eq!(merged.projectiles[1].position, Vec3f::new(2.0, 2.0, 2.0));
    }

    /// `projectile_destroyed` removes exactly the named ids and nothing else.
    #[test]
    fn a_projectile_destroy_removes_exactly_the_named_id() {
        let mut d = delta();
        d.projectile_created = vec![wire_projectile(600)];
        d.projectile_destroyed = vec![EntityId::new(500)];

        let merged = base_snapshot().apply_delta(&d);

        let ids: Vec<u64> = merged.projectiles.iter().map(|p| p.entity_id.0).collect();
        assert_eq!(ids, vec![600], "the named shell is gone, the rest stays");
    }

    /// Bug №672: the full-state branch — `Snapshot::to_state_packet`, fed by
    /// `EntitySnapshot::to_state` and the whole `to_state` family for
    /// ship/station/player/compartment/projectile — must carry every snapshot
    /// field through the wire round-trip. The recipient rebuilds its view with
    /// the symmetric `From<&EntityState>`s, so a field dropped on the way out
    /// shows up here as a changed snapshot, not as a silent gap.
    #[test]
    fn a_full_state_packet_carries_every_field_back() {
        let source = EntitySnapshot {
            entity_id: EntityId::new(2),
            entity_type: EntityType::Ship,
            transform: Transform::new(
                Vec3f::new(4.0, 5.0, 6.0),
                Quatf::from_euler(0.1, 0.2, 0.0),
                Vec3f::ONE,
            ),
            velocity: Vec3f::new(3.0, 0.0, 0.0),
            angular_velocity: Vec3f::new(0.0, 0.1, 0.0),
            health: 70.0,
            max_health: 100.0,
            // Anything but the NONE constant: a dropped field must change the
            // round-trip, so neither side may match a default here.
            flags: EntityFlags::ON_FIRE | EntityFlags::FLOODING,
            ship_data: Some(ShipSnapshotData {
                ship_class_id: 7,
                compartments: vec![CompartmentSnapshot {
                    compartment_id: EntityId::new(1001),
                    water_level: 30.0,
                    max_water_level: 100.0,
                    is_sealed: false,
                    is_breached: true,
                    fire_intensity: 0.0,
                    pump_active: true,
                    connected_compartments: SmallVec::from_slice(&[EntityId::new(1002)]),
                }],
                stations: vec![EntityId::new(2001)],
                fuel: 400.0,
                max_fuel: 500.0,
                speed: 12.0,
                max_speed: 30.0,
                heading: 1.5,
                rudder_angle: -0.2,
                throttle: 0.8,
                last_hit: Some(HitMark {
                    hit_tick: 55,
                    position: Vec3f::new(9.0, 0.0, 0.0),
                    normal: Vec3f::new(-1.0, 0.0, 0.0),
                    compartment: Some(EntityId::new(1001)),
                    damage: 42.0,
                }),
            }),
            station_data: Some(StationSnapshotData {
                station_type: StationType::Gun,
                occupant: Some(EntityId::new(42)),
                yaw: 0.5,
                pitch: -0.1,
                reload_progress: 0.25,
                ammo_type: 3,
                ammo_count: 20,
                max_ammo: 50,
                health: 400.0,
                max_health: 500.0,
                cooldown: 2.0,
                max_cooldown: 10.0,
                is_operational: true,
            }),
            player_data: Some(PlayerSnapshotData {
                player_id: 42,
                name: "fixture".into(),
                team: 1,
                current_station: Some(EntityId::new(2001)),
                current_ship: Some(EntityId::new(2)),
                posture: PlayerPosture::Seated,
                health: 90.0,
                stamina: 80.0,
            }),
        };

        let packet = Snapshot {
            tick: Tick(12),
            time: 0.4,
            entities: vec![source.clone()],
            projectiles: vec![],
            events: Vec::new(),
        }
        .to_state_packet();

        let restored = EntitySnapshot::from(&packet.entities[0]);

        // Bug №746: the transform rides the quantized wire form — position
        // and scale are exact, the rotation reconstructs within the codec
        // residual (≤ 1.5e-4 per component; the step is 1/32767 ≈ 3e-5 plus
        // reconstruction margin). Every other field must survive bitwise —
        // that is what a dropped wire field is for: it shows up as here, not
        // as a silent gap.
        assert_eq!(restored.entity_id, source.entity_id, "entity_id dropped");
        assert_eq!(
            restored.entity_type, source.entity_type,
            "entity_type dropped"
        );
        assert_eq!(restored.velocity, source.velocity, "velocity dropped");
        assert_eq!(
            restored.angular_velocity, source.angular_velocity,
            "angular_velocity dropped"
        );
        assert_eq!(restored.health, source.health, "health dropped");
        assert_eq!(restored.max_health, source.max_health, "max_health dropped");
        assert_eq!(restored.flags, source.flags, "flags dropped");
        assert_eq!(restored.ship_data, source.ship_data, "ship_data dropped");
        assert_eq!(
            restored.station_data, source.station_data,
            "station_data dropped"
        );
        assert_eq!(
            restored.player_data, source.player_data,
            "player_data dropped"
        );
        assert_eq!(
            restored.transform.position, source.transform.position,
            "position dropped"
        );
        assert_eq!(
            restored.transform.scale, source.transform.scale,
            "scale dropped"
        );
        let r = restored.transform.rotation;
        let s = source.transform.rotation;
        // The wire canonizes the binary sign (q ≡ −q): align hemispheres
        // before the component compare.
        let dot = r.x * s.x + r.y * s.y + r.z * s.z + r.w * s.w;
        let sign = if dot < 0.0 { -1.0 } else { 1.0 };
        for (a, b, what) in [
            (r.x * sign, s.x, "x"),
            (r.y * sign, s.y, "y"),
            (r.z * sign, s.z, "z"),
            (r.w * sign, s.w, "w"),
        ] {
            assert!(
                (a - b).abs() <= 1.5e-4,
                "rotation.{what} drifted by {:.2e} through the quantized wire",
                (a - b).abs()
            );
        }
    }

    /// Bug №746: the wire transform merges like any other Option field — the
    /// record replaces the entity transform wholesale, so the quantized wire
    /// form is all the consumer ever sees. Position and scale arrive exact,
    /// the rotation within the codec residual (step 1/32767 ≈ 3e-5, bound
    /// pinned here with margin).
    #[test]
    fn a_delta_merge_replaces_the_entity_transform_with_the_wire_value() {
        let target = Transform::new(
            Vec3f::new(412.5, -90.25, 1024.0),
            Quatf::from_euler(2.1, -0.7, 0.5),
            Vec3f::ONE,
        );
        let mut d = delta();
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(1),
            transform: Some(WireTransform::from_transform(&target)),
            velocity: None,
            angular_velocity: None,
            health: None,
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });

        let merged = base_snapshot().apply_delta_on(&d, None);

        let got = merged.entities[0].transform;
        assert_eq!(
            got.position, target.position,
            "position is exact through the wire"
        );
        assert_eq!(
            got.scale,
            Vec3f::ONE,
            "the ONE-scale fast path decodes to exactly ONE"
        );
        // The wire canonizes the binary sign (q ≡ −q): align hemispheres
        // before the component compare.
        let dot = got.rotation.x * target.rotation.x
            + got.rotation.y * target.rotation.y
            + got.rotation.z * target.rotation.z
            + got.rotation.w * target.rotation.w;
        let s = if dot < 0.0 { -1.0 } else { 1.0 };
        let worst = [
            (s * got.rotation.x - target.rotation.x).abs(),
            (s * got.rotation.y - target.rotation.y).abs(),
            (s * got.rotation.z - target.rotation.z).abs(),
            (s * got.rotation.w - target.rotation.w).abs(),
        ]
        .into_iter()
        .fold(0.0f32, f32::max);
        assert!(
            worst <= 1.5e-4,
            "rotation drifted {worst:.2e} through the quantized merge (bound 1.5e-4)"
        );
    }

    /// Bug №672 (delta branch): `DeltaSnapshot::to_state_delta` feeds both
    /// `to_state_update` converters. The packet must apply onto a base
    /// snapshot exactly like the records say — created upserts, the partial
    /// update names its fields, and a None stays None through the converter.
    #[test]
    fn a_state_delta_packet_applies_like_the_records_say() {
        let source = entity(4, 60.0);
        let update = EntityUpdate {
            entity_id: EntityId::new(1),
            transform: None,
            velocity: Some(Vec3f::new(6.0, 0.0, 0.0)),
            angular_velocity: None,
            health: Some(50.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        };
        let proj_update = ProjectileUpdate {
            entity_id: EntityId::new(500),
            position: Some(Vec3f::new(5.0, 5.0, 5.0)),
            velocity: None,
            lifetime: Some(9.0),
        };

        let packet = DeltaSnapshot {
            layer: LAYER_SHIP,
            base_tick: Tick(10),
            target_tick: Tick(12),
            target_time: 12.0 / 30.0,
            created: vec![source.clone()],
            updated: vec![update],
            destroyed: vec![EntityId::new(2)],
            projectile_created: vec![],
            projectile_updated: vec![proj_update],
            projectile_destroyed: vec![],
        }
        .to_state_delta();

        // The created record survived the converter: the recipient can
        // rebuild the source snapshot from exactly what arrived.
        assert_eq!(
            EntitySnapshot::from(&packet.created[0]),
            source,
            "the created record changed shape through to_state"
        );
        assert_eq!(
            packet.updated[0].entity_id,
            EntityId::new(1),
            "the update record keeps its subject"
        );
        assert_eq!(packet.updated[0].health, Some(50.0));
        assert_eq!(packet.updated[0].velocity, Some(Vec3f::new(6.0, 0.0, 0.0)));
        assert_eq!(
            packet.updated[0].angular_velocity, None,
            "None must stay None through the update converter (bug №24 semantics)"
        );
        assert_eq!(packet.destroyed, vec![EntityId::new(2)]);
        assert_eq!(
            packet.projectile_updated[0].position,
            Some(Vec3f::new(5.0, 5.0, 5.0))
        );
        assert_eq!(packet.projectile_updated[0].lifetime, Some(9.0));
        assert_eq!(
            packet.projectile_updated[0].velocity, None,
            "None must stay None through the update converter (bug №24 semantics)"
        );

        // And it applies: the merge is the consumer the packet is built for.
        let merged = base_snapshot().apply_delta(&packet);
        assert_eq!(
            merged
                .entities
                .iter()
                .map(|e| e.entity_id.0)
                .collect::<Vec<_>>(),
            vec![1, 4],
            "created became an entity, destroyed is gone"
        );
        assert_eq!(merged.entities[0].health, 50.0);
        assert_eq!(merged.entities[0].velocity, Vec3f::new(6.0, 0.0, 0.0));
        let restored = &merged.entities[1];
        assert_eq!(
            restored.health, 60.0,
            "the created record carries its own health through the full path"
        );
        assert_eq!(merged.projectiles[0].position, Vec3f::new(5.0, 5.0, 5.0));
        assert_eq!(merged.projectiles[0].lifetime, 9.0);
        assert_eq!(
            merged.projectiles[0].velocity,
            Vec3f::new(10.0, 0.0, 0.0),
            "fields the update left None keep the stored value"
        );
    }
}

/// Bug №745, negative controls: the client's apply path hands out SHARED
/// allocations instead of whole-world deep copies. №697 traced the ~3k
/// deltas/s consumption ceiling to copies at every hand-off — the merge-base
/// read (`get_latest`), the two storage re-stores (ring, interpolator) and
/// the coalescing `StateUpdate` slot. These tests fail if any site starts
/// deep-copying again or if the reference merge twin (`apply_delta_on`)
/// drifts from the by-value merge.
#[cfg(test)]
mod snapshot_sharing_tests_745 {
    //! RED discipline: T1 was forced red with a temporary deep clone inside
    //! `get_latest` (a reverted probe edit); T2/T3 with a temporary
    //! twin that ignored `destroyed` and `resync_layer`; T4 with a temporary
    //! `add_arc` that skipped the truncation guard. Each probe failed exactly
    //! its own test, then the revert restored green.

    use super::*;
    use rfs_core::entity::EntityId;
    use rfs_core::math::Quatf;

    fn entity(id: u64, health: f32) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(1.0, 2.0, 3.0), Quatf::IDENTITY, Vec3f::ONE),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn wire_entity(id: u64, health: f32) -> EntityState {
        EntityState {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(9.0, 0.0, 0.0), Quatf::IDENTITY, Vec3f::ONE)
                .into(),
            velocity: Vec3f::new(5.0, 0.0, 0.0),
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn projectile(id: u64, lifetime: f32) -> ProjectileSnapshot {
        ProjectileSnapshot {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(1.0, 1.0, 1.0),
            velocity: Vec3f::new(10.0, 0.0, 0.0),
            spawn_tick: 1,
            lifetime,
            owner: EntityId::new(1),
            damage: 5.0,
            penetration: 0.0,
        }
    }

    fn wire_projectile(id: u64) -> ProjectileState {
        ProjectileState {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(2.0, 2.0, 2.0),
            velocity: Vec3f::new(3.0, 0.0, 0.0),
            spawn_tick: 2,
            lifetime: 7.0,
            owner: EntityId::new(1),
            damage: 9.0,
            penetration: 0.0,
        }
    }

    fn base_snapshot() -> Snapshot {
        Snapshot {
            tick: Tick(10),
            time: 10.0 / 30.0,
            entities: vec![entity(1, 100.0), entity(2, 90.0)],
            projectiles: vec![projectile(500, 4.0)],
            events: Vec::new(),
        }
    }

    fn delta() -> StateDeltaPacket {
        StateDeltaPacket {
            layer: LAYER_SHIP,
            base_tick: 10,
            server_tick: 12,
            server_time: 12.0 / 30.0,
            is_resync: false,
            created: Vec::new(),
            updated: Vec::new(),
            destroyed: Vec::new(),
            projectile_created: Vec::new(),
            projectile_updated: Vec::new(),
            projectile_destroyed: Vec::new(),
        }
    }

    /// T1: the ring shares its allocation. Two consecutive `get_latest` reads
    /// must hand out the exact same `Arc` (`ptr_eq`), and a merged result
    /// re-stored through `write_arc` must stay the caller's allocation —
    /// a deep clone at either site is one whole-world copy per applied delta
    /// again.
    #[test]
    fn the_buffer_hands_out_shared_allocations_not_deep_copies() {
        let buffer = SnapshotBuffer::new(8);
        buffer.write_arc(Arc::new(base_snapshot()));

        let first = buffer
            .get_latest()
            .expect("the written snapshot is readable");
        let second = buffer
            .get_latest()
            .expect("the written snapshot is still there");
        assert!(
            Arc::ptr_eq(&first, &second),
            "two get_latest reads must hand out the SAME allocation, not two \
             deep copies of the whole world"
        );

        let merge = delta();
        let merged = Arc::new(first.apply_delta_on(&merge, None));
        buffer.write_arc(merged.clone());
        let re_stored = buffer
            .get_latest()
            .expect("the re-stored snapshot is readable");
        assert!(
            Arc::ptr_eq(&merged, &re_stored),
            "write_arc must store the caller's allocation, not a copy of it"
        );
    }

    /// T2: the reference twin is behaviorally identical to the by-value
    /// merge — created/upsert, partial update, destroyed and both projectile
    /// halves — and it leaves the shared base untouched.
    #[test]
    fn the_reference_merge_twin_matches_the_by_value_merge() {
        let mut d = delta();
        d.created = vec![wire_entity(3, 70.0)];
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(1),
            transform: None,
            velocity: Some(Vec3f::new(7.0, 0.0, 0.0)),
            angular_velocity: None,
            health: Some(42.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });
        d.destroyed = vec![EntityId::new(2)];
        d.projectile_created = vec![wire_projectile(600)];
        d.projectile_updated.push(ProjectileStateUpdate {
            entity_id: EntityId::new(500),
            position: None,
            velocity: Some(Vec3f::new(4.0, 0.0, 0.0)),
            lifetime: Some(6.0),
        });

        let owned = base_snapshot().apply_delta(&d);
        let shared = Arc::new(base_snapshot());
        let on_ref = shared.apply_delta_on(&d, None);

        assert_eq!(on_ref.tick, owned.tick, "both twins stamp the delta's tick");
        assert_eq!(on_ref.time, owned.time, "both twins stamp the delta's time");
        assert_eq!(
            on_ref.entities, owned.entities,
            "created/upsert/updated/destroyed must behave identically through \
             the reference twin"
        );
        assert_eq!(
            on_ref.projectiles, owned.projectiles,
            "the projectile half must behave identically through the reference twin"
        );
        assert_eq!(
            shared.entities.len(),
            2,
            "the twin must not mutate the shared base's entities"
        );
        assert_eq!(
            shared.projectiles.len(),
            1,
            "the twin must not mutate the shared base's projectiles"
        );
    }

    /// T3: a resync is a full layer replace — stale entities of the resolve
    /// layer must not survive in the result, a projectile-layer resync clears
    /// the shells, other layers' entities stay — and all pruning happens in
    /// the fresh result, never on the shared base in place.
    #[test]
    fn a_resync_replaces_only_its_own_layer_in_the_result_not_its_neighbors() {
        // A player entity (layer 2) rides in the base next to the ships.
        let mut base = base_snapshot();
        base.entities.push(EntitySnapshot {
            entity_id: EntityId::new(9),
            entity_type: EntityType::Player,
            transform: Transform::new(Vec3f::new(5.0, 0.0, 5.0), Quatf::IDENTITY, Vec3f::ONE),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: 88.0,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        });
        let mut d = delta();
        d.is_resync = true;
        d.created = vec![wire_entity(4, 99.0)];

        let shared = Arc::new(base);
        let merged = shared.apply_delta_on(&d, Some(LAYER_SHIP as usize));

        assert!(
            !merged
                .entities
                .iter()
                .any(|e| e.entity_id == EntityId::new(1))
                && !merged
                    .entities
                    .iter()
                    .any(|e| e.entity_id == EntityId::new(2)),
            "a layer-0 resync replaces the layer's content: stale ships must \
             not linger as ghosts"
        );
        assert!(
            merged
                .entities
                .iter()
                .any(|e| e.entity_id == EntityId::new(4)),
            "the resync delta's created records still apply"
        );
        assert!(
            merged
                .entities
                .iter()
                .any(|e| e.entity_id == EntityId::new(9)),
            "a resync of layer 0 must not prune other layers' entities"
        );
        assert_eq!(
            shared.entities.len(),
            3,
            "the resync prunes the RESULT (a fresh allocation), never the \
             shared base in place"
        );

        // A projectile-layer resync clears the shells and leaves every
        // entity layer alone.
        let mut dp = delta();
        dp.layer = LAYER_PROJECTILE;
        dp.is_resync = true;
        let merged_p = shared.apply_delta_on(&dp, Some(LAYER_PROJECTILE as usize));
        assert!(
            merged_p.projectiles.is_empty(),
            "a projectile-layer resync clears the projectile list"
        );
        assert_eq!(
            merged_p.entities.len(),
            3,
            "a projectile-layer resync leaves every entity layer alone"
        );
        assert_eq!(
            shared.projectiles.len(),
            1,
            "the shared base's projectiles are untouched by the twin"
        );
    }

    /// T4: the interpolator stores the shared samples whole and the Bug №20
    /// truncation guard still applies on the Arc path (an oversized sample
    /// pays the old deep-copy-then-truncate price instead of ballooning).
    #[test]
    fn the_interpolator_keeps_arc_samples_and_still_truncates_oversized_ones() {
        let mut interp = SnapshotInterpolator::new(4);
        interp.add_arc(Arc::new(base_snapshot())); // tick 10, time 10/30
        let mut late = base_snapshot();
        late.tick = Tick(11);
        late.time = 14.0 / 30.0;
        interp.add_arc(Arc::new(late));

        // Before the interval: the first sample's content comes back intact.
        let early = interp
            .interpolate(f64::NEG_INFINITY)
            .expect("the interpolator answers for any time");
        assert_eq!(
            early.entities.len(),
            2,
            "the shared samples are stored whole — nothing was lost on the Arc path"
        );
        assert_eq!(early.projectiles.len(), 1);

        // Past every sample: the newest one comes back. Make it oversized on
        // both caps and expect the guards to hold.
        let oversized = Snapshot {
            tick: Tick(20),
            time: 20.0 / 30.0,
            entities: (0..(MAX_ENTITIES_PER_SNAPSHOT as u64 + 4))
                .map(|i| entity(i, 100.0))
                .collect::<Vec<_>>(),
            projectiles: (0..(MAX_PROJECTILES_PER_SNAPSHOT as u64 + 2))
                .map(|i| projectile(i + 10_000, 1.0))
                .collect::<Vec<_>>(),
            events: Vec::new(),
        };
        interp.add_arc(Arc::new(oversized));

        let truncated = interp
            .interpolate(1.0)
            .expect("the newest sample is answerable");
        assert_eq!(
            truncated.entities.len(),
            MAX_ENTITIES_PER_SNAPSHOT,
            "the entity cap applies on the shared path too"
        );
        assert_eq!(
            truncated.projectiles.len(),
            MAX_PROJECTILES_PER_SNAPSHOT,
            "the projectile cap applies on the shared path too"
        );
    }

    /// Bug #882: get_snapshot is a dead public path unless exercised; wire it
    /// with a behavior test so the API stays verified instead of silently rotting.
    #[test]
    fn get_snapshot_returns_snapshot_for_existing_tick_and_none_outside_window() {
        let buffer = SnapshotBuffer::new(4);
        let first = Arc::new(base_snapshot()); // tick 10
        let mut second = base_snapshot();
        second.tick = Tick(11);
        second.time = 11.0 / 30.0;
        buffer.write_arc(first);
        buffer.write_arc(Arc::new(second));

        let got = buffer.get_snapshot(Tick(10)).expect("tick 10 should exist");
        assert_eq!(got.tick, Tick(10));
        assert!(
            buffer.get_snapshot(Tick(9)).is_none(),
            "tick before base should be None"
        );
        assert!(
            buffer.get_snapshot(Tick(999)).is_none(),
            "tick outside window should be None"
        );
    }
}

#[cfg(test)]
mod delta_compressor_tests {
    use super::*;
    use rfs_core::entity::EntityId;
    use rfs_core::math::Quatf;

    fn entity(id: u64, health: f32) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(1.0, 2.0, 3.0), Quatf::IDENTITY, Vec3f::ONE),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn projectile(id: u64, lifetime: f32) -> ProjectileSnapshot {
        ProjectileSnapshot {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(1.0, 1.0, 1.0),
            velocity: Vec3f::new(10.0, 0.0, 0.0),
            spawn_tick: 1,
            lifetime,
            owner: EntityId::new(1),
            damage: 5.0,
            penetration: 0.0,
        }
    }

    fn snapshot(
        tick: u64,
        entities: Vec<EntitySnapshot>,
        projectiles: Vec<ProjectileSnapshot>,
    ) -> Snapshot {
        Snapshot {
            tick: Tick(tick),
            time: tick as f64 / 30.0,
            entities,
            projectiles,
            events: Vec::new(),
        }
    }

    /// Bug #809: static world with identical content should produce an empty
    /// delta without requiring HashMap diff work to find changes. Correctness:
    /// empty delta, base stays at confirmed base, target tick advances.
    #[test]
    fn static_no_change_world_returns_empty_delta() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(
            10,
            vec![entity(1, 100.0), entity(2, 50.0)],
            vec![projectile(500, 4.0)],
        );
        let target = snapshot(
            11,
            vec![entity(1, 100.0), entity(2, 50.0)],
            vec![projectile(500, 4.0)],
        );

        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);

        assert!(
            delta.is_empty(),
            "identical content should yield empty delta"
        );
        assert_eq!(delta.base_tick, Tick(10), "base stays at confirmed base");
        assert_eq!(delta.target_tick, Tick(11));
        assert_eq!(delta.created.len(), 0);
        assert_eq!(delta.updated.len(), 0);
        assert_eq!(delta.destroyed.len(), 0);
        assert_eq!(delta.projectile_created.len(), 0);
        assert_eq!(delta.projectile_updated.len(), 0);
        assert_eq!(delta.projectile_destroyed.len(), 0);
    }

    /// Bug #809: empty world/no entities and no projectiles should also be cheap
    /// and produce an empty delta.
    #[test]
    fn empty_world_no_change_returns_empty_delta() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(5, Vec::new(), Vec::new());
        let target = snapshot(6, Vec::new(), Vec::new());

        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);
        assert!(delta.is_empty());
        assert_eq!(delta.base_tick, Tick(5));
        assert_eq!(delta.target_tick, Tick(6));
    }

    /// Existing delta correctness: created/updated/destroyed entities and
    /// projectiles must still be reported when content changes.
    #[test]
    fn changed_world_reports_created_updated_destroyed() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(
            10,
            vec![entity(1, 100.0), entity(2, 50.0)],
            vec![projectile(500, 4.0)],
        );
        let mut changed = entity(1, 80.0);
        changed.velocity = Vec3f::new(1.0, 0.0, 0.0);
        let target = snapshot(
            11,
            vec![changed, entity(3, 70.0)],
            vec![projectile(501, 3.0)],
        );

        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);

        assert!(!delta.is_empty());
        assert_eq!(delta.base_tick, Tick(10));
        assert_eq!(delta.target_tick, Tick(11));
        assert_eq!(delta.created.len(), 1);
        assert_eq!(delta.created[0].entity_id, EntityId::new(3));
        assert_eq!(delta.destroyed, vec![EntityId::new(2)]);
        assert_eq!(delta.updated.len(), 1);
        assert_eq!(delta.updated[0].entity_id, EntityId::new(1));
        assert!(delta.updated[0].health.is_some() || delta.updated[0].velocity.is_some());

        assert_eq!(delta.projectile_created.len(), 1);
        assert_eq!(delta.projectile_created[0].entity_id, EntityId::new(501));
        assert_eq!(delta.projectile_destroyed, vec![EntityId::new(500)]);
    }

    /// A threshold-equal-but-not-identical change should not be treated as
    /// identical by the fast path; normal diff decides emptiness. This ensures
    /// the fast path is sound (only exact equality short-circuits).
    #[test]
    fn threshold_equal_nonidentical_falls_through_to_normal_diff() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(10, vec![entity(1, 100.0)], Vec::new());
        let mut e = entity(1, 100.0);
        // Below transform distance threshold (0.01) and other thresholds.
        e.transform.position = Vec3f::new(1.005, 2.0, 3.0);
        let target = snapshot(11, vec![e], Vec::new());

        // Content is not PartialEq-identical because position differs slightly.
        assert_ne!(base.entities[0], target.entities[0]);

        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);
        assert!(
            delta.is_empty(),
            "threshold-small change should still produce empty delta via normal diff"
        );
        assert_eq!(delta.base_tick, Tick(10));
        assert_eq!(delta.target_tick, Tick(11));
    }
}
