use super::*;
use rfs_core::math::{Quatf, Transform, Vec3f};

fn contact(
    a_position: Vec3f,
    a_half: Vec3f,
    a_rotation: Quatf,
    b_position: Vec3f,
    b_half: Vec3f,
    b_rotation: Quatf,
) -> ContactPoint {
    let system = CollisionSystem::new(CollisionConfig::default());
    system
        .box_vs_box(
            Transform::new(a_position, a_rotation, Vec3f::ONE),
            a_half,
            Transform::new(b_position, b_rotation, Vec3f::ONE),
            b_half,
            0,
            0,
        )
        .expect("the boxes overlap")
}

/// Bug №984: the contact point was placed `half.length()` from the centre
/// along the normal. For a unit cube that is 1.73 where the face is at 1,
/// so A's point landed outside A's own hull and the torque arm `r` was
/// wrong. With projection it sits on the overlap interface.
#[test]
fn an_axis_aligned_contact_point_lies_on_the_overlap_interface() {
    let cp = contact(
        Vec3f::ZERO,
        Vec3f::new(1.0, 1.0, 1.0),
        Quatf::IDENTITY,
        Vec3f::new(1.5, 0.0, 0.0),
        Vec3f::new(1.0, 1.0, 1.0),
        Quatf::IDENTITY,
    );

    // The overlap runs from x = 0.5 (B's face) to x = 1.0 (A's face); the
    // contact midpoint is x = 0.75.
    assert!(
        (cp.point_a.x - 0.75).abs() < 1e-3,
        "point_a = {:?}",
        cp.point_a
    );
    assert!(
        (cp.point_b.x - 0.75).abs() < 1e-3,
        "point_b = {:?}",
        cp.point_b
    );
    assert!(
        (cp.point_a - cp.point_b).length() < 1e-3,
        "the two contact points must meet at the interface"
    );
}

/// The same bug on a rotated box, where the diagonal is much longer than
/// the support distance along the chosen axis.
#[test]
fn a_rotated_contact_point_stays_inside_the_box() {
    let rotation = Quatf::from_axis_angle(Vec3f::UP, std::f32::consts::FRAC_PI_4);
    let half = Vec3f::new(2.0, 0.5, 1.0);
    let cp = contact(
        Vec3f::ZERO,
        half,
        rotation,
        Vec3f::new(1.5, 0.0, 0.0),
        Vec3f::new(0.5, 0.5, 0.5),
        Quatf::IDENTITY,
    );

    // Express the point in A's local frame: every component must stay
    // within the half extents.
    let local = rotation.inverse().mul_vec3(cp.point_a);
    assert!(local.x.abs() <= half.x + 1e-3, "local = {local:?}");
    assert!(local.y.abs() <= half.y + 1e-3, "local = {local:?}");
    assert!(local.z.abs() <= half.z + 1e-3, "local = {local:?}");

    let b_local = cp.point_b - Vec3f::new(1.5, 0.0, 0.0);
    assert!(b_local.x.abs() <= 0.5 + 1e-3, "b_local = {b_local:?}");
    assert!(b_local.y.abs() <= 0.5 + 1e-3, "b_local = {b_local:?}");
    assert!(b_local.z.abs() <= 0.5 + 1e-3, "b_local = {b_local:?}");
}

/// Scan finding: a sphere centre inside the box got a generic UP normal and
/// penetration = radius; the nearest face owns both.
#[test]
fn an_inside_sphere_is_pushed_out_through_the_nearest_face() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let cp = system
        .box_vs_sphere(
            Transform::IDENTITY,
            Vec3f::new(1.0, 1.0, 1.0),
            Transform::from_position(Vec3f::new(0.9, 0.0, 0.0)),
            0.5,
            0,
            0,
        )
        .expect("the sphere overlaps the box");
    assert!(cp.normal.x > 0.9, "normal = {:?}", cp.normal);
    assert!(
        (cp.penetration - 0.6).abs() < 1e-3,
        "penetration = {}",
        cp.penetration
    );
    assert!(
        (cp.point_a.x - 1.0).abs() < 1e-3,
        "point_a = {:?}",
        cp.point_a
    );
}
