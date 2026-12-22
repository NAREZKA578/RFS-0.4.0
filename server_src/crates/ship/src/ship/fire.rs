//! Fire on board: ignition from explosive hits and extinguishing.

use super::*;
use rfs_core::entity::EntityId;

impl Ship {
    pub fn extinguish_compartment(&self, compartment_id: EntityId) -> bool {
        let Some(compartment) = self.compartments.get(&compartment_id) else {
            return false;
        };
        let mut state = self.state.write();
        let Some(cs) = state.compartment_states.get_mut(&compartment_id) else {
            return false;
        };
        // Bug №607 (analysis 4.5): this used to return `true` whenever the
        // compartment existed, so `ExtinguishFire` acked success on a
        // compartment that was never on fire — the ship-state fire stayed 0.0
        // and the command went into the void. Report honestly: nothing
        // burning means nothing was extinguished.
        if cs.fire_intensity <= 0.0 {
            return false;
        }
        compartment.extinguish_fire(cs);
        true
    }

    /// Lights a fire in `compartment_id`. Returns `true` only when the
    /// compartment was not already burning, so the caller can emit a single
    /// `FireStarted` instead of one per shell that lands on a live fire.
    ///
    /// Bug №607 (analysis 4.5): the fire model, its spread and its decay were
    /// all written and ticked every frame, but nothing on the live path ever
    /// raised `fire_intensity` above zero — the only ignition calls lived in
    /// tests. This is that missing source, driven from explosive hits.
    pub fn ignite_compartment(&self, compartment_id: EntityId, intensity: f32) -> bool {
        if !intensity.is_finite() || intensity <= 0.0 {
            return false;
        }
        let Some(compartment) = self.compartments.get(&compartment_id) else {
            return false;
        };
        let mut state = self.state.write();
        let Some(cs) = state.compartment_states.get_mut(&compartment_id) else {
            return false;
        };
        // Water wins: a flooded compartment cannot be lit. The propagation
        // model documents the same rule and puts out any fire in a flooded
        // space on the next tick, so igniting one would only report a fire
        // that is already condemned.
        if cs.is_flooded() {
            return false;
        }
        let was_burning = cs.fire_intensity > 0.0;
        compartment.set_fire(cs, intensity);
        !was_burning && cs.fire_intensity > 0.0
    }
}
