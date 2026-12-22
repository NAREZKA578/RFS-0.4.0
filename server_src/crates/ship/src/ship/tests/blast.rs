use super::*;

/// Bug №194: `Station::apply_damage` had no caller, so a station could
/// never be destroyed — `is_operational` and `occupant` never cleared and
/// the gun fired forever.
#[test]
fn a_blast_can_destroy_a_station() {
    let (s, station_id) = ship_with_station();
    let before = s.get_state();
    let station = before.station_states.get(&station_id).expect("no station");
    assert!(
        station.is_operational,
        "the fixture station is not operational"
    );
    assert!(station.health > 0.0);

    s.apply_damage(10_000.0, Vec3f::new(1.0, 0.0, 0.0));

    let after = s.get_state();
    let station = after
        .station_states
        .get(&station_id)
        .expect("station vanished");
    assert!(
        !station.is_operational,
        "a direct hit left the station operational"
    );
    assert!(
        station.health <= 0.0,
        "the station kept health after a huge hit"
    );
    assert!(
        station.occupant.is_none(),
        "a destroyed station kept its crew"
    );
}

/// The falloff has to apply to stations too: a blast far away must not
/// reach a gun that a near one destroys.
#[test]
fn station_damage_obeys_the_falloff() {
    let (near_ship, station_id) = ship_with_station();
    near_ship.apply_damage(60.0, Vec3f::new(1.0, 0.0, 0.0));
    assert!(
        !near_ship.get_state().station_states[&station_id].is_operational,
        "a 50-health station survived 60 damage at point blank"
    );

    // Same damage, far outside max_damage_radius (12.0).
    let (far_ship, far_station) = ship_with_station();
    far_ship.apply_damage(60.0, Vec3f::new(900.0, 900.0, 900.0));
    let s = far_ship.get_state().station_states[&far_station].clone();
    assert!(s.is_operational, "a station was hit from 1500 units away");
    assert_eq!(s.health, 50.0, "a distant blast damaged the station");
}

/// Bug №194 secondary: a template with a negative `max_health` used to
/// abort the process in `f32::clamp`, because clamp asserts min <= max.
#[test]
fn a_negative_station_max_health_does_not_panic() {
    let cfg = ShipConfig {
        max_health: 100.0,
        stations: vec![StationTemplate {
            name: "bad gun".into(),
            station_type: StationType::Gun,
            compartment_name: String::new(),
            local_transform: Transform::from_position(Vec3f::ZERO),
            max_health: -10.0,
            max_ammo: 10,
            default_ammo_type: 0,
            cooldown: 1.0,
            yaw_range: (-90.0, 90.0),
            pitch_range: (-30.0, 30.0),
        }],
        ..Default::default()
    };
    let s = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    let station_id = EntityId::new(2001);

    // Must not panic, and must not report a bogus negative health.
    s.apply_damage(100_000.0, Vec3f::new(1.0, 0.0, 0.0));
    let st = s.get_state().station_states[&station_id].clone();
    assert!(st.health >= 0.0, "health went negative: {}", st.health);
    assert!(!st.health.is_nan(), "health became NaN");
}

/// Stations must not leak into the flooding graph: they hold no water, so
/// reporting them as compartments would fabricate capacity and bulkhead
/// edges for a gun mount.
#[test]
fn stations_are_not_treated_as_floodable_compartments() {
    let (s, station_id) = ship_with_station();
    let hits = DamageTarget::compartment_hits(&s);
    assert!(
        !hits.iter().any(|h| h.entity_id == station_id),
        "a station was reported as a water compartment"
    );
    // It must be reachable as a station, though.
    assert!(
        DamageTarget::station_hits(&s)
            .iter()
            .any(|h| h.entity_id == station_id),
        "the station is not in the blast path either, so it is now invulnerable"
    );
}

/// Scan finding: `compartment_hits` walked the HashMap, so
/// `DamageReport.inflicted` (and the `max_by` that picks what to ignite)
/// inherited a hasher-dependent order: with equal damage a random
/// compartment caught fire. The canonical id order fixes it.
#[test]
fn compartment_hits_follow_the_canonical_id_order() {
    let template = CompartmentTemplate {
        name: "box".into(),
        local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
        max_water_level: 100.0,
        pump_capacity: 5.0,
        connected_compartments: Vec::new(),
        bulkheads: Vec::new(),
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        compartments: vec![template; 8],
        ..Default::default()
    };
    let ship = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));

    let ids: Vec<u64> = ship
        .compartment_hits()
        .iter()
        .map(|hit| hit.entity_id.0)
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids.len(), 8);
    assert_eq!(ids, sorted, "the hit order followed the hasher");
}
