//! The shared snapshot history ring. One lock, one order: writers append by
//! tick, readers take the newest entry (for interpolation) or the last
//! written one (as the next delta's merge base) without deep-copying.

use std::sync::Arc;

use parking_lot::RwLock;
use rfs_core::time::Tick;
use tracing::warn;

use super::types::{Snapshot, MAX_ENTITIES_PER_SNAPSHOT, MAX_PROJECTILES_PER_SNAPSHOT};

// Bug №877: dead constant; the live window is 512 in server.rs. Kept per the
// dead-is-not-removed policy.
#[allow(dead_code)]
pub const MAX_SNAPSHOT_HISTORY: usize = 128;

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
    /// Bug №1065: the base the next delta merges onto. It is the last
    /// snapshot WRITTEN (apply order), not the highest tick: layers publish at
    /// different rates, so a layer's delta can target a lower tick than
    /// another layer's already-applied one. Reading the max-tick entry then
    /// merged the next delta onto a snapshot that predated the layer's own
    /// last apply, silently corrupting the layer while `last_applied_layer`
    /// claimed otherwise. The ring keeps max-tick order for interpolation;
    /// the merge base follows the apply chain so every applied delta is
    /// visible to the next one.
    merge_base: Option<Arc<Snapshot>>,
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
                merge_base: None,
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

        // Bug №1065: apply order, not tick order, is what the next merge
        // needs to see. Set it before the ring's window check: another
        // layer's high tick can push the ring's base past this layer's next
        // applied tick, and returning early used to leave the merge chain on
        // an older snapshot while `last_applied_layer` moved on (bug №1057).
        inner.merge_base = Some(snapshot.clone());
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
        // The merge chain was moved at the top (bug №1057), so it also
        // follows ticks the ring itself refuses.
        inner.snapshots[idx] = Some(snapshot);
        if inner.latest_tick.is_none_or(|latest| tick >= latest) {
            inner.latest_tick = Some(tick);
        } else if inner
            .latest_tick
            .is_some_and(|latest| latest < inner.base_tick)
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
        // Bug №1065: the merge chain belongs to the session that built it.
        inner.merge_base = None;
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

    /// Bug №1065: the base the next delta merges onto — the most recently
    /// WRITTEN snapshot, which is the accumulation of every applied delta in
    /// apply order. `get_latest` answers a different question (newest tick for
    /// interpolation) and using it as the merge base loses a layer's apply
    /// whenever another layer wrote a higher tick in between.
    pub fn get_merge_base(&self) -> Option<Arc<Snapshot>> {
        self.inner.read().merge_base.clone()
    }
}

// Bug №745, negative controls: the client's apply path hands out SHARED
// allocations instead of whole-world deep copies. №697 traced the ~3k
// deltas/s consumption ceiling to copies at every hand-off — the merge-base
// read (`get_latest`), the two storage re-stores (ring, interpolator) and
// the coalescing `StateUpdate` slot. These tests fail if any site starts
// deep-copying again or if the reference merge twin (`apply_delta_on`)
// drifts from the by-value merge.
#[cfg(test)]
mod snapshot_sharing_tests_745 {
    //! RED discipline: T1 was forced red with a temporary deep clone inside
    //! `get_latest` (a reverted probe edit); T2/T3 with a temporary
    //! twin that ignored `destroyed` and `resync_layer`; T4 with a temporary
    //! `add_arc` that skipped the truncation guard. Each probe failed exactly
    //! its own test, then the revert restored green.

    use crate::snapshot::*;
    use rfs_core::math::*;
    use rfs_core::packet::*;
    use rfs_core::time::Tick;
    use rfs_core::world_position::*;
    use std::sync::Arc;

    fn entity(id: u64, health: f32) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(1.0, 2.0, 3.0), Quatf::IDENTITY, Vec3f::ONE),
            position_exact: WorldPosition::from_vec3(Vec3f::new(1.0, 2.0, 3.0)),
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
            position: WorldPosition::from_vec3(Vec3f::new(1.0, 1.0, 1.0)),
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
            position: WirePosition::from_world(WorldPosition::from_vec3(Vec3f::new(2.0, 2.0, 2.0))),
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
            position_exact: WorldPosition::new(5.0, 0.0, 5.0),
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

    /// Bug №1057: the apply path appends in APPLY order, which layers can
    /// reorder in time. `interpolate` scans for the pair around a target
    /// time, so the ring must be kept in time order on insert.
    #[test]
    fn an_out_of_order_sample_does_not_break_interpolation() {
        let mut interp = SnapshotInterpolator::new(4);
        for (tick, time) in [(2u64, 0.2f64), (0, 0.0), (1, 0.1)] {
            interp.add_snapshot(Snapshot {
                tick: Tick(tick),
                time,
                entities: Vec::new(),
                projectiles: Vec::new(),
                events: Vec::new(),
            });
        }
        let at = interp
            .interpolate(0.1)
            .expect("a sample around the time is answerable");
        assert_eq!(
            at.tick,
            Tick(1),
            "the 0.1 sample must be found, not the 0.2 one"
        );
    }

    /// Bug №1027: the same-order zip is a fast path, not the only path. A
    /// reordered pair (and one with ids on only one side) must fall back to
    /// the id-map path and keep its exact semantics: matched ids interpolate,
    /// before-only ids clone, after-only ids are taken as-is.
    #[test]
    fn a_reordered_pair_falls_back_to_the_id_map_with_the_same_semantics() {
        let mut interp = SnapshotInterpolator::new(4);
        interp.add_snapshot(Snapshot {
            tick: Tick(1),
            time: 0.0,
            entities: vec![entity(1, 100.0), entity(2, 50.0)],
            projectiles: vec![projectile(10, 1.0)],
            events: Vec::new(),
        });
        interp.add_snapshot(Snapshot {
            tick: Tick(2),
            time: 1.0,
            // Reversed order, id 1 only in before, id 3 only in after.
            entities: vec![entity(3, 10.0), entity(2, 90.0)],
            projectiles: vec![projectile(11, 9.0)],
            events: Vec::new(),
        });

        let mid = interp.interpolate(0.5).expect("the pair is answerable");
        let ids: Vec<u64> = mid.entities.iter().map(|e| e.entity_id.0).collect();
        assert_eq!(
            ids.len(),
            3,
            "matched, before-only and after-only ids all survive"
        );
        assert!(ids.contains(&1) && ids.contains(&2) && ids.contains(&3));
        let e1 = mid.entities.iter().find(|e| e.entity_id.0 == 1).unwrap();
        assert_eq!(e1.health, 100.0, "a before-only entity is cloned as-is");
        let e2 = mid.entities.iter().find(|e| e.entity_id.0 == 2).unwrap();
        assert!(
            (e2.health - 70.0).abs() < 1e-4,
            "a matched entity interpolates"
        );
        let e3 = mid.entities.iter().find(|e| e.entity_id.0 == 3).unwrap();
        assert_eq!(e3.health, 10.0, "an after-only entity is taken as-is");

        let pids: Vec<u64> = mid.projectiles.iter().map(|p| p.entity_id.0).collect();
        assert_eq!(
            pids,
            vec![10, 11],
            "the projectile half keeps its upsert order"
        );
    }

    /// Bug №1027: the reordered fallback must be deterministic. It used to
    /// iterate two HashMaps, so the interpolated frame's order changed from
    /// run to run; the contract now is before-order first, then the
    /// after-only ids ascending.
    #[test]
    fn a_reordered_pair_keeps_a_deterministic_order() {
        let mut interp = SnapshotInterpolator::new(4);
        let before_entities: Vec<EntitySnapshot> = (1..=16).map(|id| entity(id, 100.0)).collect();
        // Only id 8 survives; 40 and 20 exist only in `after`.
        let after_entities = vec![entity(8, 50.0), entity(40, 1.0), entity(20, 2.0)];
        interp.add_snapshot(Snapshot {
            tick: Tick(1),
            time: 0.0,
            entities: before_entities,
            projectiles: vec![projectile(7, 1.0), projectile(5, 1.0)],
            events: Vec::new(),
        });
        interp.add_snapshot(Snapshot {
            tick: Tick(2),
            time: 1.0,
            entities: after_entities,
            projectiles: vec![projectile(9, 1.0), projectile(6, 1.0)],
            events: Vec::new(),
        });

        let mid = interp.interpolate(0.5).expect("the pair is answerable");
        let ids: Vec<u64> = mid.entities.iter().map(|e| e.entity_id.0).collect();
        let mut expected: Vec<u64> = (1..=16).collect();
        expected.extend([20, 40]);
        assert_eq!(
            ids, expected,
            "the reordered fallback followed a HashMap instead of before-order + sorted new ids"
        );

        let pids: Vec<u64> = mid.projectiles.iter().map(|p| p.entity_id.0).collect();
        assert_eq!(pids, vec![7, 5, 6, 9]);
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
