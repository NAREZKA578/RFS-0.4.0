use super::*;
use rfs_core::entity::EntityId;
use rfs_core::math::{Transform, Vec3f};

fn cube(id: u64, position: Vec3f) -> CollisionObject {
    CollisionObject {
        entity_id: EntityId::new(id),
        shapes: vec![CollisionShape {
            shape_type: CollisionShapeType::Box,
            half_extents: Vec3f::new(5.0, 5.0, 5.0),
            radius: 0.0,
            height: 0.0,
            local_transform: Transform::IDENTITY,
        }],
        transform: Transform::from_position(position),
        velocity: Vec3f::ZERO,
        angular_velocity: Vec3f::ZERO,
        mass: 1.0,
        is_static: true,
        collision_layers: u32::MAX,
        collision_mask: u32::MAX,
    }
}

/// Bug №1035 (API contract): the hit distance was measured on a
/// normalized ray, but the point was rebuilt from the raw direction, so a
/// direction of length 2 reported the right distance and a point twice as
/// far as the face.
#[test]
fn a_scaled_direction_reports_the_same_world_hit_point() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    system.add_object(cube(1, Vec3f::ZERO));

    let unit = system
        .raycast(Vec3f::new(-20.0, 0.0, 0.0), Vec3f::RIGHT, 100.0, u32::MAX)
        .expect("the unit ray must hit the cube");
    let scaled = system
        .raycast(
            Vec3f::new(-20.0, 0.0, 0.0),
            Vec3f::new(2.0, 0.0, 0.0),
            100.0,
            u32::MAX,
        )
        .expect("the scaled ray must hit the same cube");

    assert!(
        (unit.distance - scaled.distance).abs() < 1e-3,
        "distance depends on the direction length: {} vs {}",
        unit.distance,
        scaled.distance
    );
    assert!(
        (unit.point - scaled.point).length() < 1e-3,
        "the hit point was rebuilt from the raw direction: {:?} vs {:?}",
        unit.point,
        scaled.point
    );
}

/// A zero or non-finite direction is not a ray. The box slab test used to
/// accept it whenever the origin lay inside the box, returning a
/// zero-distance hit with a zero normal.
#[test]
fn a_degenerate_direction_is_not_a_hit() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    system.add_object(cube(1, Vec3f::ZERO));

    assert!(system
        .raycast(Vec3f::ZERO, Vec3f::ZERO, 100.0, u32::MAX)
        .is_none());
    assert!(system
        .raycast(Vec3f::ZERO, Vec3f::new(f32::NAN, 0.0, 0.0), 100.0, u32::MAX)
        .is_none());
    assert!(system
        .raycast(
            Vec3f::new(f32::NAN, 0.0, 0.0),
            Vec3f::RIGHT,
            100.0,
            u32::MAX
        )
        .is_none());
}

/// Scan finding: `raycast_shape` returned the LOCAL hit length as the
/// world distance and rotated the normal without the inverse scale.
#[test]
fn a_scaled_object_reports_the_world_hit_and_the_inverse_scaled_normal() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let scaled = Transform::new(
        Vec3f::new(3.0, 0.0, 0.0),
        rfs_core::math::Quatf::IDENTITY,
        Vec3f::new(2.0, 1.0, 1.0),
    );
    let bx = CollisionShape {
        shape_type: CollisionShapeType::Box,
        half_extents: Vec3f::new(1.0, 1.0, 1.0),
        radius: 0.0,
        height: 0.0,
        local_transform: Transform::IDENTITY,
    };
    // The box spans world x 1..5; the ray from the origin hits x=1.
    let hit = system
        .raycast_shape(Vec3f::ZERO, Vec3f::RIGHT, &scaled, &bx, EntityId::new(1), 0)
        .expect("the ray hits the box");
    assert!(
        (hit.distance - 1.0).abs() < 1e-3,
        "distance is local, not world: {}",
        hit.distance
    );
    assert!((hit.point.x - 1.0).abs() < 1e-3, "point = {:?}", hit.point);
    assert!(
        (hit.normal.x + 1.0).abs() < 1e-3,
        "normal = {:?}",
        hit.normal
    );

    // Off-axis sphere hit: the normal is a covector, so its x component is
    // divided by the x scale before normalization.
    let sphere = CollisionShape {
        shape_type: CollisionShapeType::Sphere,
        half_extents: Vec3f::ZERO,
        radius: 1.0,
        height: 0.0,
        local_transform: Transform::IDENTITY,
    };
    let stretched = Transform::new(
        Vec3f::ZERO,
        rfs_core::math::Quatf::IDENTITY,
        Vec3f::new(2.0, 1.0, 1.0),
    );
    let hit = system
        .raycast_shape(
            Vec3f::new(0.5, 3.0, 0.0),
            Vec3f::new(0.0, -1.0, 0.0),
            &stretched,
            &sphere,
            EntityId::new(2),
            0,
        )
        .expect("the ray hits the sphere");
    let expected_ratio = 0.125_f32 / (1.0_f32 - 0.25 * 0.25).sqrt();
    assert!(
        (hit.normal.x / hit.normal.y - expected_ratio).abs() < 1e-3,
        "the normal was not inverse-scaled: {:?}",
        hit.normal
    );
    assert!(
        (hit.normal.length() - 1.0).abs() < 1e-3,
        "the normal is not unit: {:?}",
        hit.normal
    );
}

/// Scan finding: a ray starting inside a box returned distance 0 with a
/// zero normal, while the sphere twin already answered the far wall.
#[test]
fn a_ray_starting_inside_a_box_exits_through_the_far_side() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let bx = CollisionShape {
        shape_type: CollisionShapeType::Box,
        half_extents: Vec3f::new(1.0, 1.0, 1.0),
        radius: 0.0,
        height: 0.0,
        local_transform: Transform::IDENTITY,
    };
    let hit = system
        .raycast_shape(
            Vec3f::ZERO,
            Vec3f::RIGHT,
            &Transform::IDENTITY,
            &bx,
            EntityId::new(1),
            0,
        )
        .expect("the inside ray exits the box");
    assert!(
        (hit.distance - 1.0).abs() < 1e-3,
        "distance = {}",
        hit.distance
    );
    assert!((hit.point.x - 1.0).abs() < 1e-3, "point = {:?}", hit.point);
    assert!(
        (hit.normal.x - 1.0).abs() < 1e-3,
        "normal = {:?}",
        hit.normal
    );
}
