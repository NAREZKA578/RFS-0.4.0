//! Bug №308 and the design note's ramming: what a hull contact does.
//!
//! The note is specific: "a heavy fast destroyer rams a light frigate
//! devastatingly and barely notices the hit itself", and the damage has to be
//! the same compartment graph a shell uses — a different SOURCE, not a new
//! damage system.

use super::*;

use rfs_core::math::Bounds;
use rfs_damage::damage::DamageSystem;
use rfs_ship::ship::{Ship, ShipConfig};

const HEAVY: f32 = 2_000_000.0;
const LIGHT: f32 = 200_000.0;

fn ship(id: u64, mass: f32, position: Vec3f, velocity: Vec3f) -> Ship {
    let config = ShipConfig {
        mass,
        ..ShipConfig::default()
    };
    let ship = Ship::new(config, EntityId::new(id), Arc::new(DamageSystem::new()));
    let mut state = ship.get_state();
    state.transform.position = position;
    state.velocity = velocity;
    ship.apply_state(state);
    ship
}

/// Two hulls on a closing course, one tick of contact, and the tick that
/// lands the damage.
///
/// The hulls start nose to nose: a ship's box is 50×30×150 around its
/// centre, so at ±40 along X they already overlap and the contact
/// happens in the first tick.
fn ram(heavy_mass: f32, light_mass: f32, speed: f32) -> TickSystem {
    let mut sim = TickSystem::new();
    let heavy = ship(
        1,
        heavy_mass,
        Vec3f::new(-40.0, 0.0, 0.0),
        Vec3f::new(speed, 0.0, 0.0),
    );
    let light = ship(
        2,
        light_mass,
        Vec3f::new(40.0, 0.0, 0.0),
        Vec3f::new(-speed, 0.0, 0.0),
    );
    sim.add_ship(heavy);
    sim.add_ship(light);
    sim.tick();
    sim.tick();
    sim
}

#[test]
fn a_ram_damages_the_light_ship_far_more_than_the_heavy_one() {
    let sim = ram(HEAVY, LIGHT, 12.0);
    let heavy_health = sim.get_ship(EntityId::new(1)).unwrap().get_state().health;
    let light_health = sim.get_ship(EntityId::new(2)).unwrap().get_state().health;

    let heavy_loss = ShipConfig::default().max_health - heavy_health;
    let light_loss = ShipConfig::default().max_health - light_health;
    assert!(
        light_loss > heavy_loss * 5.0,
        "the heavy ship must barely notice the hit: it lost {heavy_loss}, the light one {light_loss}"
    );
    assert!(
        light_loss > 0.0,
        "a ram at 12 m/s must actually hurt the ship it hits"
    );
}

/// One moving hull into one standing hull: the tick of contact and the
/// tick that lands its damage. Returns what each hull lost and the
/// (rammer, target) pairs of the ShipRam events of the landing tick.
///
/// The hulls start overlapping along X, so the contact normal is +X and
/// the standing hull is the target.
fn ram_into_standing(
    mover_mass: f32,
    standing_mass: f32,
    speed: f32,
) -> (f32, f32, Vec<(EntityId, EntityId)>) {
    let mut sim = TickSystem::new();
    let mover = ship(
        1,
        mover_mass,
        Vec3f::new(-40.0, 0.0, 0.0),
        Vec3f::new(speed, 0.0, 0.0),
    );
    let standing = ship(2, standing_mass, Vec3f::new(40.0, 0.0, 0.0), Vec3f::ZERO);
    sim.add_ship(mover);
    sim.add_ship(standing);
    sim.tick();
    let landed = sim.tick();
    let max = ShipConfig::default().max_health;
    let loss = |id: u64| max - sim.get_ship(EntityId::new(id)).unwrap().get_state().health;
    let rams = landed
        .events
        .iter()
        .filter_map(|event| match event {
            GameEvent::ShipRam { rammer, target, .. } => Some((*rammer, *target)),
            _ => None,
        })
        .collect();
    (loss(1), loss(2), rams)
}

/// Regression: a standing hull is still hit.
///
/// The old arithmetic priced each hull from its OWN normal speed, so a
/// target standing still had none: it took no damage, the hull that
/// rammed it took all of it, and the ShipRam event named the standing
/// hull as the rammer.
#[test]
fn a_moving_hull_into_a_standing_one_hurts_the_standing_one() {
    let (mover_loss, standing_loss, rams) = ram_into_standing(HEAVY, LIGHT, 12.0);
    assert!(
        standing_loss > 0.0,
        "the standing target took no damage at all"
    );
    assert!(
        mover_loss > 0.0,
        "the ramming hull must also lose way in the contact"
    );
    assert!(
        mover_loss < standing_loss,
        "the heavy rammer lost {mover_loss}, the light target {standing_loss}"
    );
    assert_eq!(
        rams,
        vec![(EntityId::new(1), EntityId::new(2))],
        "the moving hull is the rammer; the standing one can only be the target: {rams:?}"
    );
}

/// The mass asymmetry is the same whichever hull moves: the light one is
/// hurt far more, even when it is the one that ran in.
#[test]
fn a_light_hull_ramming_a_heavy_one_is_hurt_more_than_the_heavy_one() {
    let (mover_loss, standing_loss, _) = ram_into_standing(LIGHT, HEAVY, 12.0);
    assert!(
        standing_loss > 0.0,
        "the standing heavy hull took no damage"
    );
    assert!(
        mover_loss > standing_loss,
        "the light rammer lost {mover_loss}, the heavy target {standing_loss}"
    );
}

#[test]
fn a_heavy_hull_ramming_a_light_one_devastates_the_light_one() {
    let (mover_loss, standing_loss, _) = ram_into_standing(HEAVY, LIGHT, 12.0);
    assert!(
        standing_loss > mover_loss * 5.0,
        "the heavy rammer lost {mover_loss}, the light target {standing_loss}"
    );
}

/// Equal hulls meeting head-on: equal damage on both sides, and the pair
/// ends up not closing any more. The second half is the "no bounce, no
/// half-measure" check: the old arithmetic took only half the closing
/// speed from each equal hull, so they kept approaching.
#[test]
fn equal_hulls_meeting_head_on_are_hurt_equally_and_stop_closing() {
    let sim = ram(LIGHT, LIGHT, 12.0);
    let a = sim.get_ship(EntityId::new(1)).unwrap().get_state();
    let b = sim.get_ship(EntityId::new(2)).unwrap().get_state();
    let max = ShipConfig::default().max_health;
    let loss_a = max - a.health;
    let loss_b = max - b.health;
    assert!(
        loss_a > 0.0 && loss_b > 0.0,
        "both hulls must be hurt: {loss_a} vs {loss_b}"
    );
    assert!(
        (loss_a - loss_b).abs() < 0.01,
        "equal hulls must be hurt equally: {loss_a} vs {loss_b}"
    );
    let closing = (a.velocity - b.velocity).dot(Vec3f::new(1.0, 0.0, 0.0));
    assert!(
        closing <= 0.0,
        "the hulls are still closing after the ram, closing={closing}"
    );
    assert!(
        closing > -1.0,
        "the hulls bounced apart instead of losing their way, closing={closing}"
    );
}

#[test]
fn a_ram_is_reported_as_a_ram_and_not_as_a_shell_hit() {
    let mut sim = TickSystem::new();
    let heavy = ship(
        1,
        HEAVY,
        Vec3f::new(-40.0, 0.0, 0.0),
        Vec3f::new(12.0, 0.0, 0.0),
    );
    let light = ship(
        2,
        LIGHT,
        Vec3f::new(40.0, 0.0, 0.0),
        Vec3f::new(-12.0, 0.0, 0.0),
    );
    sim.add_ship(heavy);
    sim.add_ship(light);
    let first = sim.tick();
    let second = sim.tick();

    let rams: Vec<&GameEvent> = second
        .events
        .iter()
        .filter(|e| matches!(e, GameEvent::ShipRam { .. }))
        .collect();
    assert!(
        !rams.is_empty(),
        "the ram must be reported; events were {:?}",
        second.events
    );
    assert!(
        first
            .events
            .iter()
            .all(|e| !matches!(e, GameEvent::ShipRam { .. })),
        "the damage lands on the next tick, not in the contact tick"
    );
}

#[test]
fn the_ramming_ships_do_not_pass_through_each_other() {
    let mut sim = TickSystem::new();
    let heavy = ship(
        1,
        HEAVY,
        Vec3f::new(-40.0, 0.0, 0.0),
        Vec3f::new(40.0, 0.0, 0.0),
    );
    let light = ship(
        2,
        LIGHT,
        Vec3f::new(40.0, 0.0, 0.0),
        Vec3f::new(-40.0, 0.0, 0.0),
    );
    sim.add_ship(heavy);
    sim.add_ship(light);
    for _ in 0..5 {
        sim.tick();
    }
    let a = sim.get_ship(EntityId::new(1)).unwrap().get_state();
    let b = sim.get_ship(EntityId::new(2)).unwrap().get_state();
    let gap = b.transform.position.x - a.transform.position.x;
    assert!(
        gap > 0.0,
        "the hulls must not end up on the wrong sides of each other, gap={gap}"
    );
}

/// Owner decision (2026-10-21): the loss of speed depends on the angle of
/// the contact — a head-on ram takes the way away, a glancing blow barely
/// touches it. No bounce, no grip.
#[test]
fn a_glancing_ram_costs_little_way_and_a_head_on_ram_costs_a_lot() {
    let glancing = ram_speed_loss(75.0);
    let head_on = ram_speed_loss(0.0);
    assert!(
        head_on > glancing * 3.0,
        "a head-on ram must cost far more way than a glancing one: {head_on} vs {glancing}"
    );
    // A sanity bound, not the contract: the ratio above is what the owner
    // decided. The calibrated inertia leaves a glancing contact at ~1.1
    // m/s of lost way, against a head-on one several times larger.
    assert!(
        glancing < 2.0,
        "a glancing blow must barely take the way away, it took {glancing}"
    );
}

/// How much of its own speed the struck hull loses in a ram, for a
/// contact at `angle_degrees` off the head-on direction.
///
/// The two hulls start ALREADY overlapping, so the contact happens in the
/// first tick whatever their directions are: a glancing blow is a hull
/// that slides along another, not one that misses it.
fn ram_speed_loss(angle_degrees: f32) -> f32 {
    let mut sim = TickSystem::new();
    let speed = 12.0;
    let angle = angle_degrees.to_radians();
    let a = ship(
        1,
        LIGHT,
        Vec3f::new(-40.0, 0.0, 0.0),
        Vec3f::new(speed, 0.0, 0.0),
    );
    let b = ship(
        2,
        LIGHT,
        Vec3f::new(40.0, 0.0, 0.0),
        Vec3f::new(-speed * angle.cos(), -speed * angle.sin(), 0.0),
    );
    sim.add_ship(a);
    sim.add_ship(b);
    sim.tick();
    let after = sim.get_ship(EntityId::new(2)).unwrap().get_state();
    let before = speed;
    (before - after.velocity.length()).abs()
}

#[test]
fn a_ship_inside_a_structure_is_pushed_out_of_it() {
    // Bug №308: the world was solid for shells and permeable for ships.
    //
    // The contact model here is "leaning": a hull that overlaps a solid
    // volume is pushed out along the shallowest axis and loses the speed
    // that was carrying it in. A full "stopped outside" model — the hull
    // never entering the volume at all — is a different decision about
    // contact, and the record leaves it open; what is NOT open is a hull
    // that drives deeper into the rock every tick.
    let mut sim = TickSystem::new();
    let structure = Bounds::new(
        Vec3f::new(-100.0, -100.0, -100.0),
        Vec3f::new(100.0, 100.0, 100.0),
    );
    sim.set_world(crate::map::WorldMap {
        name: "structure-test".into(),
        bounds: Bounds::new(
            Vec3f::new(-5000.0, -5000.0, -5000.0),
            Vec3f::new(5000.0, 5000.0, 5000.0),
        ),
        obstacles: vec![crate::map::MapObstacle {
            id: 1,
            bounds: structure,
            kind: crate::map::ObstacleKind::Structure,
        }],
    })
    .expect("the test world is valid");

    let hull = ship(
        1,
        LIGHT,
        Vec3f::new(0.0, 0.0, 0.0),
        Vec3f::new(-30.0, 0.0, 0.0),
    );
    sim.add_ship(hull);
    sim.tick();
    let after = sim.get_ship(EntityId::new(1)).unwrap().get_state();

    // The hull was pushed out of the structure: it starts centred in it,
    // and afterwards it lies on the surface.
    assert!(
        after.transform.position.length() > 1.0,
        "the hull was not pushed out of the structure at all: {:?}",
        after.transform.position
    );

    // And it must not sink deeper with every tick: the overlap with the
    // structure may not grow.
    let mut previous = structure_overlap(&after.transform.position, &structure);
    for _ in 0..3 {
        sim.tick();
        let state = sim.get_ship(EntityId::new(1)).unwrap().get_state();
        let depth = structure_overlap(&state.transform.position, &structure);
        assert!(
            depth <= previous + 1e-3,
            "the hull sank deeper into the structure: {previous} -> {depth}"
        );
        previous = depth;
    }
}

/// How deeply a hull overlaps a structure, summed over the axes.
fn structure_overlap(position: &Vec3f, structure: &Bounds) -> f32 {
    let half = Vec3f::new(50.0, 30.0, 150.0);
    let hull_min = [
        position.x - half.x,
        position.y - half.y,
        position.z - half.z,
    ];
    let hull_max = [
        position.x + half.x,
        position.y + half.y,
        position.z + half.z,
    ];
    let rock_min = [structure.min.x, structure.min.y, structure.min.z];
    let rock_max = [structure.max.x, structure.max.y, structure.max.z];
    let mut total = 0.0;
    for axis in 0..3 {
        let overlap = (hull_max[axis].min(rock_max[axis])) - (hull_min[axis].max(rock_min[axis]));
        if overlap > 0.0 {
            total += overlap;
        }
    }
    total
}
