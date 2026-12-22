//! The server's world as the render loop sees it.
//!
//! The connection slice taught the client to *receive* the server's world:
//! [`NetBridge::take_latest_state`](crate::net::NetBridge::take_latest_state)
//! hands over the newest merged snapshot, and the loading screen treated its
//! mere presence as "the world arrived". Nothing else read it — the render
//! went on drawing the local showcase scene, so connecting changed nothing
//! on screen. This module is the missing half: it takes the snapshot and
//! puts the server's entities into the scene the geometry pass draws.
//!
//! ```text
//! loop frame: bridge.take_latest_state() -> ServerWorldView::apply()
//!                |  ships, players, projectiles mapped into a pre-built
//!                |  slot pool; drawn transforms computed here, in client
//!                |  space, against the same ocean the sea is drawn from
//!                v
//!              ServerWorldView::sync(&mut scene)
//!                |  the stored transforms written into the scene entities
//!                v
//!            geometry pass draws them (they are ordinary scene entities)
//! ```
//!
//! ## The slot pool
//!
//! The geometry pass builds its draw items once (one uniform buffer per
//! item), so the scene's entity *set* is fixed after the first frame. A pool
//! of entities is therefore built with the scene itself — before
//! `items_for_scene` runs — and an idle slot parks its transform at zero
//! scale: every vertex collapses onto one point, the triangles are
//! degenerate and nothing reaches the rasterizer. Activating a server
//! entity means writing a real transform into a parked slot; releasing one
//! parks it again. No GPU state is ever rebuilt mid-flight.
//!
//! One invariant makes the parked pool drawable at all: `items_for_scene`
//! frustum-culls at build time, and a parked slot's degenerate box sits at
//! the world origin — which the deterministic start camera
//! (`camera_start`, pinned under `RFS_CAMERA_LOCK`) is looking straight at.
//! The pool is therefore always inside the first item build; after that no
//! pass re-culls, so a slot can claim a transform anywhere in the server
//! world and be drawn there.
//!
//! Pool sizes follow the server's replication envelope (a client only ever
//! receives what is within its interest radii): every hull within 5 km, the
//! whole crew of its own hull (the same-ship radius covers the interior),
//! and every shell within 3 km. A pool that is still too small for the
//! traffic is not silent: the entities it cannot draw are counted per kind,
//! the stats line names the totals, and stderr repeats the warning at a
//! bounded rate instead of going quiet after the first line. The excess
//! entity is honestly not drawn rather than silently overwriting an
//! occupied slot.
//!
//! ## Client space
//!
//! The server simulates in metres with its waterline at y = 0 and no ocean.
//! The client's sea is a Gerstner field whose calm surface sits at
//! `OCEAN_LEVEL`. One convention maps everything: a server entity at world
//! `p` is drawn at `p.xz` unchanged, with its height shifted so the
//! server's waterline (y = 0) lands on the drawn surface — hulls and the
//! crew riding them get the wave height at their spot from the same ocean
//! the mesh is drawn from (buoyancy and picture are one field, never two);
//! shells in flight skip the wave (they are above the sea) but keep the
//! level shift. This is the same single source of truth the local showcase
//! ship rides.
//!
//! Hull meshes: the server does not replicate hull dimensions, so a ship is
//! drawn as the client's own hull model fitted to a documented display
//! length (the frigate class's compartments span ~90 m; the constant keeps
//! that in metres). The mesh is centre-compensated the same way the local
//! ship is, so its centre lands on the server's transform.
//!
//! ## Identity
//!
//! The camera anchor is the hull our own crew member stands on. Who "ours"
//! is comes from the wire, not from a menu string: the server assigns a
//! connection id at ConnectAccept and echoes it in every player snapshot's
//! `player_id`, while naming every connection `player` — the display name
//! cannot tell crew members apart. [`ServerWorldView::set_connection_id`]
//! carries that id over (the main loop does it as soon as the link is up);
//! until it is, the case-blind display name is the fallback identity.

use std::collections::HashMap;
use std::sync::Arc;

use glam::{Quat, Vec3};

use rfs_core::packet::{EntityFlags, EntityType};
use rfs_net::snapshot::{EntitySnapshot, ProjectileSnapshot, StationSnapshotData};
use rfs_net::Snapshot;

use crate::render::game_loop::{model_fit, ModelFit};
use crate::render::meshes::mesh::Mesh;
use crate::render::scene::{Entity, MeshComponent, Scene, Transform};
use crate::render::water::ocean::{Ocean, OCEAN_LEVEL};
use crate::rhi::{Device, RhiResult};

// ------------------------------------------------------------- constants

/// How many server ships the pool can draw at once. Interest keeps a client
/// to every ship within 5 km of its hull; a 200-bot stress run spreads the
/// bots over roughly 16 hulls on the 3 km spawn line, and a busy match can
/// add more, so the pool holds 32 hulls. Every slot is one permanent draw
/// item, so the size is a budget: what does not fit is counted and reported
/// (see [`ServerWorldView::drawn_summary`]), never dropped silently.
pub const SERVER_SHIP_POOL: usize = 32;
/// How many server players the pool can draw at once. The default frigate
/// declares `crew_max = 40` and the same-hull interest radius replicates the
/// whole crew, so the pool holds a full frigate crew plus room for crews of
/// nearby hulls.
pub const SERVER_PLAYER_POOL: usize = 64;
/// How many server projectiles the pool can draw at once. Interest is 3 km
/// and one delta carries at most 512 projectile changes; a sustained barrage
/// is hundreds of shells in flight. A full-state resync can carry more
/// (2048), and that excess is then honestly counted as dropped.
pub const SERVER_PROJECTILE_POOL: usize = 512;

/// The length a server ship is drawn at, in world metres. The wire carries
/// no hull dimensions; the frigate class's compartments span roughly 90 m
/// (aft quarter to forecastle), so the drawn hull keeps to that scale.
pub const SERVER_SHIP_LENGTH: f32 = 100.0;
/// A player is a 1.8 m marker on the deck: the server simulates people, the
/// client has no person model yet.
pub const SERVER_PLAYER_SIZE: f32 = 1.8;
/// A projectile is a 0.6 m marker: a shell at server scale, visible in
/// flight, not a ship.
pub const SERVER_PROJECTILE_SIZE: f32 = 0.6;

/// The wake collar radius for a hull drawn at [`SERVER_SHIP_LENGTH`]: the
/// showcase collar (2.6 m around a 3 m model) scaled with the hull.
pub const SERVER_WAKE_RADIUS: f32 = 12.0;

/// How strongly a hull tilts with the wave normal — the same blend the local
/// showcase ship uses, so server hulls bob the way the sea under them does.
const HULL_TILT_BLEND: f32 = 0.55;

/// A still-full pool repeats its warning at most once per this many applied
/// snapshots (about ten seconds at the server's 30 Hz tick). The old
/// once-per-session flag went silent after its first line, which made a
/// permanently saturated pool invisible.
const OVERFLOW_REPORT_INTERVAL: u64 = 300;

/// Our hull's numbers as the HUD shows them.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OurShipHud {
    pub health: f32,
    pub max_health: f32,
    pub speed: f32,
    pub max_speed: f32,
    pub fuel: f32,
    pub max_fuel: f32,
    pub heading: f32,
    pub throttle: f32,
}

/// One station of our own hull, as the snapshot describes it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OwnStation {
    pub id: u64,
    pub station_type: rfs_core::packet::StationType,
    pub occupied: bool,
    pub operational: bool,
    pub position: Vec3,
}

// ------------------------------------------------------------- slots

/// One computed transform, ready to be written into a scene entity.
#[derive(Debug, Clone, Copy, PartialEq)]
struct StoredTransform {
    position: Vec3,
    rotation: Quat,
    scale: Vec3,
}

/// One pool slot: a scene entity that either draws a server entity or sits
/// parked at zero scale.
struct PoolSlot {
    scene_entity: usize,
    /// `None` is parked: `sync` keeps the entity collapsed at zero scale so
    /// the rasterizer discards every triangle of the slot.
    content: Option<StoredTransform>,
}

impl PoolSlot {
    /// The transform parked slots are kept at.
    fn parked_transform() -> StoredTransform {
        StoredTransform {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ZERO,
        }
    }
}

// ------------------------------------------------------------- view

/// The server's world, mapped into the client's scene.
pub struct ServerWorldView {
    /// Hull slots and the ship entity id -> slot index map.
    ship_slots: Vec<PoolSlot>,
    ships: HashMap<u64, usize>,
    /// Crew slots and the player entity id -> slot index map.
    player_slots: Vec<PoolSlot>,
    players: HashMap<u64, usize>,
    /// Shell slots and the projectile entity id -> slot index map.
    projectile_slots: Vec<PoolSlot>,
    projectiles: HashMap<u64, usize>,
    /// The hull mesh every ship slot draws, fitted to [`SERVER_SHIP_LENGTH`].
    ship_fit: ModelFit,
    /// The player name whose `current_ship` becomes the camera anchor. The
    /// fallback identity: the server names every connection `player`, so the
    /// name alone cannot tell crew members apart.
    our_name: String,
    /// Our client's connection id, the server-assigned identity. Every
    /// player snapshot carries it in `player_id`, so this — not the name —
    /// is what binds the camera anchor to our own hull.
    our_connection: Option<u32>,
    /// Our player's hull, once seen in a snapshot.
    our_ship: Option<u64>,
    /// The station our crew member occupies, as the snapshot reports it.
    our_station: Option<u64>,
    /// The station ids of our own hull, as the hull snapshot lists them.
    our_ship_stations: Vec<u64>,
    /// World position of each of our hull's stations, refreshed per snapshot.
    station_positions: HashMap<u64, Vec3>,
    /// Our crew member's world position, for picking the nearest station.
    our_player_position: Vec3,
    /// Every player in view: connection id -> player entity id. The vote
    /// command names a connection (what the players list speaks); the server
    /// votes against an entity.
    player_entities: HashMap<u32, u64>,
    /// Our own player entity, as the snapshot reports it.
    our_player_entity: Option<u64>,
    /// Whether our player is dead as the server would judge it: no hull to
    /// steer and no health left. Only then is `Respawn` a legal command.
    our_player_needs_respawn: bool,
    /// Our hull's live drive/health numbers, for the HUD.
    our_ship_hud: Option<OurShipHud>,
    /// The live state of the post we occupy, for the HUD.
    our_station_state: Option<StationSnapshotData>,
    /// Every station of our own hull, ordered by id.
    our_station_rows: Vec<OwnStation>,
    /// Our hull's drawn position (buoyancy included), for the camera and the
    /// water shader's wake focus.
    anchor: Option<Vec3>,
    /// Our hull's server-side drive, as the snapshot reports it: throttle
    /// commanded and speed measured. The diagnostics line reads this —
    /// throttle near 1 with zero speed is a server-physics fact, throttle
    /// zero means our input never became thrust.
    hull_drive: Option<(f32, f32)>,
    /// Diagnostics for the stats line: snapshots accepted, entities drawn.
    applied_snapshots: u64,
    drawn_ships: usize,
    drawn_players: usize,
    drawn_projectiles: usize,
    /// Entities the pool could not draw in the last snapshot, per kind
    /// (ship, player, projectile).
    overflow_dropped: [usize; 3],
    /// Cumulative entities the pool could not draw since attach or reset.
    overflow_total: [u64; 3],
    /// The snapshot stamp of the last overflow warning, per kind. A still
    /// full pool repeats its warning every [`OVERFLOW_REPORT_INTERVAL`]
    /// snapshots instead of falling silent after the first.
    overflow_warned_at: [Option<u64>; 3],
}

impl ServerWorldView {
    /// Build the pool meshes and attach the pool entities to `scene`.
    ///
    /// Must run before the geometry pass builds its items — the pool
    /// entities have to be part of the first item build or they can never be
    /// drawn. The hull slots share the client's own hull mesh (the same
    /// `Arc` the showcase ship draws); the player and shell slots get small
    /// cubes with their own GPU buffers. A hull mesh that could not load
    /// leaves the ship slots empty — players and shells still draw, and the
    /// log says so.
    pub fn attach(
        scene: &mut Scene,
        device: &Device,
        ship_mesh: Option<&Arc<Mesh>>,
        our_name: &str,
    ) -> RhiResult<Self> {
        Self::attach_with(scene, Some(device), ship_mesh, our_name)
    }

    /// [`Self::attach`] with the device optional: the CPU tests build pools
    /// without GPU buffers, because nothing draws there. Production always
    /// passes a device.
    fn attach_with(
        scene: &mut Scene,
        device: Option<&Device>,
        ship_mesh: Option<&Arc<Mesh>>,
        our_name: &str,
    ) -> RhiResult<Self> {
        // The hull fit is computed once from the mesh's own extent: the same
        // normalisation the showcase ship gets, at server hull length.
        let ship_fit = ship_mesh
            .map(|mesh| model_fit(mesh, SERVER_SHIP_LENGTH))
            .unwrap_or(ModelFit {
                center: Vec3::ZERO,
                scale: 1.0,
            });

        // Everything that can fail is built BEFORE the first entity is added
        // to the scene: a failure halfway used to leave the ship pool behind
        // with no view to own or park it.
        let player_mesh = Self::marker_mesh(device, "server-player", SERVER_PLAYER_SIZE)?;
        let projectile_mesh =
            Self::marker_mesh(device, "server-projectile", SERVER_PROJECTILE_SIZE)?;
        let ship_slots =
            Self::spawn_pool(scene, "server ship", SERVER_SHIP_POOL, ship_mesh.cloned());
        let player_slots = Self::spawn_pool(
            scene,
            "server player",
            SERVER_PLAYER_POOL,
            Some(player_mesh),
        );
        let projectile_slots = Self::spawn_pool(
            scene,
            "server projectile",
            SERVER_PROJECTILE_POOL,
            Some(projectile_mesh),
        );

        Ok(Self {
            ship_slots,
            ships: HashMap::new(),
            player_slots,
            players: HashMap::new(),
            projectile_slots,
            projectiles: HashMap::new(),
            ship_fit,
            our_name: our_name.to_string(),
            our_connection: None,
            our_ship: None,
            our_station: None,
            our_ship_stations: Vec::new(),
            station_positions: HashMap::new(),
            our_player_position: Vec3::ZERO,
            player_entities: HashMap::new(),
            our_player_entity: None,
            our_player_needs_respawn: false,
            our_ship_hud: None,
            our_station_state: None,
            our_station_rows: Vec::new(),
            anchor: None,
            hull_drive: None,
            applied_snapshots: 0,
            drawn_ships: 0,
            drawn_players: 0,
            drawn_projectiles: 0,
            overflow_dropped: [0; 3],
            overflow_total: [0; 3],
            overflow_warned_at: [None; 3],
        })
    }

    /// A small centred cube with GPU buffers, for marker entities.
    fn marker_mesh(device: Option<&Device>, name: &str, size: f32) -> RhiResult<Arc<Mesh>> {
        let mut mesh = Mesh::cube(name, size);
        if let Some(device) = device {
            mesh.create_buffers(device)?;
        }
        Ok(Arc::new(mesh))
    }

    /// Create `count` parked entities drawing `mesh`, and return their slots.
    fn spawn_pool(
        scene: &mut Scene,
        label: &str,
        count: usize,
        mesh: Option<Arc<Mesh>>,
    ) -> Vec<PoolSlot> {
        let Some(mesh) = mesh else {
            // A missing hull mesh is not a failure of the whole view: the
            // caller's log already names it, and the other pools still work.
            return Vec::new();
        };
        (0..count)
            .map(|index| {
                let mut entity = Entity::new(&format!("{label} {index}"));
                entity.add_component(PoolSlot::parked_transform().into_scene_transform());
                // Every slot shares the one mesh through the `Arc`; the
                // geometry pass clones the same handle into each draw item.
                entity.add_component(MeshComponent::new(mesh.clone()));
                let scene_entity = scene.add_entity(entity);
                PoolSlot {
                    scene_entity,
                    content: None,
                }
            })
            .collect()
    }

    /// Feed one snapshot in: map new entities to free slots, release slots
    /// whose entities are no longer in the world, and compute the drawn
    /// transforms. Call `sync` afterwards to write them into the scene.
    ///
    /// `ocean` is the same field the drawn sea and the showcase ship ride:
    /// hulls and crew take their lift from it, so buoyancy and picture stay
    /// one source of truth.
    pub fn apply(&mut self, snapshot: &Snapshot, ocean: &Ocean) {
        self.applied_snapshots += 1;
        self.overflow_dropped = [0; 3];

        // Presence release: a slot whose entity is absent from this snapshot
        // is freed and parked. The merged snapshot the client builds is the
        // protocol's whole known world, so absence here is the protocol
        // telling us the entity is gone from view.
        Self::release_absent(&mut self.ships, &mut self.ship_slots, &snapshot.entities);
        Self::release_absent(
            &mut self.players,
            &mut self.player_slots,
            &snapshot.entities,
        );
        self.release_projectiles_absent(&snapshot.projectiles);

        // Reset all still-claimed slots to the parked sentinel so persistent
        // entities are rewritten this frame, while a duplicate entity id in the
        // same snapshot can be detected after its first real write (#918).
        let parked = PoolSlot::parked_transform();
        for &slot in self.ships.values() {
            if let Some(entry) = self.ship_slots.get_mut(slot) {
                entry.content = Some(parked);
            }
        }
        for &slot in self.players.values() {
            if let Some(entry) = self.player_slots.get_mut(slot) {
                entry.content = Some(parked);
            }
        }
        for &slot in self.projectiles.values() {
            if let Some(entry) = self.projectile_slots.get_mut(slot) {
                entry.content = Some(parked);
            }
        }

        self.drawn_ships = 0;
        self.drawn_players = 0;
        self.drawn_projectiles = 0;
        // Players first: whose hull is ours must be known before the ships
        // are placed, or a snapshot that lists the player after its ship —
        // the wire makes no order promise — would report no anchor, and the
        // camera would wait a snapshot to move.
        self.player_entities.clear();
        for entity in &snapshot.entities {
            if entity.entity_type == EntityType::Player {
                self.take_player(entity, ocean);
            }
        }
        // Our own hull is placed first. The pool is finite and the snapshot
        // has no order promise, so a crowded view could otherwise spend every
        // slot on other hulls and leave ours undrawn - the anchor would then
        // keep pointing at where our previous hull was.
        let our_ship = self.our_ship;
        let mut our_hull_placed = false;
        if let Some(id) = our_ship {
            if let Some(entity) = snapshot
                .entities
                .iter()
                .find(|e| e.entity_type == EntityType::Ship && e.entity_id.0 == id)
            {
                our_hull_placed = self.take_ship(entity, ocean);
            }
        }
        for entity in &snapshot.entities {
            match entity.entity_type {
                EntityType::Ship => {
                    if Some(entity.entity_id.0) != our_ship {
                        self.take_ship(entity, ocean);
                    }
                }
                EntityType::Player => {}
                // Stations and compartments are gameplay state inside the
                // hull: they are replicated for interaction, not for the
                // picture, and drawing them would put cubes inside the hull
                // mesh. They stay undrawn by design.
                EntityType::Station | EntityType::Compartment | EntityType::Projectile => {}
            }
        }
        self.take_projectiles(&snapshot.projectiles);
        self.take_own_stations(snapshot);
        self.refresh_respawn_state(snapshot);

        // The anchor is strictly this snapshot's answer: it is kept only when
        // our hull was actually placed this frame. A hull that is absent, or
        // present but without a slot, must not leave the camera chasing a
        // ghost from an earlier snapshot.
        if !our_hull_placed {
            self.anchor = None;
            self.hull_drive = None;
        }

        self.report_overflow();
    }

    /// Release every slot whose id is absent from this snapshot's entities.
    fn release_absent(
        map: &mut HashMap<u64, usize>,
        slots: &mut [PoolSlot],
        entities: &[EntitySnapshot],
    ) {
        let absent: Vec<u64> = map
            .keys()
            .filter(|id| !entities.iter().any(|entity| entity.entity_id.0 == **id))
            .copied()
            .collect();
        for id in absent {
            if let Some(slot) = map.remove(&id) {
                if let Some(entry) = slots.get_mut(slot) {
                    entry.content = None;
                }
            }
        }
    }

    /// Release shell slots whose shells are absent from this snapshot.
    fn release_projectiles_absent(&mut self, shells: &[ProjectileSnapshot]) {
        let absent: Vec<u64> = self
            .projectiles
            .keys()
            .filter(|id| !shells.iter().any(|shell| shell.entity_id.0 == **id))
            .copied()
            .collect();
        for id in absent {
            if let Some(slot) = self.projectiles.remove(&id) {
                if let Some(entry) = self.projectile_slots.get_mut(slot) {
                    entry.content = None;
                }
            }
        }
    }

    /// Claim a free slot of the given pool.
    fn free_slot(slots: &mut [PoolSlot]) -> Option<usize> {
        slots
            .iter()
            .position(|slot| slot.content.is_none())
            .inspect(|index| slots[*index].content = Some(PoolSlot::parked_transform()))
    }

    /// Count an entity the pool could not draw. The line is printed later,
    /// once per snapshot and per kind, so a saturated pool costs one message
    /// instead of one per entity.
    fn note_overflow(&mut self, kind: usize) {
        self.overflow_dropped[kind] += 1;
        self.overflow_total[kind] += 1;
    }

    /// Whether a warning stamped at `last` is due again at `now`.
    fn overflow_warning_due(last: Option<u64>, now: u64) -> bool {
        last.is_none_or(|at| now.saturating_sub(at) >= OVERFLOW_REPORT_INTERVAL)
    }

    /// Report every kind that dropped entities in this snapshot, at most once
    /// per [`OVERFLOW_REPORT_INTERVAL`] snapshots per kind. Unlike the old
    /// once-per-session flag, a pool that stays full keeps saying so: silent
    /// degradation was the defect, not the drop itself.
    fn report_overflow(&mut self) {
        for (kind, label) in ["ship", "player", "projectile"].iter().enumerate() {
            let dropped = self.overflow_dropped[kind];
            if dropped == 0 {
                continue;
            }
            if Self::overflow_warning_due(self.overflow_warned_at[kind], self.applied_snapshots) {
                self.overflow_warned_at[kind] = Some(self.applied_snapshots);
                eprintln!(
                    "[net_world] {label} pool full: {dropped} not drawn this snapshot, \
                     {} total since connect",
                    self.overflow_total[kind]
                );
            }
        }
    }

    /// Map one ship onto a slot and compute its drawn transform. Returns
    /// whether it was placed (a duplicate write of the same entity counts:
    /// the slot already holds its real transform).
    fn take_ship(&mut self, entity: &EntitySnapshot, ocean: &Ocean) -> bool {
        if self.ship_slots.is_empty() {
            self.note_overflow(0);
            return false;
        }
        let slot = match self.ships.get(&entity.entity_id.0) {
            Some(&slot) => slot,
            None => match Self::free_slot(&mut self.ship_slots) {
                Some(slot) => {
                    self.ships.insert(entity.entity_id.0, slot);
                    slot
                }
                None => {
                    self.note_overflow(0);
                    return false;
                }
            },
        };
        // Bug №918: dedup by entity id within a frame to avoid double-count and
        // duplicate slot writes from adversarial/malformed full-state snapshots.
        if matches!(
            self.ship_slots[slot].content,
            Some(c) if c != PoolSlot::parked_transform()
        ) {
            return true;
        }
        let (target, rotation, scale) =
            Self::hull_transform(&entity.transform, &self.ship_fit, ocean);
        self.ship_slots[slot].content = Some(StoredTransform {
            position: Self::hull_mesh_position(target, rotation, scale, &self.ship_fit),
            rotation,
            scale,
        });
        self.drawn_ships += 1;
        // The hull our player stands on is the anchor the camera teleports
        // to and the wake draws around: the hull's world position, buoyancy
        // included, without the mesh's own centre compensation.
        if self.our_ship == Some(entity.entity_id.0) {
            self.anchor = Some(target);
            // The snapshot carries our hull's own drive report; the station
            // and compartment details stay undrawn, but the throttle and the
            // speed they measure are the diagnostics line's facts.
            self.hull_drive = entity
                .ship_data
                .as_ref()
                .map(|data| (data.throttle, data.speed));
            // The hull names its own stations; the station records later in
            // the same snapshot carry where they are.
            if let Some(data) = entity.ship_data.as_ref() {
                self.our_ship_stations = data.stations.iter().map(|station| station.0).collect();
                self.our_ship_hud = Some(OurShipHud {
                    health: entity.health,
                    max_health: entity.max_health,
                    speed: data.speed,
                    max_speed: data.max_speed,
                    fuel: data.fuel,
                    max_fuel: data.max_fuel,
                    heading: data.heading,
                    throttle: data.throttle,
                });
            } else {
                self.our_ship_hud = None;
            }
        }
        true
    }

    /// Map one player onto a slot; remember whose hull is ours.
    fn take_player(&mut self, entity: &EntitySnapshot, ocean: &Ocean) {
        let player_data = match &entity.player_data {
            Some(data) => data,
            None => return,
        };
        // Whose hull is ours: the server-assigned connection id when it is
        // known (every player snapshot carries it in `player_id`; the name
        // is `player` for every connection, so it cannot tell crew members
        // apart), and the display name — case-blind, the server lowercases
        // — until it is.
        let ours = match self.our_connection {
            Some(id) => player_data.player_id == id,
            None => player_data.name.eq_ignore_ascii_case(&self.our_name),
        };
        // Every player in view is addressable by the connection id the
        // players list speaks; the vote command needs that mapping.
        self.player_entities
            .insert(player_data.player_id, entity.entity_id.0);
        if ours {
            // Assign unconditionally, including None: a crew member who left
            // the hull must clear the anchor, exactly as the server clears
            // ship_id on leave (№174). Writing only Some kept the camera on a
            // hull we were no longer aboard.
            let next_ship = player_data.current_ship.map(|ship| ship.0);
            if self.our_ship != next_ship {
                // The HUD and the station list describe the hull we just
                // left; they must not outlive the binding.
                self.our_ship_hud = None;
                self.our_ship_stations.clear();
                self.our_station_state = None;
            }
            self.our_ship = next_ship;
            // Same rule for the post: leaving it must clear it here too.
            self.our_station = player_data.current_station.map(|station| station.0);
            self.our_player_position = Vec3::from(entity.position_exact.to_vec3());
            self.our_player_entity = Some(entity.entity_id.0);
            // The binding is one half of the server's death test; the hull's
            // own state is the other and is refreshed after the ships are
            // mapped (`refresh_respawn_state`). The player's personal health
            // is NOT part of it: the server judges the ship, not the crew.
            self.our_player_needs_respawn = player_data.current_ship.is_none();
        }
        if self.player_slots.is_empty() {
            self.note_overflow(1);
            return;
        }
        let slot = match self.players.get(&entity.entity_id.0) {
            Some(&slot) => slot,
            None => match Self::free_slot(&mut self.player_slots) {
                Some(slot) => {
                    self.players.insert(entity.entity_id.0, slot);
                    slot
                }
                None => {
                    self.note_overflow(1);
                    return;
                }
            },
        };
        // Bug №918: dedup by entity id within a frame to avoid double-count and
        // duplicate slot writes from adversarial/malformed full-state snapshots.
        if matches!(
            self.player_slots[slot].content,
            Some(c) if c != PoolSlot::parked_transform()
        ) {
            return;
        }
        // A crew member rides the hull: the server already places them in
        // world space on the deck, so the mapping is the plain waterline
        // shift plus the wave under their feet.
        let position = Self::crew_position(&entity.transform, ocean);
        let rotation = Quat::from_xyzw(
            entity.transform.rotation.x,
            entity.transform.rotation.y,
            entity.transform.rotation.z,
            entity.transform.rotation.w,
        );
        self.player_slots[slot].content = Some(StoredTransform {
            position,
            rotation,
            scale: Vec3::ONE,
        });
        self.drawn_players += 1;
    }

    /// Whether a hull snapshot is operational, by the server's own test.
    ///
    /// `Ship::is_operational` is `health > 0 && !is_sinking`. The snapshot
    /// carries the hull's health on the entity and the sinking flag in
    /// `EntityFlags`, so the client can replicate the exact predicate instead
    /// of guessing from the player's personal health (which the server's
    /// respawn glue never looks at).
    fn hull_is_operational(entity: &EntitySnapshot) -> bool {
        entity.health > 0.0 && !entity.flags.contains(EntityFlags::SINKING)
    }

    /// Replicate the server's respawn precondition for our player: the hull
    /// binding is gone (the wreck was removed) or the bound hull is not
    /// operational. `handle_respawn` refuses the command otherwise.
    fn refresh_respawn_state(&mut self, snapshot: &Snapshot) {
        if self.our_player_entity.is_none() {
            return;
        }
        let Some(ship_id) = self.our_ship else {
            self.our_player_needs_respawn = true;
            return;
        };
        let operational = snapshot
            .entities
            .iter()
            .find(|entity| entity.entity_type == EntityType::Ship && entity.entity_id.0 == ship_id)
            .is_some_and(Self::hull_is_operational);
        self.our_player_needs_respawn = !operational;
    }

    /// Map this snapshot's shells onto slots.
    ///
    /// A shell that cannot get a slot is skipped and counted; the loop goes
    /// on. Breaking there lost every later shell too: all still-claimed
    /// slots were parked at the start of the frame, so the tail of the list
    /// stayed parked even though it had slots, and the overflow counter
    /// named one loss for all of them.
    fn take_projectiles(&mut self, shells: &[ProjectileSnapshot]) {
        for shell in shells {
            if self.projectile_slots.is_empty() {
                self.note_overflow(2);
                continue;
            }
            let slot = match self.projectiles.get(&shell.entity_id.0) {
                Some(&slot) => slot,
                None => match Self::free_slot(&mut self.projectile_slots) {
                    Some(slot) => {
                        self.projectiles.insert(shell.entity_id.0, slot);
                        slot
                    }
                    None => {
                        self.note_overflow(2);
                        continue;
                    }
                },
            };
            // Bug №918: dedup by entity id within a frame to avoid double-count and
            // duplicate slot writes from adversarial/malformed full-state snapshots.
            if matches!(
                self.projectile_slots[slot].content,
                Some(c) if c != PoolSlot::parked_transform()
            ) {
                continue;
            }
            // A shell flies above the sea: the level shift aligns it with
            // everything else, the wave does not chase it. This is the one
            // scene boundary: f64 arrives on the wire and turns f32 here.
            let position = shell.position.to_vec3();
            self.projectile_slots[slot].content = Some(StoredTransform {
                position: Vec3::new(position.x, position.y + OCEAN_LEVEL, position.z),
                rotation: Quat::IDENTITY,
                scale: Vec3::ONE,
            });
            self.drawn_projectiles += 1;
        }
    }

    /// Remember where our hull's own stations are this snapshot.
    ///
    /// Stations are replicated for interaction, not for the picture, so
    /// nothing is drawn for them. The ids and world positions are exactly what
    /// the "press E to man the nearest post" rule needs: the hull names its
    /// stations, these records say where they are.
    fn take_own_stations(&mut self, snapshot: &Snapshot) {
        self.station_positions.clear();
        self.our_station_state = None;
        self.our_station_rows.clear();
        if self.our_ship_stations.is_empty() {
            return;
        }
        for entity in &snapshot.entities {
            if entity.entity_type != EntityType::Station {
                continue;
            }
            if self.our_ship_stations.contains(&entity.entity_id.0) {
                let position = Vec3::from(entity.position_exact.to_vec3());
                self.station_positions.insert(entity.entity_id.0, position);
                let data = entity.station_data.clone();
                if self.our_station == Some(entity.entity_id.0) {
                    self.our_station_state = data.clone();
                }
                let (station_type, occupied, operational) = match data {
                    Some(data) => (
                        data.station_type,
                        data.occupant.is_some(),
                        data.is_operational,
                    ),
                    // A station record without its state still exists; it is
                    // listed as unusable rather than hidden.
                    None => (rfs_core::packet::StationType::Gun, false, false),
                };
                self.our_station_rows.push(OwnStation {
                    id: entity.entity_id.0,
                    station_type,
                    occupied,
                    operational,
                    position,
                });
            }
        }
        // The list is a menu: a HashMap-order list would move rows under the
        // player's finger between frames.
        self.our_station_rows
            .sort_unstable_by_key(|station| station.id);
    }

    /// The drawn transform of a hull at server scale: the server transform,
    /// lifted and tilted by the wave field the drawn sea uses.
    ///
    /// Returns the hull's *world* position (the point its mesh centre must
    /// land on), the drawn rotation and the drawn scale. The mesh's own
    /// centre compensation is applied separately in
    /// [`Self::hull_mesh_position`], because it must rotate with the hull.
    fn hull_transform(
        server: &rfs_core::math::Transform,
        fit: &ModelFit,
        ocean: &Ocean,
    ) -> (Vec3, Quat, Vec3) {
        let position = Vec3::from(server.position);
        let rotation = Quat::from_xyzw(
            server.rotation.x,
            server.rotation.y,
            server.rotation.z,
            server.rotation.w,
        );
        let server_scale = Vec3::from(server.scale);
        let surface = ocean.height_at(position.x, position.z);
        let normal = ocean.normal_at(position.x, position.z);
        let tilt = Quat::IDENTITY.slerp(
            Quat::from_rotation_arc(Vec3::Y, Vec3::new(normal.x, normal.y, normal.z)),
            HULL_TILT_BLEND,
        );
        let drawn_rotation = rotation * tilt;
        // The server's waterline (y = 0) lands on the drawn surface, so the
        // hull rises and falls with the same field the picture shows.
        let target = Vec3::new(position.x, position.y + surface, position.z);
        (target, drawn_rotation, server_scale * fit.scale)
    }

    /// Where the hull *entity's* origin must sit so the mesh's centre lands
    /// on `target`: the centre compensation, rotated with the hull.
    fn hull_mesh_position(target: Vec3, rotation: Quat, scale: Vec3, fit: &ModelFit) -> Vec3 {
        // The mesh vertex v maps to `position + R * (scale * v)`. The mesh
        // centre `fit.center` must land on `target`, so
        // `position = target - R * (scale * fit.center)`.
        target - rotation * (scale * fit.center)
    }

    /// Where a crew member (or any deck-level server entity) is drawn: the
    /// server's world position with the waterline shifted onto the surface,
    /// riding the same wave the hull under them does.
    fn crew_position(server: &rfs_core::math::Transform, ocean: &Ocean) -> Vec3 {
        let position = Vec3::from(server.position);
        let surface = ocean.height_at(position.x, position.z);
        Vec3::new(position.x, position.y + surface, position.z)
    }

    /// Write the computed server world into the scene: every claimed slot
    /// gets its transform, parked slots stay collapsed. Idempotent — the
    /// loop calls it every frame with whatever `apply` last computed.
    pub fn sync(&mut self, scene: &mut Scene) {
        for slot in self
            .ship_slots
            .iter()
            .chain(self.player_slots.iter())
            .chain(self.projectile_slots.iter())
        {
            let transform = slot.content.unwrap_or_else(PoolSlot::parked_transform);
            if let Some(entity) = scene.get_entity_mut(slot.scene_entity) {
                if let Some(entity_transform) = entity.transform_mut() {
                    entity_transform.set_position(transform.position);
                    entity_transform.set_rotation(transform.rotation);
                    entity_transform.set_scale(transform.scale);
                }
            }
        }
    }

    /// Our hull's drawn position, once seen. The camera teleport and the
    /// water shader's wake focus both read this.
    pub fn anchor(&self) -> Option<Vec3> {
        self.anchor
    }

    /// The station our crew member occupies, as the snapshot reports it.
    pub fn our_station(&self) -> Option<u64> {
        self.our_station
    }

    /// The station of our own hull nearest to us, for "press E to man it".
    pub fn nearest_own_station(&self) -> Option<u64> {
        nearest_station(&self.station_positions, self.our_player_position)
    }

    /// The live state of our post, when we hold one.
    pub fn our_station_state(&self) -> Option<StationSnapshotData> {
        self.our_station_state.clone()
    }

    /// Our hull's drive/health numbers for the HUD.
    pub fn our_ship_hud(&self) -> Option<OurShipHud> {
        self.our_ship_hud
    }

    /// Our own player entity id, for the commands that name us.
    pub fn our_player_entity(&self) -> Option<u64> {
        self.our_player_entity
    }

    /// Whether the server would accept a `Respawn` for us right now.
    pub fn our_player_needs_respawn(&self) -> bool {
        self.our_player_needs_respawn
    }

    /// The player entity behind a connection id, for the vote command.
    pub fn player_entity(&self, connection_id: u32) -> Option<u64> {
        self.player_entities.get(&connection_id).copied()
    }

    /// Every station of our own hull, ordered by id.
    pub fn our_stations(&self) -> &[OwnStation] {
        &self.our_station_rows
    }

    /// Tell the view who we are on the wire: the server-assigned connection
    /// id the client learned from ConnectAccept. Call it once the link is up
    /// (the id is constant for the session; re-sending it is harmless).
    /// With this set, the anchor follows the player whose snapshot
    /// `player_id` is ours, regardless of the display name.
    pub fn set_connection_id(&mut self, id: u32) {
        self.our_connection = Some(id);
    }

    /// Our hull's server-side drive report from the newest snapshot:
    /// `(throttle, speed)`, or `None` while no hull of ours is in view.
    pub fn hull_drive(&self) -> Option<(f32, f32)> {
        self.hull_drive
    }

    /// How many snapshots the view has applied, for the stats line.
    pub fn applied_snapshots(&self) -> u64 {
        self.applied_snapshots
    }

    /// The stats line: how much of the server world is currently drawn, and
    /// how much the pools could not draw since the connection started. The
    /// dropped part appears only when it is non-zero, so a healthy line stays
    /// short while a saturated pool is visible instead of silent.
    pub fn drawn_summary(&self) -> String {
        let mut summary = format!(
            "{} ships, {} players, {} projectiles",
            self.drawn_ships, self.drawn_players, self.drawn_projectiles
        );
        let dropped: u64 = self.overflow_total.iter().sum();
        if dropped > 0 {
            summary.push_str(&format!(
                ", {dropped} dropped ({} ships, {} players, {} projectiles)",
                self.overflow_total[0], self.overflow_total[1], self.overflow_total[2]
            ));
        }
        summary
    }

    /// Drop the whole server world back to parked slots (the connection is
    /// gone; the client keeps drawing its own local scene again).
    pub fn reset(&mut self) {
        self.ships.clear();
        self.players.clear();
        self.projectiles.clear();
        for slot in self
            .ship_slots
            .iter_mut()
            .chain(self.player_slots.iter_mut())
            .chain(self.projectile_slots.iter_mut())
        {
            slot.content = None;
        }
        self.our_ship = None;
        self.our_connection = None;
        self.our_station = None;
        self.our_ship_stations.clear();
        self.station_positions.clear();
        self.our_player_position = Vec3::ZERO;
        self.player_entities.clear();
        self.our_player_entity = None;
        self.our_player_needs_respawn = false;
        self.our_ship_hud = None;
        self.our_station_state = None;
        self.our_station_rows.clear();
        self.anchor = None;
        self.hull_drive = None;
        // The diagnostics are about this connection too: a new session must
        // not inherit the previous one's snapshot and draw counts.
        self.applied_snapshots = 0;
        self.drawn_ships = 0;
        self.drawn_players = 0;
        self.drawn_projectiles = 0;
        self.overflow_dropped = [0; 3];
        self.overflow_total = [0; 3];
        self.overflow_warned_at = [None; 3];
    }
}

impl StoredTransform {
    /// The scene-component form of a parked slot.
    fn into_scene_transform(self) -> Transform {
        let mut transform = Transform::new();
        transform.set_position(self.position);
        transform.set_rotation(self.rotation);
        transform.set_scale(self.scale);
        transform
    }
}

/// The nearest station to `from`, ties going to the lower id.
///
/// A `HashMap` has no order, so without the id tie-break the chosen post would
/// depend on the process's hash seed and a player standing exactly between two
/// posts would be sent to a different one between runs.
fn nearest_station(positions: &HashMap<u64, Vec3>, from: Vec3) -> Option<u64> {
    positions
        .iter()
        .min_by(|(id_a, a), (id_b, b)| {
            a.distance_squared(from)
                .total_cmp(&b.distance_squared(from))
                .then(id_a.cmp(id_b))
        })
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::scene::Scene as TestScene;
    use rfs_core::math::{Quatf, Transform as ServerTransform, Vec3f};
    use rfs_core::packet::{EntityFlags, PlayerPosture, ProjectileType};
    use rfs_core::spatial::EntityId;
    use rfs_core::time::Tick;
    use rfs_net::snapshot::{PlayerSnapshotData, Snapshot};

    fn scene_with_pool(our_name: &str) -> (TestScene, ServerWorldView) {
        let mut scene = TestScene::new("net_world test");
        let hull = Arc::new(Mesh::cube("test hull", 1.0));
        // No device: the CPU test never draws, so the meshes need no GPU
        // buffers.
        let view = ServerWorldView::attach_with(&mut scene, None, Some(&hull), our_name)
            .expect("the pool attaches without a device");
        (scene, view)
    }

    /// A backend that refuses every buffer creation, to exercise the attach
    /// failure path.
    struct RefusingBuffers;

    impl crate::rhi::backend::common::BackendResource for RefusingBuffers {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> crate::rhi::GraphicsApi {
            crate::rhi::GraphicsApi::Vulkan
        }

        fn create_buffer(
            &self,
            _desc: &crate::rhi::BufferDesc,
        ) -> crate::rhi::RhiResult<crate::rhi::Buffer> {
            Err(crate::rhi::RhiError::BackendError(
                "test: no buffers".into(),
            ))
        }
    }

    /// A failed attach must not leave half a pool in the scene: the entities
    /// would never be parked or released by the view that failed to exist.
    #[test]
    fn a_failed_attach_leaves_the_scene_untouched() {
        let mut scene = TestScene::new("failed attach");
        let device = crate::rhi::Device::from_parts(
            crate::rhi::PhysicalDevice {
                name: "refusing buffers".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: crate::rhi::PhysicalDeviceType::Cpu,
                features: Default::default(),
                limits: Default::default(),
                memory_properties: Default::default(),
                queue_families: Vec::new(),
            },
            vec![crate::rhi::Queue {
                family_index: 0,
                index: 0,
                flags: crate::rhi::QueueFlags::GRAPHICS,
            }],
            Box::new(RefusingBuffers),
        );
        let hull = Arc::new(Mesh::cube("hull", 1.0));
        let before = scene.entities().len();
        let result = ServerWorldView::attach_with(&mut scene, Some(&device), Some(&hull), "Player");
        assert!(result.is_err(), "the refused buffers must fail the attach");
        assert_eq!(
            scene.entities().len(),
            before,
            "a failed attach left pool entities behind"
        );
    }

    fn ship_entity(id: u64, position: Vec3f) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId(id),
            entity_type: EntityType::Ship,
            transform: ServerTransform::new(position, Quatf::IDENTITY, Vec3f::ONE),
            position_exact: rfs_core::world_position::WorldPosition::from_vec3(position),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: 1.0,
            max_health: 1.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn player_entity(id: u64, name: &str, ship: Option<u64>) -> EntitySnapshot {
        player_entity_with(id as u32, id, name, ship)
    }

    /// A crew member with an explicit wire identity: `player_id` is the
    /// server-assigned connection id, `entity_id` is the scene id.
    fn player_entity_with(
        player_id: u32,
        entity_id: u64,
        name: &str,
        ship: Option<u64>,
    ) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId(entity_id),
            entity_type: EntityType::Player,
            transform: ServerTransform::new(
                Vec3f::new(3002.0, 4.0, -8.0),
                Quatf::IDENTITY,
                Vec3f::ONE,
            ),
            position_exact: rfs_core::world_position::WorldPosition::from_vec3(Vec3f::new(
                3002.0, 4.0, -8.0,
            )),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health: 100.0,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: Some(PlayerSnapshotData {
                player_id,
                name: name.to_string(),
                team: 0,
                current_station: None,
                current_ship: ship.map(EntityId),
                posture: PlayerPosture::Standing,
                health: 100.0,
                stamina: 100.0,
            }),
        }
    }

    fn shell_entity(id: u64, position: Vec3f) -> ProjectileSnapshot {
        ProjectileSnapshot {
            entity_id: EntityId(id),
            projectile_type: ProjectileType::ExplosiveShell,
            position: rfs_core::world_position::WorldPosition::from_vec3(position),
            velocity: Vec3f::ZERO,
            spawn_tick: 0,
            lifetime: 10.0,
            owner: EntityId(10),
            damage: 1.0,
            penetration: 1.0,
        }
    }

    fn snapshot_at(entities: Vec<EntitySnapshot>, shells: Vec<ProjectileSnapshot>) -> Snapshot {
        Snapshot {
            tick: Tick(1),
            time: 0.0,
            entities,
            projectiles: shells,
            events: Vec::new(),
        }
    }

    /// The transform of the pool entity with the given name.
    fn pool_transform(scene: &TestScene, label: &str) -> (Vec3, Quat, Vec3) {
        let entity = scene
            .entities()
            .iter()
            .find(|entity| entity.name() == label)
            .unwrap_or_else(|| panic!("{label} is not in the scene"));
        let transform = entity.transform().expect("the slot has a transform");
        (transform.position, transform.rotation, transform.scale)
    }

    #[test]
    fn a_hull_is_drawn_with_its_mesh_centre_on_the_server_transform() {
        // A hand-made fit: the mesh's centre sits at (0, 2, 5) in mesh
        // space, and the mesh is drawn 4x its authored size.
        let fit = ModelFit {
            center: Vec3::new(0.0, 2.0, 5.0),
            scale: 4.0,
        };
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        // A flat sea: the tilt is identity, so the compensation arithmetic
        // can be asserted by hand. The surface mapping itself is asserted
        // against the same field the sea is drawn from.
        ocean.waves_mut().set_height_scale(0.0);
        // Identity server rotation and scale, on the spawn line.
        let server =
            ServerTransform::new(Vec3f::new(3000.0, 0.0, 100.0), Quatf::IDENTITY, Vec3f::ONE);
        let (target, rotation, scale) = ServerWorldView::hull_transform(&server, &fit, &ocean);

        // The hull's world anchor is the server position with the waterline
        // shifted onto the drawn surface — the same field the sea is drawn
        // from, not a second source of truth; the drawn scale carries the
        // fit.
        let surface = ocean.height_at(target.x, target.z);
        assert!(
            (target.y - surface).abs() < 1e-4,
            "target {target:?} vs surface {surface}"
        );
        assert!(target.x == 3000.0 && target.z == 100.0);
        assert!((scale.x - 4.0).abs() < 1e-5);

        // The compensation really moves the origin: with the centre at
        // (0, 2, 5), drawn at scale 4 under identity rotation, the drawn
        // origin sits exactly (0, 8, 20) short of the anchor.
        let position = ServerWorldView::hull_mesh_position(target, rotation, scale, &fit);
        let centre_drawn = position + rotation * (scale * fit.center);
        assert!(
            centre_drawn.abs_diff_eq(target, 1e-4),
            "the mesh centre drifted off the server transform: {centre_drawn:?} vs {target:?}"
        );
        let expected_origin = target - Vec3::new(0.0, 8.0, 20.0);
        assert!(
            position.abs_diff_eq(expected_origin, 1e-4),
            "the origin is not the compensated anchor: {position:?} vs {expected_origin:?}"
        );
    }

    #[test]
    fn an_idle_hull_rides_the_calm_surface_without_tilting() {
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        // A zero height scale is the documented flat sea: height is the
        // level everywhere and the normal is straight up.
        ocean.waves_mut().set_height_scale(0.0);
        let fit = ModelFit {
            center: Vec3::ZERO,
            scale: 1.0,
        };
        let server = ServerTransform::new(Vec3f::new(1.0, 0.0, 1.0), Quatf::IDENTITY, Vec3f::ONE);
        let (target, rotation, _) = ServerWorldView::hull_transform(&server, &fit, &ocean);
        // A hull at the server's waterline (y = 0) rides the calm surface:
        // exactly the level.
        assert!((target.y - OCEAN_LEVEL).abs() < 1e-5);
        assert!(
            rotation.abs_diff_eq(Quat::IDENTITY, 1e-5),
            "a calm sea must not tilt the hull"
        );
    }

    #[test]
    fn the_pool_takes_claims_and_releases_absent_entities() {
        let (mut scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        // A flat sea keeps every expected world Y exact: the server's
        // waterline (y = 0) must land on the drawn surface, whatever the
        // waves are doing, and the flat field makes that OCEAN_LEVEL.
        ocean.waves_mut().set_height_scale(0.0);

        // Two ships on the spawn line, our player on the first, one shell.
        let first = snapshot_at(
            vec![
                ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0)),
                ship_entity(20, Vec3f::new(6000.0, 0.0, 0.0)),
                player_entity(1_000_001, "Player", Some(10)),
            ],
            vec![shell_entity(7, Vec3f::new(3100.0, 5.0, 10.0))],
        );
        view.apply(&first, &ocean);
        view.sync(&mut scene);

        assert_eq!(view.applied_snapshots(), 1);
        assert!(
            view.drawn_summary().contains("2 ships"),
            "both ships claimed a slot: {}",
            view.drawn_summary()
        );
        assert!(view.drawn_summary().contains("1 players"));
        assert!(view.drawn_summary().contains("1 projectiles"));
        // Our player's hull is the anchor: the first ship's drawn position.
        let anchor = view.anchor().expect("our hull is seen");
        assert!((anchor.x - 3000.0).abs() < 1e-4);

        // The claimed slots are un-collapsed and placed in client space.
        let (ship_position, _, ship_scale) = pool_transform(&scene, "server ship 0");
        assert!(ship_scale.x > 0.5, "a claimed slot is not parked");
        assert!((ship_position.x - 3000.0).abs() < 1e-3);
        assert!((ship_position.y - OCEAN_LEVEL).abs() < 1e-3);
        let (crew_position, _, crew_scale) = pool_transform(&scene, "server player 0");
        assert!(crew_scale.x > 0.5);
        // The server's waterline (deck y=4) lands on the drawn surface.
        assert!((crew_position.y - (4.0 + OCEAN_LEVEL)).abs() < 1e-3);
        let (shell_position, _, _) = pool_transform(&scene, "server projectile 0");
        assert!((shell_position.y - (5.0 + OCEAN_LEVEL)).abs() < 1e-3);

        // The second ship took the NEXT slot, not the same one.
        let (other_position, _, other_scale) = pool_transform(&scene, "server ship 1");
        assert!(other_scale.x > 0.5);
        assert!((other_position.x - 6000.0).abs() < 1e-3);

        // Both ships leave the world: their slots park again, and the crew
        // and shell slots park when their entities go too.
        let second = snapshot_at(
            vec![player_entity(1_000_001, "Player", Some(10))],
            Vec::new(),
        );
        view.apply(&second, &ocean);
        view.sync(&mut scene);
        let (_, _, parked) = pool_transform(&scene, "server ship 0");
        assert!(parked.x == 0.0, "a released slot parks at zero scale");
        let (_, _, parked_crew) = pool_transform(&scene, "server ship 1");
        assert!(parked_crew.x == 0.0);

        // The anchor goes with the hull: our ship is gone from view, so no
        // anchor is reported until the next snapshot places one.
        assert!(view.anchor().is_none());
    }

    #[test]
    fn the_connection_id_binds_the_anchor_even_when_names_collide() {
        let (mut scene, mut view) = scene_with_pool("Player");
        // The server answered ConnectAccept with id 7, and it names every
        // connection `player`: two crew members cannot be told apart by
        // name, so the wire id is the identity.
        view.set_connection_id(7);
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let first = snapshot_at(
            vec![
                ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0)),
                ship_entity(20, Vec3f::new(6000.0, 0.0, 0.0)),
                player_entity_with(7, 1_000_001, "player", Some(10)),
                player_entity_with(8, 1_000_002, "player", Some(20)),
            ],
            Vec::new(),
        );
        view.apply(&first, &ocean);
        view.sync(&mut scene);

        // Ours is the hull our connection id rides — not the one a namesake
        // rides, however it is ordered in the snapshot.
        let anchor = view.anchor().expect("our hull is bound by connection id");
        assert!((anchor.x - 3000.0).abs() < 1e-4, "{anchor:?}");
    }

    #[test]
    fn without_a_connection_id_the_name_is_the_identity_and_case_blind() {
        let (mut scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);
        // The server lowercases its names: the menu's `Player` still binds.
        let first = snapshot_at(
            vec![
                ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0)),
                player_entity_with(7, 1_000_001, "player", Some(10)),
            ],
            Vec::new(),
        );
        view.apply(&first, &ocean);
        view.sync(&mut scene);
        let anchor = view.anchor().expect("the case-blind name binds our hull");
        assert!((anchor.x - 3000.0).abs() < 1e-4, "{anchor:?}");
    }

    #[test]
    fn a_hull_mesh_that_never_loaded_leaves_the_ship_pool_empty_but_the_rest_works() {
        let mut scene = TestScene::new("no hull");
        let mut view = ServerWorldView::attach_with(&mut scene, None, None, "Player")
            .expect("attaching without a hull mesh is not a failure");
        let ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        let first = snapshot_at(
            vec![ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0))],
            vec![shell_entity(7, Vec3f::new(3100.0, 5.0, 10.0))],
        );
        view.apply(&first, &ocean);
        // The honest summary: the ship exists but cannot be drawn; the shell
        // still can.
        assert!(
            view.drawn_summary().contains("0 ships"),
            "an empty pool must not claim a ship: {}",
            view.drawn_summary()
        );
        assert!(view.drawn_summary().contains("1 projectiles"));
    }

    /// The owner's target is up to 30 people on one hull; the pool must draw
    /// all of them, not silently stop at the old eight.
    /// Leaving the hull clears the anchor. The server clears `ship_id` when a
    /// player leaves a ship (№174); the client used to keep following the old
    /// hull because only `Some` was ever written.
    #[test]
    fn leaving_the_hull_clears_the_anchor() {
        let (mut scene, mut view) = scene_with_pool("Player");
        view.set_connection_id(7);
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let aboard = snapshot_at(
            vec![
                ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0)),
                player_entity_with(7, 1_000_001, "player", Some(10)),
            ],
            Vec::new(),
        );
        view.apply(&aboard, &ocean);
        view.sync(&mut scene);
        assert!(view.anchor().is_some(), "the fixture must start aboard");

        let adrift = snapshot_at(
            vec![
                ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0)),
                player_entity_with(7, 1_000_001, "player", None),
            ],
            Vec::new(),
        );
        view.apply(&adrift, &ocean);
        view.sync(&mut scene);
        assert!(
            view.anchor().is_none(),
            "the anchor stayed on a hull the player left"
        );
    }

    /// The owner's target is up to 30 people on one hull; the pool must draw
    /// all of them, not silently stop at the old eight.
    #[test]
    fn the_player_pool_draws_a_full_thirty_person_crew() {
        let (mut scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let crew: Vec<EntitySnapshot> = (1..=30u32)
            .map(|id| player_entity_with(id, 1_000_000 + u64::from(id), "player", None))
            .collect();
        view.apply(&snapshot_at(crew, Vec::new()), &ocean);
        view.sync(&mut scene);

        assert!(
            view.drawn_summary().contains("30 players"),
            "the pool must hold a 30-person crew, got {}",
            view.drawn_summary()
        );
    }

    /// The hull pool must cover a whole flotilla, not the old eight: a
    /// 200-bot run spreads over roughly 16 hulls and a busy match can add
    /// more. The count is literal on purpose — shrinking the pool below the
    /// audited envelope must fail this test.
    #[test]
    fn the_ship_pool_draws_a_full_flotilla() {
        let (mut scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let flotilla: Vec<EntitySnapshot> = (0..32u64)
            .map(|index| {
                ship_entity(
                    100 + index,
                    Vec3f::new(3000.0 + index as f32 * 10.0, 0.0, 0.0),
                )
            })
            .collect();
        view.apply(&snapshot_at(flotilla, Vec::new()), &ocean);
        view.sync(&mut scene);

        assert!(
            view.drawn_summary().contains("32 ships"),
            "the pool must hold a full flotilla, got {}",
            view.drawn_summary()
        );
    }

    /// A sustained barrage fills every projectile slot, and leaving the world
    /// releases them: the pool is sized for the envelope, and a released slot
    /// parks again instead of drawing a stale shell.
    #[test]
    fn the_projectile_pool_draws_a_full_barrage_and_releases() {
        let (mut scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let barrage: Vec<ProjectileSnapshot> = (0..SERVER_PROJECTILE_POOL as u64)
            .map(|index| shell_entity(500 + index, Vec3f::new(3100.0, 5.0, index as f32)))
            .collect();
        view.apply(&snapshot_at(Vec::new(), barrage.clone()), &ocean);
        view.sync(&mut scene);

        assert!(
            view.drawn_summary()
                .contains(&format!("{SERVER_PROJECTILE_POOL} projectiles")),
            "the pool must hold a sustained barrage, got {}",
            view.drawn_summary()
        );

        // Half the barrage leaves: those slots park again.
        view.apply(
            &snapshot_at(Vec::new(), barrage[..SERVER_PROJECTILE_POOL / 2].to_vec()),
            &ocean,
        );
        view.sync(&mut scene);
        assert!(
            view.drawn_summary()
                .contains(&format!("{} projectiles", SERVER_PROJECTILE_POOL / 2)),
            "the remaining shells must stay drawn, got {}",
            view.drawn_summary()
        );
        let (_, _, parked) = pool_transform(
            &scene,
            &format!("server projectile {}", SERVER_PROJECTILE_POOL - 1),
        );
        assert_eq!(
            parked,
            Vec3::ZERO,
            "a released projectile slot must park at zero scale"
        );
    }

    /// Our own hull is guaranteed a slot even when the snapshot is crowded
    /// and lists it last: otherwise the finite pool spends every slot on
    /// other hulls and the anchor keeps the previous hull's position.
    #[test]
    fn a_crowded_snapshot_still_places_our_hull_first() {
        let (mut scene, mut view) = scene_with_pool("Player");
        view.set_connection_id(7);
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let first = snapshot_at(
            vec![
                ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0)),
                player_entity_with(7, 1_000_001, "player", Some(10)),
            ],
            Vec::new(),
        );
        view.apply(&first, &ocean);
        view.sync(&mut scene);
        assert!(
            (view.anchor().expect("our hull is seen").x - 3000.0).abs() < 1e-4,
            "the fixture must start with the anchor on our first hull"
        );

        // A crowded view: a full pool of other hulls first, ours last.
        let mut entities: Vec<EntitySnapshot> = (0..SERVER_SHIP_POOL as u64)
            .map(|index| ship_entity(100 + index, Vec3f::new(6000.0 + index as f32, 0.0, 0.0)))
            .collect();
        entities.push(ship_entity(10, Vec3f::new(9000.0, 0.0, 0.0)));
        entities.push(player_entity_with(7, 1_000_001, "player", Some(10)));
        view.apply(&snapshot_at(entities, Vec::new()), &ocean);
        view.sync(&mut scene);

        let anchor = view.anchor().expect("our hull is in the view");
        assert!(
            (anchor.x - 9000.0).abs() < 1e-4,
            "the anchor stayed on the previous hull instead of following ours: {anchor:?}"
        );
    }

    /// A shell that cannot get a slot is skipped alone: the shells later in
    /// the list keep their slots and are still drawn, and every loss is
    /// counted.
    #[test]
    fn a_saturated_projectile_pool_skips_only_the_new_shells() {
        let (mut scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let existing: Vec<ProjectileSnapshot> = (0..SERVER_PROJECTILE_POOL as u64)
            .map(|index| shell_entity(500 + index, Vec3f::new(3100.0, 5.0, index as f32)))
            .collect();
        view.apply(&snapshot_at(Vec::new(), existing.clone()), &ocean);

        // The pool is full; five new shells come FIRST, the known ones after.
        let mut shells: Vec<ProjectileSnapshot> = (0..5u64)
            .map(|index| shell_entity(9000 + index, Vec3f::new(4000.0, 5.0, 0.0)))
            .collect();
        shells.extend(existing);
        view.apply(&snapshot_at(Vec::new(), shells), &ocean);
        view.sync(&mut scene);

        assert!(
            view.drawn_summary()
                .contains(&format!("{SERVER_PROJECTILE_POOL} projectiles")),
            "the known shells after the new ones must stay drawn, got {}",
            view.drawn_summary()
        );
        assert!(
            view.drawn_summary().contains("5 dropped"),
            "every shell that got no slot must be counted, got {}",
            view.drawn_summary()
        );
    }

    /// Reset is a new connection: the diagnostics must not carry the old
    /// session's counters into the new one.
    #[test]
    fn reset_clears_the_diagnostics_along_with_the_world() {
        let (_scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);
        view.apply(
            &snapshot_at(
                vec![ship_entity(10, Vec3f::new(3000.0, 0.0, 0.0))],
                Vec::new(),
            ),
            &ocean,
        );
        assert_eq!(view.applied_snapshots(), 1);
        assert!(view.drawn_summary().contains("1 ships"));

        view.reset();
        assert_eq!(view.applied_snapshots(), 0);
        assert!(
            view.drawn_summary()
                .starts_with("0 ships, 0 players, 0 projectiles"),
            "the reset left the old draw counts: {}",
            view.drawn_summary()
        );
    }

    /// A pool that is still too small is not silent: every undrawn entity is
    /// counted, the summary names the total, and the stderr warning is
    /// rate-limited per kind instead of once per session.
    #[test]
    fn a_saturated_pool_counts_every_drop_and_keeps_warning() {
        let (_scene, mut view) = scene_with_pool("Player");
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let crew: Vec<EntitySnapshot> = (0..=SERVER_PLAYER_POOL as u32)
            .map(|id| player_entity_with(id, 1_000_000 + u64::from(id), "player", None))
            .collect();
        view.apply(&snapshot_at(crew.clone(), Vec::new()), &ocean);
        assert!(view
            .drawn_summary()
            .contains(&format!("{SERVER_PLAYER_POOL} players")));
        assert!(
            view.drawn_summary().contains("1 dropped"),
            "the one entity over the pool is named: {}",
            view.drawn_summary()
        );
        assert_eq!(view.overflow_warned_at[1], Some(1));

        // The same pressure next snapshot: the total grows, the warning waits
        // for the interval instead of repeating per snapshot.
        view.apply(&snapshot_at(crew, Vec::new()), &ocean);
        assert!(view.drawn_summary().contains("2 dropped"));
        assert_eq!(view.overflow_warned_at[1], Some(1));

        // After the interval the warning is due again; before it, not.
        assert!(!ServerWorldView::overflow_warning_due(
            view.overflow_warned_at[1],
            OVERFLOW_REPORT_INTERVAL
        ));
        assert!(ServerWorldView::overflow_warning_due(
            view.overflow_warned_at[1],
            1 + OVERFLOW_REPORT_INTERVAL
        ));

        // Reset is a new connection: the counters start over.
        view.reset();
        assert_eq!(view.overflow_total, [0; 3]);
        assert!(!view.drawn_summary().contains("dropped"));
    }

    #[test]
    fn our_player_identity_and_respawn_state_follow_the_snapshot() {
        let (_scene, mut view) = scene_with_pool("Player");
        view.set_connection_id(7);
        let mut ocean = Ocean::new(40.0, 4, OCEAN_LEVEL);
        ocean.waves_mut().set_height_scale(0.0);

        let aboard = snapshot_at(
            vec![
                ship_entity(10, Vec3f::ZERO),
                player_entity_with(7, 1_000_001, "player", Some(10)),
            ],
            Vec::new(),
        );
        view.apply(&aboard, &ocean);
        assert_eq!(view.player_entity(7), Some(1_000_001));
        assert_eq!(view.our_player_entity(), Some(1_000_001));
        assert!(!view.our_player_needs_respawn());

        // The hull's own state is the second half of the server's test:
        // `is_operational` is health > 0 AND not sinking.
        let mut wrecked = ship_entity(10, Vec3f::ZERO);
        wrecked.health = 0.0;
        view.apply(
            &snapshot_at(
                vec![
                    wrecked,
                    player_entity_with(7, 1_000_001, "player", Some(10)),
                ],
                Vec::new(),
            ),
            &ocean,
        );
        assert!(view.our_player_needs_respawn(), "a dead hull needs respawn");

        let mut sinking = ship_entity(10, Vec3f::ZERO);
        sinking.flags = EntityFlags::SINKING;
        view.apply(
            &snapshot_at(
                vec![
                    sinking,
                    player_entity_with(7, 1_000_001, "player", Some(10)),
                ],
                Vec::new(),
            ),
            &ocean,
        );
        assert!(
            view.our_player_needs_respawn(),
            "a sinking hull needs respawn even at full health"
        );

        // The crew member's personal health is not the server's test: a
        // healthy hull stays operational with a wounded player.
        let mut wounded = player_entity_with(7, 1_000_001, "player", Some(10));
        wounded.player_data.as_mut().expect("player data").health = 0.0;
        view.apply(
            &snapshot_at(vec![ship_entity(10, Vec3f::ZERO), wounded], Vec::new()),
            &ocean,
        );
        assert!(
            !view.our_player_needs_respawn(),
            "the server judges the hull, not the player's health"
        );

        // The binding is gone: the server's own death test, so the client can
        // offer Respawn.
        let adrift = snapshot_at(
            vec![player_entity_with(7, 1_000_001, "player", None)],
            Vec::new(),
        );
        view.apply(&adrift, &ocean);
        assert!(view.our_player_needs_respawn());
        assert_eq!(view.player_entity(7), Some(1_000_001), "identity survives");
        assert_eq!(view.player_entity(8), None);
    }

    #[test]
    fn the_nearest_station_is_picked_deterministically() {
        let mut positions = HashMap::new();
        positions.insert(200u64, Vec3::new(5.0, 0.0, 0.0));
        positions.insert(201u64, Vec3::new(-1.0, 0.0, 0.0));
        positions.insert(202u64, Vec3::new(3.0, 0.0, 0.0));
        assert_eq!(nearest_station(&positions, Vec3::ZERO), Some(201));

        // A tie is broken by the id, not by the hash order of the map.
        positions.insert(199u64, Vec3::new(1.0, 0.0, 0.0));
        positions.insert(203u64, Vec3::new(-1.0, 0.0, 0.0));
        assert_eq!(nearest_station(&positions, Vec3::ZERO), Some(199));

        // Nothing in range: no post, no guess.
        assert_eq!(nearest_station(&HashMap::new(), Vec3::ZERO), None);
    }
}
