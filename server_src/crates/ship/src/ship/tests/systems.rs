use super::*;

/// Bug №668: the compartment's hull-side seal — the flag a breached
/// compartment checks before taking water at all — was unreachable from
/// the command path, because the pump/bulkhead paths wrote the state map
/// from the side. The command now drives `Compartment::seal`/`unseal`,
/// an unknown compartment is the only refusal, and repeating a set is
/// a success, not an error.
#[test]
fn a_compartment_seal_can_be_set_and_repeated() {
    let (s, _) = ship_with_station();
    let compartment = EntityId::new(1001);

    assert!(s.set_compartment_seal(compartment, true));
    assert!(s.get_state().compartment_states[&compartment].is_sealed);

    assert!(s.set_compartment_seal(compartment, true));
    assert!(s.get_state().compartment_states[&compartment].is_sealed);

    assert!(s.set_compartment_seal(compartment, false));
    assert!(!s.get_state().compartment_states[&compartment].is_sealed);

    assert!(
        !s.set_compartment_seal(EntityId::new(9999), true),
        "an unknown compartment was acked"
    );
}

/// Scan finding: the compartment cap was 900 while each compartment owns
/// 8 bulkhead ids from +3000, so compartment 875's bulkhead was the next
/// ship's +10000. One ship's whole id space must stay inside its stride.
#[test]
fn bulkhead_ids_stay_inside_the_ships_id_stride() {
    use rfs_core::entity::BulkheadTemplate;

    let compartments: Vec<CompartmentTemplate> = (0..=MAX_COMPARTMENTS)
        .map(|i| CompartmentTemplate {
            name: format!("c{i}"),
            local_bounds: CoreBounds::new(Vec3f::ZERO, Vec3f::new(1.0, 1.0, 1.0)),
            max_water_level: 10.0,
            pump_capacity: 0.0,
            connected_compartments: Vec::new(),
            bulkheads: vec![BulkheadTemplate {
                name: format!("b{i}"),
                local_position: Vec3f::ZERO,
                connects_to: format!("c{}", (i + 1) % (MAX_COMPARTMENTS + 1)),
                seal_strength: 10.0,
            }],
            stations: Vec::new(),
        })
        .collect();
    let ship = Ship::new(
        ShipConfig {
            compartments,
            ..Default::default()
        },
        EntityId::new(1),
        Arc::new(DamageSystem::new()),
    );

    let state = ship.get_state();
    assert_eq!(
        state.compartment_states.len(),
        MAX_COMPARTMENTS,
        "the compartment cap changed without re-deriving the bulkhead region"
    );
    let stride_end = EntityId::new(1).0 + 10_000;
    for compartment in state.compartment_states.values() {
        for bulkhead in &compartment.bulkhead_states {
            assert!(
                bulkhead.entity_id.0 < stride_end,
                "bulkhead {:?} crossed into the next ship's stride",
                bulkhead.entity_id
            );
        }
    }
}

/// The adjacency list is replicated (`CompartmentEntity`) and hashed into the
/// snapshot. It used to be template order plus mutual links appended while
/// iterating the state HashMap, i.e. this process's hash order: two processes
/// describing the same ship put different bytes on the wire. Canonical id
/// order, one entry per neighbour, is the invariant the wire depends on.
#[test]
fn a_compartments_links_are_canonical_id_order() {
    let bounds = CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0));
    let template = |name: &str, links: &[&str]| CompartmentTemplate {
        name: name.into(),
        local_bounds: bounds,
        max_water_level: 100.0,
        pump_capacity: 0.0,
        connected_compartments: links.iter().map(|s| s.to_string()).collect(),
        bulkheads: Vec::new(),
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        compartments: vec![
            // Deliberately out of id order, with a repeat.
            template("a", &["c", "b", "c"]),
            template("b", &[]),
            template("c", &[]),
        ],
        ..Default::default()
    };
    let ship = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    let state = ship.get_state();
    for (id, cs) in &state.compartment_states {
        let mut canonical = cs.connected_compartments.clone();
        canonical.sort_unstable_by_key(|e| e.0);
        canonical.dedup();
        assert_eq!(
            cs.connected_compartments, canonical,
            "compartment {id:?} replicated a hash-ordered adjacency list"
        );
    }
    // The mutual links are still there: b was only named by a.
    assert!(
        state.compartment_states[&EntityId::new(1002)]
            .connected_compartments
            .contains(&EntityId::new(1001)),
        "the sort dropped a mutual link"
    );
}

/// A bulkhead declared on one side is still one hole: water must flow both
/// ways. The default frigate declares wardroom→crew_quarters only, so
/// without this the crew quarters could never drain back.
#[test]
fn a_one_sided_bulkhead_declaration_is_a_two_way_hole() {
    use rfs_core::entity::BulkheadTemplate;

    let bounds = CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0));
    let cfg = ShipConfig {
        compartments: vec![
            CompartmentTemplate {
                name: "a".into(),
                local_bounds: bounds,
                max_water_level: 100.0,
                pump_capacity: 0.0,
                connected_compartments: vec!["b".into()],
                // Only this side authors the hole.
                bulkheads: vec![BulkheadTemplate {
                    name: "a_b".into(),
                    local_position: Vec3f::ZERO,
                    connects_to: "b".into(),
                    seal_strength: 100.0,
                }],
                stations: Vec::new(),
            },
            CompartmentTemplate {
                name: "b".into(),
                local_bounds: bounds,
                max_water_level: 100.0,
                pump_capacity: 0.0,
                connected_compartments: Vec::new(),
                bulkheads: Vec::new(),
                stations: Vec::new(),
            },
        ],
        ..Default::default()
    };
    let ship = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    let a = EntityId::new(1001);
    let b = EntityId::new(1002);

    // The seal is a property of the one bulkhead record, reachable from
    // both directions.
    let bulkhead = ship.get_state().compartment_states[&a].bulkhead_states[0].entity_id;
    assert!(ship.set_bulkhead_seal(bulkhead, false));

    let mut state = ship.get_state();
    state.compartment_states.get_mut(&a).unwrap().water_level = 40.0;
    // A production-scale step: at dt = 1.0 the propagation model's default
    // rates overshoot and oscillate back to the start.
    ship.update(0.1, &mut state);
    assert!(
        state.compartment_states[&b].water_level > 0.0,
        "water did not cross from the declaring side"
    );

    let mut state = ship.get_state();
    state.compartment_states.get_mut(&b).unwrap().water_level = 40.0;
    ship.update(0.1, &mut state);
    assert!(
        state.compartment_states[&a].water_level > 0.0,
        "water could not flow back from the side that did not declare the bulkhead"
    );
}

/// Bug №1034: the stock classes author one hole on both sides, so a hole
/// has two records with two ids. Sealing one record must seal the hole,
/// otherwise the command writes a seal the water model never reads.
#[test]
fn sealing_one_record_of_a_hole_seals_the_hole() {
    use rfs_core::entity::BulkheadTemplate;

    let bounds = CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0));
    let side = |name: &str, other: &str, bulkhead: &str| CompartmentTemplate {
        name: name.into(),
        local_bounds: bounds,
        max_water_level: 100.0,
        pump_capacity: 0.0,
        connected_compartments: vec![other.into()],
        bulkheads: vec![BulkheadTemplate {
            name: bulkhead.into(),
            local_position: Vec3f::ZERO,
            connects_to: other.into(),
            seal_strength: 100.0,
        }],
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        compartments: vec![side("a", "b", "a_b"), side("b", "a", "b_a")],
        ..Default::default()
    };
    let ship = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    let a = EntityId::new(1001);
    let b = EntityId::new(1002);

    let state = ship.get_state();
    let id_a = state.compartment_states[&a].bulkhead_states[0].entity_id;
    let id_b = state.compartment_states[&b].bulkhead_states[0].entity_id;
    assert_ne!(id_a, id_b, "the fixture must author two records");

    // Open the hole through one record: both records are one hole, so both
    // must open (the old code left the second record sealed).
    assert!(ship.set_bulkhead_seal(id_a, false));
    let state = ship.get_state();
    assert!(!state.compartment_states[&a].bulkhead_states[0].is_sealed);
    assert!(
        !state.compartment_states[&b].bulkhead_states[0].is_sealed,
        "the other record of the same hole stayed sealed"
    );

    assert!(ship.set_bulkhead_seal(id_b, true));
    let state = ship.get_state();
    assert!(state.compartment_states[&a].bulkhead_states[0].is_sealed);
    assert!(state.compartment_states[&b].bulkhead_states[0].is_sealed);
    for id in [id_a, id_b] {
        assert_eq!(
            ship.damage_system.bulkhead_is_sealed(id),
            Some(true),
            "the damage graph's record {id:?} stayed open"
        );
    }

    // A destroyed hole cannot be sealed: the water model treats it as
    // passable regardless, so success would be a lie (scan finding).
    {
        let mut state = ship.state.write();
        state
            .compartment_states
            .get_mut(&a)
            .expect("the fixture compartment exists")
            .bulkhead_states[0]
            .is_destroyed = true;
    }
    assert!(ship.set_bulkhead_seal(id_a, false), "opening still works");
    assert!(
        !ship.set_bulkhead_seal(id_a, true),
        "a destroyed bulkhead was reported sealed"
    );
    let state = ship.get_state();
    assert!(
        !state.compartment_states[&a].bulkhead_states[0].is_sealed,
        "the refused seal was still written"
    );
}

/// Scan finding: `set_station_pump` returned true for any station and
/// `set_compartment_pump` returned silently when the state was missing,
/// so the pump command acked a pump that was never written.
#[test]
fn a_pump_command_without_live_state_is_refused() {
    let (ship, station_id) = ship_with_station();
    assert!(
        ship.set_station_pump(station_id, true),
        "the fixture pump is live"
    );
    // The compartment state the station points at is gone (a despawned or
    // half-synced ship): the write cannot happen, so the ack must refuse.
    let compartment = ship
        .stations
        .get(&station_id)
        .expect("the fixture station exists")
        .compartment_id();
    ship.state.write().compartment_states.remove(&compartment);
    assert!(!ship.set_station_pump(station_id, true));
    assert!(!ship.set_compartment_pump(compartment, true));
    assert!(!ship.set_station_pump(EntityId::new(9999), true));
}
