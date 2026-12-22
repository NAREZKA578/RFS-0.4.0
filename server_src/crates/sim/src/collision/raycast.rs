//! Raycast queries against registered objects and their shapes.

use rfs_core::entity::EntityId;
use rfs_core::math::{Transform, Vec3f};

use super::system::CollisionSystem;
use super::types::{CollisionShape, CollisionShapeType, RaycastHit};

impl CollisionSystem {
    /// Nearest hit along the ray, in world units.
    ///
    /// The direction may have any non-zero length: it is normalized once here,
    /// and the returned distance and hit point are measured along that unit
    /// direction. A zero or non-finite direction, a non-finite origin, or a
    /// non-positive `max_distance` has no ray to cast and returns `None`.
    pub fn raycast(
        &self,
        origin: Vec3f,
        direction: Vec3f,
        max_distance: f32,
        mask: u32,
    ) -> Option<RaycastHit> {
        // Bug №1035 (API contract): `raycast_shape` measures the hit along a
        // NORMALIZED direction, while the hit point was rebuilt as
        // `origin + direction * distance` from the caller's raw vector: with a
        // direction of length 2 the distance was right and the point was twice
        // as far as the surface. Normalizing once here fixes both, and a
        // degenerate ray is refused instead of returning a zero-distance hit
        // with a zero normal.
        let direction = direction.normalize();
        if !origin.is_finite() || direction == Vec3f::ZERO {
            return None;
        }
        let mut closest_hit: Option<RaycastHit> = None;
        let mut closest_dist = max_distance;

        for obj in &self.objects {
            if (obj.collision_layers & mask) == 0 {
                continue;
            }

            for (i, shape) in obj.shapes.iter().enumerate() {
                let world_shape = obj.transform * shape.local_transform;

                if let Some(hit) =
                    self.raycast_shape(origin, direction, &world_shape, shape, obj.entity_id, i)
                {
                    if hit.distance < closest_dist {
                        closest_dist = hit.distance;
                        closest_hit = Some(hit);
                    }
                }
            }
        }

        closest_hit
    }

    pub(super) fn raycast_shape(
        &self,
        origin: Vec3f,
        direction: Vec3f,
        transform: &Transform,
        shape: &CollisionShape,
        entity_id: EntityId,
        shape_index: usize,
    ) -> Option<RaycastHit> {
        let inverse = transform.inverse();
        let local_origin = inverse.transform_point(origin);
        let local_dir = inverse.transform_vector(direction).normalize();

        let (local_dist, local_normal) = match shape.shape_type {
            CollisionShapeType::Box => {
                self.raycast_box(local_origin, local_dir, shape.half_extents)
            }
            CollisionShapeType::Sphere => {
                self.raycast_sphere(local_origin, local_dir, shape.radius)
            }
            // Bug №998: a capsule raycast is a cylinder plus two cap spheres.
            CollisionShapeType::Capsule => {
                self.raycast_capsule(local_origin, local_dir, shape.radius, shape.height)
            }
        }?;

        // The hit above is measured in LOCAL units. With a non-uniform scale
        // that is not the world distance, and the old code reported it as one
        // while rebuilding the point from the raw world direction (scan
        // finding). Map the local hit to the world and measure there.
        let local_hit = local_origin + local_dir * local_dist;
        let world_hit = transform.transform_point(local_hit);
        // `raycast` normalizes the direction, so the dot is the ray parameter.
        let distance = (world_hit - origin).dot(direction);

        // A normal is a covector: it transforms by the inverse transpose of
        // the linear part. With R*S that is R * S^-1, so each component is
        // divided by its scale before the rotation.
        let scale = transform.scale;
        let inv = |s: f32| {
            if s.is_finite() && s != 0.0 {
                1.0 / s
            } else {
                0.0
            }
        };
        let scaled_normal = Vec3f::new(
            local_normal.x * inv(scale.x),
            local_normal.y * inv(scale.y),
            local_normal.z * inv(scale.z),
        );
        let normal = transform.rotation.mul_vec3(scaled_normal).normalize();

        Some(RaycastHit {
            entity_id,
            shape_index,
            distance,
            point: world_hit,
            normal,
        })
    }

    fn raycast_box(&self, origin: Vec3f, dir: Vec3f, half: Vec3f) -> Option<(f32, Vec3f)> {
        // Bug №46: a zero direction component used to produce 1.0/0.0 = inf,
        // and 0*inf = NaN when the origin lay exactly on a face plane, so the
        // hit was silently dropped. Robust slab method below skips the axis
        // when the ray is parallel to it (accepting it iff origin is inside).
        let mut enter = f32::NEG_INFINITY;
        let mut exit = f32::INFINITY;
        for (d, lo, o, hi) in [
            (dir.x, -half.x, origin.x, half.x),
            (dir.y, -half.y, origin.y, half.y),
            (dir.z, -half.z, origin.z, half.z),
        ] {
            if d.abs() > f32::EPSILON {
                let inv = 1.0 / d;
                let t1 = (lo - o) * inv;
                let t2 = (hi - o) * inv;
                enter = enter.max(t1.min(t2));
                exit = exit.min(t1.max(t2));
            } else if o < lo || o > hi {
                return None;
            }
        }

        if exit < 0.0 || enter > exit {
            return None;
        }

        // A ray starting inside the box hits the FAR side on its way out.
        // `enter.max(0.0)` returned a zero-distance hit at the origin with a
        // zero normal (scan finding; the sphere twin was №998).
        let dist = if enter >= 0.0 { enter } else { exit };
        let hit_point = origin + dir * dist;

        let mut normal = Vec3f::ZERO;
        let eps = 0.001;
        if (hit_point.x - half.x).abs() < eps {
            normal.x = 1.0;
        } else if (hit_point.x + half.x).abs() < eps {
            normal.x = -1.0;
        } else if (hit_point.y - half.y).abs() < eps {
            normal.y = 1.0;
        } else if (hit_point.y + half.y).abs() < eps {
            normal.y = -1.0;
        } else if (hit_point.z - half.z).abs() < eps {
            normal.z = 1.0;
        } else if (hit_point.z + half.z).abs() < eps {
            normal.z = -1.0;
        }

        Some((dist, normal.normalize()))
    }

    pub(super) fn raycast_sphere(
        &self,
        origin: Vec3f,
        dir: Vec3f,
        radius: f32,
    ) -> Option<(f32, Vec3f)> {
        self.raycast_sphere_at(origin, dir, Vec3f::ZERO, radius)
    }

    /// Ray vs sphere with an explicit centre, also used by the capsule caps.
    /// Bug №998: when the origin is inside the sphere the near root is
    /// negative; returning `None` there made a hitscan started inside a hull
    /// pass straight through it. Fall through to the far root instead.
    fn raycast_sphere_at(
        &self,
        origin: Vec3f,
        dir: Vec3f,
        center: Vec3f,
        radius: f32,
    ) -> Option<(f32, Vec3f)> {
        let oc = origin - center;
        let a = dir.dot(dir);
        if a <= 1e-12 {
            return None;
        }
        let b = 2.0 * oc.dot(dir);
        let c = oc.dot(oc) - radius * radius;
        let disc = b * b - 4.0 * a * c;

        if disc < 0.0 {
            return None;
        }

        let sqrt_disc = disc.sqrt();
        let near = (-b - sqrt_disc) / (2.0 * a);
        let far = (-b + sqrt_disc) / (2.0 * a);
        let t = if near >= 0.0 {
            near
        } else if far >= 0.0 {
            far
        } else {
            return None;
        };

        let hit_point = origin + dir * t;
        let normal = (hit_point - center).normalize();

        Some((t, normal))
    }

    fn raycast_capsule(
        &self,
        origin: Vec3f,
        dir: Vec3f,
        radius: f32,
        height: f32,
    ) -> Option<(f32, Vec3f)> {
        let half = height * 0.5;
        let mut best: Option<(f32, Vec3f)> = None;
        let mut consider = |t: f32, normal: Vec3f| {
            if t >= 0.0 && best.is_none_or(|(best_t, _)| t < best_t) {
                best = Some((t, normal));
            }
        };

        // Cylindrical side: solve in the XZ plane, keep the roots whose height
        // falls within the segment, so the flat middle does not extend past
        // the caps.
        let a = dir.x * dir.x + dir.z * dir.z;
        if a > 1e-8 {
            let b = 2.0 * (origin.x * dir.x + origin.z * dir.z);
            let c = origin.x * origin.x + origin.z * origin.z - radius * radius;
            let disc = b * b - 4.0 * a * c;
            if disc >= 0.0 {
                let sqrt_disc = disc.sqrt();
                for t in [(-b - sqrt_disc) / (2.0 * a), (-b + sqrt_disc) / (2.0 * a)] {
                    if t < 0.0 {
                        continue;
                    }
                    let y = origin.y + dir.y * t;
                    if y.abs() <= half + 1e-4 {
                        let hit = origin + dir * t;
                        let normal = Vec3f::new(hit.x, 0.0, hit.z).normalize();
                        consider(t, normal);
                    }
                }
            }
        }

        // The two spherical caps. Their hit must lie beyond the segment end in
        // the cap's own direction, otherwise it is the tube's job.
        for sign in [1.0f32, -1.0f32] {
            let center = Vec3f::new(0.0, sign * half, 0.0);
            if let Some((t, normal)) = self.raycast_sphere_at(origin, dir, center, radius) {
                let y = (origin.y + dir.y * t) * sign;
                if y >= half - 1e-4 {
                    consider(t, normal);
                }
            }
        }

        best
    }
}
