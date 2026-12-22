//! Hull integration, world bounds and the ship table's lifecycle.

use super::*;

use rfs_core::math::Transform;
use rfs_ship::ship::ShipState;

/// Starts one ship at a position and runs a single tick, returning where it
/// ended up. The same ship, the same tick, with and without a world.
fn ship_after_one_tick(
    world: Option<crate::map::WorldMap>,
    position: Vec3f,
    velocity: Vec3f,
) -> ShipState {
    let mut sim = TickSystem::new();
    if let Some(map) = world {
        sim.set_world(map).expect("the test world is not valid");
    }
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    let mut state = ship.get_state();
    state.transform.position = position;
    state.velocity = velocity;
    ship.apply_state(state);
    sim.add_ship(ship);
    sim.tick();
    sim.get_ship(EntityId::new(1))
        .expect("ship registered")
        .get_state()
}

/// Bug №743: the physics config a tick actually sails a ship with is the
/// class bridge (`from_ship_config`), applied at `add_ship` — the same
/// constructor every real spawn takes. Sailed through the tick loop, the
/// hull's pose stays the authority: an idle ship at the fleet spawn holds
/// it (weight balances buoyancy there by construction), instead of
/// rocketing up or sinking away like the pre-cutover unpowered physics
/// would have.
fn idle_ship_at_spawn() -> (TickSystem, ShipState) {
    let mut sim = TickSystem::new();
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    let spawn = ship.get_state();
    sim.add_ship(ship);
    for _ in 0..90 {
        sim.tick();
    }
    (sim, spawn)
}

/// Stage II / 5.2: a stale generated handle that collides with a live raw
/// id in the low bits must not remove the live ship's component rows.
#[test]
fn a_stale_ship_handle_cannot_retire_a_live_ship() {
    let sim = TickSystem::new();
    let live = EntityId::new(9);
    sim.add_ship(rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        live,
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    ));
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(600),
        owner: live,
        ..shell(600)
    })
    .expect("the owned shell was accepted");

    let stale = EntityId::from_parts(live.index(), 1);
    assert_ne!(stale, live, "the stale handle lost its generation");
    sim.retire_ship(stale);

    assert!(
        sim.get_ship(live).is_some(),
        "the stale handle killed the hull"
    );
    assert!(
        sim.ship_physics.read().get(live).is_some(),
        "the stale handle killed its physics"
    );
    assert_eq!(
        sim.get_active_projectiles().len(),
        1,
        "a live shell was lost"
    );
}

/// A ship placed outside the world has to be brought back in. The velocity
/// half matters as much: a ship whose position is corrected while it keeps
/// its outward speed sits against the face at full throttle, which reads as
/// a collision bug rather than as a boundary.
#[test]
fn a_ship_outside_the_world_is_pulled_back_and_its_outward_speed_is_gone() {
    let after = ship_after_one_tick(
        Some(test_world()),
        Vec3f::new(5000.0, 0.0, 0.0),
        Vec3f::new(120.0, 0.0, 0.0),
    );
    assert!(
        after.transform.position.x < 1000.0,
        "the ship is still outside the world at {:?}",
        after.transform.position
    );
    assert!(
        after.velocity.x <= 0.0,
        "the ship still carries outward speed: {}",
        after.velocity.x
    );
}

/// Loading a map must not change anything for a ship already inside it.
///
/// Written as a comparison against the same tick with no world rather than
/// against a literal position: a ship moves under its own physics every
/// tick, so "the position equals what I set" would be false whether or not
/// the boundary touched it. The only difference between the two runs is the
/// map, so any difference in the outcome is the map's doing.
///
/// Bug №308: the world is now solid for ships too, so the ship has to start
/// clear of the test world's structure — a hull inside a rock is pushed out
/// (that is the point of the new contact pass), and this test is about the
/// BOUNDARY, not about the rock.
/// The world holds a ship by its CENTRE, and a hull may cross the face.
///
/// Bug №308: the record noticed that the boundary kept the ship by its
/// centre only, so a hull 300 m long could sit half out of the world and
/// still count as inside. The model is now a decision, not an accident:
/// the world holds the CENTRE, the hull may cross the face. Telling
/// "leaning against the world" from "half out of it" needs a contact model
/// (the same one the hull-to-hull and hull-to-structure contacts still do
/// not have), and choosing it is the owner's call — so this test pins the
/// decision instead of hiding it.
#[test]
fn the_world_holds_the_ship_by_its_centre_and_the_hull_may_cross_the_face() {
    // The test world spans ±1000 and a hull is 300 m long, so a centre at
    // 990 already puts the stern outside.
    let after = ship_after_one_tick(
        Some(test_world()),
        Vec3f::new(990.0, 0.0, 0.0),
        Vec3f::new(0.0, 0.0, 0.0),
    );
    assert!(
        after.transform.position.x > 900.0,
        "the centre must not be dragged in: {:?}",
        after.transform.position
    );
}

#[test]
fn a_ship_inside_the_world_is_left_alone() {
    let start = Vec3f::new(10.0, 100.0, 30.0);
    let velocity = Vec3f::new(35.0, 0.0, 0.0);
    let with_world = ship_after_one_tick(Some(test_world()), start, velocity);
    let without_world = ship_after_one_tick(None, start, velocity);

    assert_eq!(
        with_world.transform.position, without_world.transform.position,
        "the world moved a ship that was inside it"
    );
    assert_eq!(
        with_world.velocity, without_world.velocity,
        "the world changed the speed of a ship that was inside it"
    );
}

#[test]
fn an_idle_ship_holds_its_spawn_pose() {
    let (sim, spawn) = idle_ship_at_spawn();
    let after = sim
        .get_ship(EntityId::new(1))
        .expect("ship registered")
        .get_state();

    let drift = after.transform.position - spawn.transform.position;
    assert!(
        drift.length() < 2.0,
        "an idle ship must hold its spawn pose, drifted to {:?}",
        after.transform.position
    );
    assert!(
        after.velocity.length() < 5.0,
        "an idle ship must not sail itself, velocity {:?}",
        after.velocity
    );
}

/// Scan finding: the sinking clock lowers the hull, and the integrator's
/// write-back then floated it back to the waterline, so the wreck hovered
/// (probe: y ≈ -0.03 after 10 s instead of ≈ -1.0). A sinking hull must
/// keep descending through the merge.
#[test]
fn a_sinking_hull_keeps_descending_through_the_integrator() {
    let mut sim = TickSystem::new();
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    let mut state = ship.get_state();
    state.health = 0.0;
    ship.apply_state(state);
    sim.add_ship(ship);

    // The sink clock runs 30 s; 10 s is well inside it and would be one
    // metre of descent at the model's 0.1 m/s.
    for _ in 0..300 {
        sim.tick();
    }
    let after = sim
        .get_ship(EntityId::new(1))
        .expect("the wreck is still in the water")
        .get_state();
    assert!(after.is_sinking, "the hull never started sinking");
    assert!(
        after.transform.position.y < -0.5,
        "the integrator floated the wreck back up: y = {}",
        after.transform.position.y
    );
}

/// Bug №743: the helm reaches the integrator and the integrator's pose
/// reaches back. The write-back (`install_hull_motion`) is what makes the
/// motion visible on the ship record; a throttle with no plumbing must
/// leave the hull at its spawn, and this is the test that goes red when
/// either half of that path is lost.
#[test]
fn a_throttled_ship_builds_way_forward() {
    let mut sim = TickSystem::new();
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    ship.set_throttle(1.0);
    sim.add_ship(ship);
    for _ in 0..90 {
        sim.tick();
    }
    let after = sim
        .get_ship(EntityId::new(1))
        .expect("ship registered")
        .get_state();

    // The default pose faces FORWARD = +Z, so the way made is +Z. The
    // magnitudes are not calibrated yet, so the test is qualitative: it
    // must hold its line (no sideways wander) and move well beyond a
    // drift.
    // Calibrated hull: 0.5 m/s² for 3 s is ≈1 m after drag; the old
    // threshold of 2.0 belonged to the arcade acceleration.
    assert!(
        after.transform.position.z > 1.0,
        "full throttle for 90 ticks made no way: z = {}",
        after.transform.position.z
    );
    assert!(
        after.transform.position.x.abs() < 5.0,
        "a straight run must not wander sideways: x = {}",
        after.transform.position.x
    );
    assert!(
        after.speed > 0.5,
        "the derived speed must reflect the run: {}",
        after.speed
    );
}

/// Stage III / 6.1: a station that is dead in `ShipState` must reach the
/// motion integrator through the tick's hull seed. The component tests
/// prove both ends; this one proves the pipe between them.
#[test]
fn a_destroyed_engine_reaches_the_hull_integrator() {
    let ship_config = || rfs_ship::ship::ShipConfig {
        max_health: 10000.0,
        stations: vec![rfs_core::entity::StationTemplate {
            name: "engine".to_string(),
            station_type: rfs_core::packet::StationType::Engine,
            compartment_name: "engine_room".to_string(),
            local_transform: Transform::IDENTITY,
            max_health: 500.0,
            max_ammo: 0,
            default_ammo_type: 0,
            cooldown: 1.0,
            yaw_range: (-90.0, 90.0),
            pitch_range: (-30.0, 30.0),
        }],
        ..Default::default()
    };

    let run = |destroy_engine: bool| {
        let mut sim = TickSystem::new();
        let ship = rfs_ship::ship::Ship::new(
            ship_config(),
            EntityId::new(1),
            std::sync::Arc::new(rfs_damage::DamageSystem::new()),
        );
        if destroy_engine {
            let mut state = ship.get_state();
            for station in state.station_states.values_mut() {
                station.health = 0.0;
                station.is_operational = false;
            }
            ship.apply_state(state);
        }
        ship.set_throttle(1.0);
        sim.add_ship(ship);
        for _ in 0..60 {
            sim.tick();
        }
        sim.get_ship(EntityId::new(1))
            .expect("ship registered")
            .get_state()
            .speed
    };

    let intact = run(false);
    let damaged = run(true);
    // Calibrated: 0.5 m/s² over 2 s, minus drag.
    assert!(intact > 0.5, "the intact ship never built way: {intact}");
    assert!(
        damaged < intact * 0.75,
        "the dead engine still made full speed: {damaged} vs {intact}"
    );
}

/// Stage III / 6.2: the component test proves the physics can use a water
/// load; this one proves the live tick actually delivers it. A full hold
/// must sink the hull deeper through the same path a real breach takes —
/// `Ship::update` -> hull seed -> `ShipPhysics`.
#[test]
fn a_flooded_hold_reaches_the_hull_integrator() {
    let ship_config = || rfs_ship::ship::ShipConfig {
        max_health: 10000.0,
        compartments: vec![rfs_core::entity::CompartmentTemplate {
            name: "hold".to_string(),
            local_bounds: rfs_core::math::Bounds::new(
                Vec3f::new(-10.0, -4.0, -20.0),
                Vec3f::new(10.0, 0.0, 20.0),
            ),
            max_water_level: 200.0,
            pump_capacity: 0.0,
            connected_compartments: Vec::new(),
            bulkheads: Vec::new(),
            stations: Vec::new(),
        }],
        ..Default::default()
    };

    let settle_height = |flood: bool| {
        let mut sim = TickSystem::new();
        let ship = rfs_ship::ship::Ship::new(
            ship_config(),
            EntityId::new(1),
            std::sync::Arc::new(rfs_damage::DamageSystem::new()),
        );
        if flood {
            let mut state = ship.get_state();
            for compartment in state.compartment_states.values_mut() {
                compartment.water_level = 200.0;
            }
            ship.apply_state(state);
        }
        sim.add_ship(ship);
        for _ in 0..600 {
            sim.tick();
        }
        let mut summed = 0.0;
        for _ in 0..120 {
            sim.tick();
            summed += sim
                .get_ship(EntityId::new(1))
                .expect("ship registered")
                .get_state()
                .transform
                .position
                .y;
        }
        summed / 120.0
    };

    let dry = settle_height(false);
    let flooded = settle_height(true);
    assert!(
        flooded < dry - 0.5,
        "a full hold did not sink the hull on the live tick: {flooded} vs {dry}"
    );
}

/// Bug №743: steering is a real rotation about +Y now, projected back into
/// `heading` by `yaw_heading`. The rudder needs flow to bite (speed above
/// 1 m/s), so the run starts throttled; and the two helm positions must
/// turn OPPOSITE ways — a sign error that always turned the same way
/// would otherwise pass.
#[test]
fn the_rudder_turns_the_heading() {
    let run = |rudder: f32| {
        let mut sim = TickSystem::new();
        let ship = rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig::default(),
            EntityId::new(1),
            std::sync::Arc::new(rfs_damage::DamageSystem::new()),
        );
        ship.set_throttle(1.0);
        ship.set_rudder(rudder);
        sim.add_ship(ship);
        // Long enough for the calibrated hull to pass the rudder's 1 m/s
        // flow threshold with way to spare: at 0.5 m/s² the old 90 ticks
        // (3 s) left it barely moving and the rudder never bit.
        for _ in 0..240 {
            sim.tick();
        }
        sim.get_ship(EntityId::new(1))
            .expect("ship registered")
            .get_state()
    };
    let hard_to_port = run(1.0);
    let hard_to_starboard = run(-1.0);

    assert!(
        hard_to_port.heading.abs() > 0.05,
        "240 ticks under full rudder must turn the heading, got {}",
        hard_to_port.heading
    );
    assert!(
        hard_to_starboard.heading * hard_to_port.heading < 0.0,
        "the two helm positions must turn opposite ways: {} and {}",
        hard_to_starboard.heading,
        hard_to_port.heading
    );
}

/// Regression: the ship record's `rudder_angle` is clamped by the hull's
/// `turn_rate` (ship crate), not to a −1..1 factor, while the integrator takes
/// a factor. Passing it through unnormalized gave a slow hull only a fraction
/// of its helm and saturated a nimble one. Half turn rate, half rudder must
/// reach half of the integrator's maximum helm.
#[test]
fn the_rudder_factor_is_normalized_by_turn_rate() {
    let mut sim = TickSystem::new();
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig {
            turn_rate: 0.5,
            ..rfs_ship::ship::ShipConfig::default()
        },
        EntityId::new(1),
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    // Half of this hull's ±0.5 limit.
    ship.set_rudder(0.25);
    sim.add_ship(ship);
    sim.tick();

    let physics = sim.ship_physics.read();
    let state = physics
        .get(EntityId::new(1))
        .expect("the ship has a physics record")
        .get_state();
    let expected = 0.5 * crate::physics::ShipPhysicsConfig::default().max_rudder_angle;
    assert!(
        (state.rudder_angle - expected).abs() < 1e-4,
        "rudder angle = {} (expected {expected})",
        state.rudder_angle
    );
}

/// A map that fails validation must never reach the tick. `set_world` is the
/// only way in, so this is the test that the door is actually shut.
///
/// The inverted box is built with a struct literal, not with `Bounds::new`:
/// `new` sorts a reversed pair into order, so a "broken" map assembled
/// through it is silently repaired and validation has nothing left to
/// catch. Deserialisation goes the other way — straight into the fields —
/// which is why an authored file can produce an invalid map and a
/// hand-built one cannot.
#[test]
fn an_invalid_map_is_refused_at_the_door() {
    let sim = TickSystem::new();
    let mut broken = test_world();
    broken.obstacles[0].bounds = rfs_core::math::Bounds {
        min: Vec3f::new(5.0, 10.0, -10.0),
        max: Vec3f::new(25.0, -10.0, 10.0),
    };
    assert!(
        sim.set_world(broken).is_err(),
        "an inverted rock was accepted"
    );
    assert!(sim.world().is_none(), "a refused map was installed anyway");
}

/// Stage II: one removal path owns the hull, its physics entry, every shell
/// it fired and every queued hit those shells produced. The old manual
/// removal dropped only the first two, leaving zombies in the world and
/// damage from a ship that no longer existed.
#[test]
fn retiring_a_ship_removes_its_shells_and_their_pending_damage() {
    let sim = TickSystem::new();
    let dead = EntityId::new(9);
    let stranger = EntityId::new(999);
    sim.add_ship(rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        dead,
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    ));
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(600),
        owner: dead,
        ..shell(600)
    })
    .expect("the owned shell was accepted");
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(601),
        owner: stranger,
        ..shell(601)
    })
    .expect("the unrelated shell was accepted");

    let pending = |target, source| PendingDamage {
        target,
        source,
        damage: 10.0,
        penetration: 5.0,
        position: Vec3f::ZERO,
        normal: Vec3f::new(1.0, 0.0, 0.0),
        incendiary: false,
        ricochet_bounce: None,
    };
    {
        let mut queue = sim.pending_damage.write();
        queue.push(pending(dead, DamageSource::Projectile(EntityId::new(600))));
        queue.push(pending(dead, DamageSource::Ram(dead)));
        queue.push(pending(
            EntityId::new(77),
            DamageSource::Projectile(EntityId::new(600)),
        ));
        queue.push(pending(
            EntityId::new(77),
            DamageSource::Projectile(EntityId::new(601)),
        ));
    }

    sim.retire_ship(dead);

    assert!(sim.get_ship(dead).is_none(), "the hull survived");
    assert!(
        sim.ship_physics.read().get(dead).is_none(),
        "the hull's physics survived"
    );
    let mut ids: Vec<u64> = sim
        .get_active_projectiles()
        .iter()
        .map(|projectile| projectile.entity_id.0)
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![601], "a shell outlived its owner: {ids:?}");
    let queue = sim.pending_damage.read();
    assert_eq!(queue.len(), 1, "stale damage survived: {queue:?}");
    assert_eq!(
        queue[0].source,
        DamageSource::Projectile(EntityId::new(601))
    );
}

/// The sinking path must call the same utility: setting `has_sunk` is the
/// shortest honest way to trigger that exact branch. This catches a future
/// "optimisation" that puts the manual two-store removal back.
#[test]
fn a_sunk_ship_takes_its_live_shells_with_it() {
    let mut sim = TickSystem::new();
    let dead = EntityId::new(9);
    let ship = rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        dead,
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    );
    let mut state = ship.get_state();
    state.has_sunk = true;
    ship.apply_state(state);
    sim.add_ship(ship);
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(602),
        owner: dead,
        ..shell(602)
    })
    .expect("the owned shell was accepted");
    sim.fire_projectile(Projectile {
        entity_id: EntityId::new(603),
        owner: EntityId::new(999),
        ..shell(603)
    })
    .expect("the unrelated shell was accepted");

    let result = sim.tick();

    assert!(
        result
            .events
            .iter()
            .any(|event| matches!(event, GameEvent::ShipSunk { ship, .. } if *ship == dead)),
        "the sunk hull was not reported: {:?}",
        result.events
    );
    assert!(sim.get_ship(dead).is_none(), "the wreck was not despawned");
    let mut ids: Vec<u64> = sim
        .get_active_projectiles()
        .iter()
        .map(|projectile| projectile.entity_id.0)
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![603], "the dead ship's shell kept flying: {ids:?}");
}

/// Stage II: publication order is part of the result. Inserting hulls in
/// a deliberately non-sorted order must not leak `HashMap` order into what
/// every client sees on the wire.
#[test]
fn ship_updates_are_published_in_entity_id_order() {
    let mut sim = TickSystem::new();
    for id in [3, 1, 2] {
        sim.add_ship(rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig::default(),
            EntityId::new(id),
            std::sync::Arc::new(rfs_damage::DamageSystem::new()),
        ));
    }

    let result = sim.tick();
    let ids: Vec<u64> = result
        .ship_updates
        .iter()
        .map(|update| update.entity_id.0)
        .collect();
    assert_eq!(
        ids,
        vec![1, 2, 3],
        "publication followed hash order: {ids:?}"
    );
}

/// Stage II: every pass that touches more than one hull walks this view.
/// Sorting the final publication alone would hide a hash-order-dependent
/// contact resolution; the view itself is the contract.
#[test]
fn the_world_view_is_sorted_by_entity_id() {
    let sim = TickSystem::new();
    for id in [9, 3, 12, 1, 7, 5, 11, 2, 8, 4, 10, 6] {
        sim.add_ship(rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig::default(),
            EntityId::new(id),
            std::sync::Arc::new(rfs_damage::DamageSystem::new()),
        ));
    }
    let ids: Vec<u64> = sim
        .ordered_ships()
        .iter()
        .map(|ship| ship.entity_id().0)
        .collect();
    assert_eq!(
        ids,
        (1..=12).collect::<Vec<_>>(),
        "the world view followed HashMap order: {ids:?}"
    );
}

/// Stage II: retiring a ship releases its shells' identities in entity-id
/// order. The registry's free list is LIFO, so the next three spawns must
/// hand back slots 2, 1, 0 on every run, whatever the hash seed was. The
/// shells are FIRED out of order so this test fails if despawn ever falls
/// back to the table's insertion order.
#[test]
fn retiring_a_ship_recycles_shell_slots_in_deterministic_order() {
    let sim = TickSystem::new();
    let ship = EntityId::new(1);
    sim.add_ship(rfs_ship::ship::Ship::new(
        rfs_ship::ship::ShipConfig::default(),
        ship,
        std::sync::Arc::new(rfs_damage::DamageSystem::new()),
    ));
    let shells: Vec<EntityId> = (0..3).map(|_| sim.registry.write().spawn()).collect();
    for slot in [2usize, 0, 1] {
        sim.fire_projectile(Projectile {
            entity_id: shells[slot],
            owner: ship,
            ..shell(999)
        })
        .expect("the owned shell was accepted");
    }

    sim.retire_ship(ship);

    assert!(
        sim.get_active_projectiles().is_empty(),
        "the dead ship's shells survived"
    );
    assert!(
        shells.iter().all(|id| !sim.registry.read().is_alive(*id)),
        "a shell identity outlived its table row"
    );
    let recycled: Vec<u32> = (0..3)
        .map(|_| sim.registry.write().spawn().index())
        .collect();
    assert_eq!(
        recycled,
        vec![2, 1, 0],
        "despawn order leaked into the registry free list"
    );
}
