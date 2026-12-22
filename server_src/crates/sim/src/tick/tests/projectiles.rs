//! Shells: acceptance, the f64 authority, publication order and retirement.

use super::*;

use rfs_core::time::FIXED_DT;

/// Bug №196: the old comment on this function promised "drop with a counter",
/// and no counter existed. A refused shot was therefore unobservable, which
/// is the whole of the defect — the drop itself was correct, its silence was
/// not.
#[test]
fn a_refused_shell_is_counted() {
    let sim = TickSystem::new();
    assert_eq!(sim.dropped_projectiles(), 0);

    let bad = Projectile {
        position: Vec3f::new(f32::NAN, 0.0, 0.0),
        ..shell(1)
    };
    assert_eq!(
        sim.fire_projectile(bad),
        Err(ProjectileRejected::NonFiniteBallistics)
    );
    assert_eq!(sim.dropped_projectiles(), 1, "the refusal was not counted");
}

/// An accepted shell must not be counted, or the number means nothing.
#[test]
fn an_accepted_shell_is_not_counted() {
    let sim = TickSystem::new();
    assert_eq!(sim.fire_projectile(shell(1)), Ok(()));
    assert_eq!(sim.get_active_projectiles().len(), 1);
    assert_eq!(sim.dropped_projectiles(), 0);
}

/// Stage II / 5.2: a generated id names an entity only while its registry
/// slot is alive. A delayed shot carrying a dead generation must be refused
/// instead of overwriting whatever now occupies that slot.
#[test]
fn a_stale_generated_projectile_id_is_refused() {
    let sim = TickSystem::new();
    let mut registry = EntityRegistry::new();
    let stale = registry.spawn();
    assert!(registry.despawn(stale));

    let shot = Projectile {
        entity_id: stale,
        ..shell(999)
    };
    assert_eq!(
        sim.fire_projectile(shot),
        Err(ProjectileRejected::StaleIdentity)
    );
    assert!(sim.get_active_projectiles().is_empty());
    assert_eq!(sim.dropped_projectiles(), 1);
}

/// Stage II / 5.2: the registry must not outlive the component row. Without
/// this, every expired shell leaves an adopted id behind forever and the
/// registry grows without bound across a long session.
#[test]
fn an_expired_shell_releases_its_identity() {
    let mut sim = TickSystem::new();
    let id = EntityId::new(4242);
    sim.fire_projectile(Projectile {
        entity_id: id,
        max_lifetime: FIXED_DT * 0.5,
        ..shell(4242)
    })
    .expect("the shell was accepted");
    assert!(sim.registry.read().is_alive(id));

    let result = sim.tick();
    assert!(
        result.projectile_updates.is_empty(),
        "the shell should have expired on this tick"
    );
    assert!(sim.get_active_projectiles().is_empty());
    assert!(
        !sim.registry.read().is_alive(id),
        "the identity outlived its shell"
    );
}

/// The DoS cap has to actually refuse, and refuse with the reason that
/// distinguishes it from a bad-geometry refusal.
#[test]
fn the_projectile_cap_refuses_and_is_visible() {
    let sim = TickSystem::new();
    const MAX: usize = MAX_PROJECTILES;
    for i in 0..MAX {
        assert_eq!(
            sim.fire_projectile(shell(i as u64 + 1)),
            Ok(()),
            "refused early at {i}"
        );
    }

    assert_eq!(
        sim.fire_projectile(shell(99999)),
        Err(ProjectileRejected::AtCapacity),
        "the cap did not refuse the shell past its limit"
    );
    assert_eq!(sim.dropped_projectiles(), 1);
    assert!(
        !sim.registry.read().is_alive(EntityId::new(99999)),
        "a capacity refusal left a live identity behind"
    );
    assert_eq!(
        sim.get_active_projectiles().len(),
        MAX,
        "a refused shell was stored anyway"
    );

    // A refusal carrying the id of a shell already in flight must not
    // retire that shell's identity, or the live row would become stale.
    assert_eq!(
        sim.fire_projectile(shell(1)),
        Err(ProjectileRejected::AtCapacity)
    );
    assert!(
        sim.registry.read().is_alive(EntityId::new(1)),
        "a capacity refusal retired a live shell's identity"
    );
    assert!(
        sim.get_active_projectiles()
            .iter()
            .any(|p| p.entity_id == EntityId::new(1)),
        "the live shell disappeared from the table"
    );
    assert_eq!(sim.dropped_projectiles(), 2);
}

/// Every reason must be distinguishable, since the caller reports one of
/// them to the player. Stage II / 5.2 adds the stale-identity case.
#[test]
fn the_rejection_reasons_are_distinguishable() {
    let reasons = [
        ProjectileRejected::NonFiniteBallistics,
        ProjectileRejected::AtCapacity,
        ProjectileRejected::StaleIdentity,
    ];
    for (index, reason) in reasons.iter().enumerate() {
        assert!(!reason.as_str().is_empty(), "a reason has no player text");
        for other in reasons.iter().skip(index + 1) {
            assert_ne!(reason, other);
            assert_ne!(reason.as_str(), other.as_str());
        }
    }
}

/// Each non-finite field is rejected on its own, so a NaN cannot sneak in
/// through the one the guard forgets.
#[test]
fn every_non_finite_field_is_rejected() {
    let cases = [
        Projectile {
            position: Vec3f::new(f32::NAN, 0.0, 0.0),
            ..shell(1)
        },
        Projectile {
            position: Vec3f::new(f32::INFINITY, 0.0, 0.0),
            ..shell(2)
        },
        Projectile {
            velocity: Vec3f::new(f32::NAN, 0.0, 0.0),
            ..shell(3)
        },
        Projectile {
            velocity: Vec3f::new(0.0, f32::NEG_INFINITY, 0.0),
            ..shell(4)
        },
        Projectile {
            lifetime: f32::NAN,
            ..shell(5)
        },
    ];
    for (i, bad) in cases.into_iter().enumerate() {
        let sim = TickSystem::new();
        assert_eq!(
            sim.fire_projectile(bad),
            Err(ProjectileRejected::NonFiniteBallistics),
            "case {i} was accepted"
        );
        assert!(
            sim.get_active_projectiles().is_empty(),
            "case {i} was stored"
        );
    }
}

/// Stage II: the f64 authority is reachable through the same method the
/// integrator uses, so a new branch cannot silently accumulate in f32.
#[test]
fn a_long_flight_accumulates_in_the_f64_authority() {
    let mut projectile = shell(55);
    let mut rounded = Vec3f::ZERO;
    for _ in 0..10_000 {
        projectile.accumulate_step(Vec3f::new(0.01, 0.0, 0.0));
        rounded += Vec3f::new(0.01, 0.0, 0.0);
    }
    let expected = 10_000.0_f64 * f64::from(0.01_f32);
    assert_eq!(projectile.position_exact.x, expected);
    assert_ne!(
        f64::from(rounded.x),
        expected,
        "the f32 control must drift for this test to prove anything"
    );
}

/// Stage II / 5.3: hulls were sorted, but the projectile table was still
/// walked in insertion order. Publication order is observable by every
/// client, so it must follow entity ids just as the hull pass does.
#[test]
fn projectile_updates_are_published_in_entity_id_order() {
    let mut sim = TickSystem::new();
    for id in [9, 2, 5] {
        let mut projectile = shell(id);
        projectile.owner = EntityId::new(999);
        sim.fire_projectile(projectile)
            .expect("the shell was accepted");
    }

    let result = sim.tick();
    let ids: Vec<u64> = result
        .projectile_updates
        .iter()
        .map(|update| update.entity_id.0)
        .collect();
    assert_eq!(
        ids,
        vec![2, 5, 9],
        "projectile publication followed insertion order: {ids:?}"
    );
}

/// Bug №608: a shell that has lost all its speed freezes — `integrate_step`
/// and `simulate_underwater` both early-return below 0.1 m/s, and nothing in
/// the loop then retires it. It therefore sits at one point for the rest of
/// its 12 s life and is replicated to every client the whole time. A shell
/// at rest is spent: `max_lifetime` is a ceiling, not a schedule.
///
/// The waterline is how it is reached: fired at `y = 0` the shell drops below
/// the surface in one tick of gravity, and water drag (~380 000 m/s² at
/// 400 m/s) removes the rest of its speed in the next one. That part is
/// honest physics and is left alone; what must not happen is the wreck then
/// hanging in the world for another eleven seconds.
#[test]
fn a_shell_that_comes_to_rest_is_spent_rather_than_left_frozen() {
    let mut sim = TickSystem::new();
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, 0.0, 0.0),
        prev_position: Vec3f::new(0.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        owner: EntityId::new(999),
        ..shell(500)
    })
    .expect("the shell was accepted");

    // Long enough for the shell to stop and then to outlive a whole second
    // of frozen replication.
    for _ in 0..30 {
        sim.tick();
    }
    assert!(
        sim.get_active_projectiles()
            .iter()
            .all(|p| p.entity_id != EntityId::new(500)),
        "a shell at rest is still in the world: {:?}",
        sim.get_active_projectiles()
            .iter()
            .map(|p| (p.entity_id, p.position, p.velocity))
            .collect::<Vec<_>>()
    );
}

/// The tick a shell is brought to rest is not the tick it is retired.
///
/// The harness oracle `underwater_shell_stops_dead_no_teleport` asserts a
/// shell that hits water at speed is *still present* right after, stopped
/// exactly where it was: the impact position is the thing worth observing,
/// and a shell that vanished on arrival could not be told from one that
/// teleported away. So the rest check runs on entry — the arriving tick keeps
/// the shell, the following tick (entered already at rest, nothing left to
/// add) drops it. This pins that boundary from my side, so a future "retire
/// as soon as the step returns zero" cannot silently re-break the oracle.
#[test]
fn a_shell_is_spent_the_tick_after_it_stops_not_the_tick_it_stops() {
    let mut sim = TickSystem::new();
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, -5.0, 0.0),
        prev_position: Vec3f::new(0.0, -5.0, 0.0),
        velocity: Vec3f::new(100.0, 0.0, 0.0),
        owner: EntityId::new(999),
        ..shell(501)
    })
    .expect("the shell was accepted");

    sim.tick();
    let live = sim.get_active_projectiles();
    assert_eq!(live.len(), 1, "the shell must survive the tick it stops on");
    assert!(
        live[0].velocity.length() < 1.0,
        "water drag must stop it, speed={}",
        live[0].velocity.length()
    );
    assert!(
        (live[0].position.x - 0.0).abs() < 10.0,
        "no teleport, x={}",
        live[0].position.x
    );

    sim.tick();
    assert!(
        sim.get_active_projectiles().is_empty(),
        "a shell entered at rest must be spent on the following tick"
    );
}

/// Bug №664 (remainder): a diving shell stops ON the waterline, not past
/// it.
///
/// A 400 m/s dive from 5 m up crosses the surface 12.5 ms into the tick;
/// the old single-step air branch carried the shell the FULL tick (~13 m)
/// past the surface and only switched it to the water integrator on the
/// next tick. `check_water_entry` names the crossing, so the tick flies
/// air until it and water after it — the shell ends THIS tick at the
/// surface, and the water drag (2.37·v²) has already stopped it dead, so
/// the following tick retires it.
#[test]
fn a_diving_shell_stops_on_the_waterline_rather_than_tunnelling() {
    let mut sim = TickSystem::new();
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, 5.0, 0.0),
        prev_position: Vec3f::new(0.0, 5.0, 0.0),
        velocity: Vec3f::new(0.0, -400.0, 0.0),
        ..shell(2)
    })
    .expect("the diving shell was accepted");

    sim.tick();
    let live = sim.get_active_projectiles();
    assert_eq!(live.len(), 1, "the shell survived the entry tick");
    assert!(
        live[0].position.y.abs() < 0.5,
        "the shell must end the entry tick AT the waterline, got y {} (the old air step put it ~13 m under)",
        live[0].position.y
    );

    // Dead in the water: the next tick retires it, it does not keep
    // diving into the sea.
    sim.tick();
    assert!(
        sim.get_active_projectiles().is_empty(),
        "a shell stopped by water drag must be retired, not left sinking"
    );
}

/// Stage II: a crossing near the END of a tick must spend only the small
/// remainder underwater. The old seconds/`dt` mix-up handed almost the
/// whole tick to water drag and stopped the shell dead at the surface.
#[test]
fn a_crossing_near_the_end_of_a_tick_keeps_its_airborne_motion() {
    let mut sim = TickSystem::new();
    let crossing = FIXED_DT * 0.99;
    let vertical_speed = 0.3_f32;
    sim.fire_projectile(Projectile {
        position: Vec3f::new(0.0, vertical_speed * crossing, 0.0),
        prev_position: Vec3f::new(0.0, vertical_speed * crossing, 0.0),
        velocity: Vec3f::new(20.0, -vertical_speed, 0.0),
        owner: EntityId::new(999),
        ..shell(504)
    })
    .expect("the shell was accepted");

    sim.tick();
    let live = sim.get_active_projectiles();
    assert_eq!(live.len(), 1, "the shell vanished at the waterline");
    assert!(
        live[0].position.x > 0.4,
        "the shell barely left the surface: x = {}",
        live[0].position.x
    );
    assert!(
        live[0].velocity.length() > 1.0,
        "water drag was applied for the whole tick: velocity = {:?}",
        live[0].velocity
    );
}
