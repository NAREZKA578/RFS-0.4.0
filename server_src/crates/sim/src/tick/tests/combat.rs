//! Combat against a hull: the damage model, fire, sinking edges and
//! ricochets.

use super::*;

use rfs_core::packet::ProjectileType;

use super::super::geometry::distance_point_to_bounds;

// Bug №664: a live ship for the model tests. The loader's frigate class is
// the same production data the server spawns, so the plate these tests face
// (armor 50.0) is the plate players face.
fn test_frigate(id: u64) -> Ship {
    use rfs_damage::damage::DamageSystem;
    use rfs_ship::loader::{create_default_frigate, ShipLoader};
    let mut loader = ShipLoader::new("tests");
    loader.register_class(create_default_frigate());
    loader
        .create_ship(1, EntityId::new(id), Arc::new(DamageSystem::new()))
        .expect("the frigate class builds a ship")
}

/// Bug №43 was still listed as open, but the tick pipeline already deferred
/// damage: `collect_damage` at the end of a tick queues into `pending_damage`,
/// and `apply_pending_damage` runs first on the next tick's settled state
/// (plan §5.1). This pins the ordering so it cannot regress into damaging a
/// ship inside the same tick its collision was detected in — which is what
/// made a client see one tick's update and its event disagree about health.
#[test]
fn damage_from_a_collision_lands_on_the_next_tick_not_the_same_one() {
    let mut sim = TickSystem::new();
    let start_health = {
        let ship = rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig {
                max_health: 1000.0,
                // A ship with no compartments has no bounds, so nothing could
                // ever hit it. One compartment centred on the origin gives
                // the collision pass something to find.
                compartments: vec![rfs_core::entity::CompartmentTemplate {
                    name: "hull".into(),
                    local_bounds: rfs_core::math::Bounds::new(
                        Vec3f::new(-20.0, -20.0, -20.0),
                        Vec3f::new(20.0, 20.0, 20.0),
                    ),
                    max_water_level: 100.0,
                    pump_capacity: 5.0,
                    connected_compartments: Vec::new(),
                    bulkheads: Vec::new(),
                    stations: Vec::new(),
                }],
                ..Default::default()
            },
            EntityId::new(1),
            std::sync::Arc::new(rfs_damage::DamageSystem::new()),
        );
        let health = ship.health();
        sim.add_ship(ship);
        health
    };
    let ship = sim
        .get_ship(EntityId::new(1))
        .expect("the ship was not registered");

    // A shell flying along +x straight through the hull, so the swept
    // segment crosses the compartment rather than starting inside it.
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(500),
        // A different owner: `check_collisions` skips a projectile whose
        // owner is the ship it would hit, so reusing the fixture's default
        // owner would silently test nothing.
        owner: EntityId::new(999),
        position: Vec3f::ZERO,
        prev_position: Vec3f::new(-30.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        damage: 250.0,
        ..shell(500)
    })
    .expect("the shell was accepted");

    // First tick: the collision is detected and queued.
    sim.tick();
    assert_eq!(
        ship.health(),
        start_health,
        "damage was applied in the same tick as the collision"
    );

    // Second tick: the queued damage lands.
    sim.tick();
    assert!(
        ship.health() < start_health,
        "the queued damage never landed: health {} vs {}",
        ship.health(),
        start_health
    );
}

/// Bug №701: the sim tells its consumers WHEN a loss became certain, not
/// when the wreck finally leaves. The shell that zeroes the hull is the
/// trigger; on the tick that crosses the edge exactly one
/// `ShipSinkingStarted` fires, in the drift ticks that follow (the ~30 s
/// `sink_timer` from №57 runs during them) the event never repeats, and a
/// healthy hull rings nothing at all. A poll-shaped event — one event per
/// tick restating `is_sinking` — would be useless to a respawn clock,
/// which is what consumes this downstream.
///
/// The damage -\> event wiring here is the same one the test above pins:
/// the crossing happens on the tick the queued damage lands, one tick
/// after the collision was detected (§5.1).
#[test]
fn the_bell_rings_exactly_once_when_the_loss_becomes_certain() {
    let mut sim = TickSystem::new();
    sim.add_ship(rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig {
            // The test's subject is the edge, not the damage model, so the
            // hull gets just enough health for ONE honest hit to cross it:
            // a cannonball at a square angle lands on the model's ~50-damage
            // arm (the plate halves it), which crosses 40 in one blow. The
            // raw `damage` field of a fired shell is not what lands — the
            // ballistics model prices the impact itself.
            max_health: 40.0,
            // A ship with no compartments has no bounds, so nothing could
            // ever hit it. One compartment centred on the origin gives
            // the collision pass something to find.
            compartments: vec![rfs_core::entity::CompartmentTemplate {
                name: "hull".into(),
                local_bounds: rfs_core::math::Bounds::new(
                    Vec3f::new(-20.0, -20.0, -20.0),
                    Vec3f::new(20.0, 20.0, 20.0),
                ),
                max_water_level: 100.0,
                pump_capacity: 5.0,
                connected_compartments: Vec::new(),
                bulkheads: Vec::new(),
                stations: Vec::new(),
            }],
            ..Default::default()
        },
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    ));

    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(500),
        // A different owner: `check_collisions` skips a projectile whose
        // owner is the ship it would hit.
        owner: EntityId::new(999),
        position: Vec3f::ZERO,
        prev_position: Vec3f::new(-30.0, 0.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        damage: 2000.0,
        ..shell(500)
    })
    .expect("the shell was accepted");

    let bell_rings = |events: &[GameEvent]| {
        events
            .iter()
            .filter(|event| matches!(event, GameEvent::ShipSinkingStarted { .. }))
            .count()
    };

    // First tick: collision detected, damage queued; the hull is intact.
    assert_eq!(
        bell_rings(&sim.tick().events),
        0,
        "the bell rang before the hull was even hurt"
    );

    // Second tick: the queued damage lands, health crosses zero, the flag
    // flips (through `apply_health_damage`, №191's guard) — one ring, once.
    assert_eq!(
        bell_rings(&sim.tick().events),
        1,
        "exactly one ring on the crossing edge"
    );

    // The drift: the wreck keeps sinking for ~30 s of ticks after the
    // edge; the event must not re-state what the state already carries.
    for tick in 3..=5 {
        assert_eq!(
            bell_rings(&sim.tick().events),
            0,
            "the edge fired again on drift tick {tick}"
        );
    }
}

/// The box a shell can hit and the boxes that can take damage are not the
/// same size, and the gap between them is wider than the distance at which
/// damage stops.
///
/// The test above passes because its shell starts *inside* the hull's
/// collision box, so the recorded hit point lands on the compartment and the
/// full damage is dealt. A shell fired from outside stops at the collision
/// box, which is nowhere near anything that can be damaged, and the falloff
/// returns zero. This runs the path a player actually takes.
#[test]
fn a_shell_fired_at_a_ship_from_outside_actually_damages_it() {
    let mut sim = TickSystem::new();
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig {
            max_health: 1000.0,
            // A compartment on the origin, which is 130 m from the hull's
            // collision box in x, 10 m in y and 130 m in z.
            compartments: vec![rfs_core::entity::CompartmentTemplate {
                name: "hull".into(),
                local_bounds: rfs_core::math::Bounds::new(
                    Vec3f::new(-20.0, -20.0, -20.0),
                    Vec3f::new(20.0, 20.0, 20.0),
                ),
                max_water_level: 100.0,
                pump_capacity: 5.0,
                connected_compartments: Vec::new(),
                bulkheads: Vec::new(),
                stations: Vec::new(),
            }],
            ..Default::default()
        },
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    let start_health = ship.health();
    sim.add_ship(ship);
    let ship = sim
        .get_ship(EntityId::new(1))
        .expect("the ship was not registered");

    // Outside the hull's collision box, which spans x in [-50, 50]. Fired
    // from y = 10 rather than y = 0: the waterline is at y = 0, and a shell
    // that starts there falls below it on the first tick and is then flown
    // by water drag, which stops it where it stands.
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(500),
        owner: EntityId::new(999),
        position: Vec3f::new(-400.0, 10.0, 0.0),
        prev_position: Vec3f::new(-400.0, 10.0, 0.0),
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        damage: 250.0,
        ..shell(500)
    })
    .expect("the shell was accepted");

    // Far enough ticks for a 250 m run at `FIXED_DT * 400` per tick, plus
    // the tick the queued damage lands on.
    let mut health = start_health;
    for _ in 0..60 {
        sim.tick();
        health = ship.health();
        if health < start_health {
            break;
        }
    }
    assert!(
        health < start_health,
        "a shell fired at the ship from 400 m dealt no damage at all: health {health} vs {start_health}"
    );
}

/// Bug №607, on the path a match actually runs: fire had no source at all.
/// `set_fire` was called only from tests, so `fire_intensity` stayed zero for
/// a whole match, `ExtinguishFire` acked a fire that never existed, and a
/// compartment could never actually burn. An explosive shell must light the
/// compartment its blast reached — and a second shell into a live fire must
/// not report a fresh start.
#[test]
fn an_explosive_hit_lights_the_compartment_the_blast_reached() {
    let mut sim = TickSystem::new();
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig {
            max_health: 1000.0,
            compartments: vec![rfs_core::entity::CompartmentTemplate {
                name: "hull".into(),
                local_bounds: rfs_core::math::Bounds::new(
                    Vec3f::new(-20.0, -20.0, -20.0),
                    Vec3f::new(20.0, 20.0, 20.0),
                ),
                max_water_level: 100.0,
                pump_capacity: 5.0,
                connected_compartments: Vec::new(),
                bulkheads: Vec::new(),
                stations: Vec::new(),
            }],
            ..Default::default()
        },
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    sim.add_ship(ship);
    let ship = sim
        .get_ship(EntityId::new(1))
        .expect("the ship was not registered");
    let compartment = *ship
        .get_state()
        .compartment_states
        .keys()
        .next()
        .expect("the fixture has no compartment, so this would prove nothing");
    assert_eq!(
        ship.get_state().compartment_states[&compartment].fire_intensity,
        0.0,
        "the fixture starts on fire"
    );

    let mut starts: Vec<(EntityId, f32)> = Vec::new();
    for shot in 0..2u64 {
        // A shell fired from outside the hull box (x in [-50, 50]) with a
        // live blast radius, i.e. one that starts a fire. y = 10 keeps it
        // above the waterline so water drag does not stop it short.
        sim.fire_projectile(Projectile {
            entity_id: EntityId::new(500 + shot),
            // A different owner: `check_collisions` skips a projectile whose
            // owner is the ship it would hit.
            owner: EntityId::new(999),
            position: Vec3f::new(-400.0, 10.0, 0.0),
            prev_position: Vec3f::new(-400.0, 10.0, 0.0),
            velocity: Vec3f::new(400.0, 0.0, 0.0),
            explosion_radius: 30.0,
            ..shell(500 + shot)
        })
        .expect("the shell was accepted");

        // ~27 ticks to cross 350 m at `FIXED_DT * 400`, plus the tick the
        // queued hit lands on.
        for _ in 0..40 {
            let result = sim.tick();
            starts.extend(result.events.iter().filter_map(|e| match e {
                GameEvent::FireStarted {
                    compartment,
                    intensity,
                } => Some((*compartment, *intensity)),
                _ => None,
            }));
        }
    }

    let fire = ship.get_state().compartment_states[&compartment].fire_intensity;
    assert!(
        fire > 0.0,
        "an explosive hit lit nothing: fire_intensity is {fire}"
    );
    assert_eq!(
        starts,
        vec![(compartment, FIRE_INTENSITY_ON_EXPLOSIVE_HIT)],
        "expected exactly one FireStarted for the lit compartment"
    );
}

/// The two constants that decide whether a shell can hurt a ship live in
/// different files and were never compared against each other: the hull box
/// a shell can hit (`ship/src/ship.rs`) and `DamageConfig::max_damage_radius`
/// (`damage/src/damage.rs`). With the reach smaller than the hull, every
/// shell struck the surface and did nothing at all, while every test that
/// fed `apply_damage_to_ship` a point inside the ship stayed green.
///
/// This asks the question directly: from any point of the hull a shell can
/// strike, is some compartment within the reach? Move either constant on
/// its own and this fails, which is the point — the two are one decision
/// that happens to be written in two places.
#[test]
fn every_part_of_the_default_hull_can_be_damaged() {
    let ship = Ship::new(
        rfs_ship::loader::create_default_frigate().into(),
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    let hull = ship.bounds();
    let lo = [hull.min.x, hull.min.y, hull.min.z];
    let hi = [hull.max.x, hull.max.y, hull.max.z];
    let reach = rfs_damage::damage::DamageConfig::default().max_damage_radius;
    let compartments = rfs_damage::damage::DamageTarget::compartment_hits(&ship);
    assert!(
        !compartments.is_empty(),
        "the default ship has no compartments, so this test would pass without checking anything"
    );

    let span = |a: f32, b: f32, t: f32| a + (b - a) * t;
    let mut unreachable: Vec<(Vec3f, f32)> = Vec::new();
    for axis in 0..3 {
        for side in 0..2 {
            for i in 0..9 {
                for j in 0..9 {
                    let mut p = [0.0f32; 3];
                    let (b, c) = ((axis + 1) % 3, (axis + 2) % 3);
                    p[b] = span(lo[b], hi[b], i as f32 / 8.0);
                    p[c] = span(lo[c], hi[c], j as f32 / 8.0);
                    p[axis] = if side == 0 { lo[axis] } else { hi[axis] };

                    let point = Vec3f::new(p[0], p[1], p[2]);
                    let nearest = compartments
                        .iter()
                        .map(|hit| distance_point_to_bounds(point, &hit.bounds))
                        .fold(f32::INFINITY, f32::min);
                    if nearest >= reach {
                        unreachable.push((point, nearest));
                    }
                }
            }
        }
    }

    assert!(
        unreachable.is_empty(),
        "{} of 486 points on the hull lie outside the damage reach of {reach} m; \
         the furthest compartment from any struck point is {:.1} m away",
        unreachable.len(),
        unreachable
            .iter()
            .map(|(_, nearest)| *nearest)
            .fold(0.0f32, f32::max)
    );
}

/// Bug №664: the live damage path models the hit instead of applying the
/// declared number.
///
/// A chain-shot round (declared damage 50, penetration 10) driven squarely
/// into the frigate's plate cannot punch through (10 « armor 50), so the
/// model's stopped branch halves the damage: the hull loses ~25 health,
/// not the raw 50. Impact angle 0 also means no ricochet, so the number is
/// independent of the penetration jitter.
#[test]
fn a_square_hit_stops_on_the_plate_and_halves_the_damage() {
    let mut sim = TickSystem::new();
    sim.add_ship(test_frigate(10));
    let hull = sim
        .get_ship(EntityId::new(10))
        .expect("the frigate sits in the sim");
    let bounds = hull.bounds();
    let center = bounds.center();
    // Spawn outside the +X face, straight at it: the swept segment crosses
    // the face head-on, so the collision normal is the face normal and the
    // incidence angle is zero.
    let spawn = Vec3f::new(bounds.max.x + 4.0, center.y, center.z);
    sim.fire_projectile(Projectile {
        position: spawn,
        prev_position: spawn,
        velocity: Vec3f::new(-200.0, 0.0, 0.0),
        projectile_type: ProjectileType::ChainShot,
        damage: 50.0,
        penetration: 10.0,
        ..shell(2)
    })
    .expect("the chain shot was accepted");

    // Tick 1 records the collision and prices the damage; tick 2 applies
    // it at the boundary (plan §5.1). The applied event carries the exact
    // modelled number, so the assertion is on the model, not on how the
    // damage graph later splits it across compartments.
    sim.tick();
    let applied = sim.tick();

    let hits: Vec<f32> = applied
        .events
        .iter()
        .filter_map(|e| match e {
            GameEvent::ShipHit { target, damage, .. } if *target == EntityId::new(10) => {
                Some(*damage)
            }
            _ => None,
        })
        .collect();
    assert_eq!(hits.len(), 1, "one collision, one hit priced: {hits:?}");
    assert!(
        (hits[0] - 25.0).abs() < 0.5,
        "a stopped plate must halve the damage, got {} (the raw path would land 50)",
        hits[0]
    );
    assert!(
        10000.0 - hull.health() > 0.5,
        "the modelled damage never reached the hull"
    );
}

/// Bug №664: the ricochet branch fires off shallow impacts.
///
/// The same chain shot skimming nearly parallel to the plate (|v·n| ≈ 0.32,
/// i.e. ~72° off the normal) is past the ricochet threshold (0.707 rad),
/// so the model keeps a quarter: ~12.5, not the raw 50 — and not the ~25
/// the square hit dealt.
#[test]
fn a_shallow_hit_ricochets_for_a_quarter() {
    let mut sim = TickSystem::new();
    sim.add_ship(test_frigate(10));
    let hull = sim
        .get_ship(EntityId::new(10))
        .expect("the frigate sits in the sim");
    let bounds = hull.bounds();
    let center = bounds.center();
    let half_x = (bounds.max.x - bounds.min.x) * 0.5;
    // Skim the +X face: mostly parallel drift (z), slight inward creep
    // (x). The contact point stays near the face middle in z, so the
    // dominant-axis normal is the face normal.
    let spawn = Vec3f::new(bounds.max.x + 0.8, center.y, center.z - 0.25 * half_x);
    sim.fire_projectile(Projectile {
        position: spawn,
        prev_position: spawn,
        velocity: Vec3f::new(-30.0, 0.0, 90.0),
        projectile_type: ProjectileType::ChainShot,
        damage: 50.0,
        penetration: 10.0,
        ..shell(2)
    })
    .expect("the chain shot was accepted");

    sim.tick();
    let applied = sim.tick();

    let hits: Vec<f32> = applied
        .events
        .iter()
        .filter_map(|e| match e {
            GameEvent::ShipHit { target, damage, .. } if *target == EntityId::new(10) => {
                Some(*damage)
            }
            _ => None,
        })
        .collect();
    assert_eq!(hits.len(), 1, "one collision, one hit priced: {hits:?}");
    assert!(
        (hits[0] - 12.5).abs() < 0.5,
        "a grazing hit must ricochet for a quarter, got {} (raw would be 50)",
        hits[0]
    );
    assert!(
        10000.0 - hull.health() > 0.5,
        "the modelled damage never reached the hull"
    );
}

/// Bug №664 (remainder): a ricochet is a shell that keeps going.
///
/// The same grazing chain shot as above, but on a rise (+3 m/s in y) so
/// the impact lands on the freeboard — OVER the waterline. This matters:
/// gravity drops the flat shot's impact point to y ≈ −0.009, just under
/// the surface, and the water integrator then honestly drowns the bounce
/// (water drag stops the reflected shell in the same tick). The mechanic
/// is tested where it is visible: the hit is still priced once (~12.5),
/// and the shell stays in the world, reflected off the plate and with its
/// bounce count bumped. The reflected velocity points OUT of the hull
/// face (the inbound creep was in -X, so the bounce flips that). The old
/// model treated a graze as hit-and-vanish, where nothing would remain in
/// flight.
#[test]
fn a_ricochet_reflects_the_shell_rather_than_vanishing() {
    let mut sim = TickSystem::new();
    sim.add_ship(test_frigate(10));
    let hull = sim
        .get_ship(EntityId::new(10))
        .expect("the frigate sits in the sim");
    let bounds = hull.bounds();
    let center = bounds.center();
    let half_x = (bounds.max.x - bounds.min.x) * 0.5;
    let spawn = Vec3f::new(bounds.max.x + 0.8, center.y, center.z - 0.25 * half_x);
    sim.fire_projectile(Projectile {
        position: spawn,
        prev_position: spawn,
        velocity: Vec3f::new(-30.0, 3.0, 90.0),
        projectile_type: ProjectileType::ChainShot,
        damage: 50.0,
        penetration: 10.0,
        ..shell(2)
    })
    .expect("the chain shot was accepted");

    sim.tick();
    let applied = sim.tick();

    let hits: Vec<f32> = applied
        .events
        .iter()
        .filter_map(|e| match e {
            GameEvent::ShipHit { target, damage, .. } if *target == EntityId::new(10) => {
                Some(*damage)
            }
            _ => None,
        })
        .collect();
    assert_eq!(hits.len(), 1, "one collision, one hit priced: {hits:?}");
    assert!(
        (hits[0] - 12.5).abs() < 0.5,
        "the grazing pricing is unchanged by the bounce: {hits:?}"
    );

    let live = sim.get_active_projectiles();
    assert_eq!(
        live.len(),
        1,
        "a ricochet keeps the shell in flight, it does not vanish"
    );
    assert_eq!(
        live[0].ricochet_count, 1,
        "the bounce must be counted on the shell itself"
    );
    assert!(
        live[0].velocity.x > 0.0,
        "the bounce must push the shell back OFF the +X face, got vx {} (inbound was -30)",
        live[0].velocity.x
    );
    assert!(
        live[0].position.x > bounds.max.x,
        "the shell must rest outside the plate it was ejected from, x {}",
        live[0].position.x
    );

    // And it flies on without re-colliding with the hull it just left.
    sim.tick();
    assert_eq!(
        sim.get_active_projectiles().len(),
        1,
        "a bounced shell must not immediately collide again"
    );
}

/// Bug №664 (remainder): the config caps the bounces, not just the math.
///
/// The same graze with `max_ricochets: 0`: no bounce budget means no
/// reflection — the shell is spent where it struck, which is the original
/// hit-and-vanish behaviour. A cap that was written but never read would
/// not make this difference.
#[test]
fn the_ricochet_budget_caps_the_bounces() {
    let mut sim = TickSystem::with_ballistics(BallisticsConfig {
        max_ricochets: 0,
        ..BallisticsConfig::default()
    });
    sim.add_ship(test_frigate(10));
    let hull = sim
        .get_ship(EntityId::new(10))
        .expect("the frigate sits in the sim");
    let bounds = hull.bounds();
    let center = bounds.center();
    let half_x = (bounds.max.x - bounds.min.x) * 0.5;
    let spawn = Vec3f::new(bounds.max.x + 0.8, center.y, center.z - 0.25 * half_x);
    sim.fire_projectile(Projectile {
        position: spawn,
        prev_position: spawn,
        velocity: Vec3f::new(-30.0, 0.0, 90.0),
        projectile_type: ProjectileType::ChainShot,
        damage: 50.0,
        penetration: 10.0,
        ..shell(2)
    })
    .expect("the chain shot was accepted");

    sim.tick();
    let applied = sim.tick();

    let hits: Vec<f32> = applied
        .events
        .iter()
        .filter_map(|e| match e {
            GameEvent::ShipHit { target, damage, .. } if *target == EntityId::new(10) => {
                Some(*damage)
            }
            _ => None,
        })
        .collect();
    assert_eq!(hits.len(), 1, "the hit is still priced: {hits:?}");
    assert!(
        10000.0 - hull.health() > 0.5,
        "the modelled damage never reached the hull"
    );
    assert!(
        sim.get_active_projectiles().is_empty(),
        "a zero bounce budget must spend the shell at the impact point"
    );
}
