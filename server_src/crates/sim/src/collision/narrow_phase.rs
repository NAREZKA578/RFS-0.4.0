//! Narrow phase: shape dispatch and the primitive pairings.

use rfs_core::math::{Transform, Vec3f};

use super::geometry::{capsule_segment, clamp_to_half, closest_point_on_segment, flip_contact};
use super::system::CollisionSystem;
use super::types::{CollisionObject, CollisionShape, CollisionShapeType, ContactPoint};

impl CollisionSystem {
    /// The one policy for an overlap deeper than `max_collision_depth`:
    /// keep the contact, cap the reported depth.
    ///
    /// Dropping it made the deepest overlaps invisible to the solver ("no
    /// collision" for the worst case) in five pairings while box/sphere
    /// already capped. The cap is a response limit, not a contact filter:
    /// the shapes really are overlapping and the solver has to see the pair
    /// so it can push them apart over the next steps. A non-finite cap means
    /// no cap; a negative one reads as zero.
    fn capped_penetration(&self, penetration: f32) -> f32 {
        let cap = self.config.max_collision_depth;
        if cap.is_finite() {
            penetration.min(cap.max(0.0))
        } else {
            penetration
        }
    }

    pub(super) fn shape_vs_shape(
        &self,
        a: &CollisionObject,
        shape_a: &CollisionShape,
        idx_a: usize,
        b: &CollisionObject,
        shape_b: &CollisionShape,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let world_a = a.transform * shape_a.local_transform;
        let world_b = b.transform * shape_b.local_transform;

        match (shape_a.shape_type, shape_b.shape_type) {
            (CollisionShapeType::Box, CollisionShapeType::Box) => self.box_vs_box(
                world_a,
                shape_a.half_extents,
                world_b,
                shape_b.half_extents,
                idx_a,
                idx_b,
            ),
            (CollisionShapeType::Sphere, CollisionShapeType::Sphere) => self.sphere_vs_sphere(
                world_a,
                shape_a.radius,
                world_b,
                shape_b.radius,
                idx_a,
                idx_b,
            ),
            (CollisionShapeType::Box, CollisionShapeType::Sphere) => self.box_vs_sphere(
                world_a,
                shape_a.half_extents,
                world_b,
                shape_b.radius,
                idx_a,
                idx_b,
            ),
            (CollisionShapeType::Sphere, CollisionShapeType::Box) => self
                .box_vs_sphere(
                    world_b,
                    shape_b.half_extents,
                    world_a,
                    shape_a.radius,
                    idx_b,
                    idx_a,
                )
                .map(flip_contact),
            (CollisionShapeType::Capsule, CollisionShapeType::Capsule) => self.capsule_vs_capsule(
                world_a,
                shape_a.radius,
                shape_a.height,
                world_b,
                shape_b.radius,
                shape_b.height,
                idx_a,
                idx_b,
            ),
            // Bug №998: a capsule is a sphere-swept segment, so it pairs with
            // the other convex primitives through closest-point tests instead
            // of falling into the catch-all and silently never colliding.
            (CollisionShapeType::Capsule, CollisionShapeType::Sphere) => self.capsule_vs_sphere(
                world_a,
                shape_a.radius,
                shape_a.height,
                world_b,
                shape_b.radius,
                idx_a,
                idx_b,
            ),
            (CollisionShapeType::Sphere, CollisionShapeType::Capsule) => self
                .capsule_vs_sphere(
                    world_b,
                    shape_b.radius,
                    shape_b.height,
                    world_a,
                    shape_a.radius,
                    idx_b,
                    idx_a,
                )
                .map(flip_contact),
            (CollisionShapeType::Capsule, CollisionShapeType::Box) => self.capsule_vs_box(
                world_a,
                shape_a.radius,
                shape_a.height,
                world_b,
                shape_b.half_extents,
                idx_a,
                idx_b,
            ),
            (CollisionShapeType::Box, CollisionShapeType::Capsule) => self
                .capsule_vs_box(
                    world_b,
                    shape_b.radius,
                    shape_b.height,
                    world_a,
                    shape_a.half_extents,
                    idx_b,
                    idx_a,
                )
                .map(flip_contact),
        }
    }

    pub(super) fn box_vs_box(
        &self,
        a: Transform,
        half_a: Vec3f,
        b: Transform,
        half_b: Vec3f,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let center_a = a.position;
        let center_b = b.position;
        let delta = center_b - center_a;

        let axes_a = [
            a.rotation.mul_vec3(Vec3f::RIGHT),
            a.rotation.mul_vec3(Vec3f::UP),
            a.rotation.mul_vec3(Vec3f::FORWARD),
        ];
        let axes_b = [
            b.rotation.mul_vec3(Vec3f::RIGHT),
            b.rotation.mul_vec3(Vec3f::UP),
            b.rotation.mul_vec3(Vec3f::FORWARD),
        ];

        let mut min_penetration = f32::MAX;
        let mut best_normal = Vec3f::ZERO;

        let all_axes = [
            axes_a[0],
            axes_a[1],
            axes_a[2],
            axes_b[0],
            axes_b[1],
            axes_b[2],
            axes_a[0].cross(axes_b[0]),
            axes_a[0].cross(axes_b[1]),
            axes_a[0].cross(axes_b[2]),
            axes_a[1].cross(axes_b[0]),
            axes_a[1].cross(axes_b[1]),
            axes_a[1].cross(axes_b[2]),
            axes_a[2].cross(axes_b[0]),
            axes_a[2].cross(axes_b[1]),
            axes_a[2].cross(axes_b[2]),
        ];

        for axis in all_axes {
            if axis.length_squared() < 0.0001 {
                continue;
            }
            let axis = axis.normalize();

            let proj_a = self.project_box(axis, half_a, axes_a);
            let proj_b = self.project_box(axis, half_b, axes_b);
            let center_dist = delta.dot(axis);

            let min_a = -proj_a;
            let max_a = proj_a;
            let min_b = center_dist - proj_b;
            let max_b = center_dist + proj_b;

            if max_a < min_b || max_b < min_a {
                return None;
            }

            let penetration = (max_a - min_b).min(max_b - min_a);
            if penetration < min_penetration {
                min_penetration = penetration;
                best_normal = if center_dist > 0.0 { axis } else { -axis };
            }
        }

        if min_penetration == f32::MAX {
            return None;
        }
        let penetration = self.capped_penetration(min_penetration);

        // Bug №984: `half.length()` is the box diagonal, not the distance from
        // the centre to the face along the collision normal. For a unit cube it
        // is 1.73 where the face is at 1, so the point sat outside the hull and
        // `r.cross(impulse)` in `resolve_contact` produced the wrong torque for
        // off-centre contacts. Project the half extents onto the actual normal
        // instead — that is the support plane for any rotation — then step
        // inward by half the penetration so both points meet at the interface.
        let support_a = self.project_box(best_normal, half_a, axes_a);
        let support_b = self.project_box(best_normal, half_b, axes_b);
        let best_point_a = center_a + best_normal * (support_a - min_penetration * 0.5);
        let best_point_b = center_b - best_normal * (support_b - min_penetration * 0.5);

        Some(ContactPoint {
            point_a: best_point_a,
            point_b: best_point_b,
            normal: best_normal,
            penetration,
            shape_a: idx_a,
            shape_b: idx_b,
        })
    }

    fn project_box(&self, axis: Vec3f, half: Vec3f, axes: [Vec3f; 3]) -> f32 {
        half.x * axis.dot(axes[0]).abs()
            + half.y * axis.dot(axes[1]).abs()
            + half.z * axis.dot(axes[2]).abs()
    }

    fn sphere_vs_sphere(
        &self,
        a: Transform,
        radius_a: f32,
        b: Transform,
        radius_b: f32,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let delta = b.position - a.position;
        let dist_sq = delta.length_squared();
        let radius_sum = radius_a + radius_b;

        if dist_sq > radius_sum * radius_sum {
            return None;
        }

        let dist = dist_sq.sqrt();
        let penetration = self.capped_penetration(radius_sum - dist);

        let normal = if dist > 0.001 {
            delta / dist
        } else {
            Vec3f::UP
        };
        let point_a = a.position + normal * radius_a;
        let point_b = b.position - normal * radius_b;

        Some(ContactPoint {
            point_a,
            point_b,
            normal,
            penetration,
            shape_a: idx_a,
            shape_b: idx_b,
        })
    }

    pub(super) fn box_vs_sphere(
        &self,
        box_t: Transform,
        half: Vec3f,
        sphere_t: Transform,
        radius: f32,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let local_sphere = box_t.inverse().transform_point(sphere_t.position);

        let closest = Vec3f::new(
            clamp_to_half(local_sphere.x, half.x),
            clamp_to_half(local_sphere.y, half.y),
            clamp_to_half(local_sphere.z, half.z),
        );

        let delta = local_sphere - closest;
        let dist_sq = delta.length_squared();

        if dist_sq > radius * radius {
            return None;
        }

        let dist = dist_sq.sqrt();
        // When the sphere's centre is inside the box the clamped point IS the
        // centre: the old code answered a generic UP normal and penetration =
        // radius, ignoring the nearest face entirely (scan finding). The
        // nearest face gives the direction and the depth is radius plus the
        // distance to it, exactly like `capsule_vs_box`.
        let (normal_local, penetration, box_point_local) = if dist > 0.001 {
            (delta / dist, radius - dist, closest)
        } else {
            let face_x = half.x - local_sphere.x.abs();
            let face_y = half.y - local_sphere.y.abs();
            let face_z = half.z - local_sphere.z.abs();
            let sign = |v: f32| if v < 0.0 { -1.0 } else { 1.0 };
            let (face, outward) = if face_x <= face_y && face_x <= face_z {
                (face_x, Vec3f::new(sign(local_sphere.x), 0.0, 0.0))
            } else if face_y <= face_z {
                (face_y, Vec3f::new(0.0, sign(local_sphere.y), 0.0))
            } else {
                (face_z, Vec3f::new(0.0, 0.0, sign(local_sphere.z)))
            };
            (outward, radius + face, local_sphere + outward * face)
        };

        // A sphere whose centre is inside the box reports radius + distance
        // to the nearest face as its depth, which can exceed the cap. Same
        // policy as every other pairing: keep the contact, cap the reported
        // depth (`capped_penetration`).
        let penetration = self.capped_penetration(penetration);
        let normal = box_t.rotation.mul_vec3(normal_local);
        let point_a = box_t.transform_point(box_point_local);
        let point_b = sphere_t.position - normal * radius;

        Some(ContactPoint {
            point_a,
            point_b,
            normal,
            penetration,
            shape_a: idx_a,
            shape_b: idx_b,
        })
    }

    // The per-connection shared state is passed explicitly rather than
    // bundled into a context struct, to keep the borrow scopes of the
    // individual locks narrow and obvious at each use site.
    #[allow(clippy::too_many_arguments)]
    fn capsule_vs_capsule(
        &self,
        a: Transform,
        radius_a: f32,
        height_a: f32,
        b: Transform,
        radius_b: f32,
        height_b: f32,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let half_height_a = height_a * 0.5;
        let half_height_b = height_b * 0.5;

        let a_top = a.transform_point(Vec3f::new(0.0, half_height_a, 0.0));
        let a_bottom = a.transform_point(Vec3f::new(0.0, -half_height_a, 0.0));
        let b_top = b.transform_point(Vec3f::new(0.0, half_height_b, 0.0));
        let b_bottom = b.transform_point(Vec3f::new(0.0, -half_height_b, 0.0));

        let (closest_a, closest_b) =
            self.closest_points_segment_segment(a_bottom, a_top, b_bottom, b_top);

        let delta = closest_b - closest_a;
        let dist_sq = delta.length_squared();
        let radius_sum = radius_a + radius_b;

        if dist_sq > radius_sum * radius_sum {
            return None;
        }

        let dist = dist_sq.sqrt();
        let penetration = self.capped_penetration(radius_sum - dist);

        let normal = if dist > 0.001 {
            delta / dist
        } else {
            Vec3f::UP
        };
        let point_a = closest_a + normal * radius_a;
        let point_b = closest_b - normal * radius_b;

        Some(ContactPoint {
            point_a,
            point_b,
            normal,
            penetration,
            shape_a: idx_a,
            shape_b: idx_b,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn capsule_vs_sphere(
        &self,
        capsule: Transform,
        capsule_radius: f32,
        capsule_height: f32,
        sphere: Transform,
        sphere_radius: f32,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let (bottom, top) = capsule_segment(&capsule, capsule_height);
        let closest = closest_point_on_segment(sphere.position, bottom, top);

        let delta = sphere.position - closest;
        let dist_sq = delta.length_squared();
        let radius_sum = capsule_radius + sphere_radius;

        if dist_sq > radius_sum * radius_sum {
            return None;
        }

        let dist = dist_sq.sqrt();
        let penetration = self.capped_penetration(radius_sum - dist);

        let normal = if dist > 0.001 {
            delta / dist
        } else {
            Vec3f::UP
        };
        let point_a = closest + normal * capsule_radius;
        let point_b = sphere.position - normal * sphere_radius;

        Some(ContactPoint {
            point_a,
            point_b,
            normal,
            penetration,
            shape_a: idx_a,
            shape_b: idx_b,
        })
    }

    /// Capsule vs oriented box. The capsule is a segment swept by a sphere, so
    /// the only quantity needed is the distance from the segment to the box:
    /// a contact exists iff it is below the capsule radius. Distance from a
    /// fixed point to a convex OBB is convex in the point, and the segment is
    /// an affine image of `t ∈ [0, 1]`, so evaluating it along the segment is
    /// a 1-D convex minimisation — ternary search converges to the true
    /// closest axis point without sampling or a GJK stack.
    #[allow(clippy::too_many_arguments)]
    fn capsule_vs_box(
        &self,
        capsule: Transform,
        capsule_radius: f32,
        capsule_height: f32,
        box_transform: Transform,
        half: Vec3f,
        idx_a: usize,
        idx_b: usize,
    ) -> Option<ContactPoint> {
        let (bottom, top) = capsule_segment(&capsule, capsule_height);
        let box_inverse = box_transform.inverse();

        let distance_squared = |t: f32| -> f32 {
            let point = bottom + (top - bottom) * t;
            let local = box_inverse.transform_point(point);
            let clamped = Vec3f::new(
                clamp_to_half(local.x, half.x),
                clamp_to_half(local.y, half.y),
                clamp_to_half(local.z, half.z),
            );
            let on_box = box_transform.transform_point(clamped);
            (point - on_box).length_squared()
        };

        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        for _ in 0..48 {
            let m1 = lo + (hi - lo) / 3.0;
            let m2 = hi - (hi - lo) / 3.0;
            if distance_squared(m1) <= distance_squared(m2) {
                hi = m2;
            } else {
                lo = m1;
            }
        }
        let axis_point = bottom + (top - bottom) * ((lo + hi) * 0.5);
        let local = box_inverse.transform_point(axis_point);
        let clamped = Vec3f::new(
            clamp_to_half(local.x, half.x),
            clamp_to_half(local.y, half.y),
            clamp_to_half(local.z, half.z),
        );
        let on_box = box_transform.transform_point(clamped);

        let delta = on_box - axis_point;
        let dist = delta.length();
        let (normal, penetration) = if dist > 0.001 {
            if dist > capsule_radius {
                // The nearest box point is farther than the capsule is
                // thick: the shapes are apart. The old code published a
                // contact with NEGATIVE penetration, and the solver pulled
                // them together.
                return None;
            }
            (delta / dist, capsule_radius - dist)
        } else {
            // The axis is inside the box: push out towards the nearest face.
            let face_x = half.x - local.x.abs();
            let face_y = half.y - local.y.abs();
            let face_z = half.z - local.z.abs();
            let (face, outward_local) = if face_x <= face_y && face_x <= face_z {
                (face_x, Vec3f::new(local.x.signum(), 0.0, 0.0))
            } else if face_y <= face_z {
                (face_y, Vec3f::new(0.0, local.y.signum(), 0.0))
            } else {
                (face_z, Vec3f::new(0.0, 0.0, local.z.signum()))
            };
            let outward = box_transform.rotation.mul_vec3(outward_local);
            (-outward, capsule_radius + face)
        };

        // Keep the contact and cap only what is reported; the points below
        // are placed from the true depth, as in every other pairing.
        let reported = self.capped_penetration(penetration);

        let point_a = axis_point + normal * capsule_radius;
        let point_b = on_box - normal * penetration;

        Some(ContactPoint {
            point_a,
            point_b,
            normal,
            penetration: reported,
            shape_a: idx_a,
            shape_b: idx_b,
        })
    }

    pub(super) fn closest_points_segment_segment(
        &self,
        p1: Vec3f,
        q1: Vec3f,
        p2: Vec3f,
        q2: Vec3f,
    ) -> (Vec3f, Vec3f) {
        // Ericson, Real-Time Collision Detection: ClosestPtSegmentSegment.
        // The old version returned the segment STARTS for parallel segments
        // and never re-derived the first parameter after clamping the second,
        // so capsule pairs missed real overlaps (scan finding).
        const EPS: f32 = 0.0001;
        let d1 = q1 - p1;
        let d2 = q2 - p2;
        let r = p1 - p2;
        let a = d1.dot(d1);
        let e = d2.dot(d2);
        let f = d2.dot(r);

        let (mut s, mut t);
        if a <= EPS && e <= EPS {
            // Both segments are points.
            s = 0.0;
            t = 0.0;
        } else if a <= EPS {
            s = 0.0;
            t = (f / e).clamp(0.0, 1.0);
        } else {
            let c = d1.dot(r);
            if e <= EPS {
                t = 0.0;
                s = (-c / a).clamp(0.0, 1.0);
            } else {
                let b = d1.dot(d2);
                let denom = a * e - b * b;
                if denom > EPS {
                    s = ((b * f - c * e) / denom).clamp(0.0, 1.0);
                } else {
                    // Parallel: every point of the first segment is equally
                    // close to the second's line; the clamp below picks the
                    // end that actually minimizes the pair distance.
                    s = 0.0;
                }
                t = (b * s + f) / e;
                if t < 0.0 {
                    t = 0.0;
                    s = (-c / a).clamp(0.0, 1.0);
                } else if t > 1.0 {
                    t = 1.0;
                    s = ((b - c) / a).clamp(0.0, 1.0);
                }
            }
        }
        (p1 + d1 * s, p2 + d2 * t)
    }
}
