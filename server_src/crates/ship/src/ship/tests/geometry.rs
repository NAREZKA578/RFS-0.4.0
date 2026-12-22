use super::*;
use rfs_core::math::Quatf;

/// Scan finding: the hull box did not turn with the ship, so a beam-on
/// hull still kept its 300 m side along Z and shells crossed the real
/// broadside.
#[test]
fn the_hull_bounds_turn_with_the_ship() {
    let s = ship(1000.0);
    let mut state = s.get_state();
    state.transform.rotation = Quatf::from_axis_angle(Vec3f::UP, std::f32::consts::FRAC_PI_2);
    s.apply_state(state);

    let bounds = s.bounds();
    let width = bounds.max - bounds.min;
    assert!(
        (width.x - 300.0).abs() < 1e-2,
        "the long side did not turn onto X: {width:?}"
    );
    assert!(
        (width.z - 100.0).abs() < 1e-2,
        "the beam did not turn onto Z: {width:?}"
    );
}

/// Bug №244: compartment bounds can overlap, and the old lookup returned the
/// first match out of a `HashMap`, so the result varied between runs. A
/// point inside every compartment is the worst case, because every entry
/// matches.
#[test]
fn an_overlapping_point_always_resolves_to_the_same_compartment() {
    let overlapping = CompartmentTemplate {
        name: "bridge".into(),
        // Every compartment covers the same box, so the point is ambiguous.
        local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
        max_water_level: 100.0,
        pump_capacity: 5.0,
        connected_compartments: Vec::new(),
        bulkheads: Vec::new(),
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        max_health: 1000.0,
        compartments: vec![
            overlapping.clone(),
            overlapping.clone(),
            overlapping.clone(),
            overlapping.clone(),
        ],
        ..Default::default()
    };

    // Many independently built ships, so each gets its own hash seed and
    // its own iteration order.
    let mut answers = std::collections::HashSet::new();
    for _ in 0..64 {
        let s = Ship::new(cfg.clone(), EntityId::new(1), Arc::new(DamageSystem::new()));
        answers.insert(s.get_compartment_at(Vec3f::ZERO));
    }

    assert_eq!(
        answers.len(),
        1,
        "an ambiguous point resolved to different compartments across runs: {:?}",
        answers.len()
    );
}

/// The tie-break is the lowest id, which is template order — so the answer is
/// also the one a player could predict, not merely a stable one.
#[test]
fn overlapping_compartments_resolve_to_the_first_in_template_order() {
    let overlapping = CompartmentTemplate {
        name: "same".into(),
        local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
        max_water_level: 100.0,
        pump_capacity: 5.0,
        connected_compartments: Vec::new(),
        bulkheads: Vec::new(),
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        max_health: 1000.0,
        compartments: vec![overlapping.clone(), overlapping.clone(), overlapping],
        ..Default::default()
    };
    let s = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));

    // Compartment ids start at ship_id + 1000 and follow template order.
    assert_eq!(
        s.get_compartment_at(Vec3f::ZERO),
        Some(EntityId::new(1001)),
        "an ambiguous point did not resolve to the first compartment"
    );
}

/// Sanity check on the fix itself: a point outside every box still finds
/// nothing, so sorting did not turn "no match" into "some match".
#[test]
fn a_point_outside_every_compartment_still_finds_nothing() {
    let cfg = ShipConfig {
        max_health: 1000.0,
        compartments: vec![CompartmentTemplate {
            name: "bridge".into(),
            local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
            max_water_level: 100.0,
            pump_capacity: 5.0,
            connected_compartments: Vec::new(),
            bulkheads: Vec::new(),
            stations: Vec::new(),
        }],
        ..Default::default()
    };
    let s = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    assert_eq!(s.get_compartment_at(Vec3f::new(500.0, 0.0, 0.0)), None);
}

/// Scan finding: a box deserialized straight into the struct bypasses
/// `Bounds::new`'s axis ordering, and `contains` then answers false for
/// every point. The compartment lookup must normalize like the
/// distance-based reader does.
#[test]
fn an_inverted_compartment_box_is_still_found() {
    let cfg = ShipConfig {
        max_health: 1000.0,
        compartments: vec![CompartmentTemplate {
            name: "bridge".into(),
            local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
            max_water_level: 100.0,
            pump_capacity: 5.0,
            connected_compartments: Vec::new(),
            bulkheads: Vec::new(),
            stations: Vec::new(),
        }],
        ..Default::default()
    };
    let mut s = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    let id = EntityId::new(1001);
    // The JSON path can produce this: swap the stored corners.
    let comp = s.compartments.get_mut(&id).expect("the compartment exists");
    let mut box_ = comp.bounds();
    std::mem::swap(&mut box_.min, &mut box_.max);
    comp.config_mut().local_bounds = box_;

    assert_eq!(
        s.get_compartment_at(Vec3f::ZERO),
        Some(id),
        "an inverted stored box swallowed its own centre"
    );
}
