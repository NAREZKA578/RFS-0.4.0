//! Time interpolation between received snapshots: a time-ordered frame ring
//! that answers the visible world for any target time.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use rfs_core::math::Transform;
use tracing::warn;

use super::types::{
    EntitySnapshot, ProjectileSnapshot, Snapshot, MAX_ENTITIES_PER_SNAPSHOT,
    MAX_PROJECTILES_PER_SNAPSHOT,
};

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
        self.insert_ordered(Arc::new(snapshot));
    }

    /// Keep the frame ring ordered by time even though callers append in
    /// APPLY order: layers publish at different rates, so a later apply can
    /// carry an earlier timestamp. `interpolate` looks for the pair around a
    /// target time, which is only meaningful in time order (bug №1057).
    fn insert_ordered(&mut self, snapshot: Arc<Snapshot>) {
        let pos = self
            .snapshots
            .iter()
            .position(|s| s.time > snapshot.time)
            .unwrap_or(self.snapshots.len());
        self.snapshots.insert(pos, snapshot);
        // Bug №819: VecDeque avoids O(n) front removal when evicting oldest.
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
        self.insert_ordered(snapshot);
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
                Some(self.interpolate_snapshots(b, a, alpha))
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
                            return Some(self.interpolate_snapshots(b2, a2, alpha));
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
        // Build the result instead of cloning the whole world and then
        // overwriting both vectors: the old `before.clone()` deep-copied every
        // entity and projectile just to throw them away (№1027).
        let mut result = Snapshot {
            tick: before.tick,
            time: before.time + (after.time - before.time) * alpha as f64,
            entities: Vec::with_capacity(before.entities.len().max(after.entities.len())),
            projectiles: Vec::with_capacity(before.projectiles.len().max(after.projectiles.len())),
            events: before.events.clone(),
        };

        // Bug №1027: the stable, id-aligned pair is the common case and the
        // only one where the id sets are equal by construction. Zip it: no
        // HashMap, no membership scan, and the result keeps the input order.
        let entities_same_order = before.entities.len() == after.entities.len()
            && before
                .entities
                .iter()
                .zip(after.entities.iter())
                .all(|(b, a)| b.entity_id == a.entity_id);
        if entities_same_order {
            result.entities.extend(
                before
                    .entities
                    .iter()
                    .zip(after.entities.iter())
                    .map(|(b, a)| self.interpolate_entity(b, a, alpha)),
            );
        } else if before.entities.is_empty() {
            result.entities.extend(after.entities.iter().cloned());
        } else if after.entities.is_empty() {
            result.entities.extend(before.entities.iter().cloned());
        } else {
            // One index, consumed as it is matched: the result keeps
            // `before`'s order and appends the entities only `after` knows.
            // The old pair of maps iterated a HashMap, so the interpolated
            // frame's order was whatever the hasher chose that run.
            let mut after_entities: HashMap<_, _> =
                after.entities.iter().map(|e| (e.entity_id, e)).collect();
            for b_entity in &before.entities {
                match after_entities.remove(&b_entity.entity_id) {
                    Some(a_entity) => {
                        result
                            .entities
                            .push(self.interpolate_entity(b_entity, a_entity, alpha));
                    }
                    None => result.entities.push((*b_entity).clone()),
                }
            }
            // Bug №22: entities created in `after` are visible now, not in
            // the next snapshot. Sorted, so a new entity's position does not
            // depend on the map's iteration order either.
            let mut created: Vec<&EntitySnapshot> = after_entities.into_values().collect();
            created.sort_unstable_by_key(|e| e.entity_id.0);
            result.entities.extend(created.into_iter().cloned());
        }

        let projectiles_same_order = before.projectiles.len() == after.projectiles.len()
            && before
                .projectiles
                .iter()
                .zip(after.projectiles.iter())
                .all(|(b, a)| b.entity_id == a.entity_id);
        if projectiles_same_order {
            result.projectiles.extend(
                before
                    .projectiles
                    .iter()
                    .zip(after.projectiles.iter())
                    .map(|(b, a)| self.interpolate_projectile(b, a, alpha)),
            );
        } else if before.projectiles.is_empty() {
            result.projectiles.extend(after.projectiles.iter().cloned());
        } else if after.projectiles.is_empty() {
            result
                .projectiles
                .extend(before.projectiles.iter().cloned());
        } else {
            // Same shape as the entity half above: before order first, then
            // the after-only shells sorted by id.
            let mut after_projs: HashMap<_, _> =
                after.projectiles.iter().map(|p| (p.entity_id, p)).collect();
            for b_proj in &before.projectiles {
                match after_projs.remove(&b_proj.entity_id) {
                    Some(a_proj) => {
                        result
                            .projectiles
                            .push(self.interpolate_projectile(b_proj, a_proj, alpha));
                    }
                    None => result.projectiles.push(b_proj.clone()),
                }
            }
            let mut created: Vec<&ProjectileSnapshot> = after_projs.into_values().collect();
            created.sort_unstable_by_key(|p| p.entity_id.0);
            result.projectiles.extend(created.into_iter().cloned());
        }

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
            position_exact: before.position_exact.lerp(after.position_exact, alpha),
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
