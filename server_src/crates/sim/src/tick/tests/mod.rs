//! Tests for the tick, grouped by subject.

use super::*;

use rfs_core::math::Vec3f;
use rfs_core::packet::ProjectileType;

use crate::world_position::WorldPosition;

mod collisions;
mod combat;
mod determinism;
mod lock_order;
mod projectiles;
mod ram;
mod ships;
mod weather_ocean;

fn shell(id: u64) -> Projectile {
    Projectile {
        entity_id: EntityId::new(id),
        projectile_type: ProjectileType::Cannonball,
        position: Vec3f::ZERO,
        prev_position: Vec3f::ZERO,
        position_exact: WorldPosition::ZERO,
        prev_position_exact: WorldPosition::ZERO,
        velocity: Vec3f::new(400.0, 0.0, 0.0),
        spawn_tick: Tick(0),
        lifetime: 0.0,
        max_lifetime: 12.0,
        distance_traveled: 0.0,
        owner: EntityId::new(1),
        weapon: EntityId::new(2001),
        damage: 100.0,
        penetration: 50.0,
        explosion_radius: 0.0,
        ricochet_count: 0,
    }
}

/// A world a shell and a ship can both be reasoned about, small enough that
/// the numbers below are legible.
///
/// The rock sits within one tick of shell travel from the origin: a shell
/// covers `FIXED_DT * velocity` per tick, so a rock placed further out would
/// need the test to reproduce that arithmetic to place the shell correctly.
fn test_world() -> crate::map::WorldMap {
    crate::map::WorldMap {
        name: "tick-test".into(),
        bounds: rfs_core::math::Bounds::new(
            Vec3f::new(-1000.0, -1000.0, -1000.0),
            Vec3f::new(1000.0, 1000.0, 1000.0),
        ),
        obstacles: vec![crate::map::MapObstacle {
            id: 100_001,
            bounds: rfs_core::math::Bounds::new(
                Vec3f::new(5.0, -10.0, -10.0),
                Vec3f::new(25.0, 10.0, 10.0),
            ),
            kind: crate::map::ObstacleKind::Structure,
        }],
    }
}
