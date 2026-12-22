//! The ship aggregate, split by concern.
//!
//! It used to be one `ship.rs`. Every public item keeps its old
//! `rfs_ship::ship::Foo` path through the re-exports below.

use crate::compartment::Compartment;
use crate::station::Station;
use parking_lot::RwLock;
use rfs_core::entity::EntityId;
use rfs_damage::damage::DamageSystem;
use std::collections::HashMap;
use std::sync::Arc;

mod build;
mod damage;
mod data;
mod engineering;
mod fire;
mod flooding;
mod hull;
mod snapshot;
mod stations;
mod update;

#[cfg(test)]
mod tests;

pub use data::{
    FloodingLoad, HitMark, ShipConfig, ShipState, CRITICAL_COMPARTMENT_CAPACITY_SHARE,
    FLOODING_WATER_DENSITY, MAX_BULKHEADS_PER_COMPARTMENT, MAX_COMPARTMENTS, MAX_STATIONS,
    TOTAL_LOSS_FILL_RATIO,
};
pub use hull::{hull_world_half_extents, state_mobility_factors};
pub use snapshot::{ShipCompartmentSnapshot, ShipSnapshot, ShipStationSnapshot};

pub struct Ship {
    config: ShipConfig,
    state: RwLock<ShipState>,
    pub(crate) compartments: HashMap<EntityId, Compartment>,
    pub(crate) stations: HashMap<EntityId, Station>,
    damage_system: Arc<DamageSystem>,
    entity_id: EntityId,
}
