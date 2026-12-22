//! Replication snapshots: the flat view of a ship sent over the wire.

use super::*;
use rfs_core::entity::{EntityId, StationType};
use rfs_core::math::{Transform, Vec3f};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipSnapshot {
    pub entity_id: EntityId,
    pub class_id: u32,
    pub transform: Transform,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub health: f32,
    pub fuel: f32,
    pub speed: f32,
    pub heading: f32,
    pub rudder_angle: f32,
    pub throttle: f32,
    pub compartments: Vec<ShipCompartmentSnapshot>,
    pub stations: Vec<ShipStationSnapshot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipCompartmentSnapshot {
    pub entity_id: EntityId,
    pub water_level: f32,
    pub is_sealed: bool,
    pub is_breached: bool,
    pub fire_intensity: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShipStationSnapshot {
    pub entity_id: EntityId,
    pub station_type: StationType,
    pub occupant: Option<EntityId>,
    pub yaw: f32,
    pub pitch: f32,
    pub reload_progress: f32,
    pub ammo_type: u8,
    pub is_operational: bool,
}

impl From<&Ship> for ShipSnapshot {
    fn from(ship: &Ship) -> Self {
        let state = ship.get_state();
        Self {
            entity_id: ship.entity_id(),
            class_id: ship.class_id(),
            transform: state.transform,
            velocity: state.velocity,
            angular_velocity: state.angular_velocity,
            health: state.health,
            fuel: state.fuel,
            speed: state.speed,
            heading: state.heading,
            rudder_angle: state.rudder_angle,
            throttle: state.throttle,
            compartments: state
                .compartment_states
                .iter()
                .map(|(id, s)| ShipCompartmentSnapshot {
                    entity_id: *id,
                    water_level: s.water_level,
                    is_sealed: s.is_sealed,
                    is_breached: s.is_breached,
                    fire_intensity: s.fire_intensity,
                })
                .collect(),
            stations: state
                .station_states
                .iter()
                .map(|(id, s)| ShipStationSnapshot {
                    entity_id: *id,
                    station_type: s.station_type,
                    occupant: s.occupant,
                    yaw: s.yaw,
                    pitch: s.pitch,
                    reload_progress: s.reload_progress,
                    ammo_type: s.ammo_type,
                    is_operational: s.is_operational,
                })
                .collect(),
        }
    }
}
