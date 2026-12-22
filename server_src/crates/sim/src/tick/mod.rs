//! The authoritative simulation of one server tick.
//!
//! `TickSystem` is the state; [`TickSystem::tick`] walks the canonical
//! [`Schedule`] and every stage runs one pass. The passes live in subject
//! modules and this root re-exports what used to sit in one file, so
//! `tick::Foo` (and through `lib.rs`, `rfs_sim::Foo`) keeps naming everything
//! it named before:
//!
//! - [`ships`]: hull integration/physics and the ship table,
//! - [`projectiles`]: shells, their f64 authority, firing and flight,
//! - [`collisions`]: the swept-segment race between world and fleet,
//! - [`contacts`]: hull-to-hull rams and hull-to-structure pushes,
//! - [`damage`]: the damage queue and its application,
//! - [`events`]: everything a tick publishes,
//! - [`geometry`]: swept-segment tests,
//! - [`sea`]: the match's ocean and weather.

use std::collections::HashMap;
use std::sync::Arc;

use parking_lot::RwLock;
use rfs_core::entity::EntityId;
use rfs_core::ocean::OceanSpec;
use rfs_core::time::Tick;
use rfs_core::weather::WeatherState;
use rfs_ship::ship::Ship;

use crate::ballistics::{BallisticsCalculator, BallisticsConfig};
use crate::ecs::{ComponentStorage, EntityRegistry};
use crate::physics::ShipPhysics;
use crate::schedule::{canonical_scheduler, Schedule, TickStage};

mod collisions;
mod contacts;
mod damage;
mod events;
mod geometry;
mod projectiles;
mod sea;
mod ships;
#[cfg(test)]
mod tests;

pub use contacts::*;
pub use damage::*;
pub use events::*;
pub use geometry::*;
pub use projectiles::*;
pub use ships::*;

pub struct TickSystem {
    /// Stage II / 5.2: identities outlive any one component table. Hulls,
    /// integrators and shells are now sparse-set component rows keyed by these
    /// generation-protected ids, so a stale handle cannot address a recycled
    /// entity's components.
    registry: RwLock<EntityRegistry>,
    ships: RwLock<ComponentStorage<Arc<Ship>>>,
    current_tick: Tick,
    projectiles: RwLock<ComponentStorage<Projectile>>,
    collisions: RwLock<Vec<CollisionEvent>>,
    /// Damage found by last tick's collision pass, applied at this tick's
    /// boundary (plan §5.1: stage-2 results never touch half-computed state).
    pending_damage: RwLock<Vec<PendingDamage>>,
    ballistics: BallisticsCalculator,
    /// Bug №196: projectiles refused by `fire_projectile`. The old comment
    /// claimed a counter existed; it did not, so a dropped shot was invisible.
    dropped_projectiles: std::sync::atomic::AtomicU64,
    /// Projectiles spent on a world obstacle rather than on a ship.
    ///
    /// Obstacle health is not modelled, so this is the only observable trace of a
    /// shell that hit a rock. Without it, a map full of asteroids would silently
    /// swallow every shot aimed at one.
    obstacle_hits: std::sync::atomic::AtomicU64,
    /// The world, if one is loaded. `None` means "no map": projectiles pass
    /// through empty space and ships are held nowhere. That is the state every
    /// test starts in, so a missing map cannot break one.
    ///
    /// The map and its broadphase grid (bug №731) travel together under this
    /// one lock: a separate cache could be half-updated against a reloaded
    /// map, and grid indices read against another map's obstacle list are an
    /// out-of-bounds read waiting to happen.
    world: RwLock<Option<WorldSlot>>,
    /// Bug №743: the hydrostatic integrator per ship. This is the hull's sole
    /// motion authority now (`Ship::update` keeps compartments/stations/
    /// sinking only): the integrator lives as long as its ship so propeller
    /// rpm and hydro bookkeeping persist tick to tick, and each tick it is
    /// handed the ship record's pose (`set_pose`) — the ship state stays the
    /// single source of truth, the integrator never runs two steps ahead or
    /// behind. When both are held, `ships` comes first and this table second;
    /// the add/remove pair below never holds both at once. Retirement takes
    /// the registry before these tables, never while a table guard is live.
    ship_physics: RwLock<ComponentStorage<ShipPhysics>>,
    /// Stage II / 5.2: the named read/write contract for the schedule above.
    scheduler: crate::ecs::SystemScheduler,
    /// Stage III / 6.3: the shared sea installed by the match. `None` keeps
    /// the old replay-frozen sine; `new()` deliberately stays in that state so
    /// the persisted digest keeps describing the same run.
    ocean: Option<OceanSpec>,
    /// Stage III / 6.4: the match's one weather roll. Also `None` in `new()`:
    /// a golden replay must not inherit weather from a live match. When set,
    /// every hull sees the same storm on the same tick.
    weather: Option<WeatherState>,
}

/// One installed world: the map, plus the broadphase grid built over it
/// (bug №731). Written together by `set_world`, read together everywhere
/// else, so the pair is never inconsistent with itself.
struct WorldSlot {
    map: crate::map::WorldMap,
    /// Built in `set_world` and never rebuilt on the tick path; the grid is
    /// immutable once built, so cloning nothing and sharing this one instance
    /// across readers is free of sync concerns.
    broadphase: std::sync::Arc<crate::map::ObstacleGrid>,
}

/// The values one tick hands from stage to stage. Nothing here is persisted;
/// keeping it in one struct is what allows the schedule to be an ordered walk
/// instead of an inlined sequence of calls.
struct TickFrame {
    result: TickResult,
    pre_sinking: HashMap<EntityId, bool>,
}

impl Default for TickSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl TickSystem {
    pub fn new() -> Self {
        Self {
            registry: RwLock::new(EntityRegistry::new()),
            ships: RwLock::new(ComponentStorage::new()),
            current_tick: Tick(0),
            projectiles: RwLock::new(ComponentStorage::new()),
            collisions: RwLock::new(Vec::new()),
            pending_damage: RwLock::new(Vec::new()),
            ballistics: BallisticsCalculator::new(BallisticsConfig::default()),
            dropped_projectiles: std::sync::atomic::AtomicU64::new(0),
            obstacle_hits: std::sync::atomic::AtomicU64::new(0),
            world: RwLock::new(None),
            ship_physics: RwLock::new(ComponentStorage::new()),
            scheduler: canonical_scheduler(),
            ocean: None,
            weather: None,
        }
    }

    /// Bug №664 (remainder): a TickSystem built with a chosen ballistics
    /// config. Tests use it to pin flag behaviour (`max_ricochets`); a server
    /// backend could use the same door later to load the config from data.
    pub fn with_ballistics(config: BallisticsConfig) -> Self {
        Self {
            ballistics: BallisticsCalculator::new(config),
            ..Self::new()
        }
    }

    /// MATCH-02: reset every match-scoped row and the tick clock for a new
    /// match in the same process.
    ///
    /// The static map, the ocean/weather roll and the diagnostic counters are
    /// server-level state, not match state: the map is reloaded only by an
    /// operator, the next match keeps the rolled sea, and the counters are
    /// monotonic process metrics. Hulls, shells, collisions, queued damage and
    /// the per-hull hydro integrators all belong to the match and go.
    pub fn reset_match(&mut self) {
        // Temporary guards, one table at a time: the table lock order
        // documented on this struct never has to be reasoned about here.
        self.registry.write().clear();
        self.ships.write().clear();
        self.projectiles.write().clear();
        self.collisions.write().clear();
        self.pending_damage.write().clear();
        self.ship_physics.write().clear();
        self.current_tick = Tick(0);
    }

    /// MATCH-02: the tick the next simulation step will publish.
    pub fn tick_now(&self) -> Tick {
        self.current_tick
    }

    /// Read access to the calculator the tick loop flies shells with. The
    /// fire-control solution (`server/src/tick.rs::ballistic_aim`) shares this
    /// one instance, so the arc it aims along and the integrator the shell
    /// actually flies cannot read different rules.
    pub fn ballistics(&self) -> &BallisticsCalculator {
        &self.ballistics
    }

    /// Stage II / 5.2: the declared component access of this simulation's
    /// canonical stages. The schedule stays sequential; `tick_with_schedule`
    /// validates this contract before running any pass, so a stale declaration
    /// can no longer be used to justify fusing two passes later.
    pub fn scheduler(&self) -> &crate::ecs::SystemScheduler {
        &self.scheduler
    }

    /// Stage II: one deterministic view of the hulls. Every published vector
    /// and every pairwise resolution must be derived from this order; taking
    /// `HashMap::values()` directly made identical runs produce different
    /// collision/damage and event sequences depending only on random hash
    /// seeds and insertion history.
    pub(crate) fn ordered_ships(&self) -> Vec<Arc<Ship>> {
        self.ships.read().values_ordered().cloned().collect()
    }

    /// Advance the authoritative tick through the one canonical schedule.
    pub fn tick(&mut self) -> TickResult {
        self.tick_with_schedule(Schedule::canonical())
    }

    /// Stage II: the tick is a walk over a named order, not a sequence of calls
    /// hidden in a function body. Tests pass a different order here to prove
    /// that the schedule, rather than the source layout, is what runs.
    pub(crate) fn tick_with_schedule(&mut self, schedule: Schedule) -> TickResult {
        assert!(
            schedule.is_well_formed(),
            "a tick requires a well-formed schedule: every canonical stage exactly once"
        );
        // The declarations come from the same stage enum the plan is built
        // from: this gate proves the scheduler accepts the contract as written,
        // while `is_well_formed` above proves no stage was dropped or repeated.
        // A future writer must keep the masks truthful; this gate alone cannot
        // audit the implementation of a pass.
        let plan = schedule
            .stages()
            .map(|stage| (stage.name(), stage.access()))
            .collect::<Vec<_>>();
        self.scheduler
            .validate_stages(plan)
            .unwrap_or_else(|error| panic!("invalid ECS schedule contract: {error:?}"));
        self.current_tick = self.current_tick.next();

        let mut frame = TickFrame {
            result: TickResult {
                tick: self.current_tick,
                ship_updates: Vec::new(),
                projectile_updates: Vec::new(),
                collisions: Vec::new(),
                events: Vec::new(),
            },
            pre_sinking: HashMap::new(),
        };
        for stage in schedule.stages() {
            self.run_stage(stage, &mut frame);
        }
        frame.result
    }

    fn run_stage(&self, stage: TickStage, frame: &mut TickFrame) {
        match stage {
            TickStage::CaptureSinkingEdges => {
                // Bug №701: the sinking edge is taken across the WHOLE tick, so
                // the pre-tick flags are captured before any of the tick's
                // fallout lands. `apply_pending_damage` can flip `is_sinking`
                // on the live state before the ship update runs; a prev-vs-
                // state comparison inside that update would then see
                // `{ true, true }` and never report the crossing.
                frame.pre_sinking = self
                    .ships
                    .read()
                    .iter()
                    .map(|(id, ship)| (id, ship.is_sinking()))
                    .collect();
            }
            TickStage::ApplyPendingDamage => self.apply_pending_damage(&mut frame.result),
            TickStage::UpdateShips => {
                self.update_ships_parallel(&frame.pre_sinking, &mut frame.result)
            }
            TickStage::HoldShipsInBounds => self.hold_ships_in_bounds(),
            TickStage::ResolveShipContacts => {
                // Bug №308/the design note: hulls meet in the same general
                // phase as ballistics, and before the shell pass, so a shell
                // fired this tick sees hulls that have already moved.
                self.resolve_ship_contacts(&mut frame.result)
            }
            TickStage::AdvanceProjectiles => self.update_projectiles(&mut frame.result),
            TickStage::DetectCollisions => self.check_collisions(&mut frame.result),
            TickStage::CollectDamage => self.collect_damage(&mut frame.result),
        }
    }

    /// Installs the world map. Replaces any previous one.
    ///
    /// The map is validated on the way in, so an invalid map is refused here
    /// rather than producing undefined collision behaviour for the rest of the
    /// process's life.
    pub fn set_world(&self, map: crate::map::WorldMap) -> Result<(), crate::map::MapError> {
        map.validated(&map.name)?;
        // Bug №731: the broadphase is built here, once per world install,
        // not once per query. Built before the write, and written together
        // with the map, the pair stays consistent: no tick can ever hold a
        // grid that describes a world that is no longer the one installed.
        let broadphase = std::sync::Arc::new(crate::map::ObstacleGrid::build(&map));
        *self.world.write() = Some(WorldSlot { map, broadphase });
        Ok(())
    }

    /// The loaded map, if any.
    pub fn world(&self) -> Option<crate::map::WorldMap> {
        self.world.read().as_ref().map(|slot| slot.map.clone())
    }
}
