use parking_lot::RwLock;
use rfs_core::entity::{
    CompartmentEntity, PlayerEntity, ProjectileEntity, ShipEntity, SpatialEntity, StationEntity,
};
use rfs_core::math::Vec3f;
use rfs_core::spatial::{EntityId, InterestConfig, InterestLayer, InterestMask, SpatialGrid};
use smallvec::SmallVec;
use std::collections::{HashMap, HashSet};

pub struct InterestManager {
    config: InterestConfig,
    ship_grid: RwLock<SpatialGrid<ShipEntity>>,
    player_grid: RwLock<SpatialGrid<PlayerEntity>>,
    station_grid: RwLock<SpatialGrid<StationEntity>>,
    projectile_grid: RwLock<SpatialGrid<ProjectileEntity>>,
    compartment_grid: RwLock<SpatialGrid<CompartmentEntity>>,
    player_interests: RwLock<HashMap<u32, PlayerInterest>>,
    entity_layers: RwLock<HashMap<EntityId, InterestLayer>>,
    /// Stage I: explicit owner for entity-bound ids the interest grids do not
    /// carry (bulkheads, pumps). An untracked id is no longer a free pass to
    /// every viewer: an emitter must register the owner once, and the event
    /// then inherits exactly the owner's visibility.
    subject_owners: RwLock<HashMap<EntityId, EntityId>>,
}

#[derive(Debug, Clone)]
pub struct PlayerInterest {
    pub player_id: u32,
    pub ship_id: EntityId,
    pub position: Vec3f,
    pub visible_ships: HashSet<EntityId>,
    pub visible_stations: HashSet<EntityId>,
    pub visible_players: HashSet<EntityId>,
    pub visible_projectiles: HashSet<EntityId>,
    pub visible_compartments: HashSet<EntityId>,
}

impl Default for PlayerInterest {
    fn default() -> Self {
        Self {
            player_id: 0,
            ship_id: EntityId::nil(),
            position: Vec3f::ZERO,
            visible_ships: HashSet::new(),
            visible_stations: HashSet::new(),
            visible_players: HashSet::new(),
            visible_projectiles: HashSet::new(),
            visible_compartments: HashSet::new(),
        }
    }
}

impl InterestManager {
    pub fn new(config: InterestConfig) -> Self {
        Self {
            config,
            ship_grid: RwLock::new(SpatialGrid::new()),
            player_grid: RwLock::new(SpatialGrid::new()),
            station_grid: RwLock::new(SpatialGrid::new()),
            projectile_grid: RwLock::new(SpatialGrid::new()),
            compartment_grid: RwLock::new(SpatialGrid::new()),
            player_interests: RwLock::new(HashMap::new()),
            entity_layers: RwLock::new(HashMap::new()),
            subject_owners: RwLock::new(HashMap::new()),
        }
    }

    /// MATCH-02: a new match has none of the old world in view.
    ///
    /// Every grid, visibility set and owner mapping is emptied. One lock at a
    /// time, same as the add/remove paths, so a concurrent reader sees either
    /// the old row or the empty table — never a half-cleared grid.
    pub fn reset(&self) {
        self.ship_grid.write().clear();
        self.player_grid.write().clear();
        self.station_grid.write().clear();
        self.projectile_grid.write().clear();
        self.compartment_grid.write().clear();
        self.player_interests.write().clear();
        self.entity_layers.write().clear();
        self.subject_owners.write().clear();
    }

    /// Stage I: declare that an untracked event subject belongs to a tracked
    /// entity. Bulkheads and pumps have no spatial grid of their own, so this
    /// is the explicit rule that lets their state changes use the owning
    /// ship's interest instead of bypassing it.
    pub fn register_subject_owner(&self, subject: EntityId, owner: EntityId) {
        self.subject_owners.write().insert(subject, owner);
    }

    pub fn unregister_subject_owner(&self, subject: EntityId) {
        self.subject_owners.write().remove(&subject);
    }

    pub fn add_ship(&self, ship: ShipEntity) {
        let entity_id = ship.entity_id();
        self.entity_layers
            .write()
            .insert(entity_id, InterestLayer::SHIP);
        self.ship_grid.write().insert(ship);
    }

    pub fn remove_ship(&self, entity_id: EntityId) {
        self.ship_grid.write().remove(entity_id);
        self.entity_layers.write().remove(&entity_id);
        // Attachments registered against this hull must not outlive it: a
        // stale owner mapping is just another way to leak a dead ship's
        // events to whoever could once see it.
        self.subject_owners
            .write()
            .retain(|_, owner| *owner != entity_id);
    }

    /// Bug №605: a hull the simulation dropped must leave together with the
    /// interior that hangs off it. Removing the hull alone left every
    /// compartment and station of the wreck in the grids, where they kept
    /// replicating to every player forever.
    pub fn retire_ship(
        &self,
        ship_id: EntityId,
        compartment_ids: &[EntityId],
        station_ids: &[EntityId],
    ) {
        self.remove_ship(ship_id);
        for id in compartment_ids {
            self.remove_compartment(*id);
        }
        for id in station_ids {
            self.remove_station(*id);
        }
    }

    pub fn update_ship(&self, ship: ShipEntity) {
        self.ship_grid.write().insert(ship);
    }

    pub fn add_player(&self, player: PlayerEntity, ship_id: EntityId) {
        let entity_id = player.entity_id();
        let player_id = player.player_id;
        let position = player.position();
        self.entity_layers
            .write()
            .insert(entity_id, InterestLayer::PLAYER);
        self.player_grid.write().insert(player);

        let mut interests = self.player_interests.write();
        interests.insert(
            player_id,
            PlayerInterest {
                player_id,
                ship_id,
                position,
                visible_ships: HashSet::new(),
                visible_stations: HashSet::new(),
                visible_players: HashSet::new(),
                visible_projectiles: HashSet::new(),
                visible_compartments: HashSet::new(),
            },
        );
    }

    pub fn remove_player(&self, player_id: u32, entity_id: EntityId) {
        self.player_grid.write().remove(entity_id);
        self.entity_layers.write().remove(&entity_id);
        self.player_interests.write().remove(&player_id);
    }

    pub fn update_player(&self, player: PlayerEntity) {
        let player_id = player.player_id;
        let position = player.position();
        // Bug №174: `current_ship` is an `Option`, so a player who left their
        // ship reports `None` — reading only the `Some(..)` case meant the
        // stored `ship_id` kept pointing at the ship they just left, and they
        // went on seeing that ship's compartments, stations and crew forever.
        let ship_id = player.current_ship.unwrap_or(EntityId::nil());

        self.player_grid.write().insert(player.clone());

        if let Some(interests) = self.player_interests.write().get_mut(&player_id) {
            interests.position = position;
            // Assign unconditionally, including the nil case: leaving a ship
            // must clear the interest, not preserve it.
            interests.ship_id = ship_id;
        }
    }

    pub fn add_station(&self, station: StationEntity) {
        // Bug №174: stations were filed under `InterestLayer::PLAYER`, so
        // `should_replicate_entity` only ever matched them through
        // `visible_players` — and `compute_interest` populates `visible_players`
        // from `current_ship == ship_id` while filling `visible_stations` from
        // `station.ship_id == ship_id`. A station was therefore replicated only
        // by accident, whenever a player happened to be a member of that ship,
        // and `get_replication_mask` reported the wrong layer to the rest of
        // the stack. Stations have their own layer.
        self.entity_layers
            .write()
            .insert(station.entity_id(), InterestLayer::COMPARTMENTS);
        self.station_grid.write().insert(station);
    }

    pub fn remove_station(&self, entity_id: EntityId) {
        self.station_grid.write().remove(entity_id);
        self.entity_layers.write().remove(&entity_id);
    }

    pub fn update_station(&self, station: StationEntity) {
        self.station_grid.write().insert(station);
    }

    pub fn add_projectile(&self, projectile: ProjectileEntity) {
        self.entity_layers
            .write()
            .insert(projectile.entity_id(), InterestLayer::PROJECTILES);
        self.projectile_grid.write().insert(projectile);
    }

    pub fn remove_projectile(&self, entity_id: EntityId) {
        self.projectile_grid.write().remove(entity_id);
        self.entity_layers.write().remove(&entity_id);
    }

    pub fn update_projectile(&self, projectile: ProjectileEntity) {
        self.projectile_grid.write().insert(projectile);
    }

    pub fn add_compartment(&self, compartment: CompartmentEntity) {
        self.entity_layers
            .write()
            .insert(compartment.entity_id(), InterestLayer::COMPARTMENTS);
        self.compartment_grid.write().insert(compartment);
    }

    pub fn remove_compartment(&self, entity_id: EntityId) {
        self.compartment_grid.write().remove(entity_id);
        self.entity_layers.write().remove(&entity_id);
    }

    pub fn update_compartment(&self, compartment: CompartmentEntity) {
        self.compartment_grid.write().insert(compartment);
    }

    /// Bug #868: iterate without cloning all entities into an intermediate Vec.
    /// build_snapshot uses these to convert directly into snapshot records.
    pub fn for_each_ship(&self, mut f: impl FnMut(&ShipEntity)) {
        self.ship_grid.read().for_each_entity(&mut f);
    }

    pub fn for_each_player(&self, mut f: impl FnMut(&PlayerEntity)) {
        self.player_grid.read().for_each_entity(&mut f);
    }

    pub fn for_each_station(&self, mut f: impl FnMut(&StationEntity)) {
        self.station_grid.read().for_each_entity(&mut f);
    }

    pub fn for_each_compartment(&self, mut f: impl FnMut(&CompartmentEntity)) {
        self.compartment_grid.read().for_each_entity(&mut f);
    }

    pub fn for_each_projectile(&self, mut f: impl FnMut(&ProjectileEntity)) {
        self.projectile_grid.read().for_each_entity(&mut f);
    }

    /// Bug #868: counts for snapshot pre-allocation without building intermediate Vecs.
    pub fn snapshot_entity_counts(&self) -> (usize, usize, usize, usize, usize) {
        let ships = self.ship_grid.read().entity_count();
        let stations = self.station_grid.read().entity_count();
        let players = self.player_grid.read().entity_count();
        let compartments = self.compartment_grid.read().entity_count();
        let projectiles = self.projectile_grid.read().entity_count();
        (ships, stations, players, compartments, projectiles)
    }

    /// Recompute a player's visible sets in place, without cloning.
    ///
    /// This is the per-tick hot path's worker. The previous body cloned the
    /// whole `PlayerInterest` out of the map, built five fresh `HashSet`s, then
    /// cloned the whole structure again on write-back. This version reads only
    /// the small scalars up front, does the grid queries lock-free, and then
    /// clears+refills the stored sets under a single write lock.
    ///
    /// `due` selects the layers to refresh, in `InterestLayer` order. The live
    /// path refreshes each layer at the rate the config declares for it;
    /// `compute_interest` asks for all of them.
    fn recompute_interest_layers(&self, player_id: u32, due: [bool; 4]) {
        use smallvec::SmallVec;
        type Ids = SmallVec<[EntityId; 24]>;

        // Read only the scalars we need. An unknown id must not be created
        // (Bug №19: untracked ids otherwise pollute the map forever).
        let (ship_id, position) = {
            let interests = self.player_interests.read();
            match interests.get(&player_id) {
                Some(i) => (i.ship_id, i.position),
                None => return,
            }
        };

        let mut visible_ships: Ids = SmallVec::new();
        if due[InterestLayer::SHIP.0 as usize] {
            let ship_grid = self.ship_grid.read();
            for ship in ship_grid.query_radius(position, self.config.ship_radius) {
                visible_ships.push(ship.entity_id());
            }
        }

        let mut visible_stations: Ids = SmallVec::new();
        let mut visible_players: Ids = SmallVec::new();
        let mut visible_compartments: Ids = SmallVec::new();
        if !ship_id.is_nil() {
            // Same-ship content is filtered by `ship_id`, not by distance:
            // the radius only has to cover the hull (see
            // SAME_SHIP_INTERIOR_RADIUS), or a crew member at the bow loses
            // the stern station of their own ship.
            let interior_radius = self.config.player_radius.max(SAME_SHIP_INTERIOR_RADIUS);
            let compartment_radius = self
                .config
                .compartments_radius
                .max(SAME_SHIP_INTERIOR_RADIUS);
            if due[InterestLayer::COMPARTMENTS.0 as usize] {
                {
                    let station_grid = self.station_grid.read();
                    for station in station_grid.query_radius(position, interior_radius) {
                        if station.ship_id == ship_id {
                            visible_stations.push(station.entity_id());
                        }
                    }
                }
                {
                    let compartment_grid = self.compartment_grid.read();
                    for comp in compartment_grid.query_radius(position, compartment_radius) {
                        if comp.ship_id == ship_id {
                            visible_compartments.push(comp.entity_id());
                        }
                    }
                }
            }
            if due[InterestLayer::PLAYER.0 as usize] {
                let player_grid = self.player_grid.read();
                for player in player_grid.query_radius(position, interior_radius) {
                    if player.current_ship == Some(ship_id) {
                        visible_players.push(player.entity_id());
                    }
                }
            }
        }

        let mut visible_projectiles: Ids = SmallVec::new();
        if due[InterestLayer::PROJECTILES.0 as usize] {
            let projectile_grid = self.projectile_grid.read();
            for proj in projectile_grid.query_radius(position, self.config.projectiles_radius) {
                visible_projectiles.push(proj.entity_id());
            }
        }

        // One write lock; only the refreshed layers are clear+refilled in
        // place, so a skipped layer keeps the set its last pass produced.
        let mut interests = self.player_interests.write();
        if let Some(interest) = interests.get_mut(&player_id) {
            if due[InterestLayer::SHIP.0 as usize] {
                interest.visible_ships.clear();
                interest.visible_ships.extend(visible_ships);
            }
            if due[InterestLayer::COMPARTMENTS.0 as usize] {
                interest.visible_stations.clear();
                interest.visible_stations.extend(visible_stations);
                interest.visible_compartments.clear();
                interest.visible_compartments.extend(visible_compartments);
            }
            if due[InterestLayer::PLAYER.0 as usize] {
                interest.visible_players.clear();
                interest.visible_players.extend(visible_players);
            }
            if due[InterestLayer::PROJECTILES.0 as usize] {
                interest.visible_projectiles.clear();
                interest.visible_projectiles.extend(visible_projectiles);
            }
        }
    }

    fn recompute_interest_in_place(&self, player_id: u32) {
        self.recompute_interest_layers(player_id, [true; 4]);
    }

    pub fn compute_interest(&self, player_id: u32) -> PlayerInterest {
        // In-place recompute, then clone only the final structure for the
        // caller (tests and one-off callers). The hot path uses
        // `recompute_interest_in_place` directly and pays no clone.
        self.recompute_interest_in_place(player_id);
        self.player_interests
            .read()
            .get(&player_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn get_interest(&self, player_id: u32) -> Option<PlayerInterest> {
        self.player_interests.read().get(&player_id).cloned()
    }

    /// Is this player tracked yet?
    ///
    /// Bug №164: the server sent a connection's first full state before the
    /// game layer had registered the player, and `should_replicate_entity`
    /// answers `false` for an unknown viewer. The caller uses this to hold the
    /// first full back until replication can actually produce content.
    pub fn has_player(&self, player_id: u32) -> bool {
        self.player_interests.read().contains_key(&player_id)
    }

    pub fn should_replicate_entity(
        &self,
        viewer_player_id: u32,
        target_entity_id: EntityId,
    ) -> bool {
        let interests = self.player_interests.read();
        if let Some(interest) = interests.get(&viewer_player_id) {
            let layers = self.entity_layers.read();
            if let Some(&layer) = layers.get(&target_entity_id) {
                match layer {
                    InterestLayer::SHIP => interest.visible_ships.contains(&target_entity_id),
                    // Bug №174: stations are filed under COMPARTMENTS, and
                    // `compute_interest` fills `visible_stations` from
                    // `station.ship_id == ship_id`. Check both sets, otherwise
                    // stations never replicate.
                    InterestLayer::COMPARTMENTS => {
                        interest.visible_compartments.contains(&target_entity_id)
                            || interest.visible_stations.contains(&target_entity_id)
                    }
                    InterestLayer::PLAYER => interest.visible_players.contains(&target_entity_id),
                    InterestLayer::PROJECTILES => {
                        interest.visible_projectiles.contains(&target_entity_id)
                    }
                    InterestLayer::ALL => true,
                    InterestLayer(_) => false,
                }
            } else {
                false
            }
        } else {
            false
        }
    }

    /// The same rule as `should_replicate_entity`, with one explicit escape
    /// hatch for ids the spatial grids do not carry.
    ///
    /// Bug №635. `broadcast_event` used to send every event to every connection
    /// while snapshots were built per interest, so a ship at the far end of the
    /// map was invisible in a client's snapshot yet fully described by its
    /// events. Events now go through the same gate.
    ///
    /// The old carve-out returned `true` for ANY untracked id. That kept
    /// bulkhead and pump state from going silent, but it also turned an
    /// unregistered id into a category-wide broadcast: a forged or simply
    /// unknown subject reached every viewer. Now an untracked subject is
    /// visible only when [`Self::register_subject_owner`] has bound it to an
    /// entity the grids do track. Match/team state names no subject at all and
    /// is handled by `event_reaches` before this method is called.
    pub fn should_replicate_subject(&self, viewer_player_id: u32, subject: EntityId) -> bool {
        let owner = self.subject_owners.read().get(&subject).copied();
        match owner {
            Some(owner) => self.should_replicate_entity(viewer_player_id, owner),
            None => self.should_replicate_entity(viewer_player_id, subject),
        }
    }

    pub fn get_replication_mask(
        &self,
        viewer_player_id: u32,
        target_entity_id: EntityId,
    ) -> InterestMask {
        let interests = self.player_interests.read();
        if let Some(interest) = interests.get(&viewer_player_id) {
            let layers = self.entity_layers.read();
            if let Some(&layer) = layers.get(&target_entity_id) {
                let mut mask = InterestMask::empty();
                match layer {
                    InterestLayer::SHIP => {
                        if interest.visible_ships.contains(&target_entity_id) {
                            mask |= InterestMask::SHIP;
                        }
                    }
                    InterestLayer::COMPARTMENTS => {
                        // Bug №174: stations share this layer.
                        if interest.visible_compartments.contains(&target_entity_id)
                            || interest.visible_stations.contains(&target_entity_id)
                        {
                            mask |= InterestMask::COMPARTMENTS;
                        }
                    }
                    InterestLayer::PLAYER => {
                        // Bug №174: players only — stations moved out of this
                        // layer, so do not leak them into the player mask.
                        if interest.visible_players.contains(&target_entity_id) {
                            mask |= InterestMask::PLAYER;
                        }
                    }
                    InterestLayer::PROJECTILES => {
                        if interest.visible_projectiles.contains(&target_entity_id) {
                            mask |= InterestMask::PROJECTILES;
                        }
                    }
                    InterestLayer::ALL => {
                        mask = InterestMask::ALL;
                    }
                    InterestLayer(_) => {}
                }
                mask
            } else {
                InterestMask::empty()
            }
        } else {
            InterestMask::empty()
        }
    }

    pub fn get_visible_entities(
        &self,
        player_id: u32,
        layer: InterestLayer,
    ) -> SmallVec<[EntityId; 32]> {
        let interests = self.player_interests.read();
        let Some(interest) = interests.get(&player_id) else {
            return SmallVec::new();
        };
        let mut result: SmallVec<[EntityId; 32]> = match layer {
            InterestLayer::SHIP => interest.visible_ships.iter().copied().collect(),
            // Bug №174: compartments and stations share this layer.
            InterestLayer::COMPARTMENTS => {
                let mut result = SmallVec::new();
                result.extend(interest.visible_compartments.iter().copied());
                result.extend(interest.visible_stations.iter().copied());
                result
            }
            InterestLayer::PLAYER => {
                // Bug №174: stations moved to COMPARTMENTS.
                interest.visible_players.iter().copied().collect()
            }
            InterestLayer::PROJECTILES => interest.visible_projectiles.iter().copied().collect(),
            InterestLayer::ALL => {
                let mut result = SmallVec::new();
                result.extend(interest.visible_ships.iter().copied());
                result.extend(interest.visible_compartments.iter().copied());
                result.extend(interest.visible_players.iter().copied());
                result.extend(interest.visible_stations.iter().copied());
                result.extend(interest.visible_projectiles.iter().copied());
                result
            }
            InterestLayer(_) => SmallVec::new(),
        };
        // The sets are HashSets: their iteration order is seeded per process.
        // A listing handed to a caller must not change between two runs of the
        // same state.
        result.sort_unstable();
        result
    }

    /// Per-tick refresh for every tracked player, at the per-layer rates the
    /// config declares.
    ///
    /// The rates (`ship_update_rate`, `compartments_update_rate`,
    /// `player_update_rate`, `projectiles_update_rate`) existed in the config
    /// and were read by nothing: every player recomputed every layer on every
    /// tick. Now a layer is refreshed when `tick % period == player_id %
    /// period`, so each layer runs at its declared rate and players are
    /// staggered instead of all recomputing on the same tick.
    ///
    /// Uses the in-place recompute so the hot path allocates nothing per
    /// player (see `recompute_interest_layers`).
    pub fn update_all_interests(&self, tick: u64) {
        let player_ids: Vec<u32> = self.player_interests.read().keys().copied().collect();
        for player_id in player_ids {
            let mut due = [false; 4];
            for layer in [
                InterestLayer::SHIP,
                InterestLayer::COMPARTMENTS,
                InterestLayer::PLAYER,
                InterestLayer::PROJECTILES,
            ] {
                let period = update_period_ticks(self.update_rate(layer));
                due[layer.0 as usize] = tick % period == player_id as u64 % period;
            }
            if due.iter().any(|due| *due) {
                self.recompute_interest_layers(player_id, due);
            }
        }
    }

    /// The configured refresh rate for one interest layer, in Hz.
    fn update_rate(&self, layer: InterestLayer) -> f32 {
        match layer {
            InterestLayer::SHIP => self.config.ship_update_rate,
            InterestLayer::COMPARTMENTS => self.config.compartments_update_rate,
            InterestLayer::PLAYER => self.config.player_update_rate,
            InterestLayer::PROJECTILES => self.config.projectiles_update_rate,
            _ => f32::INFINITY,
        }
    }

    pub fn stats(&self) -> InterestStats {
        let ships = self.ship_grid.read().entity_count();
        let players = self.player_grid.read().entity_count();
        let stations = self.station_grid.read().entity_count();
        let projectiles = self.projectile_grid.read().entity_count();
        let compartments = self.compartment_grid.read().entity_count();
        let tracked_players = self.player_interests.read().len();

        InterestStats {
            ships,
            players,
            stations,
            projectiles,
            compartments,
            tracked_players,
        }
    }
}

#[derive(Debug, Clone)]
pub struct InterestStats {
    pub ships: usize,
    pub players: usize,
    pub stations: usize,
    pub projectiles: usize,
    pub compartments: usize,
    pub tracked_players: usize,
}

/// Ticks between two refreshes of a layer running at `rate_hz`, on the
/// simulation's own tick rate. A degenerate rate reads as "every tick".
pub fn update_period_ticks(rate_hz: f32) -> u64 {
    if !rate_hz.is_finite() || rate_hz <= 0.0 {
        return 1;
    }
    ((rfs_core::time::TICK_RATE as f32 / rate_hz).round() as u64).max(1)
}

/// How far around the viewer the same-ship interior is queried.
///
/// The player, station and compartment sets are filtered to the viewer's OWN
/// hull, so this is not a detection radius: it only has to cover the whole
/// hull. A frigate is ~300 m long (declared hull half extents are 150 m), and
/// a 30-person crew can be spread over every deck, so the default 100 m
/// player radius used to hide far crewmates and aft stations from their own
/// ship. 1000 m is generous, stays bounded, and cannot leak another ship's
/// data: the same-ship check is what decides visibility, not the distance.
pub const SAME_SHIP_INTERIOR_RADIUS: f32 = 1000.0;

#[cfg(test)]
mod tests {
    use super::*;
    use rfs_core::entity::{PlayerPosture, StationType};
    use rfs_core::math::Transform;
    use rfs_core::packet::EntityFlags;

    const SHIP_ID: u64 = 10;
    const VIEWER: u32 = 1;

    fn make_ship() -> ShipEntity {
        ShipEntity {
            entity_id: EntityId::new(SHIP_ID),
            ship_class_id: 0,
            transform: Transform::IDENTITY,
            position_exact: rfs_core::world_position::WorldPosition::ZERO,
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: 100.0,
            max_health: 100.0,
            flags: EntityFlags::empty(),
            fuel: 50.0,
            max_fuel: 50.0,
            speed: 0.0,
            max_speed: 10.0,
            heading: 0.0,
            rudder_angle: 0.0,
            throttle: 0.0,
            half_size: Vec3f::new(50.0, 30.0, 150.0),
            // Bug №272 (canceled warnings registry): layer-0 hit mark; irrelevant to interest filtering.
            last_hit: None,
            compartments: Vec::new(),
            stations: Vec::new(),
            team: 0,
        }
    }

    fn make_player() -> PlayerEntity {
        PlayerEntity {
            entity_id: EntityId::new(20),
            player_id: VIEWER,
            name: "viewer".to_string(),
            team: 0,
            transform: Transform::IDENTITY,
            velocity: Vec3f::ZERO,
            posture: PlayerPosture::Standing,
            health: 100.0,
            max_health: 100.0,
            stamina: 100.0,
            max_stamina: 100.0,
            current_station: None,
            current_ship: Some(EntityId::new(SHIP_ID)),
            input_sequence: 0,
            last_acknowledged_tick: 0,
        }
    }

    /// Bug №164, root cause: an unregistered viewer replicates nothing, so a
    /// full state sent at that moment is empty. The server now holds the first
    /// full back until `has_player` is true, and refreshes interest first.
    #[test]
    fn an_unregistered_viewer_replicates_nothing() {
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(make_ship());

        assert!(
            !mgr.has_player(VIEWER),
            "a player must not be tracked before the game layer registers it"
        );
        assert!(
            !mgr.should_replicate_entity(VIEWER, EntityId::new(SHIP_ID)),
            "this is exactly why the first full used to be empty"
        );
    }

    /// The other half of the fix: registration alone is not enough. The visible
    /// sets are only filled by `compute_interest`, which is why the server
    /// calls it before building the first full.
    #[test]
    fn registration_alone_does_not_make_a_ship_visible() {
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(make_ship());
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));

        assert!(mgr.has_player(VIEWER), "now the player is tracked");
        assert!(
            !mgr.should_replicate_entity(VIEWER, EntityId::new(SHIP_ID)),
            "visible sets are still empty before compute_interest"
        );

        mgr.compute_interest(VIEWER);

        assert!(
            mgr.should_replicate_entity(VIEWER, EntityId::new(SHIP_ID)),
            "after compute_interest the first full can carry real content"
        );
    }

    #[test]
    fn a_full_built_the_way_the_server_builds_it_is_not_empty() {
        // Mirrors the ordering in `send_snapshots`: gate on has_player, refresh
        // interest, then filter. Before the fix the gate was missing.
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(make_ship());

        assert!(!mgr.has_player(VIEWER), "gate holds the first full back");
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));
        assert!(mgr.has_player(VIEWER), "gate opens");
        mgr.compute_interest(VIEWER);

        let visible: Vec<EntityId> = mgr
            .get_visible_entities(VIEWER, InterestLayer::SHIP)
            .into_iter()
            .collect();
        assert_eq!(
            visible,
            vec![EntityId::new(SHIP_ID)],
            "the first full must not be empty"
        );
    }

    fn make_station(id: u64) -> StationEntity {
        StationEntity {
            entity_id: EntityId::new(id),
            ship_id: EntityId::new(SHIP_ID),
            compartment_id: EntityId::nil(),
            station_type: StationType::Gun,
            local_transform: Transform::IDENTITY,
            world_transform: Transform::IDENTITY,
            occupant: None,
            yaw: 0.0,
            pitch: 0.0,
            reload_progress: 0.0,
            ammo_type: 0,
            ammo_count: 0,
            max_ammo: 0,
            is_operational: true,
            health: 100.0,
            max_health: 100.0,
            cooldown: 0.0,
            max_cooldown: 0.0,
        }
    }

    /// Bug №174: a player who left their ship kept the old `ship_id`, so they
    /// went on seeing that ship's interior forever.
    #[test]
    fn leaving_a_ship_clears_the_interest() {
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(make_ship());
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));
        mgr.compute_interest(VIEWER);
        assert_eq!(
            mgr.get_interest(VIEWER).unwrap().ship_id,
            EntityId::new(SHIP_ID)
        );

        // Player boards nothing: `current_ship` is None.
        let mut detached = make_player();
        detached.current_ship = None;
        mgr.update_player(detached);
        mgr.compute_interest(VIEWER);

        assert_eq!(
            mgr.get_interest(VIEWER).unwrap().ship_id,
            EntityId::nil(),
            "leaving the ship must clear ship_id, not preserve it"
        );
    }

    /// Switching to a different ship must move the interest, not be ignored.
    #[test]
    fn switching_ships_moves_the_interest() {
        let mgr = InterestManager::new(InterestConfig::default());
        let other = EntityId::new(20);
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));

        let mut moved = make_player();
        moved.current_ship = Some(other);
        mgr.update_player(moved);

        assert_eq!(mgr.get_interest(VIEWER).unwrap().ship_id, other);
    }

    /// Bug №174: stations were filed under the PLAYER layer, so they replicated
    /// only when some player happened to be a member of the ship.
    #[test]
    fn stations_replicate_to_their_own_ship() {
        let mgr = InterestManager::new(InterestConfig::default());
        let station_id = 500;
        mgr.add_ship(make_ship());
        mgr.add_station(make_station(station_id));
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));
        mgr.compute_interest(VIEWER);

        assert!(
            mgr.should_replicate_entity(VIEWER, EntityId::new(station_id)),
            "a station on the viewer's ship must replicate"
        );

        let compartments = mgr
            .get_visible_entities(VIEWER, InterestLayer::COMPARTMENTS)
            .into_iter()
            .collect::<Vec<_>>();
        assert!(
            compartments.contains(&EntityId::new(station_id)),
            "stations belong to the COMPARTMENTS layer, got {compartments:?}"
        );
    }

    /// A player with no ship must not see that ship's stations.
    #[test]
    fn stations_do_not_leak_to_a_shipless_player() {
        let mgr = InterestManager::new(InterestConfig::default());
        let station_id = 501;
        mgr.add_station(make_station(station_id));

        let mut detached = make_player();
        detached.current_ship = None;
        mgr.add_player(detached, EntityId::nil());
        mgr.compute_interest(VIEWER);

        assert!(
            !mgr.should_replicate_entity(VIEWER, EntityId::new(station_id)),
            "a player without a ship must not receive its stations"
        );
    }

    fn make_compartment(id: u64) -> CompartmentEntity {
        use rfs_core::entity::Bounds;
        let bounds = Bounds::new(Vec3f::new(-5.0, -3.0, -10.0), Vec3f::new(5.0, 3.0, 10.0));
        CompartmentEntity {
            entity_id: EntityId::new(id),
            ship_id: EntityId::new(SHIP_ID),
            name: "bay".into(),
            local_bounds: bounds,
            world_bounds: bounds,
            water_level: 0.0,
            max_water_level: 100.0,
            is_sealed: true,
            is_breached: false,
            fire_intensity: 0.0,
            pump_active: false,
            connected_compartments: SmallVec::new(),
            stations: SmallVec::new(),
            pump_capacity: 0.0,
            bulkheads: SmallVec::new(),
        }
    }

    /// Bug №605, negative control for the child pass: the old entry point
    /// removed only the hull (and was in fact never called at all), so the
    /// wreck's compartments and stations stayed in the grids and kept
    /// replicating to every player forever. Drop the children from
    /// `retire_ship` and the middle two assertions go red.
    #[test]
    fn retiring_a_ship_takes_its_interior_with_it() {
        let mgr = InterestManager::new(InterestConfig::default());
        let compartment_id = 600u64;
        let station_id = 601u64;
        mgr.add_ship(make_ship());
        mgr.add_compartment(make_compartment(compartment_id));
        mgr.add_station(make_station(station_id));
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));
        mgr.compute_interest(VIEWER);

        assert_eq!(mgr.stats().compartments, 1, "fixture must be in the grid");
        assert_eq!(mgr.stats().stations, 1, "fixture must be in the grid");

        mgr.retire_ship(
            EntityId::new(SHIP_ID),
            &[EntityId::new(compartment_id)],
            &[EntityId::new(station_id)],
        );

        let stats = mgr.stats();
        assert_eq!(stats.ships, 0, "the hull must go");
        assert_eq!(
            stats.compartments, 0,
            "the wreck's compartments must go with it"
        );
        assert_eq!(stats.stations, 0, "the wreck's stations must go with it");

        mgr.compute_interest(VIEWER);
        assert!(
            !mgr.should_replicate_entity(VIEWER, EntityId::new(compartment_id)),
            "an orphaned compartment must not be replicable"
        );
        assert!(!mgr.should_replicate_entity(VIEWER, EntityId::new(station_id)));
    }

    /// The visible sets are HashSets, so the listing used to inherit their
    /// per-process iteration order. Two runs of the same state must publish
    /// the same listing.
    #[test]
    fn visible_entities_are_listed_in_id_order() {
        let mgr = InterestManager::new(InterestConfig::default());
        let mut interest = PlayerInterest {
            player_id: VIEWER,
            ..PlayerInterest::default()
        };
        for id in [9u64, 2, 5] {
            interest.visible_ships.insert(EntityId::new(id));
            interest.visible_players.insert(EntityId::new(id));
        }
        mgr.player_interests.write().insert(VIEWER, interest);

        let ships: Vec<EntityId> = mgr
            .get_visible_entities(VIEWER, InterestLayer::SHIP)
            .into_iter()
            .collect();
        assert_eq!(
            ships,
            vec![EntityId::new(2), EntityId::new(5), EntityId::new(9)],
            "one layer must be sorted"
        );
        let all: Vec<EntityId> = mgr
            .get_visible_entities(VIEWER, InterestLayer::ALL)
            .into_iter()
            .collect();
        assert!(
            all.windows(2).all(|pair| pair[0] <= pair[1]),
            "the ALL listing must be sorted too: {all:?}"
        );
    }

    /// The configured per-layer rates are real now: 10 Hz ships at 30 ticks
    /// is every third tick, and each player's slot is staggered by its id.
    #[test]
    fn the_live_refresh_honours_the_configured_rates_and_staggers_players() {
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(make_ship());
        mgr.add_player(make_player(), EntityId::new(SHIP_ID));
        mgr.compute_interest(VIEWER); // the first-full path: all layers fresh

        let near = EntityId::new(999);
        let mut extra = make_ship();
        extra.entity_id = near;
        mgr.add_ship(extra);

        let period = update_period_ticks(InterestConfig::default().ship_update_rate);
        assert_eq!(period, 3, "10 Hz at 30 ticks is every third tick");
        let phase = VIEWER as u64 % period;
        let off = (phase + 1) % period;

        mgr.update_all_interests(off);
        assert!(
            !mgr.should_replicate_entity(VIEWER, near),
            "the ship layer refreshed outside this player's slot"
        );

        mgr.update_all_interests(phase);
        assert!(
            mgr.should_replicate_entity(VIEWER, near),
            "the ship layer never refreshed at its declared rate"
        );
    }

    /// A crew member across the hull stays visible: interior visibility is
    /// the same-ship rule, and the radius only has to cover the hull.
    #[test]
    fn a_crew_member_across_the_hull_stays_visible() {
        let mgr = InterestManager::new(InterestConfig::default());
        mgr.add_ship(make_ship());

        let mut near = make_player();
        near.transform.position = Vec3f::new(-140.0, 0.0, 0.0);
        let mut far = make_player();
        far.entity_id = EntityId::new(21);
        far.player_id = 2;
        far.transform.position = Vec3f::new(140.0, 0.0, 0.0);

        mgr.add_player(near, EntityId::new(SHIP_ID));
        mgr.add_player(far, EntityId::new(SHIP_ID));
        mgr.compute_interest(VIEWER);

        assert!(
            mgr.should_replicate_entity(VIEWER, EntityId::new(21)),
            "a crewmate 280 m away on the same 300 m hull fell outside the old 100 m radius"
        );
    }
}
