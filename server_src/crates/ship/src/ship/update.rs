//! The per-tick ship update: compartments, stations and the sinking clock.

use super::*;

impl Ship {
    pub fn update(&self, dt: f32, state: &mut ShipState) {
        // Bug №743: the hull's motion moved out of here. `update_physics` was
        // an arcade stand-in (fixed thrust/drag plus a yaw-only turn), and as
        // long as both it and the hydrostatic integrator `ShipPhysics` wrote
        // the same hull each tick, two writers on one position is a desync,
        // not a feature. The sim tick now owns the motion (single authority,
        // №743 cutover) and this update keeps exactly what it always proved
        // it does: compartments, stations, the sinking clock.
        self.update_compartments(dt, state);
        self.update_stations(dt, state);
        self.check_sinking(dt, state);
    }

    fn update_compartments(&self, dt: f32, state: &mut ShipState) {
        // Bug №1034: one water world. The intake/pump/fire/spread rules that
        // used to live here were a second implementation next to
        // `rfs_damage::propagation`, and the two had already drifted apart.
        // The live step is now the propagation model over a transient graph
        // built from `state` (see `crate::flooding`); `ShipState` stays the
        // replicated/hydrostatics projection it is written back to.
        crate::flooding::advance(state, dt);
    }

    fn update_stations(&self, dt: f32, state: &mut ShipState) {
        for (station_id, station) in &self.stations {
            if let Some(station_state) = state.station_states.get_mut(station_id) {
                let comp_state = state.compartment_states.get(&station.compartment_id());
                station.update(dt, station_state, comp_state);
            }
        }
    }

    fn check_sinking(&self, dt: f32, state: &mut ShipState) {
        // A NaN or negative dt would poison the sink timer (NaN never reaches
        // `<= 0`) or lift the hull instead of sinking it. The two sibling
        // passes of `Ship::update` already guard their dt; this one did not.
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        // Stage III / 6.2: a ship can be lost by water alone. Health is still
        // the old trigger, but two flooding outcomes now start the same clock:
        // most of the hull's capacity is water, or one main space is gone
        // completely. Both are read from the tick copy after the pumps ran.
        let (water, capacity, critical_space_lost) = self.flooding_loss_inputs(state);
        let lost_by_flooding =
            capacity > 0.0 && (water / capacity > TOTAL_LOSS_FILL_RATIO || critical_space_lost);
        if (state.health <= 0.0 || lost_by_flooding) && !state.is_sinking {
            state.is_sinking = true;
            state.sink_timer = 30.0;
        }

        if state.is_sinking {
            // Bug №57: use the real dt — the old FIXED_DT timer lied the
            // moment the tick rate changed.
            state.sink_timer -= dt;
            state.transform.position.y -= 0.1 * dt;

            // Bug №57: the old body was an empty `if` — the sink never
            // finished and the ship was never removed. Flag it for the sim
            // to despawn.
            if state.sink_timer <= 0.0 {
                state.has_sunk = true;
            }
        }
    }
}
