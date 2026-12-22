use super::*;
use crate::station::StationState;

/// Stage III / 6.1: a dead engine and a healthy one average to half
/// thrust; a destroyed helm costs steering. Sorted by ID so the result is
/// independent of hash order, and missing/non-finite records read as 1.
#[test]
fn machinery_factors_come_from_station_state() {
    let mut state = ShipState::default();
    assert_eq!(
        state_mobility_factors(&state),
        (1.0, 1.0),
        "a ship with no station records must keep the old full authority"
    );

    let engine = StationState {
        station_type: StationType::Engine,
        ..Default::default()
    };
    let destroyed_engine = StationState {
        station_type: StationType::Engine,
        health: 0.0,
        is_operational: false,
        ..Default::default()
    };
    let helm = StationState {
        station_type: StationType::Helm,
        ..Default::default()
    };
    state.station_states.insert(EntityId::new(10), engine);
    state
        .station_states
        .insert(EntityId::new(11), destroyed_engine);
    state.station_states.insert(EntityId::new(12), helm);
    assert_eq!(state_mobility_factors(&state), (0.5, 1.0));

    {
        let repaired = state.station_states.get_mut(&EntityId::new(11)).unwrap();
        repaired.health = repaired.max_health;
    }
    assert_eq!(
        state_mobility_factors(&state),
        (0.5, 1.0),
        "health alone must not resurrect a station the operational flag says is down"
    );
    state
        .station_states
        .get_mut(&EntityId::new(11))
        .unwrap()
        .is_operational = true;
    assert_eq!(state_mobility_factors(&state), (1.0, 1.0));

    let nan = state.station_states.get_mut(&EntityId::new(10)).unwrap();
    nan.health = f32::NAN;
    assert_eq!(
        state_mobility_factors(&state),
        (1.0, 1.0),
        "a non-finite health must not become a mobility factor"
    );
}
