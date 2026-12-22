//! Bug №1035, part 1: `CollisionSystem` is declared as a library API of
//! `rfs_sim`, not as the tick's collision path.
//!
//! A declaration is only worth something if the API is reachable and honest
//! from the outside, so this integration test is an ordinary downstream
//! consumer: it imports only `rfs_sim`'s public surface (the `collision`
//! module and the crate-root re-export) and exercises the documented contract
//! without private internals. The authoritative tick's collision behaviour is
//! covered by `rfs_sim`'s own tick tests and the golden replay; nothing here
//! pretends to be that path.

use rfs_core::entity::EntityId;
use rfs_core::math::{Transform, Vec3f};
use rfs_sim::collision::{
    CollisionConfig, CollisionObject, CollisionShape, CollisionShapeType, CollisionSystem,
};

fn cube(id: u64, position: Vec3f, half: f32) -> CollisionObject {
    CollisionObject {
        entity_id: EntityId::new(id),
        shapes: vec![CollisionShape {
            shape_type: CollisionShapeType::Box,
            half_extents: Vec3f::new(half, half, half),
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

#[test]
fn the_documented_api_works_for_a_downstream_consumer() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    // The module contract says `add_object` alone registers the object with
    // the broadphase - a consumer must not need a hidden update step.
    system.add_object(cube(1, Vec3f::new(-3.0, 0.0, 0.0), 5.0));
    system.add_object(cube(2, Vec3f::new(3.0, 0.0, 0.0), 5.0));

    // Raycast first: `step` resolves the overlap and moves the cubes apart.
    // The direction is deliberately not unit length - the contract normalizes
    // it and measures distance and point along the unit direction.
    let hit = system
        .raycast(
            Vec3f::new(-20.0, 0.0, 0.0),
            Vec3f::new(3.0, 0.0, 0.0),
            100.0,
            u32::MAX,
        )
        .expect("a ray through two registered cubes must hit the nearest one");
    assert_eq!(hit.entity_id, EntityId::new(1));
    assert!(
        (hit.distance - 12.0).abs() < 1e-3,
        "distance = {}",
        hit.distance
    );
    assert!(
        (hit.point - Vec3f::new(-8.0, 0.0, 0.0)).length() < 1e-3,
        "hit point = {:?}",
        hit.point
    );

    let contacts = system.step();
    assert!(
        contacts.iter().any(|c| {
            (c.object_a == EntityId::new(1) && c.object_b == EntityId::new(2))
                || (c.object_a == EntityId::new(2) && c.object_b == EntityId::new(1))
        }),
        "the two overlapping cubes did not produce a contact: {contacts:?}"
    );
}

#[test]
fn the_crate_root_reexport_names_the_same_types() {
    // The declaration is at the crate root as well as in the module; both
    // paths must name the same API.
    let _system: rfs_sim::CollisionSystem =
        rfs_sim::CollisionSystem::new(rfs_sim::CollisionConfig::default());
}
