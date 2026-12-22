use super::*;

/// Bug №191: every further hit on a sinking ship used to reset
/// `sink_timer` to 30, so a ship that kept taking fire never finished
/// sinking. `has_sunk` stayed false, the sim never despawned the wreck, and
/// it went on colliding, replicating and holding its crew.
#[test]
fn more_damage_does_not_restart_the_sinking_timer() {
    let s = ship(100.0);
    hurt(&s, 500.0);

    let started = s.get_state();
    assert!(started.is_sinking, "the ship did not start sinking");
    assert!(
        (started.sink_timer - 30.0).abs() < 1e-4,
        "timer {}",
        started.sink_timer
    );

    // Ten seconds of sinking: ten seconds should be gone from the timer.
    let mid = tick(&s, 10);
    assert!(mid.is_sinking);
    assert!(
        (mid.sink_timer - 20.0).abs() < 1e-3,
        "expected 20s left after 10s, got {}",
        mid.sink_timer
    );

    // Another hit lands while it is still sinking. Health is already 0, so
    // there is nothing left to take, and the timer must not be rearmed.
    hurt(&s, 10.0);

    let after = s.get_state();
    assert!(
        (after.sink_timer - 20.0).abs() < 1e-3,
        "a hit rearmed the sinking timer to {}",
        after.sink_timer
    );
}

/// The end-to-end consequence: a sinking ship that keeps being hit must still
/// reach `has_sunk`, so the sim can despawn it.
///
/// The order matters. Each round advances a real tick first, then applies a
/// hit, and reads the ship's own state back. An earlier version ticked a
/// local copy and applied damage to the ship, so the write-back overwrote
/// the rearm and the test passed even with the bug present — it was
/// asserting nothing.
#[test]
fn a_sinking_ship_still_finishes_sinking_while_under_fire() {
    let s = ship(100.0);
    hurt(&s, 500.0);

    let mut sunk = false;
    // 35 seconds of fire. With the bug the timer is rearmed to 30 on every
    // hit and never reaches zero inside this window.
    for _ in 0..35 {
        tick(&s, 1);
        hurt(&s, 1.0);
        if s.get_state().has_sunk {
            sunk = true;
            break;
        }
    }

    assert!(
        sunk,
        "the wreck never finished sinking under continuous fire"
    );
}

/// A ship that is not sinking must be unaffected by the new guard, and a
/// single killing blow must still arm the timer.
#[test]
fn the_first_killing_blow_arms_the_timer() {
    let s = ship(100.0);
    hurt(&s, 40.0);
    let alive = s.get_state();
    assert!(
        !alive.is_sinking,
        "a damaged but living ship started sinking"
    );
    assert_eq!(alive.sink_timer, 0.0);

    hurt(&s, 80.0);
    let dead = s.get_state();
    assert!(dead.is_sinking);
    assert!((dead.sink_timer - 30.0).abs() < 1e-4);
    assert!(dead.health <= 0.0);
}

/// Once sunk, the state must not be re-armed by later damage either.
#[test]
fn a_sunk_ship_is_not_resurrected_into_sinking() {
    let s = ship(100.0);
    hurt(&s, 500.0);
    let mut state = s.get_state();
    for _ in 0..31 {
        s.update(1.0, &mut state);
        s.apply_state(state.clone());
    }
    assert!(state.has_sunk, "the ship did not sink in 31 seconds");

    hurt(&s, 50.0);
    let after = s.get_state();
    assert!(after.has_sunk, "a late hit cleared has_sunk");
}

/// Stage III / 6.2: a completely flooded main space is fatal even while
/// the rest of the ship is dry and health is untouched.
#[test]
fn a_full_main_space_sinks_a_healthy_ship() {
    let ship = ship_with_side_compartments();
    let mut state = ship.get_state();
    state
        .compartment_states
        .get_mut(&EntityId::new(1001))
        .expect("port compartment exists")
        .water_level = 100.0;
    assert!(state.health > 0.0, "the fixture is supposed to be healthy");
    ship.update(0.1, &mut state);
    assert!(
        state.is_sinking,
        "a flooded main space left a healthy ship afloat"
    );
    assert!(
        (state.sink_timer - (30.0 - 0.1)).abs() < 1e-4,
        "the new trigger must use the same 30 s clock as hull damage: {}",
        state.sink_timer
    );
}

/// Stage III / 6.2: widespread flooding sinks, partial flooding does not.
#[test]
fn widespread_flooding_sinks_but_partial_flooding_does_not() {
    let ship = ship_with_side_compartments();
    let mut state = ship.get_state();
    for cs in state.compartment_states.values_mut() {
        cs.water_level = 80.0;
    }
    ship.update(0.1, &mut state);
    assert!(
        state.is_sinking,
        "80 % of the ship's capacity flooded and it stayed afloat"
    );

    let ship = ship_with_side_compartments();
    let mut state = ship.get_state();
    for cs in state.compartment_states.values_mut() {
        cs.water_level = 50.0;
    }
    ship.update(0.1, &mut state);
    assert!(
        !state.is_sinking,
        "a half-full ship should still be fighting"
    );
}
