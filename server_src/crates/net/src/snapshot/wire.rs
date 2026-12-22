//! Conversions between the snapshot records and the wire types, in both
//! directions, so a full state or a delta can be rebuilt field for field.

use rfs_core::packet::{
    CompartmentState, EntityState, EntityStateUpdate, PlayerStateData, ProjectileState,
    ProjectileStateUpdate, ShipStateData, StateDeltaPacket, StatePacket, StationStateData,
    WireTransform,
};
use rfs_core::time::Tick;
use rfs_core::world_position::{WirePosition, WorldPosition};

use super::delta::{DeltaSnapshot, EntityUpdate, ProjectileUpdate};
use super::types::{
    CompartmentSnapshot, EntitySnapshot, PlayerSnapshotData, ProjectileSnapshot, ShipSnapshotData,
    Snapshot, StationSnapshotData,
};

impl From<&EntityState> for EntitySnapshot {
    fn from(s: &EntityState) -> Self {
        let wire = s.transform;
        EntitySnapshot {
            entity_id: s.entity_id,
            entity_type: s.entity_type,
            position_exact: wire.position_world(),
            transform: wire.into_transform(),
            velocity: s.velocity,
            angular_velocity: s.angular_velocity,
            health: s.health,
            max_health: s.max_health,
            flags: s.flags,
            ship_data: s.ship_data.as_ref().map(ShipSnapshotData::from),
            station_data: s.station_data.as_ref().map(StationSnapshotData::from),
            player_data: s.player_data.as_ref().map(PlayerSnapshotData::from),
        }
    }
}

impl From<&ShipStateData> for ShipSnapshotData {
    fn from(s: &ShipStateData) -> Self {
        ShipSnapshotData {
            ship_class_id: s.ship_class_id,
            compartments: s
                .compartments
                .iter()
                .map(CompartmentSnapshot::from)
                .collect(),
            stations: s.stations.clone(),
            fuel: s.fuel,
            max_fuel: s.max_fuel,
            speed: s.speed,
            max_speed: s.max_speed,
            heading: s.heading,
            rudder_angle: s.rudder_angle,
            throttle: s.throttle,
            // Bug №272 (canceled warnings registry): the wire type carries the hit, so it MUST survive the
            // conversion in both directions. Dropping it here broke the
            // `updated` path: `apply_state_update` rebuilds `ShipSnapshotData`
            // through this `From`, so a hit arriving in an update was silently
            // erased before the client could see it — which is the exact loss
            // the field exists to prevent. The regression test that caught it
            // is `a_client_recovers_the_hit_from_the_layer_alone`.
            last_hit: s.last_hit,
        }
    }
}

impl From<&CompartmentState> for CompartmentSnapshot {
    fn from(s: &CompartmentState) -> Self {
        CompartmentSnapshot {
            compartment_id: s.compartment_id,
            water_level: s.water_level,
            max_water_level: s.max_water_level,
            is_sealed: s.is_sealed,
            is_breached: s.is_breached,
            fire_intensity: s.fire_intensity,
            pump_active: s.pump_active,
            connected_compartments: s.connected_compartments.clone(),
        }
    }
}

impl From<&StationStateData> for StationSnapshotData {
    fn from(s: &StationStateData) -> Self {
        StationSnapshotData {
            station_type: s.station_type,
            occupant: s.occupant,
            yaw: s.yaw,
            pitch: s.pitch,
            reload_progress: s.reload_progress,
            ammo_type: s.ammo_type,
            is_operational: s.is_operational,
            ammo_count: s.ammo_count,
            max_ammo: s.max_ammo,
            health: s.health,
            max_health: s.max_health,
            cooldown: s.cooldown,
            max_cooldown: s.max_cooldown,
        }
    }
}

impl From<&PlayerStateData> for PlayerSnapshotData {
    fn from(s: &PlayerStateData) -> Self {
        PlayerSnapshotData {
            player_id: s.player_id,
            name: s.name.clone(),
            team: s.team,
            current_station: s.current_station,
            // Symmetric with `From<&PlayerEntity>` (wire ↔ snapshot).
            current_ship: s.current_ship,
            posture: s.posture,
            health: s.health,
            stamina: s.stamina,
        }
    }
}

impl From<&ProjectileState> for ProjectileSnapshot {
    fn from(s: &ProjectileState) -> Self {
        ProjectileSnapshot {
            entity_id: s.entity_id,
            projectile_type: s.projectile_type,
            position: s.position.to_world(),
            velocity: s.velocity,
            spawn_tick: s.spawn_tick,
            lifetime: s.lifetime,
            owner: s.owner,
            damage: s.damage,
            penetration: s.penetration,
        }
    }
}

impl From<&StatePacket> for Snapshot {
    fn from(s: &StatePacket) -> Self {
        Snapshot {
            tick: Tick(s.server_tick as u64),
            time: s.server_time,
            entities: s.entities.iter().map(EntitySnapshot::from).collect(),
            projectiles: s.projectiles.iter().map(ProjectileSnapshot::from).collect(),
            events: Vec::new(),
        }
    }
}

impl Snapshot {
    pub fn to_state_packet(&self) -> StatePacket {
        StatePacket {
            server_tick: self.tick.value() as u32,
            server_time: self.time,
            entities: self.entities.iter().map(EntitySnapshot::to_state).collect(),
            projectiles: self
                .projectiles
                .iter()
                .map(ProjectileSnapshot::to_state)
                .collect(),
        }
    }
}

impl ShipSnapshotData {
    pub fn to_state(&self) -> ShipStateData {
        ShipStateData {
            ship_class_id: self.ship_class_id,
            compartments: self
                .compartments
                .iter()
                .map(CompartmentSnapshot::to_state)
                .collect(),
            stations: self.stations.clone(),
            fuel: self.fuel,
            max_fuel: self.max_fuel,
            speed: self.speed,
            max_speed: self.max_speed,
            heading: self.heading,
            rudder_angle: self.rudder_angle,
            throttle: self.throttle,
            last_hit: self.last_hit,
        }
    }
}

impl CompartmentSnapshot {
    pub fn to_state(&self) -> CompartmentState {
        CompartmentState {
            compartment_id: self.compartment_id,
            water_level: self.water_level,
            max_water_level: self.max_water_level,
            is_sealed: self.is_sealed,
            is_breached: self.is_breached,
            fire_intensity: self.fire_intensity,
            pump_active: self.pump_active,
            connected_compartments: self.connected_compartments.clone(),
        }
    }
}

impl StationSnapshotData {
    pub fn to_state(&self) -> StationStateData {
        StationStateData {
            station_type: self.station_type,
            occupant: self.occupant,
            yaw: self.yaw,
            pitch: self.pitch,
            reload_progress: self.reload_progress,
            ammo_type: self.ammo_type,
            is_operational: self.is_operational,
            ammo_count: self.ammo_count,
            max_ammo: self.max_ammo,
            health: self.health,
            max_health: self.max_health,
            cooldown: self.cooldown,
            max_cooldown: self.max_cooldown,
        }
    }
}

impl PlayerSnapshotData {
    pub fn to_state(&self) -> PlayerStateData {
        PlayerStateData {
            player_id: self.player_id,
            name: self.name.clone(),
            team: self.team,
            current_station: self.current_station,
            // Symmetric with `From<&PlayerEntity>` — a field dropped
            // here would silently vanish on a full-state rebuild.
            current_ship: self.current_ship,
            posture: self.posture,
            health: self.health,
            stamina: self.stamina,
        }
    }
}

impl ProjectileSnapshot {
    pub fn to_state(&self) -> ProjectileState {
        ProjectileState {
            entity_id: self.entity_id,
            projectile_type: self.projectile_type,
            position: WirePosition::from_world(self.position),
            velocity: self.velocity,
            spawn_tick: self.spawn_tick,
            lifetime: self.lifetime,
            owner: self.owner,
            damage: self.damage,
            penetration: self.penetration,
        }
    }

    pub fn apply_state_update(&mut self, update: &ProjectileStateUpdate) {
        // Bug №24: only overwrite fields the delta actually carried; None
        // means "unchanged", mirroring EntityStateUpdate semantics.
        if let Some(p) = update.position {
            self.position = p.to_world();
        }
        if let Some(v) = update.velocity {
            self.velocity = v;
        }
        if let Some(l) = update.lifetime {
            self.lifetime = l;
        }
    }
}

impl EntitySnapshot {
    pub fn to_state(&self) -> EntityState {
        EntityState {
            entity_id: self.entity_id,
            entity_type: self.entity_type,
            transform: WireTransform::from_exact_position(self.position_exact, &self.transform),
            velocity: self.velocity,
            angular_velocity: self.angular_velocity,
            health: self.health,
            max_health: self.max_health,
            flags: self.flags,
            ship_data: self.ship_data.as_ref().map(ShipSnapshotData::to_state),
            station_data: self
                .station_data
                .as_ref()
                .map(StationSnapshotData::to_state),
            player_data: self.player_data.as_ref().map(PlayerSnapshotData::to_state),
        }
    }

    pub fn apply_state_update(&mut self, update: &EntityStateUpdate) {
        if let Some(t) = update.transform {
            self.position_exact = t.position_world();
            self.transform = t.into_transform();
        }
        if let Some(v) = update.velocity {
            self.velocity = v;
        }
        if let Some(av) = update.angular_velocity {
            self.angular_velocity = av;
        }
        if let Some(h) = update.health {
            self.health = h;
        }
        if let Some(f) = update.flags {
            self.flags = f;
        }
        if let Some(sd) = &update.ship_data {
            self.ship_data = Some(ShipSnapshotData::from(sd));
        }
        if let Some(sd) = &update.station_data {
            self.station_data = Some(StationSnapshotData::from(sd));
        }
        if let Some(pd) = &update.player_data {
            self.player_data = Some(PlayerSnapshotData::from(pd));
        }
    }
}

impl EntityUpdate {
    pub fn to_state_update(&self) -> EntityStateUpdate {
        EntityStateUpdate {
            entity_id: self.entity_id,
            transform: self.transform.map(|t| {
                WireTransform::from_exact_position(
                    self.position_exact
                        .unwrap_or_else(|| WorldPosition::from_vec3(t.position)),
                    &t,
                )
            }),
            velocity: self.velocity,
            angular_velocity: self.angular_velocity,
            health: self.health,
            flags: self.flags,
            ship_data: self.ship_data.as_ref().map(ShipSnapshotData::to_state),
            station_data: self
                .station_data
                .as_ref()
                .map(StationSnapshotData::to_state),
            player_data: self.player_data.as_ref().map(PlayerSnapshotData::to_state),
        }
    }
}

impl ProjectileUpdate {
    pub fn to_state_update(&self) -> ProjectileStateUpdate {
        ProjectileStateUpdate {
            entity_id: self.entity_id,
            // Bug №24: keep None as None — no zeroing of unchanged fields.
            position: self.position.map(WirePosition::from_world),
            velocity: self.velocity,
            lifetime: self.lifetime,
        }
    }
}

impl DeltaSnapshot {
    pub fn to_state_delta(&self) -> StateDeltaPacket {
        StateDeltaPacket {
            layer: self.layer,
            base_tick: self.base_tick.value() as u32,
            server_tick: self.target_tick.value() as u32,
            server_time: self.target_time,
            is_resync: false,
            created: self.created.iter().map(EntitySnapshot::to_state).collect(),
            updated: self
                .updated
                .iter()
                .map(EntityUpdate::to_state_update)
                .collect(),
            destroyed: self.destroyed.clone(),
            projectile_created: self
                .projectile_created
                .iter()
                .map(ProjectileSnapshot::to_state)
                .collect(),
            projectile_updated: self
                .projectile_updated
                .iter()
                .map(ProjectileUpdate::to_state_update)
                .collect(),
            projectile_destroyed: self.projectile_destroyed.clone(),
        }
    }
}
