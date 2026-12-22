use super::broadphase::Broadphase;
use super::geometry::shape_world_bounds;
use super::*;
use rfs_core::entity::EntityId;
use rfs_core::math::{Bounds, Quatf, Transform, Vec3f};

fn shape(shape_type: CollisionShapeType, half: Vec3f, radius: f32, height: f32) -> CollisionShape {
    CollisionShape {
        shape_type,
        half_extents: half,
        radius,
        height,
        local_transform: Transform::IDENTITY,
    }
}

fn object(id: u64, transform: Transform, shape: CollisionShape) -> CollisionObject {
    CollisionObject {
        entity_id: EntityId::new(id),
        shapes: vec![shape],
        transform,
        velocity: Vec3f::ZERO,
        angular_velocity: Vec3f::ZERO,
        mass: 1.0,
        is_static: false,
        collision_layers: u32::MAX,
        collision_mask: u32::MAX,
    }
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() < 1e-2
}

/// Bug №998: capsule/sphere used to fall into the `_ => None` arm, so the
/// pair never collided no matter how much it overlapped.
#[test]
fn shape_dispatch_finds_a_capsule_sphere_contact() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let capsule = object(
        1,
        Transform::IDENTITY,
        shape(CollisionShapeType::Capsule, Vec3f::ZERO, 0.5, 2.0),
    );
    let sphere = object(
        2,
        Transform::from_position(Vec3f::new(0.8, 0.0, 0.0)),
        shape(CollisionShapeType::Sphere, Vec3f::ZERO, 0.5, 0.0),
    );

    let contact = system
        .shape_vs_shape(
            &capsule,
            &capsule.shapes[0],
            0,
            &sphere,
            &sphere.shapes[0],
            0,
        )
        .expect("a capsule touching a sphere must collide");
    assert!(
        contact.penetration > 0.15 && contact.penetration < 0.25,
        "penetration = {}",
        contact.penetration
    );
    assert!(
        contact.normal.x > 0.9,
        "normal should point from capsule to sphere: {:?}",
        contact.normal
    );
}

/// Scan finding: a negative half extent from authored data reached
/// `f32::clamp(-half, half)` and aborted the process from the public
/// `step()`. A broken extent reads as zero instead of panicking.
#[test]
fn a_negative_half_extent_does_not_panic_the_public_step() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    system.add_object(object(
        1,
        Transform::IDENTITY,
        shape(
            CollisionShapeType::Box,
            Vec3f::new(-1.0, -1.0, -1.0),
            0.0,
            0.0,
        ),
    ));
    system.add_object(object(
        2,
        Transform::from_position(Vec3f::new(0.2, 0.0, 0.0)),
        shape(CollisionShapeType::Sphere, Vec3f::ZERO, 0.5, 0.0),
    ));

    let contacts = system.step();
    assert!(
        contacts.iter().all(|c| c.penetration.is_finite()),
        "a broken extent produced a non-finite contact: {contacts:?}"
    );
}

#[test]
fn shape_dispatch_finds_a_capsule_box_contact() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let capsule = object(
        1,
        Transform::IDENTITY,
        shape(CollisionShapeType::Capsule, Vec3f::ZERO, 0.5, 2.0),
    );
    let bx = object(
        2,
        Transform::from_position(Vec3f::new(0.8, 0.0, 0.0)),
        shape(CollisionShapeType::Box, Vec3f::new(0.5, 0.5, 0.5), 0.0, 0.0),
    );

    let contact = system
        .shape_vs_shape(&capsule, &capsule.shapes[0], 0, &bx, &bx.shapes[0], 0)
        .expect("a capsule touching a box must collide");
    assert!(
        contact.penetration > 0.15 && contact.penetration < 0.25,
        "penetration = {}",
        contact.penetration
    );
    assert!(
        contact.normal.x > 0.9,
        "normal should point from capsule to box: {:?}",
        contact.normal
    );
}

/// Regression: `max_collision_depth` was a contact FILTER in five pairings
/// (box/box, sphere/sphere, capsule/capsule, capsule/sphere, capsule/box)
/// and a cap only in box/sphere. Two boxes 100×60×300 overlapping at their
/// centres therefore produced no contact at all. One policy now: the pair
/// stays, the reported depth is capped.
#[test]
fn deep_overlaps_are_capped_not_dropped() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let cap = system.config.max_collision_depth;

    let box_big = || {
        shape(
            CollisionShapeType::Box,
            Vec3f::new(100.0, 60.0, 300.0),
            0.0,
            0.0,
        )
    };
    let sphere_big = || shape(CollisionShapeType::Sphere, Vec3f::ZERO, 100.0, 0.0);
    let capsule_big = || shape(CollisionShapeType::Capsule, Vec3f::ZERO, 100.0, 200.0);

    let pairs = [
        (box_big(), box_big()),
        (sphere_big(), sphere_big()),
        (box_big(), sphere_big()),
        (sphere_big(), box_big()),
        (capsule_big(), capsule_big()),
        (capsule_big(), sphere_big()),
        (sphere_big(), capsule_big()),
        (capsule_big(), box_big()),
        (box_big(), capsule_big()),
    ];

    for (index, (shape_a, shape_b)) in pairs.into_iter().enumerate() {
        let a = object(1, Transform::IDENTITY, shape_a);
        let b = object(2, Transform::IDENTITY, shape_b);
        let contact = system
            .shape_vs_shape(&a, &a.shapes[0], 0, &b, &b.shapes[0], 0)
            .unwrap_or_else(|| panic!("deep pair {index} was dropped instead of capped"));
        assert!(
            contact.penetration > 0.0 && contact.penetration <= cap,
            "pair {index} reported penetration {} outside 0..={cap}",
            contact.penetration
        );
    }
}

/// Regression: the Sphere/Box arm swapped the normal and the points by hand
/// but not `shape_a`/`shape_b`, so the contact named the sphere's index for
/// the box and vice versa. `flip_contact` swaps all four together.
#[test]
fn a_flipped_pair_keeps_shape_indices_with_their_objects() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let sphere = object(
        1,
        Transform::from_position(Vec3f::new(0.2, 0.0, 0.0)),
        shape(CollisionShapeType::Sphere, Vec3f::ZERO, 0.5, 0.0),
    );
    let bx = object(
        2,
        Transform::IDENTITY,
        shape(CollisionShapeType::Box, Vec3f::new(0.5, 0.5, 0.5), 0.0, 0.0),
    );

    let contact = system
        .shape_vs_shape(&sphere, &sphere.shapes[0], 7, &bx, &bx.shapes[0], 3)
        .expect("the sphere overlaps the box");
    assert_eq!(contact.shape_a, 7, "shape_a no longer names the sphere");
    assert_eq!(contact.shape_b, 3, "shape_b no longer names the box");
}

/// Scan finding: parallel segments returned their starts (not the closest
/// pair) and clamping the second parameter never re-derived the first.
#[test]
fn the_closest_segment_pair_is_not_just_the_starts() {
    let system = CollisionSystem::new(CollisionConfig::default());
    // Parallel, offset along their own direction: the closest pair is the
    // end of the first against the start of the second.
    let (a, b) = system.closest_points_segment_segment(
        Vec3f::new(0.0, 0.0, 0.0),
        Vec3f::new(10.0, 0.0, 0.0),
        Vec3f::new(20.0, 1.0, 0.0),
        Vec3f::new(30.0, 1.0, 0.0),
    );
    assert!(near(a.x, 10.0) && near(a.y, 0.0), "a = {a:?}");
    assert!(near(b.x, 20.0) && near(b.y, 1.0), "b = {b:?}");

    // The second parameter clamps to 1; the first must be re-derived from
    // it, not left at the value computed before the clamp.
    let (a, b) = system.closest_points_segment_segment(
        Vec3f::new(0.0, 0.0, 0.0),
        Vec3f::new(10.0, 0.0, 0.0),
        Vec3f::new(-10.0, -15.0, 0.0),
        Vec3f::new(0.0, -5.0, 0.0),
    );
    assert!(near(a.x, 0.0) && near(a.y, 0.0), "a = {a:?}");
    assert!(near(b.x, 0.0) && near(b.y, -5.0), "b = {b:?}");
    assert!(
        near((b - a).length(), 5.0),
        "distance = {}",
        (b - a).length()
    );
}

/// Scan finding: Capsule/Capsule had no test at all. Two capsules along
/// world X, end to end with a small lateral offset: the closest pair is
/// the first's far end against the second's near end, not their starts.
#[test]
fn shape_dispatch_finds_a_capsule_capsule_contact() {
    let system = CollisionSystem::new(CollisionConfig::default());
    // local +Y becomes world +X.
    let along_x = Quatf::from_axis_angle(Vec3f::new(0.0, 0.0, 1.0), -std::f32::consts::FRAC_PI_2);
    let capsule = |id: u64, center: Vec3f| {
        object(
            id,
            Transform::new(center, along_x, Vec3f::ONE),
            shape(CollisionShapeType::Capsule, Vec3f::ZERO, 5.5, 10.0),
        )
    };
    // Segments (0,0,0)-(10,0,0) and (20,0.5,0)-(30,0.5,0): 10.01 apart,
    // inside the 11 combined radius, while the starts are 20 apart.
    let a = capsule(1, Vec3f::new(5.0, 0.0, 0.0));
    let b = capsule(2, Vec3f::new(25.0, 0.5, 0.0));

    let contact = system
        .shape_vs_shape(&a, &a.shapes[0], 0, &b, &b.shapes[0], 0)
        .expect("the parallel capsules overlap");
    assert!(
        contact.penetration > 0.5,
        "penetration = {}",
        contact.penetration
    );
}

#[test]
fn a_ray_hits_a_capsule_from_the_side() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    system.add_object(object(
        1,
        Transform::IDENTITY,
        shape(CollisionShapeType::Capsule, Vec3f::ZERO, 0.5, 2.0),
    ));

    let hit = system
        .raycast(Vec3f::new(-5.0, 0.0, 0.0), Vec3f::RIGHT, 100.0, u32::MAX)
        .expect("the ray must hit the capsule's cylindrical side");
    assert!(near(hit.distance, 4.5), "distance = {}", hit.distance);
    assert!(
        hit.normal.x < -0.9,
        "normal should face the ray: {:?}",
        hit.normal
    );
}

/// Bug №998: a hitscan that starts inside a sphere hit the near root
/// (negative) and was dropped, so the ray passed through the far wall.
#[test]
fn a_ray_starting_inside_a_sphere_exits_through_the_far_side() {
    let system = CollisionSystem::new(CollisionConfig::default());
    let (t, normal) = system
        .raycast_sphere(Vec3f::ZERO, Vec3f::RIGHT, 1.0)
        .expect("a ray inside the sphere must hit the far wall");
    assert!(near(t, 1.0), "t = {t}");
    assert!(normal.x > 0.9, "normal = {normal:?}");
}

/// Bug №998: the broadphase used `position ± 50` for every object, so two
/// 100-half-extent slabs whose surfaces overlap 50 m apart from their
/// centres landed in different cells and were never paired.
#[test]
fn a_large_box_is_registered_by_its_real_extents() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    system.add_object(object(
        1,
        Transform::IDENTITY,
        shape(
            CollisionShapeType::Box,
            Vec3f::new(100.0, 100.0, 100.0),
            0.0,
            0.0,
        ),
    ));
    system.add_object(object(
        2,
        Transform::from_position(Vec3f::new(195.0, 0.0, 0.0)),
        shape(
            CollisionShapeType::Box,
            Vec3f::new(100.0, 100.0, 100.0),
            0.0,
            0.0,
        ),
    ));

    let contacts = system.step();
    assert!(
        contacts
            .iter()
            .any(|c| c.object_a == EntityId::new(1) && c.object_b == EntityId::new(2)),
        "the overlapping large boxes were missed by the broadphase: {contacts:?}"
    );
}

#[test]
fn a_rotated_box_bounds_cover_its_rotated_corners() {
    let rotation = Quatf::from_axis_angle(Vec3f::UP, std::f32::consts::FRAC_PI_4);
    let world = Transform::new(Vec3f::ZERO, rotation, Vec3f::ONE);
    let shape = shape(CollisionShapeType::Box, Vec3f::new(1.0, 1.0, 1.0), 0.0, 0.0);
    let bounds = shape_world_bounds(&world, &shape);
    let reach = std::f32::consts::SQRT_2;
    assert!(
        bounds.max.x > reach - 1e-3 && bounds.min.x < -reach + 1e-3,
        "rotated bounds ignored the corners: {bounds:?}"
    );
}

/// Scan finding: a huge finite half extent saturated the f32 -> i32 cast
/// and the insert loops ran over the saturated range (a hang); a NaN
/// position landed in cell (0,0,0) as if it were real.
#[test]
fn an_absurd_or_non_finite_box_is_bounded_before_it_reaches_the_grid() {
    let mut bp = Broadphase::new();
    let huge = EntityId::new(1);
    bp.add_object(
        huge,
        Bounds::new(
            Vec3f::new(-1.0e30, -1.0e30, -1.0e30),
            Vec3f::new(1.0e30, 1.0e30, 1.0e30),
        ),
    );
    assert!(
        bp.grid.len() as i64 <= Broadphase::MAX_CELLS_PER_AXIS.pow(3),
        "the grid exploded to {} cells",
        bp.grid.len()
    );
    let (min, max) = bp.cell_range(&bp.object_bounds[&huge]);
    for (lo, hi) in [(min.0, max.0), (min.1, max.1), (min.2, max.2)] {
        assert!(
            (hi as i64) - (lo as i64) < Broadphase::MAX_CELLS_PER_AXIS,
            "an axis kept its saturated range: {lo}..={hi}"
        );
    }

    // A non-finite box has no cell: it reads as the origin point.
    let nan = EntityId::new(2);
    bp.add_object(
        nan,
        Bounds::new(Vec3f::new(f32::NAN, 0.0, 0.0), Vec3f::new(1.0, 1.0, 1.0)),
    );
    assert_eq!(
        bp.object_bounds[&nan],
        Bounds::new(Vec3f::ZERO, Vec3f::ZERO),
        "a non-finite box was registered as if it were real"
    );
    bp.update_object(nan, Bounds::new(Vec3f::ZERO, Vec3f::new(1.0e30, 0.0, 0.0)));
    assert!(bp.grid.len() as i64 <= Broadphase::MAX_CELLS_PER_AXIS.pow(3) * 2);
}

/// Scan finding: a zero mass divided into an infinite inverse mass, and
/// applying `0 * inf` turned both velocities into NaN for good.
#[test]
fn a_zero_mass_contact_keeps_the_velocities_finite() {
    let mut system = CollisionSystem::new(CollisionConfig::default());
    let mut a = object(
        1,
        Transform::IDENTITY,
        shape(CollisionShapeType::Box, Vec3f::new(1.0, 1.0, 1.0), 0.0, 0.0),
    );
    a.mass = 0.0;
    a.velocity = Vec3f::new(1.0, 0.0, 0.0);
    let mut b = object(
        2,
        Transform::from_position(Vec3f::new(1.5, 0.0, 0.0)),
        shape(CollisionShapeType::Box, Vec3f::new(1.0, 1.0, 1.0), 0.0, 0.0),
    );
    b.mass = f32::NAN;
    b.velocity = Vec3f::new(-1.0, 0.0, 0.0);
    system.add_object(a);
    system.add_object(b);

    let contacts = system.step();
    assert!(!contacts.is_empty(), "the fixture must actually touch");
    for obj in &system.objects {
        assert!(
            obj.velocity.is_finite(),
            "mass poisoned the velocity: {:?}",
            obj.velocity
        );
        assert!(obj.angular_velocity.is_finite());
    }
}
