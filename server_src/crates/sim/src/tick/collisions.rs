//! Finding what a shell ran into: the swept-segment race between the world
//! and the fleet, and the impact normals it reports.

use std::sync::Arc;

use rfs_core::entity::EntityId;
use rfs_core::math::Vec3f;
use rfs_core::time::Tick;
use rfs_ship::ship::Ship;

use super::events::{CollisionEvent, CollisionTarget, TickResult};
use super::geometry::{segment_entry_point, segment_intersects_bounds};
use super::TickSystem;

impl TickSystem {
    pub(super) fn check_collisions(&self, result: &mut TickResult) {
        // Guards, not copies (Bug №611): this pass reads the projectiles and the
        // world and publishes the collision buffer; it used to `clone()` both
        // inputs every tick — the whole projectile list, and the whole map with
        // every obstacle in it — purely to drop them at the end of the function.
        // The locks are released before the results are published, so nothing is
        // held across the write.
        let projectiles = self.projectiles.read();
        let ships: Vec<Arc<Ship>> = self.ordered_ships();
        let world = self.world.read();
        // One bounds read per hull for the whole projectile sweep: the inner
        // loop used to take the ship's state lock for every (shell, hull) pair.
        let hull_bounds: Vec<(EntityId, rfs_core::math::Bounds)> = ships
            .iter()
            .map(|ship| (ship.entity_id(), ship.bounds()))
            .collect();
        // Bug №731: one grid lookup for the whole pass, not per projectile.
        let map = world.as_ref().map(|slot| &slot.map);
        let broadphase = world.as_ref().map(|slot| slot.broadphase.as_ref());

        let mut collisions = Vec::new();

        // Stage II / 5.3: the collision stream is published, so the shell walk
        // must use the ordered component view. Physical insertion order changed
        // with spawn history and made the same replay report hits in a
        // different order.
        for (_, proj) in projectiles.iter_ordered() {
            // Stage II: the world and the fleet are candidates in ONE race.
            // Testing the map first (or taking the first hull in hash order)
            // lets a rock BEHIND a ship swallow a shell that struck the hull,
            // and makes the answer depend on iteration order. Distance along
            // this tick's swept segment is the only physical rule; the small
            // integer is a deterministic tie-breaker (world before hull, hulls
            // in entity-id order) so identical states cannot publish different
            // collisions.
            let mut best: Option<(f32, u32, CollisionEvent)> = None;
            let consider =
                |distance: f32,
                 order: u32,
                 event: CollisionEvent,
                 best: &mut Option<(f32, u32, CollisionEvent)>| {
                    let better = match best.as_ref() {
                        None => true,
                        Some((current, current_order, _)) => match distance.total_cmp(current) {
                            std::cmp::Ordering::Less => true,
                            std::cmp::Ordering::Equal => order < *current_order,
                            std::cmp::Ordering::Greater => false,
                        },
                    };
                    if better {
                        *best = Some((distance, order, event));
                    }
                };

            let swept_length = proj.position - proj.prev_position;
            let distance_along = |point: Vec3f| -> f32 {
                let offset = point - proj.prev_position;
                if swept_length.length_squared() > 0.0 {
                    offset.dot(swept_length) / swept_length.length_squared()
                } else {
                    offset.length_squared()
                }
            };

            if let Some((target, kind, position, penetration)) = map
                .as_ref()
                .and_then(|m| m.swept_obstacle(proj.prev_position, proj.position, broadphase))
            {
                let event = CollisionEvent {
                    tick: self.current_tick,
                    projectile: proj.entity_id,
                    target,
                    target_kind: CollisionTarget::Obstacle(*kind),
                    position,
                    normal: Self::box_impact_normal(proj.prev_position, position),
                    velocity: proj.velocity,
                    penetration,
                };
                consider(distance_along(position), 0, event, &mut best);
            }

            for (index, ship) in ships.iter().enumerate() {
                if ship.entity_id() == proj.owner {
                    continue;
                }

                let bounds = hull_bounds[index].1;
                if !segment_intersects_bounds(proj.prev_position, proj.position, &bounds) {
                    continue;
                }
                // Where the shell struck, not where the tick ended. The hull
                // box a shell can hit is far larger than the compartments
                // inside it, so the end of the segment sits outside every
                // damage falloff radius and the hit would deal nothing.
                let impact = segment_entry_point(proj.prev_position, proj.position, &bounds)
                    .unwrap_or(proj.position);
                let event = CollisionEvent {
                    tick: self.current_tick,
                    projectile: proj.entity_id,
                    target: ship.entity_id(),
                    target_kind: CollisionTarget::Ship,
                    position: impact,
                    normal: Self::calculate_impact_normal(ship, impact),
                    velocity: proj.velocity,
                    penetration: 1.0,
                };
                consider(distance_along(impact), index as u32 + 1, event, &mut best);
            }

            // One hit per projectile per tick: the shell is despawned in
            // `collect_damage` below (unless it was priced as a ricochet).
            if let Some((_, _, event)) = best {
                collisions.push(event);
            }
        }

        // Published only after both guards are gone: the tick keeps its history to
        // exactly one entry, so there is no unbounded growth to justify holding a
        // read lock across the write below.
        drop(projectiles);
        drop(world);

        result.collisions = collisions.clone();
        *self.collisions.write() = collisions;
    }

    /// Impact normal for a hit against an axis-aligned box.
    ///
    /// The dominant axis of the offset from the box centre, pushed back out.
    /// For a dead-centre hit every axis ties, and the result falls back to `+Y`,
    /// which is the least surprising direction for a top-down impact.
    fn box_impact_normal(prev: Vec3f, impact: Vec3f) -> Vec3f {
        let back = prev - impact;
        let a = [back.x.abs(), back.y.abs(), back.z.abs()];
        let mut normal = [0.0f32; 3];
        let mut best = 0usize;
        for axis in 1..3 {
            if a[axis] > a[best] {
                best = axis;
            }
        }
        if a[best] <= 1e-9 {
            normal[1] = 1.0;
            return Vec3f::new(normal[0], normal[1], normal[2]);
        }
        normal[best] = if back.x == 0.0 && back.y == 0.0 && back.z == 0.0 {
            1.0
        } else {
            [back.x, back.y, back.z][best] / a[best]
        };
        Vec3f::new(normal[0], normal[1], normal[2])
    }

    /// Impact normal in the WORLD frame: pick the dominant axis in the ship's
    /// local frame, then rotate back.
    ///
    /// An exactly centred hit has no dominant axis; `signum(0.0) == 1.0` gives
    /// +X there. That is the value the damage model has always received, and a
    /// test pins the resulting bell, so it is documented rather than changed:
    /// "up" was the old comment's wish, never the code.
    fn calculate_impact_normal(ship: &Ship, impact_pos: Vec3f) -> Vec3f {
        let local_pos = ship.world_to_local(impact_pos);
        let bounds = ship.bounds();
        // bounds() is a world AABB: bring its center into the local frame so
        // both sides of the comparison live in the same space.
        let center = ship.world_to_local(bounds.center());
        let diff = local_pos - center;

        let abs_diff = Vec3f::new(diff.x.abs(), diff.y.abs(), diff.z.abs());

        let local_normal = if abs_diff.x >= abs_diff.y && abs_diff.x >= abs_diff.z {
            Vec3f::new(diff.x.signum(), 0.0, 0.0)
        } else if abs_diff.y >= abs_diff.x && abs_diff.y >= abs_diff.z {
            Vec3f::new(0.0, diff.y.signum(), 0.0)
        } else {
            Vec3f::new(0.0, 0.0, diff.z.signum())
        };
        ship.transform().rotation.mul_vec3(local_normal)
    }

    pub fn get_collisions_since(&self, since_tick: Tick) -> Vec<CollisionEvent> {
        self.collisions
            .read()
            .iter()
            .filter(|c| c.tick > since_tick)
            .cloned()
            .collect()
    }
}
