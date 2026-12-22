//! The values one tick publishes: per-hull and per-shell updates, the
//! collisions found, and the event stream a client consumes.

use rfs_core::entity::EntityId;
use rfs_core::math::{Transform, Vec3f};
use rfs_core::time::Tick;
use serde::{Deserialize, Serialize};

/// What a projectile ran into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollisionTarget {
    /// Another ship. Existing behaviour.
    Ship,
    /// A solid volume in the world map.
    ///
    /// Nothing in the world takes damage yet — obstacle health is not modelled —
    /// so the kind travels with the event only so a caller does not have to look
    /// it up, and so adding damage later has somewhere to read it from.
    Obstacle(crate::map::ObstacleKind),
}

#[derive(Debug, Clone)]
pub struct CollisionEvent {
    pub tick: Tick,
    pub projectile: EntityId,
    pub target: EntityId,
    /// What `target` is, so a caller does not have to look it up to decide
    /// whether to apply damage.
    pub target_kind: CollisionTarget,
    pub position: Vec3f,
    pub normal: Vec3f,
    pub velocity: Vec3f,
    /// How far into the target the shell ended up, 0..=1. A graze is shallower
    /// than a square hit, and only meaningful for obstacles.
    pub penetration: f32,
}

#[derive(Debug, Clone)]
pub struct TickResult {
    pub tick: Tick,
    pub ship_updates: Vec<ShipUpdate>,
    pub projectile_updates: Vec<ProjectileUpdate>,
    pub collisions: Vec<CollisionEvent>,
    pub events: Vec<GameEvent>,
}

#[derive(Debug, Clone)]
pub struct ShipUpdate {
    pub entity_id: EntityId,
    pub transform: Transform,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub health: f32,
    pub fuel: f32,
    pub speed: f32,
    pub heading: f32,
    pub rudder_angle: f32,
    pub throttle: f32,
}

#[derive(Debug, Clone)]
pub struct ProjectileUpdate {
    pub entity_id: EntityId,
    pub position: Vec3f,
    pub velocity: Vec3f,
    pub lifetime: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GameEvent {
    ShipHit {
        target: EntityId,
        projectile: EntityId,
        position: Vec3f,
        normal: Vec3f,
        damage: f32,
        penetration: f32,
        hit_compartment: Option<EntityId>,
    },
    ShipSunk {
        ship: EntityId,
        position: Vec3f,
    },
    CompartmentFlooded {
        compartment: EntityId,
        water_level: f32,
    },
    StationOccupied {
        station: EntityId,
        player: EntityId,
    },
    StationVacated {
        station: EntityId,
        player: EntityId,
    },
    /// Bug №607: an explosive hit set a compartment on fire.
    FireStarted {
        compartment: EntityId,
        intensity: f32,
    },
    /// Bug №607: a compartment's fire was put out. The layer carries
    /// `fire_intensity` either way, so this event marks the moment rather than
    /// carrying state a client could not otherwise learn.
    FireExtinguished {
        compartment: EntityId,
    },
    /// Two hulls met and the contact did damage.
    ///
    /// The design note asks for the ram to be a different SOURCE of damage,
    /// not a new damage system: the same compartment graph does the work, and
    /// this event exists so a client can tell a ram from a shell.
    ShipRam {
        rammer: EntityId,
        target: EntityId,
        position: Vec3f,
        normal: Vec3f,
        damage: f32,
    },
    /// A shell ended its flight on something.
    ///
    /// Bug №307: a shell that struck a structure used to leave no trace at
    /// all — the shot was spent, the damage was a no-op (a structure has no
    /// health model, and the world is static by the owner's decision), and the
    /// client never heard about it. From the player's side the shell simply
    /// disappeared at the rock. This event is that trace: the shot was spent
    /// HERE.
    ProjectileImpact {
        projectile: EntityId,
        position: Vec3f,
        normal: Vec3f,
    },
    /// Bug №701: the hull's loss became certain — `is_sinking` flipped, the
    /// point of no return (the update's `check_sinking`, or earlier in the
    /// same tick `apply_health_damage`, №191's guard) — and the ship started
    /// to go under. Edge-triggered like №153's transitions: exactly once per
    /// crossing, never once per tick of the drift that follows. `ShipSunk`
    /// keeps naming the position of the wreck when it is finally removed;
    /// this event only marks the moment the loss BECAME the outcome, which is
    /// what evacuation and respawn clocks must be read against. Live through
    /// the server per-crew `PlayerDied` events — the sim cannot name players.
    ShipSinkingStarted {
        ship: EntityId,
    },
}
