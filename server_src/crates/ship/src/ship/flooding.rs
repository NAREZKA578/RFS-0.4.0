//! Flooding read-outs: the sinking inputs and the water load the physics sees.

use super::*;
use rfs_core::math::Vec3f;

impl Ship {
    /// Stage III / 6.2: the numbers `check_sinking` needs from the live
    /// compartments. A "main space" is one holding at least a fifth of the
    /// ship's water capacity; no new flag is added to `ShipState` or the wire.
    pub(super) fn flooding_loss_inputs(&self, state: &ShipState) -> (f32, f32, bool) {
        let mut entries: Vec<_> = state.compartment_states.iter().collect();
        entries.sort_unstable_by_key(|(id, _)| id.0);

        let mut water = 0.0_f32;
        let mut capacity = 0.0_f32;
        for (_, cs) in &entries {
            let amount = if cs.water_level.is_finite() && cs.water_level > 0.0 {
                cs.water_level
            } else {
                0.0
            };
            let max = if cs.max_water_level.is_finite() && cs.max_water_level > 0.0 {
                cs.max_water_level
            } else {
                0.0
            };
            water += amount;
            capacity += max;
        }

        let critical_threshold = capacity * CRITICAL_COMPARTMENT_CAPACITY_SHARE;
        let critical_space_lost = entries.iter().any(|(_, cs)| {
            let amount = if cs.water_level.is_finite() {
                cs.water_level.max(0.0)
            } else {
                0.0
            };
            let max = if cs.max_water_level.is_finite() {
                cs.max_water_level.max(0.0)
            } else {
                0.0
            };
            max >= critical_threshold && amount >= max
        });
        (water, capacity, critical_space_lost)
    }

    /// Stage III / 6.2: the mass and centre of gravity of the water the ship
    /// is carrying right now. Water is not a HUD flag: it is displacement that
    /// the hull has to support, at the place where it actually sits.
    ///
    /// The state map is hashed, so the entries are sorted before the weighted
    /// sum — floating-point addition is order-sensitive and a replay must not
    /// depend on the hash seed.
    pub fn flooding_load(&self) -> FloodingLoad {
        self.flooding_load_from(&self.state.read())
    }

    /// The same view over a caller-owned tick copy. The sim takes its copy
    /// after the flooding/pumping pass and before the integrator runs, so the
    /// physics sees THIS tick's water instead of last tick's.
    pub fn flooding_load_from(&self, state: &ShipState) -> FloodingLoad {
        let mut entries: Vec<_> = state.compartment_states.iter().collect();
        entries.sort_unstable_by_key(|(id, _)| id.0);

        let mut mass = 0.0_f32;
        let mut weighted = Vec3f::ZERO;
        for (id, compartment_state) in entries {
            let Some(compartment) = self.compartments.get(id) else {
                continue;
            };
            let amount = if compartment_state.water_level.is_finite() {
                compartment_state.water_level.max(0.0)
            } else {
                0.0
            };
            if amount <= 0.0 {
                continue;
            }
            let water_mass = amount * FLOODING_WATER_DENSITY;
            weighted += compartment.water_centroid(compartment_state) * water_mass;
            mass += water_mass;
        }

        if mass.is_finite() && mass > 0.0 && weighted.is_finite() {
            FloodingLoad {
                water_mass: mass,
                center_of_mass: weighted / mass,
            }
        } else {
            FloodingLoad::default()
        }
    }
}
