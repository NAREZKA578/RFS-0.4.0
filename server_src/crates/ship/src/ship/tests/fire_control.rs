use super::*;

/// Bug №607: fire had no live source — `set_fire` was only ever called from
/// tests, so `fire_intensity` stayed zero in a real match. This is that
/// source. It reports a *new* fire: the first shell lights a compartment, a
/// second into an existing fire does not report a fresh start.
#[test]
fn igniting_reports_only_a_new_fire() {
    let (s, _) = ship_with_station();
    let compartment = EntityId::new(1001);

    assert!(
        s.ignite_compartment(compartment, 0.5),
        "the first ignite reported nothing"
    );
    assert_eq!(
        s.get_state().compartment_states[&compartment].fire_intensity,
        0.5
    );
    assert!(
        !s.ignite_compartment(compartment, 0.5),
        "a second ignite on a burning compartment reported a new fire"
    );
}

/// The same shape as `set_fire`'s guard (Bug №198): garbage must neither
/// light a fire nor be reported as one.
#[test]
fn igniting_refuses_non_finite_and_non_positive_intensity() {
    let (s, _) = ship_with_station();
    let compartment = EntityId::new(1001);

    for bad in [f32::NAN, f32::INFINITY, 0.0, -1.0] {
        assert!(
            !s.ignite_compartment(compartment, bad),
            "{bad} reported a successful ignite"
        );
    }
    assert_eq!(
        s.get_state().compartment_states[&compartment].fire_intensity,
        0.0
    );
}

/// Water wins: the propagation model refuses to light a flooded compartment
/// and puts out a fire in one, so `ignite_compartment` must refuse it too
/// instead of reporting a fire that is already condemned.
#[test]
fn igniting_refuses_a_flooded_compartment() {
    let (s, _) = ship_with_station();
    let compartment = EntityId::new(1001);
    {
        let mut state = s.state.write();
        let cs = state
            .compartment_states
            .get_mut(&compartment)
            .expect("fixture compartment exists");
        cs.water_level = cs.max_water_level;
    }

    assert!(
        !s.ignite_compartment(compartment, 0.5),
        "a flooded compartment was lit"
    );
    assert_eq!(
        s.get_state().compartment_states[&compartment].fire_intensity,
        0.0,
        "the refused ignite still wrote fire"
    );
}

/// Bug №607: extinguish returned `true` for any existing compartment, so a
/// cold one was acked as put out. It now reports the cold case — and must
/// still clear a real fire.
#[test]
fn extinguish_reports_the_cold_case_and_clears_a_fire() {
    let (s, _) = ship_with_station();
    let compartment = EntityId::new(1001);

    assert!(
        !s.extinguish_compartment(compartment),
        "a cold compartment reported extinguished"
    );

    assert!(s.ignite_compartment(compartment, 0.5));
    assert!(
        s.extinguish_compartment(compartment),
        "a burning compartment was not extinguished"
    );
    assert_eq!(
        s.get_state().compartment_states[&compartment].fire_intensity,
        0.0
    );
    assert!(
        !s.extinguish_compartment(compartment),
        "extinguishing an already-cold compartment reported success"
    );
}

/// A compartment that is not there is refused by both, so a bad id cannot
/// light or douse anything.
#[test]
fn ignite_and_extinguish_refuse_an_unknown_compartment() {
    let (s, _) = ship_with_station();
    let missing = EntityId::new(9999);
    assert!(!s.ignite_compartment(missing, 0.5));
    assert!(!s.extinguish_compartment(missing));
}
