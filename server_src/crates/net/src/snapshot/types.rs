//! Snapshot types: the full state of one tick and the per-entity,
//! per-compartment, per-station, per-player and per-projectile records it
//! carries, plus the hard caps that bound them.

use rfs_core::entity::HitMark;
use rfs_core::math::{Transform, Vec3f};
use rfs_core::packet::{
    EntityFlags, EntityId, EntityType, GameEvent, PlayerPosture, ProjectileType, StationType,
};
use rfs_core::time::Tick;
use rfs_core::world_position::WorldPosition;
use smallvec::SmallVec;

/// Bug №20: hard caps so a corrupt/malicious snapshot cannot balloon client
/// memory through the interpolator. Normal snapshots are hundreds of entries.
pub const MAX_ENTITIES_PER_SNAPSHOT: usize = 4096;
pub const MAX_PROJECTILES_PER_SNAPSHOT: usize = 2048;

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub tick: Tick,
    pub time: f64,
    pub entities: Vec<EntitySnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub events: Vec<GameEvent>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntitySnapshot {
    pub entity_id: EntityId,
    pub entity_type: EntityType,
    pub transform: Transform,
    /// A12: the f64 authority behind `transform.position`. Ships carry the
    /// simulation's accumulator; every other entity publishes its f32 view.
    pub position_exact: WorldPosition,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub health: f32,
    pub max_health: f32,
    pub flags: EntityFlags,
    pub ship_data: Option<ShipSnapshotData>,
    pub station_data: Option<StationSnapshotData>,
    pub player_data: Option<PlayerSnapshotData>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShipSnapshotData {
    pub ship_class_id: u32,
    pub compartments: Vec<CompartmentSnapshot>,
    pub stations: Vec<EntityId>,
    pub fuel: f32,
    pub max_fuel: f32,
    pub speed: f32,
    pub max_speed: f32,
    pub heading: f32,
    pub rudder_angle: f32,
    pub throttle: f32,
    /// Bug №272 (canceled warnings registry): the most recent hit this ship took, so the hit effect does
    /// not depend on the `ShipHit` EVENT arriving.
    ///
    /// This exists because variant A of bug №272 (canceled warnings registry) makes events unreliable, and
    /// the impact normal plus the struck compartment were the ONLY parts of an
    /// event that no layer carried. Everything else an event reports — health,
    /// flooding, occupancy, projectile position — was already in a layer, so
    /// the loss was cosmetic. This makes the last one recoverable too.
    ///
    /// Deliberately "most recent", not "this tick": two shells can strike in
    /// one tick, and a layer delta is built by diffing two snapshots, so a
    /// per-tick hit list would have to accumulate a list to stay correct.
    /// Carrying one entry per ship keeps the layer a true diffable state and
    /// still guarantees the effect has something to draw.
    pub last_hit: Option<HitMark>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompartmentSnapshot {
    pub compartment_id: EntityId,
    pub water_level: f32,
    pub max_water_level: f32,
    pub is_sealed: bool,
    pub is_breached: bool,
    pub fire_intensity: f32,
    /// Bug №61: mirrors `CompartmentState.pump_active` instead of dropping it.
    pub pump_active: bool,
    pub connected_compartments: SmallVec<[EntityId; 4]>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StationSnapshotData {
    pub station_type: StationType,
    pub occupant: Option<EntityId>,
    pub yaw: f32,
    pub pitch: f32,
    pub reload_progress: f32,
    pub ammo_type: u8,
    // Bug №61: the station's full live suite makes it onto the wire now.
    pub ammo_count: u32,
    pub max_ammo: u32,
    pub health: f32,
    pub max_health: f32,
    pub cooldown: f32,
    pub max_cooldown: f32,
    pub is_operational: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerSnapshotData {
    pub player_id: u32,
    pub name: String,
    pub team: u8,
    pub current_station: Option<EntityId>,
    /// Which ship this player is on.
    ///
    /// The player's position is derived from the ship's transform
    /// (`local_to_world`), so without this a client cannot tell which ship it
    /// is riding — it has to guess by matching station lists. A bot that wants
    /// to occupy a gun or aim at an enemy needs it directly, and so does any
    /// real client drawing a HUD.
    pub current_ship: Option<EntityId>,
    pub posture: PlayerPosture,
    pub health: f32,
    pub stamina: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProjectileSnapshot {
    pub entity_id: EntityId,
    pub projectile_type: ProjectileType,
    /// A12: f64 end to end on this side of the wire. Interpolation and delta
    /// comparison stay in f64; only the scene boundary converts to f32.
    pub position: WorldPosition,
    pub velocity: Vec3f,
    pub spawn_tick: u32,
    pub lifetime: f32,
    pub owner: EntityId,
    pub damage: f32,
    pub penetration: f32,
}
