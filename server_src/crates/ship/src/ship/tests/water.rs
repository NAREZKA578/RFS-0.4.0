use super::*;

/// Stage III / 6.2: water is displacement at a place. Two partly filled
/// compartments must report one total mass and a mass-weighted centre that
/// sits between them, pulled toward the fuller one.
#[test]
fn flooding_load_weights_water_by_where_it_sits() {
    let ship = ship_with_side_compartments();
    assert_eq!(
        ship.flooding_load(),
        FloodingLoad::default(),
        "a dry hull must not invent a water load"
    );

    let mut state = ship.get_state();
    state
        .compartment_states
        .get_mut(&EntityId::new(1001))
        .expect("port compartment exists")
        .water_level = 100.0;
    state
        .compartment_states
        .get_mut(&EntityId::new(1002))
        .expect("starboard compartment exists")
        .water_level = 50.0;
    ship.apply_state(state);

    let load = ship.flooding_load();
    assert_eq!(load.water_mass, 150.0 * FLOODING_WATER_DENSITY);
    let expected_x = (-8.0 * 100.0 + 8.0 * 50.0) / 150.0;
    let expected_y = (-2.0 * 100.0 - 1.0 * 50.0) / 150.0;
    assert!(
        (load.center_of_mass.x - expected_x).abs() < 1e-4,
        "the lateral centre ignored where the water was: {:?}",
        load.center_of_mass
    );
    assert!(
        (load.center_of_mass.y - expected_y).abs() < 1e-4,
        "a water column must sit halfway up its filled part: {:?}",
        load.center_of_mass
    );
}

/// Stage III / 6.2: an unusable water amount is not an infinite load, and
/// pumping the good compartment out returns the hull to dry ballast.
#[test]
fn a_non_finite_water_amount_does_not_become_a_load() {
    let ship = ship_with_side_compartments();
    let mut state = ship.get_state();
    state
        .compartment_states
        .get_mut(&EntityId::new(1001))
        .expect("port compartment exists")
        .water_level = f32::NAN;
    state
        .compartment_states
        .get_mut(&EntityId::new(1002))
        .expect("starboard compartment exists")
        .water_level = 50.0;
    ship.apply_state(state);
    let load = ship.flooding_load();
    assert_eq!(load.water_mass, 50.0 * FLOODING_WATER_DENSITY);
    assert!(
        load.center_of_mass.is_finite(),
        "a NaN water level leaked into the centre of gravity"
    );

    let mut state = ship.get_state();
    state
        .compartment_states
        .get_mut(&EntityId::new(1002))
        .expect("starboard compartment exists")
        .water_level = 0.0;
    ship.apply_state(state);
    assert_eq!(ship.flooding_load(), FloodingLoad::default());
}

/// Bug №1034: the live tick runs the shared propagation model, not a
/// private copy of the numbers. A breached, unsealed compartment takes
/// `PropagationConfig::water_flow_rate` (50) per second; the old ship
/// model took 10, so this is red on the pre-fix code.
#[test]
fn the_ship_tick_runs_the_propagation_water_model() {
    let template = CompartmentTemplate {
        name: "hold".into(),
        local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
        max_water_level: 100.0,
        pump_capacity: 0.0,
        connected_compartments: Vec::new(),
        bulkheads: Vec::new(),
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        compartments: vec![template],
        ..Default::default()
    };
    let ship = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    let id = EntityId::new(1001);
    let mut state = ship.get_state();
    {
        let cs = state.compartment_states.get_mut(&id).unwrap();
        cs.is_breached = true;
        cs.is_sealed = false;
    }
    ship.update(1.0, &mut state);
    assert_eq!(
        state.compartment_states[&id].water_level, 50.0,
        "the ship tick did not take the propagation intake"
    );
}
