//! The match's sea and weather reaching the tick.

use super::*;

/// Stage III / 6.3: a match that installs the shared sea must hand every
/// hull a different wave than the replay-frozen sine. A calm spec is the
/// negative control: installing the API alone must not move the hull.
#[test]
fn an_installed_ocean_changes_the_tick_without_touching_the_default() {
    let vessel = || {
        rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig::default(),
            EntityId::new(31),
            Arc::new(rfs_damage::DamageSystem::new()),
        )
    };
    let first_heave = |spec: Option<OceanSpec>| {
        let mut sim = TickSystem::new();
        if let Some(spec) = spec {
            sim.set_ocean(spec);
        }
        sim.add_ship(vessel());
        let result = sim.tick();
        let update = result
            .ship_updates
            .iter()
            .find(|ship| ship.entity_id == EntityId::new(31))
            .expect("the hull was not published");
        update.velocity.y
    };

    let legacy = first_heave(None);
    let calm = first_heave(Some(OceanSpec::calm()));
    let shared = first_heave(Some(OceanSpec::default()));
    assert!(
        (calm - legacy).abs() < 1e-6,
        "a glassy spec changed the replay sea: {calm} vs {legacy}"
    );
    assert!(
        (shared - legacy).abs() > 1e-5,
        "the installed ocean never reached the hull: {shared} vs {legacy}"
    );
    assert!(shared > legacy, "the rising sea did not lift the hull");
}

/// Stage III / 6.4: weather is an input to the machinery, not a visual
/// overlay. A ship under storm makes less way than the same ship under an
/// explicit calm roll; no weather at all must equal the calm control.
#[test]
fn weather_costs_thrust_and_the_calm_roll_is_the_control() {
    let speed_with = |weather: Option<WeatherState>| {
        let mut sim = TickSystem::new();
        if let Some(weather) = weather {
            sim.set_weather(weather);
        }
        let ship = rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig::default(),
            EntityId::new(41),
            Arc::new(rfs_damage::DamageSystem::new()),
        );
        ship.set_throttle(1.0);
        sim.add_ship(ship);
        let result = sim.tick();
        result
            .ship_updates
            .iter()
            .find(|s| s.entity_id == EntityId::new(41))
            .expect("the hull was not published")
            .velocity
            .length()
    };

    let replay = speed_with(None);
    let calm = speed_with(Some(WeatherState::calm()));
    let storm = speed_with(Some(WeatherState {
        storm_force: 0.9,
        ..WeatherState::calm()
    }));
    assert!(replay > 0.0, "the fixture never moved: {replay}");
    assert!(
        (replay - calm).abs() < 1e-6,
        "installing a calm roll changed the replay: {calm} vs {replay}"
    );
    assert!(
        storm < calm,
        "a storm did not slow the hull: {storm} vs {calm}"
    );
}

/// Stage III / 6.4: the storm also reshapes the authoritative sea the
/// integrator samples. The no-weather branch must still be byte-for-byte
/// the 6.3 replay path.
#[test]
fn weather_changes_the_ship_heave_without_touching_the_replay_path() {
    let heave_with = |weather: Option<WeatherState>| {
        let mut sim = TickSystem::new();
        sim.set_ocean(OceanSpec::default());
        if let Some(weather) = weather {
            sim.set_weather(weather);
        }
        sim.add_ship(rfs_ship::ship::Ship::new(
            rfs_ship::ship::ShipConfig::default(),
            EntityId::new(42),
            Arc::new(rfs_damage::DamageSystem::new()),
        ));
        sim.tick()
            .ship_updates
            .iter()
            .find(|s| s.entity_id == EntityId::new(42))
            .expect("the hull was not published")
            .velocity
            .y
    };

    let replay = heave_with(None);
    let calm = heave_with(Some(WeatherState::calm()));
    let storm = heave_with(Some(WeatherState {
        storm_force: 0.9,
        ..WeatherState::calm()
    }));
    assert!((replay - calm).abs() < 1e-6, "calm changed the 6.3 heave");
    assert!(
        (storm - replay).abs() > 1e-5,
        "the storm never reached the integrated ocean: {storm} vs {replay}"
    );
}

/// Stage III / 6.4: detection range is an authoritative sim answer; an
/// unchanged replay has no weather to shorten it.
#[test]
fn detection_range_comes_from_the_match_weather() {
    let mut sim = TickSystem::new();
    assert_eq!(sim.detection_range(9000.0), 9000.0);
    sim.set_weather(WeatherState::calm());
    assert_eq!(sim.detection_range(9000.0), 9000.0);
    let storm = WeatherState {
        storm_force: 0.9,
        precipitation: 0.9,
        fog: 0.5,
        ..WeatherState::calm()
    }
    .sanitized();
    sim.set_weather(storm);
    assert_eq!(sim.weather(), Some(storm));
    let range = sim.detection_range(9000.0);
    assert!(range > 0.0 && range < 9000.0, "storm range {range}");
    assert_eq!(range, storm.detection_range(9000.0));
}
