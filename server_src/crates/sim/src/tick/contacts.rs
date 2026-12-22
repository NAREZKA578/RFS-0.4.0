//! Hull-to-hull and hull-to-structure contacts: the ram impulse, its damage,
//! and the push out of solid world volumes.

use std::sync::Arc;

use rfs_core::math::Vec3f;
use rfs_ship::ship::Ship;

use super::damage::{DamageSource, PendingDamage};
use super::events::TickResult;
use super::TickSystem;

/// How much of the kinetic energy of a ram becomes hull damage.
///
/// The design note asks for real damage, and for it to be asymmetric by mass
/// and speed. Both follow from the energy, so the only free number is the
/// conversion. It is sized so that a ramming run at combat speed hurts the
/// ship that is hit badly (tens of percent of its health) and the ship that
/// rams barely at all (a few percent) — the asymmetry the note describes —
/// and so that the cap, not the arithmetic, is what stops a full-speed hit
/// from ending the fight in one pass.
pub const RAM_DAMAGE_PER_JOULE: f32 = 2.0e-5;

/// The share of a ship's health one ram may take.
///
/// A ram is a blunt instrument, and a fight that ends in a single contact is
/// not a fight. Without a cap, a destroyer at full speed would erase a
/// frigate's health in one pass, and the asymmetry the note asks for would
/// read as "the heavy ship always wins", not as "the heavy ship hurts more".
pub const RAM_MAX_HEALTH_SHARE: f32 = 0.25;

/// Damage of a ram from the kinetic energy it carried, capped so that one
/// contact cannot take more than `RAM_MAX_HEALTH_SHARE` of the hull's health.
fn ram_damage(energy: f32, max_health: f32) -> f32 {
    if !energy.is_finite() || energy <= 0.0 {
        return 0.0;
    }
    let raw = energy * RAM_DAMAGE_PER_JOULE;
    let cap = max_health.max(0.0) * RAM_MAX_HEALTH_SHARE;
    raw.min(cap)
}

/// A contact between two axis-aligned boxes.
struct AabbContact {
    /// Unit normal pointing from the first box to the second.
    normal: Vec3f,
    /// The point where the two boxes meet.
    point: Vec3f,
    /// The shortest translation that separates them (equal to the overlap
    /// length for a partial overlap, larger when one box is nested).
    penetration: f32,
}

/// The contact between two boxes, or `None` when they do not overlap.
///
/// The normal is the axis of the SHALLOWEST overlap: pushing the hulls apart
/// along that axis separates them in one step, while any other axis would
/// leave them still overlapping.
fn aabb_contact(a: &rfs_core::math::Bounds, b: &rfs_core::math::Bounds) -> Option<AabbContact> {
    let a_min = [a.min.x, a.min.y, a.min.z];
    let a_max = [a.max.x, a.max.y, a.max.z];
    let b_min = [b.min.x, b.min.y, b.min.z];
    let b_max = [b.max.x, b.max.y, b.max.z];

    let mut normal = [0.0f32; 3];
    let mut penetration = f32::INFINITY;
    let mut point = [0.0f32; 3];
    for axis in 0..3 {
        let overlap = (a_max[axis].min(b_max[axis])) - (a_min[axis].max(b_min[axis]));
        if overlap <= 0.0 {
            return None;
        }
        // The minimal translation that actually separates the boxes on this
        // axis. The overlap length is NOT it when one box is nested inside the
        // other: a 2 m box inside a 20 m one overlaps 2 m but must travel 11 m
        // to leave through the nearest face. Pushing by the overlap left them
        // interpenetrating and took several ticks to converge.
        let exit_towards_min = a_max[axis] - b_min[axis];
        let exit_towards_max = b_max[axis] - a_min[axis];
        let (escape, push_positive) = if exit_towards_min <= exit_towards_max {
            (exit_towards_min, false)
        } else {
            (exit_towards_max, true)
        };
        if escape < penetration {
            penetration = escape;
            // The normal names ONE axis, so the previous candidate has to be
            // cleared: leaving it behind would push the hull diagonally out of
            // a box it was never inside on that axis.
            normal = [0.0; 3];
            // The normal points FROM A TO B, i.e. opposite the way A has to
            // move to escape.
            normal[axis] = if push_positive { -1.0 } else { 1.0 };
        }
        // The contact point on this axis: the middle of the overlap.
        point[axis] = (a_min[axis].max(b_min[axis]) + a_max[axis].min(b_max[axis])) * 0.5;
    }
    if !penetration.is_finite() {
        return None;
    }
    Some(AabbContact {
        normal: Vec3f::new(normal[0], normal[1], normal[2]),
        point: Vec3f::new(point[0], point[1], point[2]),
        penetration,
    })
}

/// How far a box must move to clear another, and the direction to push it.
///
/// The result is the direction and distance that separates the FIRST box from
/// the SECOND: `normal * penetration` is the offset that takes the first box
/// out of the second. The distance is the escape distance, not the overlap
/// length, so a nested box is freed by one push instead of several.
fn aabb_penetration(
    a: &rfs_core::math::Bounds,
    b: &rfs_core::math::Bounds,
) -> Option<(Vec3f, f32)> {
    let contact = aabb_contact(a, b)?;
    // `aabb_contact` points from A to B, so pushing A out means going the
    // other way.
    Some((-contact.normal, contact.penetration))
}

impl TickSystem {
    /// Bug №308 / the design note's ramming: hull against hull, and hull
    /// against structure.
    ///
    /// The design note is explicit about both halves:
    ///
    /// * "Open ocean without terrain means a hull collision is the only kind of
    ///   'ran into something' in the game" — and that it should be REAL damage,
    ///   not a push: "a breach from a ram is the same Torricelli formula and
    ///   the same compartment graph, just a different source of damage".
    /// * The damage is asymmetric by mass and speed: "a heavy fast destroyer
    ///   rams a light frigate devastatingly and barely notices the hit itself".
    ///
    /// So the contact is resolved as an impulse along the contact normal, and
    /// the damage each side takes is the kinetic energy its own change of
    /// velocity carries. The asymmetry is not a rule written on top of the
    /// physics — it falls out of it: the light ship takes a large share of
    /// the impulse and therefore a large share of the energy, and the heavy
    /// one barely changes speed.
    pub(super) fn resolve_ship_contacts(&self, result: &mut TickResult) {
        let ships: Vec<Arc<Ship>> = self.ordered_ships();
        if ships.len() < 2 {
            // A single ship still has to respect the world, so the structure
            // pass runs even with one hull.
            self.resolve_obstacle_contacts(&ships, result);
            return;
        }

        // One read per hull for the pair test: `bounds()` and `velocity()`
        // each take the ship's state lock, and the pair loop would take them
        // 2 x S x (S - 1) times per tick. A pair that resolves refreshes its
        // two entries, so a later pair still sees the position the impulse
        // just produced.
        let mut poses: Vec<(rfs_core::math::Bounds, Vec3f)> = ships
            .iter()
            .map(|ship| (ship.bounds(), ship.velocity()))
            .collect();

        for i in 0..ships.len() {
            for j in (i + 1)..ships.len() {
                let a = &ships[i];
                let b = &ships[j];
                let Some(contact) = aabb_contact(&poses[i].0, &poses[j].0) else {
                    continue;
                };
                let normal = contact.normal;
                let position = contact.point;

                // The normal points from A to B. The RELATIVE velocity along
                // it is the closing speed: positive means the hulls are still
                // coming together. Below zero means they are already
                // separating — nothing to do.
                //
                // Relative, not each hull's own normal speed: a hull standing
                // still has no normal speed of its own, yet the one that runs
                // into it still transfers way and damage. Reading the two
                // hulls' velocities separately made a standing target
                // weightless and put the whole hit on the hull that rammed.
                let relative = (poses[i].1 - poses[j].1).dot(normal);
                if relative <= 0.0 {
                    continue;
                }
                let mass_a = a.config().mass.max(1.0);
                let mass_b = b.config().mass.max(1.0);
                // Owner decision (2026-10-21): a ram is a LOSS OF WAY, not a
                // bounce and not a grip. The closing speed along the normal is
                // what the contact takes away, and how much of it each hull
                // loses depends on the mass of the other hull:
                //
                //   k_a = m_b / (m_a + m_b),  k_b = m_a / (m_a + m_b)
                //
                // so a heavy hull barely notices and a light one is stopped
                // dead — which is the asymmetry the design note asks for, and
                // it is the same asymmetry the damage below is priced from.
                //
                // The loss is the normal component, so it depends on the
                // ANGLE: a head-on ram takes the way away almost completely, a
                // glancing blow takes almost none. Nothing is transferred back
                // (that would be a bounce: the relative normal speed never
                // changes sign), and nothing sticks (that would be a grip) —
                // the energy of the normal component simply goes into the
                // hulls.
                let total_mass = mass_a + mass_b;
                let k_a = mass_b / total_mass;
                let k_b = mass_a / total_mass;
                let dv_a = relative * k_a;
                let dv_b = relative * k_b;
                // Who actually came in? Each hull's contribution to the
                // closing speed: A's own normal speed, and the opposite of
                // B's (the normal points A -> B). The impulse is symmetric,
                // but the report is not: a hull that stood still must never
                // be named the rammer of the one that hit it.
                let approach_a = poses[i].1.dot(normal);
                let approach_b = -poses[j].1.dot(normal);

                // Separate the hulls so they do not stay inside each other:
                // the overlap is split along the contact normal.
                let separation = contact.penetration * 0.5;
                {
                    let mut state_a = a.get_state();
                    state_a.transform.position -= normal * separation;
                    state_a.velocity -= normal * dv_a;
                    a.apply_state(state_a);
                }
                {
                    let mut state_b = b.get_state();
                    state_b.transform.position += normal * separation;
                    // B sits on the far side of the normal, so the impulse
                    // that takes its way points along +normal.
                    state_b.velocity += normal * dv_b;
                    b.apply_state(state_b);
                }
                // The pair test above reads this snapshot: keep it true for
                // the remaining pairs after the impulse moved both hulls.
                poses[i] = (a.bounds(), a.velocity());
                poses[j] = (b.bounds(), b.velocity());

                // Damage: the kinetic energy each hull lost with its normal
                // velocity. The heavier hull loses far less of it, so the
                // strike lands where the design note says it should.
                let damage_a = ram_damage(0.5 * mass_a * dv_a * dv_a, a.config().max_health);
                let damage_b = ram_damage(0.5 * mass_b * dv_b * dv_b, b.config().max_health);
                // The source of a hull's damage is the hull that hit it. A
                // hull that stood still is never the source: when the only
                // hull that moved is the one hurt, it is its own source, and
                // `apply_pending_damage` reports no ShipRam for a hull hitting
                // itself (the event names a rammer and a target, not one hull
                // twice).
                let source_b = if approach_a > 0.0 {
                    a.entity_id()
                } else {
                    b.entity_id()
                };
                let source_a = if approach_b > 0.0 {
                    b.entity_id()
                } else {
                    a.entity_id()
                };
                if damage_b > 0.0 {
                    self.pending_damage.write().push(PendingDamage {
                        target: b.entity_id(),
                        source: DamageSource::Ram(source_b),
                        damage: damage_b,
                        penetration: 0.0,
                        position,
                        normal,
                        // A hull is not a shell: nothing catches fire.
                        incendiary: false,
                        ricochet_bounce: None,
                    });
                }
                if damage_a > 0.0 {
                    self.pending_damage.write().push(PendingDamage {
                        target: a.entity_id(),
                        source: DamageSource::Ram(source_a),
                        damage: damage_a,
                        penetration: 0.0,
                        position,
                        // The normal seen from A's side points the other way.
                        normal: -normal,
                        incendiary: false,
                        ricochet_bounce: None,
                    });
                }
            }
        }

        self.resolve_obstacle_contacts(&ships, result);
    }

    /// Hulls against the world's solid volumes.
    ///
    /// Bug №308: a shell stopped by a rock while the ship drove through the
    /// same rock — the world was solid for projectiles and permeable for
    /// ships. A ship that overlaps a structure is pushed out along the
    /// shallowest axis and loses the velocity component that was carrying it
    /// in. No damage: a structure has no health model, and inventing one is a
    /// protocol decision, not a physics fix.
    fn resolve_obstacle_contacts(&self, ships: &[Arc<Ship>], _result: &mut TickResult) {
        let world = self.world.read();
        let Some(slot) = world.as_ref() else {
            return;
        };
        let map = &slot.map;
        if map.obstacles.is_empty() {
            return;
        }
        // Bug №731: the walk used to run over every obstacle of the map for
        // every hull; it now runs the grid's candidates for the hull box,
        // and keeps the everything-walk only as the fallback for a query the
        // grid cannot bound. Either way the loop keeps the two guarantees
        // that are the whole of the old loop's behaviour:
        //   - an obstacle is tested at most once per ship per pass (a push
        //     that lands the hull on an already-tested rock is not re-tested,
        //     exactly what a full scan did: one test, ascending, done), and
        //   - every push the old scan would have applied is still applied,
        //     because the candidate set of a query contains every obstacle
        //     whose box overlaps the hull box as it stands at that moment.
        for ship in ships {
            let initial = match slot
                .broadphase
                .box_candidates(ship.bounds().min, ship.bounds().max)
            {
                Some(candidates) => candidates,
                // A query the grid refuses to bound: walk everything, the
                // pre-№731 behaviour.
                None => (0..map.obstacles.len() as u32).collect(),
            };
            // Ordered worklist: `pop_first` processes pending candidates in
            // ascending obstacle order; a requery after a push adds more,
            // still ordered against what is left.
            let mut queue: std::collections::BTreeSet<u32> = initial.into_iter().collect();
            let mut done: std::collections::HashSet<u32> = std::collections::HashSet::new();
            while let Some(index) = queue.pop_first() {
                done.insert(index);
                let obstacle = &map.obstacles[index as usize];
                let Some((normal, penetration)) =
                    aabb_penetration(&ship.bounds(), &obstacle.bounds)
                else {
                    continue;
                };
                let mut state = ship.get_state();
                state.transform.position += normal * penetration;

                // The velocity that was carrying the hull INTO the structure is
                // removed. "Into" is measured on every axis the hull overlaps
                // on, not only on the axis it was pushed out along: a hull
                // that lies lengthwise inside a rock and slides along it must
                // not keep driving deeper sideways.
                let hull = ship.bounds();
                let hull_min = [hull.min.x, hull.min.y, hull.min.z];
                let hull_max = [hull.max.x, hull.max.y, hull.max.z];
                let rock_min = [
                    obstacle.bounds.min.x,
                    obstacle.bounds.min.y,
                    obstacle.bounds.min.z,
                ];
                let rock_max = [
                    obstacle.bounds.max.x,
                    obstacle.bounds.max.y,
                    obstacle.bounds.max.z,
                ];
                let position = [
                    state.transform.position.x,
                    state.transform.position.y,
                    state.transform.position.z,
                ];
                let mut velocity = [state.velocity.x, state.velocity.y, state.velocity.z];
                for axis in 0..3 {
                    let overlap =
                        (hull_max[axis].min(rock_max[axis])) - (hull_min[axis].max(rock_min[axis]));
                    if overlap <= 0.0 {
                        continue;
                    }
                    let centre = (rock_min[axis] + rock_max[axis]) * 0.5;
                    let towards_centre = centre - position[axis];
                    if towards_centre * velocity[axis] > 0.0 {
                        velocity[axis] = 0.0;
                    }
                }
                state.velocity = Vec3f::new(velocity[0], velocity[1], velocity[2]);
                ship.apply_state(state);

                // The push changed where the hull is. Requery the grid around
                // it, so an obstacle the push newly overlaps is handled in
                // this pass too — the old single full scan could not see one
                // below its cursor and would leave a hull inside that rock.
                let hull = ship.bounds();
                let discovered = match slot.broadphase.box_candidates(hull.min, hull.max) {
                    Some(found) => found,
                    // Same degenerate-query contract as the initial query.
                    None => (0..map.obstacles.len() as u32).collect(),
                };
                for found in discovered {
                    if !done.contains(&found) {
                        queue.insert(found);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rfs_core::math::Bounds;

    /// Regression: `penetration` was the overlap LENGTH. For a box nested
    /// inside another that is the inner box's own size, not the distance to
    /// the nearest way out, so the push needed several ticks and kept the
    /// boxes interpenetrating. The escape distance is 3 here (the inner box
    /// reaches the outer face at x = 10 from x = 7), where the overlap is 2.
    #[test]
    fn a_nested_box_reports_the_escape_distance_not_the_overlap() {
        let outer = Bounds::new(
            Vec3f::new(-10.0, -10.0, -10.0),
            Vec3f::new(10.0, 10.0, 10.0),
        );
        let inner = Bounds::new(Vec3f::new(7.0, 0.0, 0.0), Vec3f::new(9.0, 1.0, 1.0));

        let contact = aabb_contact(&inner, &outer).expect("the inner box is inside the outer one");
        assert!(
            (contact.penetration - 3.0).abs() < 1e-6,
            "escape distance = {} (the overlap length is 2)",
            contact.penetration
        );
        assert!(contact.normal.x < -0.9, "normal = {:?}", contact.normal);

        let (direction, distance) = aabb_penetration(&inner, &outer).expect("still overlapping");
        assert!((distance - 3.0).abs() < 1e-6);
        assert!(direction.x > 0.9, "push direction = {direction:?}");
        assert!(
            (inner.min.x + distance - outer.max.x).abs() < 1e-6,
            "one push must land the inner box on the outer face"
        );
    }
}
