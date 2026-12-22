use super::*;
use crate::station::DefaultBehavior;

/// The pump and bulkhead commands all reach their compartment *through*
/// the station, so a station built with an unset template link would
/// strand them. The binding is decided once, when the station list is
/// built, and this pins it (bug №670).
#[test]
fn a_station_starts_bound_to_its_compartment() {
    let (s, station_id) = ship_with_station();
    let station = s.get_station(station_id).expect("fixture station exists");
    assert_eq!(
        station.compartment_id(),
        EntityId::new(1001),
        "the station must be bound to the first compartment (+1000+0)"
    );
}

/// A station's behavior is the mutable connection between a command and
/// the operational flag: `Disabled` turns the station off, `Active`
/// turns it back on, and repeating a set is a success, not an error
/// (bug №669).
#[test]
fn a_station_behavior_can_be_set_and_repeated() {
    let (s, station_id) = ship_with_station();
    let operational = |s: &Ship| {
        s.get_state()
            .station_states
            .get(&station_id)
            .expect("fixture station exists")
            .is_operational
    };
    assert!(
        operational(&s),
        "the fixture station starts active (bug №58 pins this)"
    );
    assert!(
        s.set_station_behavior(station_id, DefaultBehavior::Disabled),
        "an existing station renders its behavior unreachable"
    );
    assert!(
        !operational(&s),
        "Disabled must de-operationalize the station"
    );
    // Idempotency: the same request again is a success, not a refusal.
    assert!(s.set_station_behavior(station_id, DefaultBehavior::Disabled));
    assert!(!operational(&s));
    assert!(s.set_station_behavior(station_id, DefaultBehavior::Active));
    assert!(operational(&s), "Active must put the station back");
}

/// `default_ammo_type` comes from ship JSON. `Station::new` validates it once,
/// and the ship state must carry that validated value instead of re-reading
/// the raw template field (which used to let an unknown number reach the fire
/// path's fallback arm).
#[test]
fn a_station_born_from_an_unknown_default_carries_a_valid_ammo_type() {
    let station_id = EntityId::new(2001);

    let mut class = crate::loader::create_default_frigate();
    class.stations[0].default_ammo_type = 200;
    let ship = Ship::new(
        class.into(),
        EntityId::new(1),
        Arc::new(DamageSystem::new()),
    );
    assert_eq!(
        ship.get_state().station_states[&station_id].ammo_type,
        0,
        "an unknown default reached the live station state"
    );

    let mut class = crate::loader::create_default_frigate();
    class.stations[0].default_ammo_type = 5;
    let ship = Ship::new(
        class.into(),
        EntityId::new(1),
        Arc::new(DamageSystem::new()),
    );
    assert_eq!(
        ship.get_state().station_states[&station_id].ammo_type,
        5,
        "a real shell was lost at the station door"
    );
}

/// `Disabled` de-operationalizes the station without evicting the seated
/// player: seats belong to the player, damage is what clears them, and
/// the fire refusal carries the same way it does for a broken station.
#[test]
fn a_disabled_station_keeps_its_seat() {
    let (s, station_id) = ship_with_station();
    let player = EntityId::new(4242);
    assert!(
        s.occupy_station(station_id, player),
        "fixture could not sit"
    );
    assert!(
        s.set_station_behavior(station_id, DefaultBehavior::Disabled),
        "an existing station renders its behavior unreachable"
    );
    let remained = s
        .get_state()
        .station_states
        .get(&station_id)
        .expect("fixture station exists")
        .occupant;
    assert_eq!(remained, Some(player), "Disabled evicted the seated player");
}

/// Bug №882: the station lookup stays a supported public path instead of
/// an unowned dead method. A point inside a station's bounds names it, and
/// a point outside every station names nothing.
#[test]
fn the_station_at_a_point_is_found_by_its_bounds() {
    let (s, station_id) = ship_with_station();
    let center = s
        .stations
        .get(&station_id)
        .expect("fixture station exists")
        .bounds()
        .center();
    assert_eq!(s.get_station_at(center), Some(station_id));
    assert_eq!(
        s.get_station_at(Vec3f::new(1.0e6, 1.0e6, 1.0e6)),
        None,
        "a point outside every station named one"
    );
}
