//! What a shell runs into: world obstacles, hulls, and the ordering rules
//! that keep the reported hit deterministic.

use super::*;

/// A shell that crosses a rock stops on it, is reported as hitting it, and
/// is spent. The rock is checked before the fleet so a shell cannot pass
/// through stone to hit a ship behind it.
#[test]
fn a_shell_that_crosses_a_rock_stops_on_it_and_is_spent() {
    let mut sim = TickSystem::new();
    sim.set_world(test_world())
        .expect("the test world is not valid");
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, 0.0, 0.0),
        prev_position: Vec3f::new(-400.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        owner: EntityId::new(999),
        ..shell(500)
    })
    .expect("the shell was accepted");

    let result = sim.tick();

    assert!(
        sim.get_active_projectiles().is_empty(),
        "the shell survived the rock"
    );
    let hits = result
        .collisions
        .iter()
        .filter(|c| c.target == EntityId::new(100_001))
        .collect::<Vec<_>>();
    assert_eq!(hits.len(), 1, "the rock was hit {} times", hits.len());
    assert_eq!(
        hits[0].target_kind,
        CollisionTarget::Obstacle(crate::map::ObstacleKind::Structure)
    );
    assert!(
        hits[0].position.x > 0.0 && hits[0].position.x < 25.0,
        "the impact was reported at {:?}, which is not the rock",
        hits[0].position
    );
}

/// Bug №307: a shell that strikes a structure must leave a trace the
/// client can see.
///
/// The world is static by the owner's decision, so the structure cannot be
/// hurt and no damage is dealt — but the shot IS spent, and from the
/// player's side the shell used to simply disappear at the rock. The
/// impact event is that trace.
#[test]
fn a_shell_that_strikes_a_structure_reports_the_impact() {
    let mut sim = TickSystem::new();
    sim.set_world(test_world())
        .expect("the test world is not valid");
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, 0.0, 0.0),
        prev_position: Vec3f::new(-400.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        owner: EntityId::new(999),
        ..shell(500)
    })
    .expect("the shell was accepted");

    let result = sim.tick();

    let impacts: Vec<&GameEvent> = result
        .events
        .iter()
        .filter(|e| matches!(e, GameEvent::ProjectileImpact { .. }))
        .collect();
    assert_eq!(
        impacts.len(),
        1,
        "the impact must be reported once; events were {:?}",
        result.events
    );
    match impacts[0] {
        GameEvent::ProjectileImpact {
            projectile,
            position,
            ..
        } => {
            assert_eq!(*projectile, EntityId::new(500), "the wrong shell");
            assert!(
                position.x > 0.0 && position.x < 25.0,
                "the impact was reported at {position:?}, which is not the rock"
            );
        }
        other => panic!("unexpected event {other:?}"),
    }
}

/// The negative control for the test above, in the same binary and the same
/// shape: the identical shell, against a world with no rock on its line,
/// must pass through and report nothing. Without it, "the rock was hit"
/// could be satisfied by any collision at all.
#[test]
fn without_a_rock_on_its_line_the_same_shell_passes_through() {
    let mut sim = TickSystem::new();
    let mut world = test_world();
    world.obstacles.clear();
    sim.set_world(world).expect("the empty world is not valid");
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, 0.0, 0.0),
        prev_position: Vec3f::new(-400.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        owner: EntityId::new(999),
        ..shell(500)
    })
    .expect("the shell was accepted");

    let result = sim.tick();

    assert!(
        result.collisions.is_empty(),
        "an empty world still produced {:?} collisions",
        result.collisions
    );
}

/// Stage II: the map and the fleet are candidates in one race. The old
/// collision pass asked the world first and stopped there, so a rock just
/// BEHIND the hull swallowed a shell that had already struck the hull. The
/// rock starts 1 m past this hull's bow (no contact-pass overlap) and the
/// shell starts inside the hull, so both candidates are on this tick's
/// swept segment and only their distance decides the winner.
#[test]
fn the_nearer_hull_beats_a_rock_further_along_the_same_segment() {
    let mut sim = TickSystem::new();
    let mut world = test_world();
    world.obstacles[0].bounds =
        rfs_core::math::Bounds::new(Vec3f::new(51.0, -10.0, -10.0), Vec3f::new(70.0, 10.0, 10.0));
    sim.set_world(world).expect("the test world is not valid");
    sim.add_ship(rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        EntityId::new(42),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    ));
    sim.fire_projectile(Projectile {
        position: Vec3f::new(49.0, 0.0, 0.0),
        prev_position: Vec3f::new(49.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        owner: EntityId::new(999),
        ..shell(503)
    })
    .expect("the shell was accepted");

    let result = sim.tick();

    assert_eq!(
        result.collisions.len(),
        1,
        "expected one nearest hit, got {:?}",
        result.collisions
    );
    assert_eq!(
        result.collisions[0].target,
        EntityId::new(42),
        "the rock behind the hull swallowed the hit"
    );
    assert_eq!(result.collisions[0].target_kind, CollisionTarget::Ship);
    assert!(
        result.collisions[0].position.x < 51.0,
        "the impact was reported beyond the hull at {:?}",
        result.collisions[0].position
    );
}

/// Stage II / 5.3: the collision pass must not decide which shell is
/// reported first from the order shells were fired. Same state, different
/// insertion order, different event stream is a replay divergence.
#[test]
fn collisions_are_detected_in_entity_id_order() {
    let mut sim = TickSystem::new();
    sim.add_ship(rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    ));
    for id in [9, 2, 5] {
        let mut projectile = shell(id);
        projectile.prev_position = Vec3f::new(-2.0, 0.0, 0.0);
        projectile.position = Vec3f::ZERO;
        projectile.owner = EntityId::new(999);
        sim.fire_projectile(projectile)
            .expect("the shell was accepted");
    }

    let result = sim.tick();
    let ids: Vec<u64> = result
        .collisions
        .iter()
        .map(|collision| collision.projectile.0)
        .collect();
    assert_eq!(
        ids,
        vec![2, 5, 9],
        "collision order followed insertion order: {ids:?}"
    );
}

/// Stage II / 5.3: equal collision times are a separate rule. Both hulls
/// occupy the same space, so the swept segment enters them at exactly the
/// same distance; the lower entity id is the tie-breaker, not the order the
/// hulls were added to the world.
#[test]
fn equal_time_collisions_go_to_the_lower_entity_id() {
    let run = |insertion_order: [u64; 2]| {
        let mut sim = TickSystem::new();
        for id in insertion_order {
            let ship = rfs_ship::ship::Ship::new(
                rfs_ship::ship::ShipConfig::default(),
                EntityId::new(id),
                std::sync::Arc::new(rfs_damage::DamageSystem::new()),
            );
            let mut state = ship.get_state();
            state.transform.position = Vec3f::new(100.0, 0.0, 0.0);
            ship.apply_state(state);
            sim.add_ship(ship);
        }
        let mut projectile = shell(500);
        projectile.prev_position = Vec3f::new(90.0, 0.0, 0.0);
        projectile.position = Vec3f::new(110.0, 0.0, 0.0);
        projectile.owner = EntityId::new(999);
        sim.fire_projectile(projectile)
            .expect("the shell was accepted");
        sim.tick()
            .collisions
            .first()
            .map(|collision| collision.target.0)
    };

    assert_eq!(run([9, 2]), Some(2));
    assert_eq!(run([2, 9]), Some(2), "the tie-break depended on insertion");
}
