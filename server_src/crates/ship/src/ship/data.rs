//! Plain ship data: configuration, tick state, snapshots' source types and the
//! id-stride constants.

use crate::compartment::CompartmentState;
use crate::station::StationState;
use rfs_core::entity::{CompartmentTemplate, EntityId, ShipClass, StationTemplate};
use rfs_core::math::{Transform, Vec3f};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipConfig {
    pub class_id: u32,
    pub name: String,
    pub mass: f32,
    pub max_health: f32,
    pub max_fuel: f32,
    pub max_speed: f32,
    pub acceleration: f32,
    pub turn_rate: f32,
    pub armor_thickness: f32,
    pub center_of_mass: Vec3f,
    pub center_of_buoyancy: Vec3f,
    pub waterline_height: f32,
    pub compartments: Vec<CompartmentTemplate>,
    pub stations: Vec<StationTemplate>,
    pub crew_min: u32,
    pub crew_max: u32,
}

impl Default for ShipConfig {
    fn default() -> Self {
        Self {
            class_id: 1,
            name: "Frigate".to_string(),
            mass: 500000.0,
            max_health: 10000.0,
            max_fuel: 10000.0,
            max_speed: 30.0,
            acceleration: 0.5,
            turn_rate: 1.0,
            armor_thickness: 100.0,
            center_of_mass: Vec3f::new(0.0, -2.0, 0.0),
            center_of_buoyancy: Vec3f::new(0.0, -5.0, 0.0),
            waterline_height: 5.0,
            compartments: Vec::new(),
            stations: Vec::new(),
            crew_min: 10,
            crew_max: 50,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipState {
    pub transform: Transform,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub health: f32,
    pub fuel: f32,
    pub speed: f32,
    pub heading: f32,
    pub rudder_angle: f32,
    pub throttle: f32,
    pub compartment_states: HashMap<EntityId, CompartmentState>,
    pub station_states: HashMap<EntityId, StationState>,
    pub is_sinking: bool,
    pub sink_timer: f32,
    /// Bug №57: one-shot "the ship went under" flag — it lets the sim remove
    /// the ship instead of sinking forever.
    pub has_sunk: bool,
    /// Bug №272: the most recent hit taken, replicated in layer 0.
    ///
    /// Set by `apply_damage` and cleared by the replication layer once it has
    /// been published. It exists because the `ShipHit` event became unreliable
    /// (events carry no state, and the client's world lives in the layers), and
    /// the impact normal plus the struck compartment were the only parts of an
    /// event that no layer carried — so without this, losing the event packet
    /// would lose the hit effect and the survivability feedback.
    ///
    /// `None` means "nothing new to publish". The replication side consumes it,
    /// so it is a one-shot marker rather than history.
    pub last_hit: Option<HitMark>,
}

/// Bug №272: durable record of one hit, carried in the ship layer so the client
/// can draw the impact without relying on an event packet.
///
/// Separate from the `ShipHit` event on purpose: the event is a notification
/// that may be lost, this is state that is diffed and eventually consistent.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HitMark {
    /// Simulation tick the hit landed on.
    pub tick: u64,
    /// Impact point in the WORLD frame (plan §8.1: ship state is local, this is
    /// the one-time transform to world).
    pub position: Vec3f,
    /// Surface normal in the world frame.
    pub normal: Vec3f,
    /// Compartment that took the hit, when the point resolved to one.
    pub compartment: Option<EntityId>,
    pub damage: f32,
}

/// Stage III / 6.2: sea water already inside the hull, reduced to the two
/// numbers the hydrostatic integrator needs. `water_level` in a compartment is
/// a volume in the class's own water units; sea water weighs the shared ocean
/// density per unit.
pub const FLOODING_WATER_DENSITY: f32 = rfs_core::ocean::SEAWATER_DENSITY_KG_PER_M3;

/// Stage III / 6.2: a compartment whose capacity is at least this share of
/// the ship's total is a main space (engine room, magazine, hold). Losing one
/// of these completely is fatal, even before the whole hull has filled.
pub const CRITICAL_COMPARTMENT_CAPACITY_SHARE: f32 = 0.2;

/// Stage III / 6.2: fraction of the ship's total compartment capacity that,
/// once shipped as water, means the hull is lost. Distinct from a single
/// compartment's flooded threshold: this one decides whether the whole ship
/// is gone.
///
/// The number is stated once, next to the other fill ratios in the damage
/// graph (the lower layer, shared with the propagation model), and re-exported
/// here under the path the ship code has always used.
pub use rfs_damage::graph::TOTAL_LOSS_FILL_RATIO;

/// Stage III / 6.2: the load shipped water puts on a hull.
///
/// A view, not a second copy: both numbers are derived from the live
/// `ShipState` every tick, so pumping water out immediately lightens the ship.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct FloodingLoad {
    /// Mass of the water inside the hull, kg.
    pub water_mass: f32,
    /// Mass-weighted centre of that water in the SHIP'S LOCAL frame.
    pub center_of_mass: Vec3f,
}

impl Default for ShipState {
    fn default() -> Self {
        Self {
            transform: Transform::IDENTITY,
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: 10000.0,
            fuel: 10000.0,
            speed: 0.0,
            heading: 0.0,
            rudder_angle: 0.0,
            throttle: 0.0,
            compartment_states: HashMap::new(),
            station_states: HashMap::new(),
            is_sinking: false,
            sink_timer: 0.0,
            has_sunk: false,
            last_hit: None,
        }
    }
}

/// One ship owns a 10 000-wide id stride: compartments at `+1000+rank`,
/// stations at `+2000+rank`, bulkheads at `+3000+compartment*8+rank`.
///
/// The compartment cap is set by the bulkhead region, not by the 1 000 slots
/// of its own region: 875 compartments × 8 bulkheads fills `+3000..+10000`
/// exactly, and compartment 876's first bulkhead would be this ship's
/// `+10000` — the next ship's first compartment (scan finding).
pub const MAX_COMPARTMENTS: usize = 875;
/// Stations live in the next 1 000-wide region; the cap keeps them out of the
/// bulkhead region.
pub const MAX_STATIONS: usize = 900;
/// Bulkheads per compartment, the width one compartment owns in its region.
pub const MAX_BULKHEADS_PER_COMPARTMENT: usize = 8;

impl From<ShipClass> for ShipConfig {
    fn from(class: ShipClass) -> Self {
        Self {
            class_id: class.class_id,
            name: class.name,
            mass: class.displacement * 1000.0,
            max_health: class.max_health,
            max_fuel: class.max_fuel,
            max_speed: class.max_speed,
            acceleration: class.acceleration,
            turn_rate: class.turn_rate,
            armor_thickness: class.armor_thickness,
            center_of_mass: Vec3f::new(0.0, -2.0, 0.0),
            center_of_buoyancy: Vec3f::new(0.0, -5.0, 0.0),
            waterline_height: 5.0,
            compartments: class.compartments,
            stations: class.stations,
            crew_min: class.crew_min,
            crew_max: class.crew_max,
        }
    }
}
