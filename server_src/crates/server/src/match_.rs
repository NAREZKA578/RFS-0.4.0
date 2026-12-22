//! The match: ship IDs and their spawn line, world loading, the entity
//! snapshot of a ship (`TrackedShip`), and player spawn/despawn bookkeeping.
//!
//! Split out of the binary (plan H5) so tools can drive the same code the
//! server runs, instead of reimplementing what a "player" or a "tracked ship"
//! is.

use anyhow::{Context, Result};
use rfs_core::entity::{
    BulkheadEntity, CompartmentEntity, EntityFlags, EntityId, HitMark, PlayerEntity, ShipEntity,
    StationEntity, SHIP_HULL_HALF_EXTENTS,
};
use rfs_core::math::{Bounds, Quatf, Transform, Vec3f};
use rfs_core::packet::{CommandPacket, GameEvent as CoreGameEvent, PlayerPosture, ServerCommand};
use rfs_core::world_position::WorldPosition;
use rfs_damage::damage::DamageSystem;
use rfs_net::*;
use rfs_ship::loader::{create_default_destroyer, create_default_frigate, ShipLoader};
use rfs_ship::ship::{Ship, ShipState};
use rfs_sim::map::WorldMap;
use rfs_sim::tick::TickSystem;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tracing::{debug, info, warn};

pub const SHIP_ID: u64 = 10;
pub const SHIP_ID_STRIDE: u64 = 10_000;
pub const SHIP_SPACING: f32 = 3000.0;
const PLAYER_ID_BASE: u64 = 1_000_000;
const PROJECTILE_ID_BASE: u64 = 5_000_000;

/// Name used in logs for a generated world, so a line in the log says which of
/// the two paths produced it.
const PROCEDURAL_MAP_NAME: &str = "open-sea";
const PROCEDURAL_MAP_SEED: u64 = 1;
/// Half-extent of a 50x50 km world — the size the architecture note names.
const DOCUMENTED_MAP_HALF_EXTENT: f32 = 25_000.0;
/// Room kept between the last spawn and the map face, so the boundary test in
/// the tick has something to work with instead of clamping on frame one.
const MAP_EDGE_MARGIN: f32 = 5_000.0;

/// Ticks between two chat attempts from one connection. A chat line is one
/// broadcast to every interested client, so the sender's own command rate is
/// not the right bound for it.
pub const CHAT_COOLDOWN_TICKS: u64 = 15;

/// Whether a chat attempt is outside its per-connection cooldown. A clock that
/// moved backwards saturates to zero elapsed, which refuses rather than grants.
pub fn chat_allowed(last: Option<u64>, now: u64, cooldown: u64) -> bool {
    last.is_none_or(|last| now.saturating_sub(last) >= cooldown)
}

/// Reads the value that follows a flag: `--map foo.json` gives `Some("foo.json")`.
///
/// Returns `None` for a flag at the end of the line with no value, which is a
/// typo rather than an absent flag, so the caller says so instead of quietly
/// using a default.
pub fn arg_value(args: &[String], flag: &str) -> Option<String> {
    let index = args.iter().position(|a| a == flag)?;
    args.get(index + 1).cloned()
}

/// How many ships a match runs with when `--ships` is not given.
///
/// Bug №609 (analysis 3.7.3/4.1): the default was 1. The declared scenario is
/// 15-40 ships, so running the server with no arguments produced a match that
/// the design never described, and the only way to reach the real one was to
/// know a flag. A default that does not reproduce the documented scenario makes
/// the documentation untested. The low end of the declared range is the honest
/// choice: it is a number the plan names, and `--ships` still moves it.
pub const DEFAULT_SHIP_COUNT: usize = 15;
/// The declared ceiling; also the clamp, so an absurd `--ships 1000` is refused
/// rather than silently generating a 3 000 km spawn line.
pub const MAX_SHIP_COUNT: usize = 64;

/// Resolves the ship count from the command line, or the default.
///
/// Bug №609: `--ships` with no value, or with junk, silently fell back to 1 —
/// the same number as "flag absent", so a typo looked exactly like the
/// default. Both are reported instead, because a match that runs one ship when
/// the operator asked for forty looks like the engine ignoring them.
pub fn resolve_ship_count(args: &[String]) -> Result<usize> {
    // The flag being present with nothing after it is a typo, not an absent
    // flag: `arg_value` cannot tell the two apart on its own, and treating the
    // typo as "use the default" is how a mistyped flag silently produces the
    // default match.
    if !args.iter().any(|a| a == "--ships") {
        return Ok(DEFAULT_SHIP_COUNT);
    }
    let raw = arg_value(args, "--ships").with_context(|| "`--ships` was given with no value")?;
    let parsed = raw
        .parse::<usize>()
        .with_context(|| format!("`--ships {raw}` is not a number"))?;
    if parsed == 0 || parsed > MAX_SHIP_COUNT {
        anyhow::bail!("`--ships {parsed}` is outside 1..={MAX_SHIP_COUNT}");
    }
    Ok(parsed)
}

/// Half-extent of a generated world, derived from the spawn line rather than
/// fixed.
///
/// Ships spawn from the origin along +X at `i * SHIP_SPACING`, so the LAST
/// hull stands at `(ship_count - 1) * SHIP_SPACING`; at the `--ships 64`
/// limit that is 189 km from the face. Sizing from half the line was wrong by
/// exactly that factor of two: at the default 15 ships it produced a 27.5 km
/// radius against a 42 km line, so five hulls were clamped onto the same face
/// point. Small matches get the documented 50x50 km instead, so the generated
/// world matches the architecture note whenever the layout allows it.
pub fn world_radius_for(ship_count: usize) -> f32 {
    let needed = ship_count.saturating_sub(1) as f32 * SHIP_SPACING + MAP_EDGE_MARGIN;
    needed.max(DOCUMENTED_MAP_HALF_EXTENT)
}

/// Loads the world the match runs in.
///
/// Two paths, and the log line at startup says which one produced the map:
/// an authored file (`--map <path>`) or a generated one from `--map-seed`.
/// There is no silent fallback. A match that runs in an empty universe because
/// a path was wrong looks exactly like a match where nothing happens, and the
/// first one costs an hour of looking at the wrong subsystem.
pub fn load_world(args: &[String], ship_count: usize) -> Result<WorldMap> {
    if let Some(path) = arg_value(args, "--map") {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read map file `{path}`"))?;
        let name = std::path::Path::new(&path)
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        let world = WorldMap::from_json(&name, &text)
            .with_context(|| format!("map file `{path}` is not usable"))?;
        info!(
            "world: `{}` loaded from {}, obstacles={}, bounds={:?}..{:?}",
            world.name,
            path,
            world.obstacles.len(),
            world.bounds.min,
            world.bounds.max
        );
        return Ok(world);
    }

    let seed = match arg_value(args, "--map-seed") {
        Some(raw) => raw
            .parse::<u64>()
            .with_context(|| format!("`--map-seed {raw}` is not a number"))?,
        None => PROCEDURAL_MAP_SEED,
    };
    let radius = world_radius_for(ship_count);
    let world = WorldMap::open_sea(PROCEDURAL_MAP_NAME, seed, radius)
        .context("generated world failed its own validation")?;
    info!(
        "world: `{}` generated, seed={}, obstacles={}, bounds={:?}..{:?}",
        world.name,
        seed,
        world.obstacles.len(),
        world.bounds.min,
        world.bounds.max
    );
    Ok(world)
}

/// The class id every ship of the match is built from (the built-in frigate).
pub const DEFAULT_SHIP_CLASS_ID: u32 = 1;

/// Bug №667: classes are data, not code. The loader is the single place a
/// `ShipClass` becomes a ship. Disk-first: `ships/` next to the config (JSON
/// classes) is treated like `--map` — the directory exists only for classes
/// actually to load, a broken file is a hard stop, not a silently shipped
/// default. No usable ships directory (or one without class 1) registers the
/// built-in frigate/destroyer instead, so `create_ship` stays the one spawn
/// door and the log line says which side fed it.
pub fn load_ship_classes(config_dir: Option<&std::path::Path>) -> Result<ShipLoader> {
    let ships_dir = config_dir.map(|dir| dir.join("ships"));
    let mut loader = ShipLoader::new(
        &ships_dir
            .as_ref()
            .map(|d| d.display().to_string())
            .unwrap_or_else(|| "ships".to_string()),
    );

    if let Some(dir) = ships_dir.as_deref() {
        if dir.exists() {
            loader
                .load_all()
                .with_context(|| format!("ship classes from `{}`", dir.display()))?;
            if loader.get_class(DEFAULT_SHIP_CLASS_ID).is_none() {
                warn!(
                    "`{}` has no class {DEFAULT_SHIP_CLASS_ID}; built-in frigate/destroyer registered too",
                    dir.display()
                );
                loader.register_class(create_default_frigate());
                loader.register_class(create_default_destroyer());
            }
            info!(
                "ship classes: {} registered from {}",
                loader.list_classes().len(),
                dir.display()
            );
            return Ok(loader);
        }
    }
    info!("no usable ships directory; built-in frigate/destroyer registered");
    loader.register_class(create_default_frigate());
    loader.register_class(create_default_destroyer());
    Ok(loader)
}

/// Whether a spawn point is inside a solid volume.
///
/// Reported, not repaired. Ships do not collide with map obstacles yet, so
/// moving the spawn would hide the fact rather than fix anything; the useful
/// output is the line saying the starting position is already inside a rock.
pub fn spawn_is_blocked(world: &WorldMap, point: Vec3f) -> Option<u64> {
    world
        .obstacles
        .iter()
        .find(|obstacle| obstacle.bounds.contains(point))
        .map(|obstacle| obstacle.id)
}

/// Per-ship spawn placement adjustments detected at startup (bug №760).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnPlacementIssue {
    pub ship_id: EntityId,
    pub clamped: bool,
    pub inside_obstacle: Option<u64>,
}

impl SpawnPlacementIssue {
    pub fn has_issue(&self) -> bool {
        self.clamped || self.inside_obstacle.is_some()
    }
}

/// Aggregates spawn placement issues into one summary warning (bug №760).
///
/// Returns `None` when there are no issues. Individual per-ship details are
/// included in the summary; callers should log them at `debug!` level.
pub fn summarize_spawn_placement(issues: &[SpawnPlacementIssue]) -> Option<String> {
    let active: Vec<&SpawnPlacementIssue> = issues.iter().filter(|i| i.has_issue()).collect();
    if active.is_empty() {
        return None;
    }
    let clamped = active.iter().filter(|i| i.clamped).count();
    let inside = active
        .iter()
        .filter(|i| i.inside_obstacle.is_some())
        .count();
    let mut details = Vec::with_capacity(active.len());
    for i in &active {
        let mut reasons = Vec::new();
        if i.clamped {
            reasons.push("clamped".to_string());
        }
        if let Some(obs) = i.inside_obstacle {
            reasons.push(format!("inside obstacle {obs}"));
        }
        details.push(format!("{}({})", i.ship_id.0, reasons.join(", ")));
    }
    Some(format!(
        "spawn placement adjusted for {} ship(s): clamped={clamped}, inside_obstacle={inside}; ships=[{}]",
        active.len(),
        details.join(", ")
    ))
}

static NEXT_PROJECTILE_ID: AtomicU64 = AtomicU64::new(PROJECTILE_ID_BASE);

/// One hull in the match roster: its id and the static tables captured at
/// spawn. Kept beside the spawn logic so both the initial wiring and a match
/// restart build the same roster through the same door (MATCH-02).
pub struct ShipEntry {
    pub id: EntityId,
    pub tracked: TrackedShip,
}

/// Build the match roster into a (possibly just-reset) simulation.
///
/// This is the ONE ship-spawn path: startup calls it once, and `reset_match`
/// calls it again for the next match in the same process. Doing the work here
/// instead of inline in `main` is what makes match N+1 use the same placement
/// rules, interest registration and snapshot capture as match N.
pub fn spawn_match_ships(
    classes: &ShipLoader,
    world: &WorldMap,
    ship_count: usize,
    sim: &TickSystem,
    interest: &InterestManager,
    net: &NetServer,
) -> Result<Vec<ShipEntry>> {
    let mut ships = Vec::with_capacity(ship_count);
    let mut spawn_placement_issues: Vec<SpawnPlacementIssue> = Vec::new();
    for i in 0..ship_count {
        let ship_id = EntityId::new(SHIP_ID + i as u64 * SHIP_ID_STRIDE);
        let ship = classes
            .create_ship(
                DEFAULT_SHIP_CLASS_ID,
                ship_id,
                Arc::new(DamageSystem::new()),
            )
            .with_context(|| format!("building ship {i} from class {DEFAULT_SHIP_CLASS_ID}"))?;
        let mut initial_state = ship.get_state();
        let wanted = Vec3f::new(i as f32 * SHIP_SPACING, 0.0, 0.0);
        // Clamped, not trusted: a map smaller than the spawn line would leave
        // the tail ships outside the world. `moved` says whether that happened
        // instead of letting the tick's boundary clamp hide it a few frames
        // later. The same check runs on the initial and on every later match.
        let (spawn, moved) = world.clamp_point(wanted);
        let inside_obstacle = spawn_is_blocked(world, spawn);
        if moved {
            debug!(
                "ship {:?} wanted to spawn at {:?}, outside the world; clamped to {:?}",
                ship_id, wanted, spawn
            );
        }
        if let Some(blocking) = inside_obstacle {
            debug!(
                "ship {:?} spawns inside obstacle {} at {:?}",
                ship_id, blocking, spawn
            );
        }
        if moved || inside_obstacle.is_some() {
            spawn_placement_issues.push(SpawnPlacementIssue {
                ship_id,
                clamped: moved,
                inside_obstacle,
            });
        }
        initial_state.transform = Transform::new(spawn, Quatf::IDENTITY, Vec3f::ONE);
        ship.apply_state(initial_state);

        let tracked = TrackedShip::capture(&ship);
        sim.add_ship(ship);

        let ship_handle = sim.get_ship(ship_id).expect("ship registered");
        let state = ship_handle.get_state();
        let position_exact = sim
            .ship_position_exact(ship_id)
            .unwrap_or_else(|| WorldPosition::from_vec3(state.transform.position));
        let ship_entity = tracked.ship_entity(&state, position_exact);
        for compartment in &ship_entity.compartments {
            interest.add_compartment(compartment.clone());
        }
        for station in &ship_entity.stations {
            interest.add_station(station.clone());
        }
        net.update_entity_interest(ship_entity);
        ships.push(ShipEntry {
            id: ship_id,
            tracked,
        });
    }

    if let Some(summary) = summarize_spawn_placement(&spawn_placement_issues) {
        warn!("{summary}");
    }
    Ok(ships)
}

/// MATCH-02: tear down the running match and stand up a fresh one.
///
/// The network layer gets the new `match_id`, a zeroed tick clock, empty
/// snapshot/replication state and cleared interest grids; the simulation loses
/// every hull, shell, collision and hydro integrator; the caller's roster and
/// player map are replaced by the new match's. The static map and the rolled
/// sea/weather stay — they are the server's, not the match's.
#[allow(clippy::too_many_arguments)]
pub fn reset_match(
    sim: &mut TickSystem,
    net: &NetServer,
    interest: &InterestManager,
    classes: &ShipLoader,
    world: &WorldMap,
    ship_count: usize,
    ships: &mut Vec<ShipEntry>,
    players: &mut HashMap<u32, PlayerMeta>,
) -> Result<()> {
    // The id changes and the replication state empties before the new ships
    // are registered: interest is reset inside `begin_new_match`, so spawning
    // first would write the new hulls into grids that are about to be cleared.
    net.begin_new_match();
    sim.reset_match();
    ships.clear();
    players.clear();
    *ships = spawn_match_ships(classes, world, ship_count, sim, interest, net)?;
    Ok(())
}

pub fn new_projectile_id() -> EntityId {
    EntityId::new(NEXT_PROJECTILE_ID.fetch_add(1, Ordering::Relaxed))
}

pub struct CompartmentStatic {
    name: String,
    local_bounds: Bounds,
    max_water_level: f32,
    pump_capacity: f32,
    connected_compartments: Vec<EntityId>,
}

pub struct StationStatic {
    station_type: rfs_core::entity::StationType,
    local_transform: Transform,
    compartment_id: EntityId,
    max_ammo: u32,
    max_health: f32,
    /// Bug №85: the real reload-cycle time, not `max_ammo`.
    reload_time: f32,
}

pub struct TrackedShip {
    entity_id: EntityId,
    class_id: u32,
    max_health: f32,
    max_fuel: f32,
    max_speed: f32,
    /// Static compartment tables, keyed by entity id; the per-tick values are
    /// filled from the live `ShipState`.
    pub compartments: HashMap<EntityId, CompartmentStatic>,
    pub stations: HashMap<EntityId, StationStatic>,
}

impl TrackedShip {
    pub fn capture(ship: &Ship) -> Self {
        let config = ship.config();
        let state = ship.get_state();
        let mut compartments = HashMap::new();
        for (cid, cstate) in &state.compartment_states {
            let compartment = ship.get_compartment(*cid);
            compartments.insert(
                *cid,
                CompartmentStatic {
                    name: compartment
                        .map(|c| c.config().name.clone())
                        .unwrap_or_default(),
                    local_bounds: compartment
                        .map(|c| c.bounds())
                        .unwrap_or_else(|| Bounds::new(Vec3f::ZERO, Vec3f::ZERO)),
                    max_water_level: cstate.max_water_level,
                    pump_capacity: cstate.pump_capacity,
                    connected_compartments: cstate.connected_compartments.clone(),
                },
            );
        }
        let mut stations = HashMap::new();
        for (sid, sstate) in &state.station_states {
            let station = ship.get_station(*sid);
            stations.insert(
                *sid,
                StationStatic {
                    station_type: sstate.station_type,
                    local_transform: station
                        .map(|s| s.local_transform())
                        .unwrap_or(Transform::IDENTITY),
                    compartment_id: station
                        .map(|s| s.compartment_id())
                        .unwrap_or(EntityId::nil()),
                    max_ammo: sstate.max_ammo,
                    max_health: sstate.max_health,
                    reload_time: station.map(|s| s.config().reload_time).unwrap_or(0.0),
                },
            );
        }
        Self {
            entity_id: ship.entity_id(),
            class_id: ship.class_id(),
            max_health: config.max_health,
            max_fuel: config.max_fuel,
            max_speed: config.max_speed,
            compartments,
            stations,
        }
    }

    pub fn ship_entity(&self, state: &ShipState, position_exact: WorldPosition) -> ShipEntity {
        ShipEntity {
            entity_id: self.entity_id,
            ship_class_id: self.class_id,
            transform: state.transform,
            position_exact,
            velocity: state.velocity,
            angular_velocity: state.angular_velocity,
            health: state.health,
            max_health: self.max_health,
            flags: EntityFlags::NONE,
            fuel: state.fuel,
            max_fuel: self.max_fuel,
            speed: state.speed,
            max_speed: self.max_speed,
            heading: state.heading,
            rudder_angle: state.rudder_angle,
            throttle: state.throttle,
            half_size: SHIP_HULL_HALF_EXTENTS,
            compartments: self.compartment_entities(state),
            stations: self.station_entities(state),
            team: 0,
            // Bug №272: the pending hit mark rides in layer 0, so the impact
            // effect and the struck-compartment feedback survive a lost
            // `ShipHit` event (events are unreliable by design). `note_hit`
            // stores a ship::HitMark with a u64 tick; the wire type carries the
            // same value narrowed to u32, matching `spawn_tick`/`server_tick`
            // elsewhere in the protocol.
            last_hit: state.last_hit.map(|h| HitMark {
                hit_tick: h.tick as u32,
                position: h.position,
                normal: h.normal,
                compartment: h.compartment,
                damage: h.damage,
            }),
        }
    }

    fn compartment_entities(&self, state: &ShipState) -> Vec<CompartmentEntity> {
        // The source tables are HashMaps: their iteration order is seeded per
        // process, and this output is replicated. Ordered by entity id so two
        // runs of the same state put the same bytes on the wire.
        let mut compartment_ids: Vec<EntityId> = self.compartments.keys().copied().collect();
        compartment_ids.sort_unstable();
        compartment_ids
            .into_iter()
            .map(|cid| {
                let cs = &self.compartments[&cid];
                let live = state.compartment_states.get(&cid);
                let mut station_ids: Vec<EntityId> = self
                    .stations
                    .iter()
                    .filter(|(_, ss)| ss.compartment_id == cid)
                    .map(|(sid, _)| *sid)
                    .collect();
                station_ids.sort_unstable();
                // World frame, derived once per tick from the ship transform
                // (plan §8.1). Extents stay axis-aligned (see world_bounds docs).
                let world_center = state.transform.transform_point(cs.local_bounds.center());
                let world_bounds = Bounds::new(
                    world_center + (cs.local_bounds.min - cs.local_bounds.center()),
                    world_center + (cs.local_bounds.max - cs.local_bounds.center()),
                );
                CompartmentEntity {
                    entity_id: cid,
                    ship_id: self.entity_id,
                    name: cs.name.clone(),
                    local_bounds: cs.local_bounds,
                    world_bounds,
                    water_level: live.map_or(0.0, |c| c.water_level),
                    max_water_level: cs.max_water_level,
                    is_sealed: live.is_some_and(|c| c.is_sealed),
                    is_breached: live.is_some_and(|c| c.is_breached),
                    fire_intensity: live.map_or(0.0, |c| c.fire_intensity),
                    // Bug №61: expose pump activity to replication.
                    pump_active: live.is_some_and(|c| c.pump_active),
                    connected_compartments: cs.connected_compartments.iter().copied().collect(),
                    stations: station_ids.into(),
                    pump_capacity: cs.pump_capacity,
                    // Sealing and breaching damage are RUNTIME state, written
                    // to `ShipState.bulkhead_states` by the engineering and
                    // damage paths. The static capture froze them at spawn, so
                    // a bulkhead sealed, opened or destroyed later never
                    // reached the client. Build each entity from the live
                    // compartment state, like every other per-tick field above.
                    bulkheads: live
                        .map(|c| {
                            c.bulkhead_states
                                .iter()
                                .map(|b| BulkheadEntity {
                                    entity_id: b.entity_id,
                                    compartment_a: cid,
                                    compartment_b: b.connects_to,
                                    local_position: b.local_position,
                                    is_sealed: b.is_sealed,
                                    is_destroyed: b.is_destroyed,
                                    seal_strength: b.seal_strength,
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                }
            })
            .collect()
    }

    fn station_entities(&self, state: &ShipState) -> Vec<StationEntity> {
        // Same determinism rule as `compartment_entities`: HashMap source,
        // replicated output, sorted by id.
        let mut station_ids: Vec<EntityId> = self.stations.keys().copied().collect();
        station_ids.sort_unstable();
        station_ids
            .into_iter()
            .map(|sid| {
                let ss = &self.stations[&sid];
                let live = state.station_states.get(&sid);
                // World frame, derived once per tick (plan §8.1).
                let world_transform = Transform::new(
                    state.transform.transform_point(ss.local_transform.position),
                    state.transform.rotation * ss.local_transform.rotation,
                    ss.local_transform.scale,
                );
                StationEntity {
                    entity_id: sid,
                    ship_id: self.entity_id,
                    compartment_id: ss.compartment_id,
                    station_type: ss.station_type,
                    local_transform: ss.local_transform,
                    world_transform,
                    occupant: live.and_then(|s| s.occupant),
                    yaw: live.map_or(0.0, |s| s.yaw),
                    pitch: live.map_or(0.0, |s| s.pitch),
                    reload_progress: live.map_or(0.0, |s| s.reload_progress),
                    ammo_type: live.map_or(0, |s| s.ammo_type),
                    ammo_count: live.map_or(0, |s| s.ammo_count),
                    max_ammo: ss.max_ammo,
                    is_operational: live.is_some_and(|s| s.is_operational),
                    health: live.map_or(0.0, |s| s.health),
                    max_health: ss.max_health,
                    cooldown: live.map_or(0.0, |s| s.cooldown),
                    // Bug №85: the cooldown gauge reflects the real reload
                    // cycle (seconds), not the magazine size.
                    max_cooldown: ss.reload_time,
                }
            })
            .collect()
    }
}

#[derive(Clone)]
pub struct PlayerMeta {
    pub player_entity_id: EntityId,
    pub ship_id: EntityId,
    pub name: String,
    pub spawn_local: Vec3f,
    /// STATION-01: whether this crew member may act at all. Set false when the
    /// hull starts sinking (`broadcast_player_deaths`); a respawn builds a
    /// fresh meta, so the flag cannot outlive the death. The per-ship command
    /// translator does not see the players map, so the gate lives at the only
    /// layer that does: the command/input drain in `main`.
    pub alive: bool,
}

impl PlayerMeta {
    /// The posture and health the interest snapshot publishes for this crew
    /// member.
    ///
    /// The snapshot used to hardcode `Standing` at `100.0` and never read
    /// `alive`, so a dead player was replicated as a healthy one. `PlayerMeta`
    /// is the only player-state authority the server has: alive means a whole
    /// crew member, dead means the hull is going down and the death broadcast
    /// already said so. A respawn builds a fresh (alive) meta, so the pair
    /// cannot outlive the death either.
    pub fn replicated_vitals(&self) -> (PlayerPosture, f32) {
        if self.alive {
            (PlayerPosture::Standing, 100.0)
        } else {
            (PlayerPosture::Dead, 0.0)
        }
    }
}

/// PLAYER-01: the connect packet already carries a name, but the server used
/// a hardcoded "player" for everyone. The wire value is untrusted: a name is a
/// label, not a payload, so it is trimmed, stripped of control characters (a
/// newline in a name is a log-forger's comma), and capped at a bounded rune
/// count. An empty or all-whitespace name falls back to "player" rather than
/// producing a nameless crew member.
pub fn display_name(raw: &str) -> String {
    const MAX_NAME_CHARS: usize = 24;
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    if cleaned.is_empty() {
        "player".to_string()
    } else {
        cleaned.to_string()
    }
}

pub fn spawn_player(net: &NetServer, ship: &Ship, connection_id: u32, name: &str) -> PlayerMeta {
    // One door for the label: every caller (first join and respawn) passes
    // through the same sanitizer, so an untrusted `ConnectPacket` name cannot
    // reach the snapshot, the journal or a log line unfiltered.
    let name = display_name(name);
    let player_entity_id = EntityId::new(PLAYER_ID_BASE + connection_id as u64);
    let spawn_local = Vec3f::new(0.0, 4.0, -8.0);
    let player = PlayerEntity {
        entity_id: player_entity_id,
        player_id: connection_id,
        name: name.clone(),
        team: 0,
        transform: Transform::new(
            ship.local_to_world(spawn_local),
            Quatf::IDENTITY,
            Vec3f::ONE,
        ),
        velocity: ship.velocity(),
        posture: PlayerPosture::Standing,
        health: 100.0,
        max_health: 100.0,
        stamina: 100.0,
        max_stamina: 100.0,
        current_station: None,
        current_ship: Some(ship.entity_id()),
        input_sequence: 0,
        last_acknowledged_tick: 0,
    };
    net.add_player(player.clone(), ship.entity_id());
    net.broadcast_event(CoreGameEvent::PlayerSpawned {
        player: player_entity_id,
        ship: ship.entity_id(),
        position: player.transform.position,
    });
    PlayerMeta {
        player_entity_id,
        ship_id: ship.entity_id(),
        name,
        spawn_local,
        alive: true,
    }
}

/// Bug №71: where a client's input applies — or `None` when it applies
/// nowhere.
///
/// The client cleans its pending-input map only on an ack, so an input that
/// the server drops in silence leaves the entry pending forever and the map
/// grows. The caller answers EVERY input; this function is what tells it
/// whether the input was applied or rejected, and the two cases must not
/// look alike.
pub fn resolve_input_target(
    players: &HashMap<u32, PlayerMeta>,
    sim: &TickSystem,
    connection_id: u32,
) -> Option<(EntityId, Arc<Ship>)> {
    let meta = players.get(&connection_id)?;
    let ship = sim.get_ship(meta.ship_id)?;
    Some((meta.player_entity_id, ship))
}

pub fn despawn_player(
    sim: &TickSystem,
    net: &NetServer,
    connection_id: u32,
    players: &mut HashMap<u32, PlayerMeta>,
) {
    if let Some(meta) = players.remove(&connection_id) {
        net.remove_player(connection_id, meta.player_entity_id);
        // Bug №58: vacate any station the leaving player still occupies —
        // otherwise the occupant dangles on a dead player forever, the
        // station is blocked and the ghost occupant gets replicated.
        if let Some(ship) = sim.get_ship(meta.ship_id) {
            // Vacate ALL stations held by the leaving player (one player
            // must never hold N stations, but stale states could).
            let occupied: Vec<EntityId> = ship
                .get_state()
                .station_states
                .iter()
                .filter(|(_, s)| s.occupant == Some(meta.player_entity_id))
                .map(|(id, _)| *id)
                .collect();
            for sid in occupied {
                ship.vacate_station(sid);
                // Bug №153: broadcast the real vacate event, not nothing.
                net.broadcast_event(CoreGameEvent::StationVacated {
                    station: sid,
                    player: meta.player_entity_id,
                });
            }
        }
    }
}

/// Bug №701: every member of a sinking crew is dead the moment the hull's
/// loss became certain — not when the wreck is finally removed (№57, up to
/// 30 s later).
///
/// The sim's event names only the ship (`ShipSinkingStarted`): players do not
/// exist in the sim, so it cannot name them. This is the one place that knows
/// the binding, and it fans out one honest death per member: `killer` stays
/// `None` — which hull or gun started the fire is a scoring question, and the
/// score ledger is separate.
///
/// Lives beside `handle_respawn`, not inside `core_game_event`'s pure
/// translation: the translator gets one event in and one event out, and this
/// is one-to-many.
pub fn broadcast_player_deaths(
    net: &NetServer,
    players: &mut HashMap<u32, PlayerMeta>,
    ship: EntityId,
) {
    // The players map is a HashMap: its iteration order is seeded per
    // process, and each death is a broadcast event. Walk connection ids in
    // order so two runs of the same state emit the same event sequence.
    let mut connection_ids: Vec<u32> = players
        .iter()
        .filter(|(_, meta)| meta.ship_id == ship)
        .map(|(connection_id, _)| *connection_id)
        .collect();
    connection_ids.sort_unstable();
    for connection_id in connection_ids {
        let Some(meta) = players.get_mut(&connection_id) else {
            continue;
        };
        // STATION-01: a dead crew member must not keep commanding the post
        // they sat at before the hull went under. The respawn path builds a
        // fresh `PlayerMeta` (alive), so this clears itself on rebinding.
        meta.alive = false;
        net.broadcast_event(CoreGameEvent::PlayerDied {
            player: meta.player_entity_id,
            killer: None,
        });
    }
}

/// Bug №701: what `Respawn` costs and where exactly the player returns is the
/// owner's to define later (plan §20.7 leaves it open); until then the
/// command can decide one thing honestly — a player whose binding is destroyed
/// is put back under a live hull.
///
/// Routes HERE, not through `translate_command`: a respawned player's ship is
/// by definition gone (№57 removed the wreck) or going under, so the per-ship
/// path would answer "ship not ready" before the request was even read. Like
/// VoteKick, this is a server-wide command and sits at this glue's level.
pub fn handle_respawn(
    net: &NetServer,
    sim: &TickSystem,
    connection_id: u32,
    command: &CommandPacket,
    players: &mut HashMap<u32, PlayerMeta>,
) {
    let acknowledge = |success: bool, reason: Option<String>| {
        net.send_command_ack(connection_id, command.command_id, success, reason);
    };

    let ServerCommand::Respawn { player: claimed } = &command.command else {
        acknowledge(
            false,
            Some("respawn glue received a non-respawn command".into()),
        );
        return;
    };

    let Some(meta) = players.get(&connection_id) else {
        acknowledge(false, Some("no player to respawn".into()));
        return;
    };
    // The command's `player` field is client-authored, like ChatMessage's was
    // (№634): the connection decides whose player it is, the payload does not.
    if *claimed != meta.player_entity_id {
        acknowledge(false, Some("the command names a different player".into()));
        return;
    }

    // Death is exact: the binding is gone (the №57 removal took the ship) or
    // the hull no longer keeps anyone afloat (`check_sinking` flipped the
    // flag; health ≤ 0 is the same statement earlier in the same update).
    // Either way the player is not steering anything, and no ping of the hull
    // matters — repairs cannot bring back what the point of no return already
    // fixed.
    let dead = sim
        .get_ship(meta.ship_id)
        .map(|ship| !ship.is_operational())
        .unwrap_or(true);
    if !dead {
        acknowledge(false, Some("player is not dead".into()));
        return;
    }

    let Some(target) = sim.first_alive_ship() else {
        acknowledge(false, Some("nothing to respawn to".into()));
        return;
    };

    // The old binding ends the way a disconnect ends it — the same despawn
    // path, so every rule it already owns (net cleanup, the №58 station
    // vacate, the broadcasts) holds without a second opinion about what
    // "leave" means. Then the same `spawn_player` that opened the session
    // rebinds: the crew broadcast the ServerSpawned, the players map is
    // rewritten, and the same entity id returns because it is derived from the
    // connection, not from the binding.
    let name = meta.name.clone();
    despawn_player(sim, net, connection_id, players);
    let fresh = spawn_player(net, &target, connection_id, &name);
    players.insert(connection_id, fresh);

    acknowledge(true, None);
}

/// Bug №59: the current helmsman — the player occupying a Helm station.
///
/// A hull may have more than one Helm post (the frigate has the bridge wheel
/// and the emergency tiller), and `station_states` is a `HashMap`: taking the
/// first matching value made "who is steering" depend on hash order. The
/// rule is deterministic instead: among the occupied Helm seats, the one with
/// the smallest entity id is the senior helm, and its occupant is the
/// helmsman. The input path, the station-interaction path and the command
/// path all ask this one function, so they cannot disagree about it.
pub fn current_helm_occupant(ship: &Ship) -> Option<EntityId> {
    ship.get_state()
        .station_states
        .iter()
        .filter(|(_, s)| s.station_type == rfs_core::entity::StationType::Helm)
        .filter_map(|(id, s)| s.occupant.map(|occupant| (*id, occupant)))
        .min_by_key(|(station, _)| *station)
        .map(|(_, occupant)| occupant)
}

#[cfg(test)]
mod input_target_tests {
    //! Bug №71: an input that the server cannot apply must be REJECTED, not
    //! dropped in silence. The client frees its pending-input entry only on
    //! an ack, so a silent drop grows that map without bound.

    use super::*;
    use rfs_damage::damage::DamageSystem;
    use rfs_ship::ship::ShipConfig;

    fn meta(ship_id: EntityId) -> PlayerMeta {
        PlayerMeta {
            player_entity_id: EntityId::new(7),
            ship_id,
            name: "tester".into(),
            spawn_local: Vec3f::ZERO,
            alive: true,
        }
    }

    fn sim_with_ship(entity_id: EntityId) -> TickSystem {
        let sim = TickSystem::new();
        sim.add_ship(Ship::new(
            ShipConfig::default(),
            entity_id,
            Arc::new(DamageSystem::new()),
        ));
        sim
    }

    #[test]
    fn an_unknown_client_has_no_input_target() {
        let sim = TickSystem::new();
        let mut players = HashMap::new();
        players.insert(1u32, meta(EntityId::new(99)));
        assert!(
            resolve_input_target(&players, &sim, 2).is_none(),
            "an unknown client must be rejected, not silently accepted"
        );
    }

    #[test]
    fn a_client_whose_ship_is_gone_has_no_input_target() {
        let sim = TickSystem::new();
        let mut players = HashMap::new();
        players.insert(1u32, meta(EntityId::new(99)));
        assert!(
            resolve_input_target(&players, &sim, 1).is_none(),
            "a client whose ship no longer exists must be rejected"
        );
    }

    #[test]
    fn a_known_client_with_a_ship_has_a_target() {
        let sim = sim_with_ship(EntityId::new(42));
        let mut players = HashMap::new();
        players.insert(1u32, meta(EntityId::new(42)));
        let (player_id, ship) = resolve_input_target(&players, &sim, 1)
            .expect("a known client with a live ship must have a target");
        assert_eq!(player_id, EntityId::new(7));
        assert_eq!(ship.entity_id(), EntityId::new(42));
    }
}

#[cfg(test)]
mod player_state_tests {
    //! The two player-state answers the interest snapshot reads: who the
    //! helmsman is, and what a dead crew member looks like on the wire.

    use super::*;
    use rfs_core::entity::StationType;
    use rfs_damage::damage::DamageSystem;
    use rfs_ship::loader::create_default_frigate;
    use std::sync::Arc;

    fn frigate() -> Ship {
        Ship::new(
            create_default_frigate().into(),
            EntityId::new(SHIP_ID),
            Arc::new(DamageSystem::new()),
        )
    }

    fn helms(ship: &Ship) -> Vec<EntityId> {
        let mut ids: Vec<EntityId> = ship
            .get_state()
            .station_states
            .iter()
            .filter(|(_, s)| s.station_type == StationType::Helm)
            .map(|(id, _)| *id)
            .collect();
        ids.sort();
        ids
    }

    /// The occupant used to be whichever Helm the `HashMap` yielded first.
    /// The rule is the lowest-id occupied Helm, stable across calls.
    #[test]
    fn the_helmsman_is_the_lowest_id_helm_whatever_the_hash_order() {
        let ship = frigate();
        let helms = helms(&ship);
        assert!(
            helms.len() >= 2,
            "the frigate has a bridge helm and an emergency tiller"
        );
        let senior_player = EntityId::new(9);
        let junior_player = EntityId::new(7);
        // Occupy the HIGH id first and the low id second: insertion order
        // must not decide, the id rule must.
        assert!(ship.occupy_station(helms[1], junior_player));
        assert!(ship.occupy_station(helms[0], senior_player));
        assert_eq!(current_helm_occupant(&ship), Some(senior_player));
        assert_eq!(
            current_helm_occupant(&ship),
            Some(senior_player),
            "the answer must be stable across calls"
        );

        // The high helm alone is still a helmsman: the rule picks among the
        // OCCUPIED seats, it does not insist on the first seat.
        assert!(ship.vacate_station(helms[0]).is_some());
        assert_eq!(current_helm_occupant(&ship), Some(junior_player));
    }

    /// The interest snapshot used to hardcode a healthy standing player and
    /// never read `alive`, so a dead crew member replicated as a live one.
    #[test]
    fn a_dead_crew_member_is_replicated_dead_not_standing_at_full_health() {
        let meta = |alive| PlayerMeta {
            player_entity_id: EntityId::new(7),
            ship_id: EntityId::new(SHIP_ID),
            name: "tester".into(),
            spawn_local: Vec3f::ZERO,
            alive,
        };
        assert_eq!(
            meta(true).replicated_vitals(),
            (PlayerPosture::Standing, 100.0)
        );
        assert_eq!(meta(false).replicated_vitals(), (PlayerPosture::Dead, 0.0));
    }
}

#[cfg(test)]
mod tracked_ship_tests {
    //! `TrackedShip` is the replication snapshot: whatever it copies at
    //! capture time is frozen for the life of the ship. Bulkhead flags are
    //! runtime state (sealing, breaching damage), so the snapshot must read
    //! them from the live `ShipState`, not from the spawn-time copy.

    use super::*;
    use rfs_damage::damage::DamageSystem;
    use rfs_ship::loader::create_default_frigate;
    use std::sync::Arc;

    fn frigate() -> Ship {
        Ship::new(
            create_default_frigate().into(),
            EntityId::new(SHIP_ID),
            Arc::new(DamageSystem::new()),
        )
    }

    fn replicated_bulkhead(
        ship: &Ship,
        tracked: &TrackedShip,
        compartment: EntityId,
        bulkhead: EntityId,
    ) -> BulkheadEntity {
        let state = ship.get_state();
        let entity =
            tracked.ship_entity(&state, WorldPosition::from_vec3(state.transform.position));
        entity
            .compartments
            .iter()
            .find(|c| c.entity_id == compartment)
            .expect("the compartment is replicated")
            .bulkheads
            .iter()
            .find(|b| b.entity_id == bulkhead)
            .cloned()
            .expect("the bulkhead is replicated")
    }

    #[test]
    fn a_bulkhead_changed_after_capture_is_replicated_from_the_live_state() {
        let ship = frigate();
        // Capture FIRST: this is the spawn-time copy the old code served
        // forever.
        let tracked = TrackedShip::capture(&ship);
        let (compartment, bulkhead, position) = ship
            .get_state()
            .compartment_states
            .iter()
            .find_map(|(cid, cs)| {
                cs.bulkhead_states
                    .first()
                    .map(|b| (*cid, b.entity_id, b.local_position))
            })
            .expect("the default frigate has at least one bulkhead");

        assert!(
            ship.set_bulkhead_seal(bulkhead, true),
            "the fixture could not seal the bulkhead"
        );
        assert!(
            replicated_bulkhead(&ship, &tracked, compartment, bulkhead).is_sealed,
            "a bulkhead sealed after capture still replicated open"
        );

        assert!(
            ship.set_bulkhead_seal(bulkhead, false),
            "the fixture could not open the bulkhead"
        );
        assert!(
            !replicated_bulkhead(&ship, &tracked, compartment, bulkhead).is_sealed,
            "a bulkhead opened after capture still replicated sealed"
        );

        // Breaching damage destroys it: the live record flips both flags and
        // the snapshot must show that too.
        let mut state = ship.get_state();
        let compartment_meta = ship
            .get_compartment(compartment)
            .expect("the compartment exists");
        compartment_meta.apply_damage(
            state
                .compartment_states
                .get_mut(&compartment)
                .expect("the compartment has live state"),
            1.0e9,
            position,
        );
        ship.apply_state(state);
        let destroyed = replicated_bulkhead(&ship, &tracked, compartment, bulkhead);
        assert!(
            destroyed.is_destroyed,
            "a bulkhead destroyed after capture still replicated intact"
        );
        assert!(
            !destroyed.is_sealed,
            "a destroyed bulkhead must not replicate as sealed"
        );
    }
}

/// Bug №609 (analysis 3.7.3/4.1, plan step 3): the ship count used to be
/// `…unwrap_or(1)`, so the default match was one ship while the declared
/// scenario is 15-40. These pin both halves of the decision: the default has to
/// be a number the plan names, and a malformed flag must not be indistinguishable
/// from an absent one — the old code turned `--ships banana` into the same match
/// as no flag at all.
#[cfg(test)]
mod ship_count_args {
    use super::{
        resolve_ship_count, world_radius_for, DEFAULT_SHIP_COUNT, MAX_SHIP_COUNT, SHIP_SPACING,
    };

    fn args(parts: &[&str]) -> Vec<String> {
        std::iter::once("server".to_string())
            .chain(parts.iter().map(|s| s.to_string()))
            .collect()
    }

    #[test]
    fn no_flag_gives_a_count_the_plan_declares() {
        let count = resolve_ship_count(&args(&[])).expect("the default is a number");
        assert_eq!(count, DEFAULT_SHIP_COUNT);
        assert!(
            (15..=40).contains(&count),
            "the default {count} is outside the declared 15-40 range, so the \
             documented scenario is still not what a bare run produces"
        );
    }

    #[test]
    fn an_explicit_count_is_honoured() {
        assert_eq!(
            resolve_ship_count(&args(&["--ships", "40"])).expect("40 is valid"),
            40
        );
        assert_eq!(
            resolve_ship_count(&args(&["--ships", "1"])).expect("1 is valid"),
            1,
            "asking for one ship must still be possible"
        );
    }

    /// The flag is a claim about the match. Silently running a different match
    /// than the one that was asked for is the defect, so every unusable value is
    /// refused loudly.
    #[test]
    fn an_unusable_count_is_refused_instead_of_defaulted() {
        for bad in [
            args(&["--ships"]),
            args(&["--ships", "banana"]),
            args(&["--ships", "-3"]),
            args(&["--ships", "0"]),
            args(&["--ships", "1000"]),
        ] {
            assert!(
                resolve_ship_count(&bad).is_err(),
                "{bad:?} was accepted as a ship count"
            );
        }
    }

    /// The world is sized from the count, so a count the plan does not allow
    /// must not be able to generate a 3 000 km spawn line. This ties the two
    /// decisions together instead of trusting the clamp to still hold later:
    /// the last hull spawns at `(count - 1) * SHIP_SPACING`, so THAT is what
    /// the face has to cover — checking `count * SHIP_SPACING * 0.5` only
    /// re-read the formula it was supposed to verify.
    #[test]
    fn the_world_is_big_enough_for_the_accepted_range() {
        for count in [DEFAULT_SHIP_COUNT, MAX_SHIP_COUNT] {
            let radius = world_radius_for(count);
            let last_spawn = (count - 1) as f32 * SHIP_SPACING;
            assert!(
                radius >= last_spawn,
                "at {count} ships the last spawn at {last_spawn} m runs past \
                 the map face: {radius} m"
            );
        }
    }
}

/// Bug №665: the world generator and the open_sea helper diverged — the helper
/// documented the plan's open sea and nobody called it, while the loader went
/// straight to the procedural layer with the same zero-obstacle count. Pinning
/// the loader to the helper keeps one voice for "open sea" and makes the
/// helper a live part of the path instead of a description nobody follows.
#[cfg(test)]
mod load_world_args {
    use super::load_world;

    fn args(parts: &[&str]) -> Vec<String> {
        std::iter::once("server".to_string())
            .chain(parts.iter().map(|s| s.to_string()))
            .collect()
    }

    /// The generated world is the open sea the plan names: no obstacles at
    /// the default seed, and the log name matches the world name.
    #[test]
    fn a_generated_world_is_open_sea() {
        let world = load_world(&args(&[]), 20).expect("the defaults build a world");
        assert_eq!(world.name, "open-sea");
        assert!(world.obstacles.is_empty(), "a generated world has land");
    }

    /// An explicit seed keeps working even though it changes nothing about the
    /// emptiness: the world stays deterministic and open at any seed.
    #[test]
    fn an_explicit_seed_builds_the_same_empty_world() {
        let world =
            load_world(&args(&["--map-seed", "12345"]), 20).expect("an explicit seed is honoured");
        assert!(world.obstacles.is_empty());
    }

    /// A seed that is not a number is refused loudly, never defaulted.
    #[test]
    fn a_non_numeric_seed_is_refused() {
        let bad = load_world(&args(&["--map-seed", "banana"]), 20);
        assert!(bad.is_err(), "a non-numeric seed was silently accepted");
    }
}

/// Bug №667: no ships directory is the "no flag" case — the built-in
/// frigate/destroyer are registered instead of failing the start, and the
/// registry still answers for both ids.
#[cfg(test)]
mod ship_classes_args {
    use super::{load_ship_classes, DEFAULT_SHIP_CLASS_ID};

    /// The bare-run path: no config dir at all, the built-ins answer.
    #[test]
    fn builtins_fill_in_when_the_ships_dir_is_missing() {
        let loader = load_ship_classes(None).expect("missing dir is the fallback path");
        assert!(
            loader.get_class(DEFAULT_SHIP_CLASS_ID).is_some(),
            "the frigate must answer without any ships directory"
        );
        assert!(
            loader.get_class(2).is_some(),
            "the destroyer fallback survived too"
        );
        assert_eq!(
            loader.list_classes().len(),
            2,
            "only the built-in pair may show up when no disk classes exist"
        );
    }

    /// A class the registry does not know cannot build a ship — this is the
    /// refusal `create_ship` makes, shown from the load path.
    #[test]
    fn an_unknown_class_cannot_build() {
        let loader = load_ship_classes(None).expect("missing dir is the fallback path");
        assert!(
            loader
                .create_ship(
                    99,
                    rfs_core::entity::EntityId::new(1),
                    std::sync::Arc::new(rfs_damage::damage::DamageSystem::new())
                )
                .is_err(),
            "an unknown class id must be refused"
        );
    }
}

/// Bug №701: respawn has to be honest in both directions — a dead binding
/// rebinds onto a floating hull, a live one refuses, a sea without hulls
/// refuses. The glue runs against a real `NetServer` on an OS-allocated port:
/// with no client attached, the acks and broadcasts fan out to nobody, which
/// is a no-op second opinion rather than a test double that could drift from
/// the production path.
/// Bug �760: spawn placement aggregation must summarize per-ship issues in
/// one line and keep the breakdown counts honest. The helper is pure, so the
/// test does not need a world or network harness.
#[cfg(test)]
mod chat_cooldown_tests {
    use super::*;

    #[test]
    fn a_connection_may_chat_once_per_cooldown() {
        assert!(chat_allowed(None, 0, CHAT_COOLDOWN_TICKS));
        assert!(!chat_allowed(Some(100), 110, CHAT_COOLDOWN_TICKS));
        assert!(chat_allowed(Some(100), 115, CHAT_COOLDOWN_TICKS));
        assert!(chat_allowed(Some(100), 200, CHAT_COOLDOWN_TICKS));
        // A clock that moved backwards must not grant a free line.
        assert!(!chat_allowed(Some(100), 90, CHAT_COOLDOWN_TICKS));
    }
}

#[cfg(test)]
mod arg_value_tests {
    use super::arg_value;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|part| part.to_string()).collect()
    }

    #[test]
    fn a_flag_returns_the_word_after_it() {
        let line = args(&["server", "--map", "foo.json", "--ships", "20"]);
        assert_eq!(arg_value(&line, "--map"), Some("foo.json".into()));
        assert_eq!(arg_value(&line, "--ships"), Some("20".into()));
    }

    #[test]
    fn an_absent_flag_is_none_and_a_flag_at_the_end_is_not_a_value() {
        let line = args(&["server", "--map"]);
        assert_eq!(arg_value(&line, "--ships"), None, "absent is absent");
        assert_eq!(
            arg_value(&line, "--map"),
            None,
            "a flag with no value must not eat the next flag or invent one"
        );
    }
}

#[cfg(test)]
mod spawn_clearance_tests {
    use super::*;
    use rfs_sim::map::{MapObstacle, ObstacleKind, WorldMap};

    fn world_with_rock_at_origin() -> WorldMap {
        WorldMap {
            name: "fixture".into(),
            bounds: Bounds::new(
                Vec3f::new(-1_000.0, -1_000.0, -1_000.0),
                Vec3f::new(1_000.0, 1_000.0, 1_000.0),
            ),
            obstacles: vec![MapObstacle {
                id: 7,
                bounds: Bounds::new(
                    Vec3f::new(-10.0, -10.0, -10.0),
                    Vec3f::new(10.0, 10.0, 10.0),
                ),
                kind: ObstacleKind::default(),
            }],
        }
    }

    /// Bug №760: a spawn inside a rock is reported (with the rock's id), not
    /// silently moved. Open water is the empty answer.
    #[test]
    fn a_spawn_inside_a_rock_names_it_and_open_water_is_clear() {
        let world = world_with_rock_at_origin();
        assert_eq!(spawn_is_blocked(&world, Vec3f::ZERO), Some(7));
        assert_eq!(
            spawn_is_blocked(&world, Vec3f::new(500.0, 0.0, 0.0)),
            None,
            "a point outside every obstacle is not blocked"
        );
        // The boundary belongs to the box (Bounds::contains is inclusive).
        assert_eq!(
            spawn_is_blocked(&world, Vec3f::new(10.0, 10.0, 10.0)),
            Some(7)
        );
        assert_eq!(spawn_is_blocked(&world, Vec3f::new(10.5, 10.5, 10.5)), None);
    }
}

#[cfg(test)]
mod projectile_id_tests {
    use super::new_projectile_id;

    /// Every shell gets its own id: a repeated id would make two projectiles
    /// the same entity for damage, interest and despawn.
    #[test]
    fn projectile_ids_never_repeat() {
        let first = new_projectile_id();
        let second = new_projectile_id();
        assert_ne!(first, second);
        assert!(second.0 > first.0, "the id sequence moves forward");
    }
}

#[cfg(test)]
mod spawn_placement_tests {
    use super::*;

    #[test]
    fn summarize_spawn_placement_aggregates_clamped_and_blocked() {
        let issues = vec![
            SpawnPlacementIssue {
                ship_id: EntityId::new(10),
                clamped: true,
                inside_obstacle: None,
            },
            SpawnPlacementIssue {
                ship_id: EntityId::new(20),
                clamped: false,
                inside_obstacle: Some(7),
            },
            SpawnPlacementIssue {
                ship_id: EntityId::new(30),
                clamped: true,
                inside_obstacle: Some(9),
            },
            SpawnPlacementIssue {
                ship_id: EntityId::new(40),
                clamped: false,
                inside_obstacle: None,
            },
        ];

        let summary = summarize_spawn_placement(&issues).expect("issues present");
        assert!(summary.contains("adjusted for 3 ship(s)"));
        assert!(summary.contains("clamped=2"));
        assert!(summary.contains("inside_obstacle=2"));
        assert!(summary.contains("10(clamped)"));
        assert!(summary.contains("20(inside obstacle 7)"));
        assert!(summary.contains("30(clamped, inside obstacle 9)"));
        assert!(!summary.contains("40("));
        assert_eq!(summarize_spawn_placement(&[]), None);
    }
}

/// MATCH-02/MATCH-03: a second match in the same process starts from none of
/// the first match's state.
///
/// This runs the real `reset_match` door over a real `NetServer`, a real
/// `TickSystem` and the real interest manager — no doubles. Before the reset
/// the first match has advanced its clock, fired a shell and bound a player;
/// after it, every one of those rows has to be gone and the roster must be the
/// one fresh spawn, not a second copy stacked on the old one.
#[cfg(test)]
mod match_reset_tests {
    use super::*;
    use rfs_core::packet::ProjectileType;
    use rfs_core::time::Tick;
    use rfs_net::{NetServer, ServerConfig};
    use rfs_sim::tick::Projectile;
    use rfs_sim::WorldPosition;

    async fn server() -> NetServer {
        NetServer::new(ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
            ..ServerConfig::default()
        })
        .await
        .expect("server bind")
    }

    fn test_world() -> WorldMap {
        WorldMap::open_sea("match-reset-test", 1, 10_000.0)
            .expect("the generated test world is valid")
    }

    fn carried_player(ship_id: EntityId) -> PlayerMeta {
        PlayerMeta {
            player_entity_id: EntityId::new(1_000_001),
            ship_id,
            name: "tester".into(),
            spawn_local: Vec3f::ZERO,
            alive: true,
        }
    }

    #[tokio::test]
    async fn a_second_match_does_not_inherit_the_first_matchs_state() {
        let net = server().await;
        let interest = net.interest_manager();
        let classes = load_ship_classes(None).expect("built-in classes");
        let world = test_world();

        let mut sim = TickSystem::new();
        sim.set_world(world.clone()).expect("test world installs");
        let mut ships = spawn_match_ships(&classes, &world, 2, &sim, &interest, &net)
            .expect("the first match's roster");
        let first_match = net.match_id();
        let first_roster: Vec<EntityId> = ships.iter().map(|s| s.id).collect();
        assert_eq!(first_roster.len(), 2);

        // Advance the clock, fire a shell and bind a player: all three are
        // match-scoped rows the next match must not see.
        sim.tick();
        sim.fire_projectile(Projectile {
            entity_id: EntityId::new(9_000_001),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(0.0, 5_000.0, 0.0),
            prev_position: Vec3f::new(0.0, 5_000.0, 0.0),
            position_exact: WorldPosition::ZERO,
            prev_position_exact: WorldPosition::ZERO,
            velocity: Vec3f::new(400.0, 0.0, 0.0),
            spawn_tick: Tick(0),
            lifetime: 0.0,
            max_lifetime: 12.0,
            distance_traveled: 0.0,
            owner: first_roster[0],
            weapon: EntityId::new(2001),
            damage: 100.0,
            penetration: 50.0,
            explosion_radius: 0.0,
            ricochet_count: 0,
        })
        .expect("a finite shell is accepted");
        interest.add_projectile(rfs_core::entity::ProjectileEntity {
            entity_id: EntityId::new(9_000_001),
            projectile_type: ProjectileType::Cannonball,
            position: Vec3f::new(0.0, 5_000.0, 0.0),
            position_exact: WorldPosition::from_vec3(Vec3f::new(0.0, 5_000.0, 0.0)),
            velocity: Vec3f::new(400.0, 0.0, 0.0),
            spawn_tick: 0,
            lifetime: 0.0,
            max_lifetime: 12.0,
            owner: first_roster[0],
            weapon: EntityId::new(2001),
            damage: 100.0,
            penetration: 50.0,
            explosion_radius: 0.0,
            has_exploded: false,
        });
        let mut players = HashMap::new();
        players.insert(1, carried_player(first_roster[0]));

        assert!(sim.tick_now().0 > 0, "the first match advanced its clock");
        assert!(!sim.get_active_projectiles().is_empty());
        assert_eq!(interest.stats().projectiles, 1);
        assert!(!players.is_empty());

        reset_match(
            &mut sim,
            &net,
            &interest,
            &classes,
            &world,
            2,
            &mut ships,
            &mut players,
        )
        .expect("the next match is built");

        assert_ne!(
            net.match_id(),
            first_match,
            "a new match gets a new match id"
        );
        assert_eq!(
            sim.tick_now(),
            Tick(0),
            "the new match's clock starts at zero"
        );
        assert!(
            sim.get_active_projectiles().is_empty(),
            "the old match's shells are gone"
        );
        assert_eq!(
            interest.stats().projectiles,
            0,
            "the old match's shells left the interest grid too"
        );
        assert!(players.is_empty(), "the old crew bindings are gone");
        assert_eq!(
            ships.iter().map(|s| s.id).collect::<Vec<_>>(),
            first_roster,
            "the next match has its own fresh roster from the same spawn door"
        );
        assert_eq!(
            interest.stats().ships,
            2,
            "the old roster was not stacked on top of the new one"
        );
        assert!(
            sim.get_ship(first_roster[0]).is_some(),
            "the next match's hulls are live in the simulation"
        );

        // Two more matches: the transition has to be repeatable, not a
        // one-off that leaves something behind on the second reset.
        let mut previous = net.match_id();
        for _ in 0..2 {
            sim.tick();
            players.insert(1, carried_player(first_roster[0]));
            reset_match(
                &mut sim,
                &net,
                &interest,
                &classes,
                &world,
                2,
                &mut ships,
                &mut players,
            )
            .expect("the next match is built");
            assert_ne!(net.match_id(), previous, "every match gets a new id");
            assert_eq!(sim.tick_now(), Tick(0), "every match starts at tick zero");
            assert!(players.is_empty(), "no crew binding survives a reset");
            assert!(
                sim.get_active_projectiles().is_empty(),
                "no shell survives a reset"
            );
            assert_eq!(
                ships.iter().map(|s| s.id).collect::<Vec<_>>(),
                first_roster,
                "every match rebuilds the same fresh roster"
            );
            previous = net.match_id();
        }
    }
}

#[cfg(test)]
mod respawn_tests {
    use super::*;

    use rfs_net::{NetServer, ServerConfig};

    fn meta(player: u64, ship_id: u64) -> PlayerMeta {
        PlayerMeta {
            player_entity_id: EntityId::new(player),
            ship_id: EntityId::new(ship_id),
            name: "tester".into(),
            spawn_local: Vec3f::ZERO,
            alive: true,
        }
    }

    /// The entity id a real join gets: it is derived from the connection, so
    /// a respawned player's id is the one they had before the loss — the test
    /// meta must claim exactly that, not a convenient small number.
    fn real_player_id(connection_id: u32) -> EntityId {
        EntityId::new(PLAYER_ID_BASE + u64::from(connection_id))
    }

    fn respawn_packet(connection_id: u32) -> CommandPacket {
        CommandPacket {
            command_id: 7,
            command: ServerCommand::Respawn {
                player: real_player_id(connection_id),
            },
            // Bug №216: the server crate never opens command packets itself —
            // the session echo belongs to the transport, not to commands.
            session: 0,
        }
    }

    fn hittable_hull(entity_id: EntityId) -> Ship {
        Ship::new(
            rfs_ship::ship::ShipConfig {
                max_health: 1000.0,
                ..Default::default()
            },
            entity_id,
            Arc::new(rfs_damage::damage::DamageSystem::new()),
        )
    }

    async fn server() -> NetServer {
        NetServer::new(ServerConfig {
            bind_addr: "127.0.0.1:0".parse().expect("a loopback address"),
            ..ServerConfig::default()
        })
        .await
        .expect("server bind")
    }

    /// A dead binding (the hull no 57 took away) is rebindable: the old
    /// binding ends through the same despawn path as anything else, and the
    /// same spawn path that opened the session rebinds under the one hull
    /// still floating.
    #[tokio::test]
    async fn a_dead_player_rebinds_onto_the_floating_hull() {
        let net = server().await;
        let sim = TickSystem::new();
        let floating = EntityId::new(SHIP_ID);
        sim.add_ship(hittable_hull(floating));
        let mut players = HashMap::new();
        // The binding points at a hull the sim does not have: the dead half.
        players.insert(1, meta(real_player_id(1).0, 999));

        handle_respawn(&net, &sim, 1, &respawn_packet(1), &mut players);

        let rebound = players.get(&1).expect("the player survived the respawn");
        assert_eq!(
            rebound.ship_id, floating,
            "the only floating hull is the fallback target"
        );
        assert_eq!(
            rebound.player_entity_id,
            real_player_id(1),
            "the id belongs to the connection, not to the binding it lost"
        );
        assert_eq!(rebound.name, "tester", "the loss must not change the name");
    }

    /// A binding that is still steering an operational hull is NOT dead, and
    /// respawn has no reason to exist for it — the refusal must leave the
    /// binding untouched, because a silent rebind would be a kick, not a
    /// respawn.
    #[tokio::test]
    async fn a_live_player_is_refused_and_stays_bound() {
        let net = server().await;
        let sim = TickSystem::new();
        let hull = EntityId::new(SHIP_ID);
        sim.add_ship(hittable_hull(hull));
        let mut players = HashMap::new();
        players.insert(1, meta(real_player_id(1).0, hull.0));

        handle_respawn(&net, &sim, 1, &respawn_packet(1), &mut players);

        let started = players.get(&1).expect("the player stayed");
        assert_eq!(
            started.ship_id, hull,
            "a live player must not be silently rebound"
        );
        assert_eq!(started.name, "tester");
    }

    /// A sea without floating hulls cannot put anyone under any roof: the
    /// refusal names it, and nothing about the binding moves — the meta keeps
    /// its last known binding so a later respawn still resolves against it.
    #[tokio::test]
    async fn a_world_without_hulls_refuses() {
        let net = server().await;
        let sim = TickSystem::new();
        let mut players = HashMap::new();
        players.insert(1, meta(real_player_id(1).0, 999));

        handle_respawn(&net, &sim, 1, &respawn_packet(1), &mut players);

        let kept = players
            .get(&1)
            .expect("the binding is untouched on refusal");
        assert_eq!(
            kept.ship_id,
            EntityId::new(999),
            "a refused respawn must not invent a binding either"
        );
    }

    /// The owner's target: up to 30 people on one hull. Nothing in the server
    /// caps players per ship, and interest must track every one of them.
    #[tokio::test]
    async fn thirty_players_fit_on_one_hull() {
        let net = server().await;
        let sim = TickSystem::new();
        let hull = EntityId::new(SHIP_ID);
        sim.add_ship(hittable_hull(hull));
        let ship = sim.get_ship(hull).expect("the hull is live");

        for connection in 1..=30u32 {
            let meta = spawn_player(&net, &ship, connection, &format!("crew-{connection}"));
            assert_eq!(meta.ship_id, hull);
        }

        let interest = net.interest_manager();
        assert_eq!(
            interest.stats().players,
            30,
            "every crew member must be tracked in the player grid"
        );
        for connection in 1..=30u32 {
            assert!(
                interest.has_player(connection),
                "connection {connection} lost its interest row"
            );
        }
    }
}

#[cfg(test)]
mod display_name_tests {
    //! PLAYER-01: the connect packet's name is untrusted input that used to be
    //! thrown away in favour of the hardcoded "player". It now reaches the
    //! snapshot, so it is bounded and cleaned first.

    use super::display_name;

    #[test]
    fn an_ordinary_name_is_kept() {
        assert_eq!(display_name("Vasya"), "Vasya");
        assert_eq!(display_name("  Vasya  "), "Vasya");
    }

    #[test]
    fn an_empty_name_falls_back_instead_of_producing_a_nameless_player() {
        assert_eq!(display_name(""), "player");
        assert_eq!(display_name("   "), "player");
    }

    #[test]
    fn control_characters_cannot_forge_a_log_line() {
        assert_eq!(display_name("а\nб\tв"), "абв");
        assert_eq!(display_name("\u{0}player\u{7f}"), "player");
    }

    #[test]
    fn an_over_long_name_is_capped_on_a_rune_boundary() {
        let long = "я".repeat(100);
        let out = display_name(&long);
        assert_eq!(out.chars().count(), 24);
        assert!(long.starts_with(&out), "the cap must not corrupt the runes");
    }

    #[test]
    fn a_name_that_is_only_control_characters_becomes_the_fallback() {
        assert_eq!(display_name("\n\t\r"), "player");
    }
}
