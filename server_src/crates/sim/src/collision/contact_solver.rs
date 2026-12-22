//! Contact resolution: impulse response and penetration correction.

use std::collections::HashMap;

use rfs_core::entity::EntityId;

use super::system::CollisionSystem;
use super::types::{CollisionObject, CollisionResult};

impl CollisionSystem {
    pub(super) fn resolve_contacts(&mut self) {
        // Bug №1035: the object list was rescanned linearly for every contact
        // (`objects.iter().position` per id). One id→slot map per step turns
        // that into O(1) lookups; the objects themselves are not borrowed by
        // the map, so the mutable split below still works. `or_insert` keeps
        // first-wins resolution, exactly what `position` returned if a caller
        // ever registered the same id twice.
        let mut index: HashMap<EntityId, usize> = HashMap::with_capacity(self.objects.len());
        for (slot, object) in self.objects.iter().enumerate() {
            index.entry(object.entity_id).or_insert(slot);
        }
        for contact in &self.contacts {
            let (Some(&ia), Some(&ib)) =
                (index.get(&contact.object_a), index.get(&contact.object_b))
            else {
                continue;
            };

            let (obj_a, obj_b) = if ia < ib {
                let (left, right) = self.objects.split_at_mut(ib);
                (&mut left[ia], &mut right[0])
            } else {
                let (left, right) = self.objects.split_at_mut(ia);
                (&mut right[0], &mut left[ib])
            };

            Self::resolve_contact(
                obj_a,
                obj_b,
                contact,
                self.config.restitution,
                self.config.max_penetration_correction,
            );
        }
    }

    fn resolve_contact(
        a: &mut CollisionObject,
        b: &mut CollisionObject,
        contact: &CollisionResult,
        restitution_config: f32,
        max_pen_corr: f32,
    ) {
        for cp in &contact.contacts {
            let normal = cp.normal;
            let penetration = cp.penetration;

            let r_a = cp.point_a - a.transform.position;
            let r_b = cp.point_b - b.transform.position;

            let v_a = a.velocity + a.angular_velocity.cross(r_a);
            let v_b = b.velocity + b.angular_velocity.cross(r_b);
            let rel_vel = v_b - v_a;
            let vel_along_normal = rel_vel.dot(normal);

            if vel_along_normal > 0.0 {
                continue;
            }

            let restitution = restitution_config.min(1.0);
            // A zero, negative or non-finite mass used to divide into
            // inf/NaN and poison the velocity for good (0 * inf = NaN in the
            // impulse application). Same policy as
            // `ShipPhysics::effective_mass`: an unusable mass reads as 1 kg.
            let mass = |m: f32| if m.is_finite() && m > 1e-6 { m } else { 1.0 };
            let inv_mass_a = if a.is_static { 0.0 } else { 1.0 / mass(a.mass) };
            let inv_mass_b = if b.is_static { 0.0 } else { 1.0 / mass(b.mass) };

            let mut impulse_mag = -(1.0 + restitution) * vel_along_normal;
            // Bug №88: two static bodies give 0/0 = inf. Guard the divisor
            // so the impulse set stays finite.
            let inv_mass_sum = inv_mass_a + inv_mass_b;
            if inv_mass_sum > 0.0 {
                impulse_mag /= inv_mass_sum;
            }

            // A negative or NaN penetration (bad shape data) must not turn
            // `clamp` into a panic with min > max.
            let max_impulse = (penetration * 1000.0).max(0.0);
            impulse_mag = impulse_mag.clamp(-max_impulse, max_impulse);

            let impulse = normal * impulse_mag;

            if !a.is_static {
                a.velocity -= impulse * inv_mass_a;
                a.angular_velocity -= r_a.cross(impulse) * inv_mass_a;
            }

            if !b.is_static {
                b.velocity += impulse * inv_mass_b;
                b.angular_velocity += r_b.cross(impulse) * inv_mass_b;
            }

            let correction = normal * (penetration * 0.5 * max_pen_corr);
            if !a.is_static {
                a.transform.position -= correction;
            }
            if !b.is_static {
                b.transform.position += correction;
            }
        }
    }
}
