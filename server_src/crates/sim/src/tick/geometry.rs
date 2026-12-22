//! Swept-segment geometry shared by the collision and damage passes.

use rfs_core::math::Vec3f;

/// Swept point-vs-AABB test over one tick segment (plan §4: the shell must
/// not tunnel through a thin target between two ticks). Slab method with
/// explicit parallel-axis handling, so no NaN on zero-length segments.
pub fn segment_intersects_bounds(
    prev: Vec3f,
    curr: Vec3f,
    bounds: &rfs_core::math::Bounds,
) -> bool {
    let dir = curr - prev;
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;

    macro_rules! axis {
        ($p:expr, $d:expr, $mn:expr, $mx:expr) => {{
            if $d.abs() < 1e-9 {
                if $p < $mn || $p > $mx {
                    return false;
                }
            } else {
                let inv = 1.0 / $d;
                let (mut t0, mut t1) = (($mn - $p) * inv, ($mx - $p) * inv);
                if t0 > t1 {
                    std::mem::swap(&mut t0, &mut t1);
                }
                if t0 > tmin {
                    tmin = t0;
                }
                if t1 < tmax {
                    tmax = t1;
                }
                if tmin > tmax {
                    return false;
                }
            }
        }};
    }

    axis!(prev.x, dir.x, bounds.min.x, bounds.max.x);
    axis!(prev.y, dir.y, bounds.min.y, bounds.max.y);
    axis!(prev.z, dir.z, bounds.min.z, bounds.max.z);
    true
}

/// Where a swept segment first enters a box. The same slab test as
/// [`segment_intersects_bounds`], keeping the entry parameter instead of
/// throwing it away.
///
/// This is the point a shell actually strikes, not the end of the tick in which
/// it noticed. The difference is the whole damage model: the box a shell can
/// hit (the hull) is much larger than the boxes that can be hurt (the
/// compartments inside it), so measuring from the end of the segment puts the
/// impact outside every falloff radius and the shell deals nothing at all.
///
/// A segment that starts inside the box enters it at `prev`, which is the right
/// answer there too.
pub fn segment_entry_point(
    prev: Vec3f,
    curr: Vec3f,
    bounds: &rfs_core::math::Bounds,
) -> Option<Vec3f> {
    let dir = curr - prev;
    let mut tmin = 0.0f32;
    let mut tmax = 1.0f32;

    macro_rules! axis {
        ($p:expr, $d:expr, $mn:expr, $mx:expr) => {{
            if $d.abs() < 1e-9 {
                if $p < $mn || $p > $mx {
                    return None;
                }
            } else {
                let inv = 1.0 / $d;
                let (mut t0, mut t1) = (($mn - $p) * inv, ($mx - $p) * inv);
                if t0 > t1 {
                    std::mem::swap(&mut t0, &mut t1);
                }
                if t0 > tmin {
                    tmin = t0;
                }
                if t1 < tmax {
                    tmax = t1;
                }
                if tmin > tmax {
                    return None;
                }
            }
        }};
    }

    axis!(prev.x, dir.x, bounds.min.x, bounds.max.x);
    axis!(prev.y, dir.y, bounds.min.y, bounds.max.y);
    axis!(prev.z, dir.z, bounds.min.z, bounds.max.z);
    Some(prev + dir * tmin.clamp(0.0, 1.0))
}

/// Distance from a point to the nearest point of an axis-aligned box
/// (0 when inside). NaN-safe: a non-finite input returns f32::INFINITY.
pub(super) fn distance_point_to_bounds(point: Vec3f, bounds: &rfs_core::math::Bounds) -> f32 {
    if !point.is_finite()
        || !bounds.min.x.is_finite()
        || !bounds.min.y.is_finite()
        || !bounds.min.z.is_finite()
        || !bounds.max.x.is_finite()
        || !bounds.max.y.is_finite()
        || !bounds.max.z.is_finite()
    {
        return f32::INFINITY;
    }
    let dx = point.x.clamp(bounds.min.x, bounds.max.x) - point.x;
    let dy = point.y.clamp(bounds.min.y, bounds.max.y) - point.y;
    let dz = point.z.clamp(bounds.min.z, bounds.max.z) - point.z;
    (dx * dx + dy * dy + dz * dz).sqrt()
}
