//! Delta construction: the layer diff between two snapshots, the per-record
//! update types it emits, and the compressor that keeps it bounded.

use std::collections::HashMap;

use rfs_core::math::{Transform, Vec3f};
use rfs_core::packet::{EntityFlags, EntityId};
use rfs_core::time::Tick;
use rfs_core::world_position::WorldPosition;
use tracing::warn;

use super::types::{
    EntitySnapshot, PlayerSnapshotData, ProjectileSnapshot, ShipSnapshotData, Snapshot,
    StationSnapshotData, MAX_ENTITIES_PER_SNAPSHOT, MAX_PROJECTILES_PER_SNAPSHOT,
};

/// Bug №24: per-delta budget. `created` beats `updated` beats projectiles;
/// `destroyed` is never cut (it is tiny and dropping it resurrects ghosts).
/// The layer base still advances to the full content, so anything cut here
/// converges on the next change or periodic resync.
pub const MAX_DELTA_CREATED: usize = 512;
pub const MAX_DELTA_UPDATED: usize = 512;
pub const MAX_DELTA_PROJECTILES: usize = 512;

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
    /// A12: the f64 authority that produced `transform`. `Some` exactly when
    /// the position moved, even if the f32 view did not.
    pub position_exact: Option<WorldPosition>,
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
    pub position: Option<WorldPosition>,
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

        // Bug №1057: a resync diffs against an empty base, and the client's
        // own bound for what it accepts is MAX_ENTITIES_PER_SNAPSHOT /
        // MAX_PROJECTILES_PER_SNAPSHOT, not the incremental delta caps. With
        // the small caps a layer larger than them was withheld forever: every
        // resync was cut, the base never moved, and the client could not
        // converge. The wider bound is the one the first full state already
        // sends under.
        let resync_base = base_snapshot.entities.is_empty() && base_snapshot.projectiles.is_empty();
        let max_created = if resync_base {
            MAX_ENTITIES_PER_SNAPSHOT
        } else {
            MAX_DELTA_CREATED
        };
        let max_updated = if resync_base {
            MAX_ENTITIES_PER_SNAPSHOT
        } else {
            MAX_DELTA_UPDATED
        };
        let max_projectiles = if resync_base {
            MAX_PROJECTILES_PER_SNAPSHOT
        } else {
            MAX_DELTA_PROJECTILES
        };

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

        let (created, updated, destroyed) = if entities_equal
            || (base_snapshot.entities.is_empty() && target_snapshot.entities.is_empty())
        {
            (Vec::new(), Vec::new(), Vec::new())
        } else if base_snapshot.entities.is_empty() {
            // Bug #809: avoid HashMap build when all entities are new.
            // Bug #971: reserve at most what the cap lets through.
            let mut created = Vec::with_capacity(target_snapshot.entities.len().min(max_created));
            for entity in &target_snapshot.entities {
                if created.len() >= max_created {
                    warn!(
                        "create_delta: created exceeds {}; withholding the delta for this tick",
                        max_created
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
                // Bug #971: reserve the pair count, capped by what the diff
                // can actually emit (updated never exceeds the pair count).
                let mut updated =
                    Vec::with_capacity(target_snapshot.entities.len().min(MAX_DELTA_UPDATED));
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

                // Bug #971: bound the collections by what the diff can emit.
                let mut created =
                    Vec::with_capacity(target_snapshot.entities.len().min(MAX_DELTA_CREATED));
                let mut updated =
                    Vec::with_capacity(target_snapshot.entities.len().min(MAX_DELTA_UPDATED));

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

                let mut destroyed = Vec::with_capacity(base_entities.len());
                destroyed.extend(base_entities.keys().copied());
                (created, updated, destroyed)
            }
        };

        let (projectile_created, projectile_updated, projectile_destroyed) = if projectiles_equal
            || (base_snapshot.projectiles.is_empty() && target_snapshot.projectiles.is_empty())
        {
            (Vec::new(), Vec::new(), Vec::new())
        } else if base_snapshot.projectiles.is_empty() {
            // Bug #809: avoid HashMap build when all projectiles are new.
            // Bug #971: reserve at most what the cap lets through.
            let mut projectile_created =
                Vec::with_capacity(target_snapshot.projectiles.len().min(max_projectiles));
            for proj in &target_snapshot.projectiles {
                if projectile_created.len() >= max_projectiles {
                    warn!("create_delta: projectile changes exceed {}; withholding the delta for this tick", max_projectiles);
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
                // Bug #971: reserve the pair count, capped by what the diff
                // can actually emit (updated never exceeds the pair count).
                let mut projectile_updated = Vec::with_capacity(
                    target_snapshot.projectiles.len().min(MAX_DELTA_PROJECTILES),
                );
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

                // Bug #971: bound the collections by what the diff can emit.
                let mut projectile_created = Vec::with_capacity(
                    target_snapshot.projectiles.len().min(MAX_DELTA_PROJECTILES),
                );
                let mut projectile_updated = Vec::with_capacity(
                    target_snapshot.projectiles.len().min(MAX_DELTA_PROJECTILES),
                );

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

                let mut projectile_destroyed = Vec::with_capacity(base_projectiles.len());
                projectile_destroyed.extend(base_projectiles.keys().copied());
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
        if created.len() > max_created {
            warn!(
                "create_delta: {} created exceeds {}; withholding the delta for this tick",
                created.len(),
                max_created
            );
            truncated = true;
        }
        if updated.len() > max_updated {
            warn!(
                "create_delta: {} updated exceeds {}; withholding the delta for this tick",
                updated.len(),
                max_updated
            );
            truncated = true;
        }
        if projectile_created.len() + projectile_updated.len() > max_projectiles {
            warn!("create_delta: {} projectile changes exceed {}; withholding the delta for this tick", projectile_created.len() + projectile_updated.len(), max_projectiles);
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

        // The destroyed lists are built from a HashMap's keys on the paths
        // below, and a HashMap's iteration order is seeded per process. They
        // are part of the serialized delta, so leaving them unsorted makes
        // identical state produce different wire bytes (and different golden
        // replays) between runs.
        let mut destroyed = destroyed;
        destroyed.sort_unstable();
        let mut projectile_destroyed = projectile_destroyed;
        projectile_destroyed.sort_unstable();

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
            position_exact: None,
            velocity: None,
            angular_velocity: None,
            health: None,
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        };

        if base.transform.position.distance(target.transform.position) > 0.01
            || base.position_exact.distance_squared(target.position_exact) > 0.0001
            || (base.transform.rotation.x - target.transform.rotation.x).abs() > 0.001
            || (base.transform.rotation.y - target.transform.rotation.y).abs() > 0.001
            || (base.transform.rotation.z - target.transform.rotation.z).abs() > 0.001
            || (base.transform.rotation.w - target.transform.rotation.w).abs() > 0.001
            // Bug №1057: scale is part of the transform too; leaving it out
            // meant a resized entity never produced an update.
            || (base.transform.scale - target.transform.scale).length_squared() > 0.0001
        {
            update.transform = Some(target.transform);
            update.position_exact = Some(target.position_exact);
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

        if base.position.distance_squared(target.position) > 0.01 {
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
            || self.position_exact.is_some()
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

#[cfg(test)]
mod delta_compressor_tests {
    use crate::snapshot::*;
    use rfs_core::math::*;
    use rfs_core::packet::*;
    use rfs_core::time::Tick;
    use rfs_core::world_position::*;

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

    // Bug №809: the destroyed half comes out of a HashMap on the diff paths,
    // so its order used to follow the process's hash seed. The list is wire
    // content: identical state must serialize identically on every run.
    #[test]
    fn destroyed_lists_are_published_in_a_stable_order() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(
            10,
            vec![entity(9, 1.0), entity(3, 1.0), entity(7, 1.0)],
            vec![projectile(9, 1.0), projectile(3, 1.0), projectile(7, 1.0)],
        );
        let target = snapshot(11, Vec::new(), Vec::new());

        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);

        let expected = vec![EntityId::new(3), EntityId::new(7), EntityId::new(9)];
        assert_eq!(delta.destroyed, expected);
        assert_eq!(delta.projectile_destroyed, expected);
    }

    /// A12 stage 4: when a ship moves, the wire carries the f64 authority in
    /// millimetres -- not the f32 view rounded a second time. The control is
    /// the wire form built from the f32 view alone: at 50 km it disagrees.
    #[test]
    fn a_ship_update_carries_the_authority_not_the_f32_view() {
        let exact = WorldPosition::new(50_000.001, 0.0, 0.0);
        let mut before = entity(1, 100.0);
        before.position_exact = exact;
        before.transform.position = exact.to_vec3();

        let moved = exact.plus(Vec3f::new(0.02, 0.0, 0.0));
        let mut after = before.clone();
        after.position_exact = moved;
        after.transform.position = moved.to_vec3();

        let compressor = DeltaCompressor::new();
        let base = snapshot(10, vec![before], Vec::new());
        let target = snapshot(11, vec![after.clone()], Vec::new());
        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);

        let transform = delta.updated[0]
            .to_state_update()
            .transform
            .expect("the position moved");
        assert_eq!(
            transform.position_world().to_fixed_mm(),
            moved.to_fixed_mm()
        );
        assert_ne!(
            transform.position,
            WireTransform::from_transform(&after.transform).position,
            "the control: the f32 view rounds the millimetre away"
        );
    }

    /// The layer fingerprint is the delta cache's correctness anchor: equal
    /// hashes must mean equal content, and every serialized field must move it.
    #[test]
    fn the_layer_content_hash_is_stable_and_content_sensitive() {
        let entities = vec![entity(1, 100.0)];
        let projectiles = vec![projectile(500, 4.0)];
        let first = hash_layer_content(&entities, &projectiles);
        assert_eq!(
            first,
            hash_layer_content(&entities, &projectiles),
            "the same content must hash the same"
        );

        let mut changed_health = entities.clone();
        changed_health[0].health = 99.0;
        assert_ne!(first, hash_layer_content(&changed_health, &projectiles));

        let mut changed_projectile = projectiles.clone();
        changed_projectile[0].lifetime = 3.0;
        assert_ne!(first, hash_layer_content(&entities, &changed_projectile));

        assert_ne!(
            first,
            hash_layer_content(&entities, &[]),
            "an empty projectile half is different content"
        );
    }

    /// Bug №1057: a resync diffs against an empty base, and a layer larger
    /// than the incremental delta cap must still converge. With the small cap
    /// every resync was withheld, the base never moved, and the client could
    /// never heal.
    #[test]
    fn a_resync_of_a_large_layer_is_not_withheld() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(10, Vec::new(), Vec::new());
        let entities: Vec<_> = (0..(MAX_DELTA_CREATED + 1) as u64)
            .map(|id| entity(id, 100.0))
            .collect();
        let target = snapshot(11, entities, Vec::new());
        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);
        assert!(
            !delta.is_empty(),
            "a resync larger than the incremental cap was withheld forever"
        );
        assert_eq!(delta.created.len(), MAX_DELTA_CREATED + 1);
        assert_eq!(delta.base_tick, Tick(10));
    }

    /// Bug №1057: scale is part of the transform; a target that differs only
    /// in scale must still produce an update.
    #[test]
    fn a_scale_only_change_is_an_update() {
        let compressor = DeltaCompressor::new();
        let base = entity(1, 100.0);
        let mut target = base.clone();
        target.transform.scale = Vec3f::new(2.0, 2.0, 2.0);
        let update = compressor.compute_entity_update(&base, &target);
        assert!(
            update.transform.is_some(),
            "a resized entity produced no transform update"
        );
        assert!(update.has_changes());
    }

    /// The wider resync bound must not remove the incremental bound: an
    /// ordinary delta (non-empty base) still withholds above its cap.
    #[test]
    fn an_incremental_delta_still_respects_the_small_cap() {
        let compressor = DeltaCompressor::new();
        let base = snapshot(10, vec![entity(0, 100.0)], Vec::new());
        let entities: Vec<_> = (1..=(MAX_DELTA_CREATED + 1) as u64)
            .map(|id| entity(id, 100.0))
            .collect();
        let target = snapshot(11, entities, Vec::new());
        let delta = compressor.create_delta(1, LAYER_SHIP, &base, &target);
        assert!(
            delta.is_empty(),
            "the incremental cap was widened along with the resync bound"
        );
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

    /// A12 stage 4: a ship's f64 authority survives the wire, and the f32 view
    /// is the control -- at 50 km it cannot tell the exact point from the
    /// rounded one.
    #[test]
    fn a_ship_position_keeps_its_millimetres_across_the_wire() {
        let exact = WorldPosition::new(50_000.001, -12_345.678, 42.5);
        let transform = Transform::new(exact.to_vec3(), Quatf::IDENTITY, Vec3f::ONE);
        let entity = EntitySnapshot {
            entity_id: EntityId::new(1),
            entity_type: EntityType::Ship,
            transform,
            position_exact: exact,
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: 1.0,
            max_health: 1.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        };

        let wire = entity.to_state();
        assert_eq!(wire.transform.position, [50_000_001, -12_345_678, 42_500]);

        let back = EntitySnapshot::from(&wire);
        assert_eq!(back.position_exact.to_fixed_mm(), exact.to_fixed_mm());
        assert!((back.position_exact.x - exact.x).abs() < 1e-9);
        assert_eq!(
            transform.position.x, 50_000.0,
            "the control: f32 collapsed the millimetre"
        );
    }
}
