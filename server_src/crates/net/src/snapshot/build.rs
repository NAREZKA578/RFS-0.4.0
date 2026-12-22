//! Building snapshots from the simulation world: one conversion per entity
//! kind, so a full state carries exactly what the entity exposes.

use rfs_core::entity::{
    CompartmentEntity, PlayerEntity, ProjectileEntity, ShipEntity, StationEntity,
};
use rfs_core::math::{Transform, Vec3f};
use rfs_core::packet::{EntityFlags, EntityType};
use rfs_core::world_position::WorldPosition;

use super::types::{
    CompartmentSnapshot, EntitySnapshot, PlayerSnapshotData, ProjectileSnapshot, ShipSnapshotData,
    StationSnapshotData,
};

impl From<&ShipEntity> for EntitySnapshot {
    fn from(ship: &ShipEntity) -> Self {
        EntitySnapshot {
            entity_id: ship.entity_id,
            entity_type: EntityType::Ship,
            transform: ship.transform,
            position_exact: ship.position_exact,
            velocity: ship.velocity,
            angular_velocity: ship.angular_velocity,
            health: ship.health,
            max_health: ship.max_health,
            flags: ship.flags,
            ship_data: Some(ShipSnapshotData {
                ship_class_id: ship.ship_class_id,
                compartments: ship
                    .compartments
                    .iter()
                    .map(|c| CompartmentSnapshot {
                        compartment_id: c.entity_id,
                        water_level: c.water_level,
                        max_water_level: c.max_water_level,
                        is_sealed: c.is_sealed,
                        is_breached: c.is_breached,
                        fire_intensity: c.fire_intensity,
                        pump_active: c.pump_active,
                        connected_compartments: c.connected_compartments.clone(),
                    })
                    .collect(),
                stations: ship.stations.iter().map(|s| s.entity_id).collect(),
                fuel: ship.fuel,
                max_fuel: ship.max_fuel,
                speed: ship.speed,
                max_speed: ship.max_speed,
                heading: ship.heading,
                rudder_angle: ship.rudder_angle,
                throttle: ship.throttle,
                last_hit: ship.last_hit,
            }),
            station_data: None,
            player_data: None,
        }
    }
}

impl From<&PlayerEntity> for EntitySnapshot {
    fn from(player: &PlayerEntity) -> Self {
        EntitySnapshot {
            entity_id: player.entity_id,
            entity_type: EntityType::Player,
            transform: player.transform,
            position_exact: WorldPosition::from_vec3(player.transform.position),
            velocity: player.velocity,
            angular_velocity: Vec3f::ZERO,
            health: player.health,
            max_health: player.max_health,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: Some(PlayerSnapshotData {
                player_id: player.player_id,
                name: player.name.clone(),
                team: player.team,
                current_station: player.current_station,
                // The ship this player rides, so a client can tell
                // which ship it is on without reverse-engineering station lists.
                current_ship: player.current_ship,
                posture: player.posture,
                health: player.health,
                stamina: player.stamina,
            }),
        }
    }
}

impl From<&StationEntity> for EntitySnapshot {
    fn from(station: &StationEntity) -> Self {
        EntitySnapshot {
            entity_id: station.entity_id,
            entity_type: EntityType::Station,
            transform: station.world_transform,
            position_exact: WorldPosition::from_vec3(station.world_transform.position),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: station.health,
            max_health: station.max_health,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: Some(StationSnapshotData {
                station_type: station.station_type,
                occupant: station.occupant,
                yaw: station.yaw,
                pitch: station.pitch,
                reload_progress: station.reload_progress,
                ammo_type: station.ammo_type,
                is_operational: station.is_operational,
                // Bug №61: carry the full station state the entity exposes.
                ammo_count: station.ammo_count,
                max_ammo: station.max_ammo,
                health: station.health,
                max_health: station.max_health,
                cooldown: station.cooldown,
                max_cooldown: station.max_cooldown,
            }),
            player_data: None,
        }
    }
}

impl From<&CompartmentEntity> for EntitySnapshot {
    fn from(compartment: &CompartmentEntity) -> Self {
        EntitySnapshot {
            entity_id: compartment.entity_id,
            entity_type: EntityType::Compartment,
            transform: Transform::from_position(compartment.world_bounds.center()),
            position_exact: WorldPosition::from_vec3(compartment.world_bounds.center()),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            // Bug №606: a constant `100.0` claimed every compartment was at
            // full health no matter what layer 0 said, so layer 1 contradicted
            // the truth it is supposed to mirror. Compartments have no HP
            // model anywhere (no field in `CompartmentTemplate`, none in
            // `CompartmentState`), and the wire type carries a mandatory
            // `f32`, so the honest mapping is structural: intact = full,
            // breached = destroyed. Flood and fire stay layer 0's job —
            // this field no longer asserts anything those two contradict.
            health: if compartment.is_breached { 0.0 } else { 100.0 },
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }
}

impl From<&ProjectileEntity> for ProjectileSnapshot {
    fn from(projectile: &ProjectileEntity) -> Self {
        ProjectileSnapshot {
            entity_id: projectile.entity_id,
            projectile_type: projectile.projectile_type,
            position: projectile.position_exact,
            velocity: projectile.velocity,
            spawn_tick: projectile.spawn_tick,
            lifetime: projectile.lifetime,
            owner: projectile.owner,
            damage: projectile.damage,
            penetration: projectile.penetration,
        }
    }
}

#[cfg(test)]
mod compartment_entity_snapshot_tests {
    use super::*;
    use rfs_core::entity::{Bounds, CompartmentEntity, EntityId};
    use smallvec::SmallVec;

    fn compartment(is_breached: bool) -> CompartmentEntity {
        let local = Bounds::new(Vec3f::new(-10.0, -5.0, -20.0), Vec3f::new(10.0, 5.0, 20.0));
        CompartmentEntity {
            entity_id: EntityId::new(7),
            ship_id: EntityId::new(1),
            name: "bow".into(),
            local_bounds: local,
            world_bounds: local,
            water_level: 0.0,
            max_water_level: 100.0,
            is_sealed: !is_breached,
            is_breached,
            fire_intensity: 0.0,
            pump_active: false,
            connected_compartments: SmallVec::new(),
            stations: SmallVec::new(),
            pump_capacity: 0.0,
            bulkheads: SmallVec::new(),
        }
    }

    #[test]
    fn an_intact_compartment_reports_full_health() {
        let snapshot = EntitySnapshot::from(&compartment(false));
        assert_eq!(snapshot.health, 100.0);
        assert_eq!(snapshot.max_health, 100.0);
    }

    /// Bug №606, negative control: with the old constant this passes 100.0 and
    /// the assertion below goes red, so the test measures the fix and not the
    /// fixture.
    #[test]
    fn a_breached_compartment_does_not_claim_full_health() {
        let snapshot = EntitySnapshot::from(&compartment(true));
        assert_eq!(
            snapshot.health, 0.0,
            "layer 1 reports full health for a compartment layer 0 marks breached"
        );
        assert_eq!(
            snapshot.max_health, 100.0,
            "the ceiling must stay for ratio math"
        );
    }
}
