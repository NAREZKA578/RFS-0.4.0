//! Shared shape helpers: contact flipping, segment math, clamping and bounds.

use rfs_core::math::{Bounds, Transform, Vec3f};

use super::types::{CollisionShape, CollisionShapeType, ContactPoint};

/// Swap a contact so it describes the same pair seen from the other object.
/// Used by the asymmetric primitive pairings (sphere/capsule, box/capsule),
/// which all solve with the capsule as the first argument.
pub(super) fn flip_contact(mut contact: ContactPoint) -> ContactPoint {
    contact.normal = -contact.normal;
    std::mem::swap(&mut contact.point_a, &mut contact.point_b);
    std::mem::swap(&mut contact.shape_a, &mut contact.shape_b);
    contact
}

/// Closest point on segment `a..b` to `point`.
pub(super) fn closest_point_on_segment(point: Vec3f, a: Vec3f, b: Vec3f) -> Vec3f {
    let ab = b - a;
    let denom = ab.length_squared();
    if denom < 1e-12 {
        return a;
    }
    let t = ((point - a).dot(ab) / denom).clamp(0.0, 1.0);
    a + ab * t
}

/// One-axis clamp against a half extent that came from authored data.
///
/// `f32::clamp` panics when `min > max`, and a negative half extent (a shape
/// straight out of JSON) turned the collision API into a process abort. A
/// broken extent reads as zero, the same policy the finite guards elsewhere
/// use, and a NaN coordinate reads as the centre instead of poisoning the
/// contact.
pub(super) fn clamp_to_half(value: f32, half: f32) -> f32 {
    let half = if half.is_finite() { half.abs() } else { 0.0 };
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-half, half)
    }
}

/// World-space endpoints of a capsule whose local axis is `+Y`.
pub(super) fn capsule_segment(transform: &Transform, height: f32) -> (Vec3f, Vec3f) {
    let half = height * 0.5;
    (
        transform.transform_point(Vec3f::new(0.0, -half, 0.0)),
        transform.transform_point(Vec3f::new(0.0, half, 0.0)),
    )
}

/// Axis-aligned world bounds of one shape under a world transform.
///
/// Bug №998: the broadphase used to place every object in a fixed
/// `position ± 50` box, so anything larger than that (a long hull, a scaled
/// mesh) silently disappeared from pair queries. Boxes are expanded by their
/// eight transformed corners; spheres/capsules use their scaled radius. A
/// non-uniform scale is bounded conservatively by the largest axis scale.
pub(super) fn shape_world_bounds(world: &Transform, shape: &CollisionShape) -> Bounds {
    let max_scale = world
        .scale
        .x
        .abs()
        .max(world.scale.y.abs())
        .max(world.scale.z.abs());
    match shape.shape_type {
        CollisionShapeType::Box => {
            let mut min = Vec3f::new(f32::INFINITY, f32::INFINITY, f32::INFINITY);
            let mut max = Vec3f::new(f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            for sx in [-1.0f32, 1.0] {
                for sy in [-1.0f32, 1.0] {
                    for sz in [-1.0f32, 1.0] {
                        let corner = world.transform_point(Vec3f::new(
                            shape.half_extents.x * sx,
                            shape.half_extents.y * sy,
                            shape.half_extents.z * sz,
                        ));
                        min = Vec3f::new(
                            min.x.min(corner.x),
                            min.y.min(corner.y),
                            min.z.min(corner.z),
                        );
                        max = Vec3f::new(
                            max.x.max(corner.x),
                            max.y.max(corner.y),
                            max.z.max(corner.z),
                        );
                    }
                }
            }
            Bounds::new(min, max)
        }
        CollisionShapeType::Sphere => {
            let radius = shape.radius * max_scale;
            Bounds::new(
                world.position - Vec3f::new(radius, radius, radius),
                world.position + Vec3f::new(radius, radius, radius),
            )
        }
        CollisionShapeType::Capsule => {
            let (bottom, top) = capsule_segment(world, shape.height);
            let radius = shape.radius * max_scale;
            Bounds::new(
                Vec3f::new(
                    bottom.x.min(top.x) - radius,
                    bottom.y.min(top.y) - radius,
                    bottom.z.min(top.z) - radius,
                ),
                Vec3f::new(
                    bottom.x.max(top.x) + radius,
                    bottom.y.max(top.y) + radius,
                    bottom.z.max(top.z) + radius,
                ),
            )
        }
    }
}

/// Union of every shape's world bounds.
pub(super) fn object_bounds(transform: Transform, shapes: &[CollisionShape]) -> Bounds {
    if shapes.is_empty() {
        return Bounds::new(transform.position, transform.position);
    }
    let mut min = Vec3f::new(f32::INFINITY, f32::INFINITY, f32::INFINITY);
    let mut max = Vec3f::new(f32::NEG_INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
    for shape in shapes {
        let world = transform * shape.local_transform;
        let bounds = shape_world_bounds(&world, shape);
        min = Vec3f::new(
            min.x.min(bounds.min.x),
            min.y.min(bounds.min.y),
            min.z.min(bounds.min.z),
        );
        max = Vec3f::new(
            max.x.max(bounds.max.x),
            max.y.max(bounds.max.y),
            max.z.max(bounds.max.z),
        );
    }
    Bounds::new(min, max)
}
