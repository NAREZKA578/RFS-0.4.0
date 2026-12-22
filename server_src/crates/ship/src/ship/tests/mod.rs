//! Unit tests for the ship aggregate.
//!
//! The shared fixtures live here; each submodule covers one subject and pulls
//! them in with `use super::*;`.

use super::*;
use rfs_core::entity::{CompartmentTemplate, EntityId, StationTemplate, StationType};
use rfs_core::math::{Bounds as CoreBounds, Transform, Vec3f};
use rfs_damage::damage::DamageTarget;
use rfs_damage::DamageSystem;
use std::sync::Arc;

mod blast;
mod fire_control;
mod geometry;
mod mobility;
mod posts;
mod sinking;
mod systems;
mod water;

fn ship(max_health: f32) -> Ship {
    let cfg = ShipConfig {
        max_health,
        ..Default::default()
    };
    Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()))
}

/// One compartment holding a single gun mount, so a blast has something
/// to destroy.
fn ship_with_station() -> (Ship, EntityId) {
    let cfg = ShipConfig {
        max_health: 1000.0,
        compartments: vec![CompartmentTemplate {
            name: "bridge".into(),
            local_bounds: CoreBounds::new(Vec3f::new(-5.0, -5.0, -5.0), Vec3f::new(5.0, 5.0, 5.0)),
            max_water_level: 100.0,
            pump_capacity: 5.0,
            connected_compartments: Vec::new(),
            bulkheads: Vec::new(),
            stations: vec!["main gun".into()],
        }],
        stations: vec![StationTemplate {
            name: "main gun".into(),
            station_type: StationType::Gun,
            compartment_name: "bridge".into(),
            local_transform: Transform::from_position(Vec3f::ZERO),
            max_health: 50.0,
            max_ammo: 10,
            default_ammo_type: 0,
            cooldown: 1.0,
            yaw_range: (-90.0, 90.0),
            pitch_range: (-30.0, 30.0),
        }],
        ..Default::default()
    };
    // Station ids are derived from the ship id (+2000+index).
    let ship = Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()));
    (ship, EntityId::new(2001))
}

/// `apply_health_damage` is a trait method, so it is reached the same way
/// the damage system reaches it.
fn hurt(s: &Ship, amount: f32) {
    DamageTarget::apply_health_damage(s, amount);
}

/// Runs `n` ticks of one second, which is what drains `sink_timer`.
///
/// `update` takes the state as a parameter rather than mutating the ship's
/// own copy, so each tick is written back with `apply_state`. Without that,
/// damage applied between ticks would read a timer that never advanced.
fn tick(s: &Ship, n: usize) -> ShipState {
    let mut state = s.get_state();
    for _ in 0..n {
        s.update(1.0, &mut state);
        s.apply_state(state.clone());
    }
    state
}

/// Two side-by-side compartments with different vertical extents, so the
/// mass-weighted centre is neither the box centre nor a simple average.
fn ship_with_side_compartments() -> Ship {
    let compartment = |name: &str, min: Vec3f, max: Vec3f| CompartmentTemplate {
        name: name.to_string(),
        local_bounds: CoreBounds::new(min, max),
        max_water_level: 100.0,
        pump_capacity: 0.0,
        connected_compartments: Vec::new(),
        bulkheads: Vec::new(),
        stations: Vec::new(),
    };
    let cfg = ShipConfig {
        max_health: 10000.0,
        compartments: vec![
            compartment(
                "port",
                Vec3f::new(-12.0, -4.0, -10.0),
                Vec3f::new(-4.0, 0.0, 10.0),
            ),
            compartment(
                "starboard",
                Vec3f::new(4.0, -2.0, -10.0),
                Vec3f::new(12.0, 2.0, 10.0),
            ),
        ],
        ..Default::default()
    };
    Ship::new(cfg, EntityId::new(1), Arc::new(DamageSystem::new()))
}
