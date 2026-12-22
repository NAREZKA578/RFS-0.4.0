//! Hull geometry, cheap state accessors and the mobility factors read by the
//! motion integrator.

use super::*;
use rfs_core::entity::{EntityId, StationType};
use rfs_core::math::{Bounds as CoreBounds, Quatf, Transform, Vec3f};

/// World-space half extents of the hull's axis-aligned box for a rotation.
///
/// The hull box is fixed in the ship frame, so an axis-aligned world box that
/// ignored the rotation kept the 300 m long side on Z even with the bow
/// pointing along X — shells crossed the broadside that was really facing
/// them (scan finding). Rotating the three half-axis vectors and summing the
/// absolute components gives the exact AABB of the rotated box.
///
/// The box itself is still the fleet-wide hull extent: a class carries no
/// dimensions of its own on the server, so per-class boxes are not modelled.
pub fn hull_world_half_extents(rotation: Quatf) -> Vec3f {
    let half = rfs_core::entity::SHIP_HULL_HALF_EXTENTS;
    let axes = [
        rotation.mul_vec3(Vec3f::new(half.x, 0.0, 0.0)),
        rotation.mul_vec3(Vec3f::new(0.0, half.y, 0.0)),
        rotation.mul_vec3(Vec3f::new(0.0, 0.0, half.z)),
    ];
    Vec3f::new(
        axes[0].x.abs() + axes[1].x.abs() + axes[2].x.abs(),
        axes[0].y.abs() + axes[1].y.abs() + axes[2].y.abs(),
        axes[0].z.abs() + axes[1].z.abs() + axes[2].z.abs(),
    )
}

impl Ship {
    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }

    pub fn class_id(&self) -> u32 {
        self.config.class_id
    }

    pub fn config(&self) -> &ShipConfig {
        &self.config
    }

    pub fn get_state(&self) -> ShipState {
        self.state.read().clone()
    }

    pub fn apply_state(&self, state: ShipState) {
        *self.state.write() = state;
    }

    pub fn transform(&self) -> Transform {
        self.state.read().transform
    }

    pub fn velocity(&self) -> Vec3f {
        self.state.read().velocity
    }

    pub fn angular_velocity(&self) -> Vec3f {
        self.state.read().angular_velocity
    }

    pub fn health(&self) -> f32 {
        self.state.read().health
    }

    pub fn max_health(&self) -> f32 {
        self.config.max_health
    }

    pub fn fuel(&self) -> f32 {
        self.state.read().fuel
    }

    pub fn max_fuel(&self) -> f32 {
        self.config.max_fuel
    }

    pub fn speed(&self) -> f32 {
        self.state.read().speed
    }

    pub fn heading(&self) -> f32 {
        self.state.read().heading
    }

    pub fn rudder_angle(&self) -> f32 {
        self.state.read().rudder_angle
    }

    pub fn throttle(&self) -> f32 {
        self.state.read().throttle
    }

    pub fn set_throttle(&self, throttle: f32) {
        // Bug №150: f32::clamp passes NaN through — a non-finite throttle
        // poisoned physics. Non-finite inputs are treated as 0.
        let mut state = self.state.write();
        state.throttle = if throttle.is_finite() {
            throttle.clamp(-1.0, 1.0)
        } else {
            0.0
        };
    }

    pub fn set_rudder(&self, angle: f32) {
        // Bug №150: same NaN guard. A non-finite turn_rate must not turn the
        // clamp into a panic (min > max) or into NaN output.
        if !angle.is_finite() {
            return;
        }
        let turn_limit = if self.config.turn_rate.is_finite() {
            self.config.turn_rate.abs()
        } else {
            1.0
        };
        self.state.write().rudder_angle = angle.clamp(-turn_limit, turn_limit);
    }

    pub fn bounds(&self) -> CoreBounds {
        let transform = self.transform();
        let half_size = hull_world_half_extents(transform.rotation);
        CoreBounds::new(
            transform.position - half_size,
            transform.position + half_size,
        )
    }

    pub fn world_to_local(&self, world_pos: Vec3f) -> Vec3f {
        self.transform().inverse().transform_point(world_pos)
    }

    pub fn local_to_world(&self, local_pos: Vec3f) -> Vec3f {
        self.transform().transform_point(local_pos)
    }

    /// Bug №244: this iterated a `HashMap` and returned the first hit. Where
    /// compartment bounds overlap, the answer then depended on hash order —
    /// different between runs and between platforms — so a hit, a shot and a
    /// flood could be attributed to different compartments, and a report could
    /// not be reproduced.
    ///
    /// Sorting by id makes the choice deterministic. Ids are assigned in
    /// template order (`entity_id + 1000 + index`), so the tie-break is the
    /// first compartment in the class file, which is predictable to a player.
    /// `EntityId` derives no `Ord`, so the sort is on its public `u64` rather
    /// than on the wrapper.
    pub fn get_compartment_at(&self, local_pos: Vec3f) -> Option<EntityId> {
        let mut ids: Vec<EntityId> = self.compartments.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        ids.into_iter().find(|id| {
            self.compartments
                .get(id)
                // Scan finding: a box deserialized straight into the struct
                // (bypassing `Bounds::new`, which orders the axes) is inverted
                // and `contains` then answers false for every point. The
                // distance-based reader already normalizes; this one must too.
                .is_some_and(|comp| comp.bounds().normalized().contains(local_pos))
        })
    }

    /// Bug №244, same defect as `get_compartment_at`: station bounds can overlap,
    /// and the first match out of a `HashMap` was not a stable choice.
    pub fn get_station_at(&self, local_pos: Vec3f) -> Option<EntityId> {
        let mut ids: Vec<EntityId> = self.stations.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        ids.into_iter().find(|id| {
            self.stations
                .get(id)
                .is_some_and(|station| station.bounds().contains(local_pos))
        })
    }

    pub fn total_water_volume(&self) -> f32 {
        let state = self.state.read();
        state
            .compartment_states
            .values()
            .map(|c| c.water_level)
            .sum()
    }

    pub fn is_operational(&self) -> bool {
        // One guard: two `read()` calls in one expression can deadlock against
        // a waiting writer under a fair lock (the same class as Bug №70).
        let state = self.state.read();
        state.health > 0.0 && !state.is_sinking
    }

    /// Stage III / 6.1: the machinery state the motion integrator reads.
    pub fn mobility_factors(&self) -> (f32, f32) {
        state_mobility_factors(&self.state.read())
    }

    /// Bug №701: the raw sinking flag, without the "operational" reading on
    /// top. The sim takes the crossing edge across a whole tick — the flag
    /// can flip during `apply_pending_damage` (`apply_health_damage`, №191's
    /// guard), before `update_ships_parallel` captures its pre-tick state —
    /// so the sim needs this before the tick's fallout lands.
    pub fn is_sinking(&self) -> bool {
        self.state.read().is_sinking
    }
}

/// Stage III / 6.1: turn the live station states into the two mobility inputs
/// the hull integrator needs — propulsion and steering, each in `[0, 1]`.
///
/// The tick copy of `ShipState` is the single source of truth: damage lowers
/// station health, pumping/fire can take a post out of service, and repair
/// brings it back. A ship with no engine or helm posts is legacy data: it
/// keeps the old full-authority behaviour rather than being immobilized by
/// an absent record. A non-finite health or maximum is ignored the same way.
///
/// A station that is not operational contributes nothing: it is disabled by
/// the crew or dead from its compartment, and reading only its health gave a
/// taken-down engine full thrust (scan finding).
pub fn state_mobility_factors(state: &ShipState) -> (f32, f32) {
    let mut entries: Vec<_> = state.station_states.iter().collect();
    entries.sort_unstable_by_key(|(id, _)| id.0);

    let mut engine_health = 0.0_f32;
    let mut engines = 0usize;
    let mut helm_health = 0.0_f32;
    let mut helms = 0usize;
    for (_, station) in entries {
        let health = if station.health.is_finite()
            && station.max_health.is_finite()
            && station.max_health > 0.0
        {
            (station.health / station.max_health).clamp(0.0, 1.0)
        } else {
            1.0
        };
        let authority = if station.is_operational { health } else { 0.0 };
        match station.station_type {
            StationType::Engine => {
                engine_health += authority;
                engines += 1;
            }
            StationType::Helm => {
                helm_health += authority;
                helms += 1;
            }
            _ => {}
        }
    }

    let propulsion = if engines > 0 {
        engine_health / engines as f32
    } else {
        1.0
    };
    let steering = if helms > 0 {
        helm_health / helms as f32
    } else {
        1.0
    };
    (propulsion, steering)
}
