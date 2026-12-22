//! Shells: the projectile row, its f64 authority, firing and flight.

use std::sync::atomic::Ordering;

use rfs_core::entity::EntityId;
use rfs_core::math::Vec3f;
use rfs_core::packet::ProjectileType;
use rfs_core::time::{Tick, FIXED_DT};

use crate::ecs::ComponentMask;
use crate::world_position::WorldPosition;

use super::events::{ProjectileUpdate, TickResult};
use super::TickSystem;

/// Why a projectile was not accepted.
///
/// Bug №196: `fire_projectile` returned `()` and dropped silently, so a client
/// whose shot hit the cap got no reply and the command looked successful. The
/// caller now has something to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectileRejected {
    /// Position, velocity or lifetime was not finite, which would create a shell
    /// that can never be culled.
    NonFiniteBallistics,
    /// The server already holds `MAX_PROJECTILES`.
    AtCapacity,
    /// Stage II / 5.2: the shell named an id whose generation is no longer live.
    /// Accepting it would write a new shell over a recycled entity's row.
    StaleIdentity,
}

impl ProjectileRejected {
    pub fn as_str(self) -> &'static str {
        match self {
            ProjectileRejected::NonFiniteBallistics => "non-finite ballistics",
            ProjectileRejected::AtCapacity => "projectile limit reached",
            ProjectileRejected::StaleIdentity => "stale entity id",
        }
    }
}

/// Hard cap on live shells in one match. Without it a fleet of 256 clients at
/// 30 Hz with 12 s lifetimes is an unbounded allocation, so the cap is a DoS
/// bound; it is named once here so the refusal and the tests read the same
/// number.
pub const MAX_PROJECTILES: usize = 8192;

#[derive(Debug, Clone)]
pub struct Projectile {
    pub entity_id: EntityId,
    pub projectile_type: ProjectileType,
    /// Published f32 view of `position_exact`. Collision tests and wire state
    /// are f32; nobody should write this field directly to move a shell.
    pub position: Vec3f,
    /// Position at the end of the previous tick. Together with `position`
    /// it forms the swept segment used by the hit test (plan §4: a fast
    /// shell must not tunnel through a thin target between two ticks).
    pub prev_position: Vec3f,
    /// Stage II: the authoritative f64 accumulator. The integrator adds each
    /// step here and publishes through `to_vec3()`, so a long flight does not
    /// pay an f32 rounding tax every tick.
    pub position_exact: WorldPosition,
    /// The authority corresponding to `prev_position`.
    pub prev_position_exact: WorldPosition,
    pub velocity: Vec3f,
    pub spawn_tick: Tick,
    pub lifetime: f32,
    pub max_lifetime: f32,
    /// Accumulated flight path length, for max_range expiry (plan §4).
    pub distance_traveled: f32,
    pub owner: EntityId,
    pub weapon: EntityId,
    pub damage: f32,
    pub penetration: f32,
    pub explosion_radius: f32,
    /// Bug №664 (remainder): how many hull bounces this shell already made.
    /// `BallisticsConfig::max_ricochets` is the ceiling; the count lives on the
    /// shell rather than in a side table so the bounce rule cannot disagree
    /// with the visible flight.
    pub ricochet_count: u32,
}

impl Projectile {
    /// Stage II: the ONLY way a shell advances its position. Keeping the step
    /// inside one method makes the f64 authority impossible to bypass by
    /// accident in a new integrator branch.
    pub fn accumulate_step(&mut self, delta: Vec3f) {
        self.position_exact = self.position_exact.plus(delta);
        self.position = self.position_exact.to_vec3();
    }
}

impl TickSystem {
    pub(super) fn update_projectiles(&self, result: &mut TickResult) {
        let ballistics = &self.ballistics;
        let mut projectiles = self.projectiles.write();
        let dt = FIXED_DT;
        // Stage II / 5.2: a component row and its identity die together. The
        // registry is updated after this guard is dropped, never inside the
        // closure: a table guard and the registry are never held together.
        let mut expired = Vec::new();

        projectiles.retain_mut_ordered(|id, proj| {
            // Non-finite or non-positive lifetime config: expire immediately
            // instead of living forever (NaN comparisons are always false).
            if !proj.max_lifetime.is_finite() || proj.max_lifetime <= 0.0 {
                expired.push(id);
                return false;
            }
            proj.lifetime += dt;
            if proj.lifetime >= proj.max_lifetime {
                expired.push(id);
                return false;
            }

            // Bug №608: both integrators freeze a projectile below
            // RESTING_SPEED and hand it straight back, so nothing else ever
            // retired it — the shell stopped where it was and was still in the
            // world, replicated to every client, for the rest of its 12 s life.
            // `max_lifetime` is a ceiling, not a schedule: a shell *entered at
            // rest* is spent.
            //
            // The test is on entry, not on the integrated velocity, and the
            // difference is not cosmetic. A shell hitting water at speed stops
            // dead in a single step (`clamp_no_reverse`, water drag 2.37·v²), so
            // a check on `new_vel` retires it on the very tick it arrives — and
            // the stopped position is the thing the impact oracle exists to see
            // (`underwater_shell_stops_dead_no_teleport` asserts the shell is
            // still there, still where it was). It is the *following* tick,
            // entered already at rest with nothing left to add, that has no
            // reason to exist.
            if proj.velocity.length() < crate::ballistics::RESTING_SPEED {
                expired.push(id);
                return false;
            }

            proj.prev_position = proj.position;
            proj.prev_position_exact = proj.position_exact;
            let (new_pos, new_vel) = match ballistics.get_config(proj.projectile_type) {
                Some(config) => {
                    // Strictly below the surface: buoyancy + water drag.
                    // y == 0 is still air (sea-skimmers must not teleport).
                    //
                    // Bug №664 (remainder): a diving shell did not see the
                    // waterline. The air branch dropped it a whole tick length
                    // (~13 m at 400 m/s) past the surface, and only the next
                    // tick switched it to the water integrator. `check_water_
                    // entry` names the crossing; when the step would cross the
                    // surface this tick, fly air until it and water after it —
                    // both segments inside this one tick.
                    let step = if proj.position.y < 0.0 {
                        ballistics.simulate_underwater(proj.position, proj.velocity, config, dt)
                    } else if let Some(entry) =
                        ballistics.check_water_entry(proj.position, proj.velocity, 0.0, dt)
                    {
                        // Stage II: one tick, two media. Fly the air portion
                        // for the real number of seconds it takes to reach the
                        // surface, then hand that state to the water integrator
                        // for what is left. `time_to_entry` is seconds already;
                        // multiplying it by `dt` again was the unit bug.
                        let (air_pos, air_vel) = ballistics.integrate_step(
                            proj.position,
                            proj.velocity,
                            config,
                            entry.time_to_entry,
                        );
                        let remaining = (dt - entry.time_to_entry).max(0.0);
                        ballistics.simulate_underwater(air_pos, air_vel, config, remaining)
                    } else {
                        ballistics.integrate_step(proj.position, proj.velocity, config, dt)
                    };
                    proj.distance_traveled += (step.0 - proj.position).length();
                    if config.max_range > 0.0 && proj.distance_traveled >= config.max_range {
                        expired.push(id);
                        return false;
                    }
                    step
                }
                // Unknown type: legacy gravity Euler, lifetime-bounded.
                None => {
                    let gravity = Vec3f::new(0.0, -9.81, 0.0);
                    let new_vel = proj.velocity + gravity * dt;
                    let new_pos = proj.position + proj.velocity * dt;
                    (new_pos, new_vel)
                }
            };
            proj.velocity = new_vel;
            // Stage II: the step is f32 (the integrators are), but the running
            // position is f64. Publish through the one conversion point so the
            // f32 view can never become a second accumulator.
            proj.accumulate_step(new_pos - proj.position);

            result.projectile_updates.push(ProjectileUpdate {
                entity_id: proj.entity_id,
                position: proj.position,
                velocity: proj.velocity,
                lifetime: proj.lifetime,
            });

            true
        });
        drop(projectiles);

        if !expired.is_empty() {
            let mut registry = self.registry.write();
            for id in expired {
                registry.despawn(id);
            }
        }
    }

    /// Spawns a projectile, or reports why it was refused.
    pub fn fire_projectile(&self, mut projectile: Projectile) -> Result<(), ProjectileRejected> {
        // Stage II: the spawn is the ONLY ingestion point. Whatever a caller
        // put in the f64 fields is discarded in favour of the published f32
        // pose, so there is one documented boundary from data into authority.
        projectile.position_exact = WorldPosition::from_vec3(projectile.position);
        projectile.prev_position_exact = WorldPosition::from_vec3(projectile.prev_position);
        // Unbounded spawn is a DoS/OOM (256 clients x 30Hz x 12s), so the count is
        // capped. Reject non-finite ballistics too: they would create immortal shells.
        if !projectile.position.is_finite()
            || !projectile.prev_position.is_finite()
            || !projectile.velocity.is_finite()
            || !projectile.lifetime.is_finite()
        {
            self.dropped_projectiles.fetch_add(1, Ordering::Relaxed);
            return Err(ProjectileRejected::NonFiniteBallistics);
        }
        // Stage II / 5.2: identity registration is the first gate. A generated
        // id becomes non-live on despawn, so a delayed shot from a dead ship
        // cannot reuse a live shell's row. Snapshot liveness first: if this id
        // belongs to a shell already in flight, an unrelated capacity refusal
        // must not retire that shell's identity.
        let id_was_live = self.registry.read().is_alive(projectile.entity_id);
        {
            let mut registry = self.registry.write();
            if !registry.adopt(projectile.entity_id) {
                self.dropped_projectiles.fetch_add(1, Ordering::Relaxed);
                return Err(ProjectileRejected::StaleIdentity);
            }
            registry.add_component(projectile.entity_id, ComponentMask::PROJECTILE);
        }
        let mut guard = self.projectiles.write();
        if guard.len() >= MAX_PROJECTILES {
            drop(guard);
            // Only release an identity this shot actually created. A reused id
            // was already live and belongs to the shell still in the table.
            if !id_was_live {
                self.registry.write().despawn(projectile.entity_id);
            }
            // Bug №196: this counter is what the old comment claimed existed. It is
            // now real, so a rejection is observable in a log or a stat instead of
            // looking like a successful shot.
            self.dropped_projectiles.fetch_add(1, Ordering::Relaxed);
            return Err(ProjectileRejected::AtCapacity);
        }
        guard.insert(projectile.entity_id, projectile);
        Ok(())
    }

    /// How many projectiles have been refused since start-up.
    ///
    /// Bug №196: the old comment described exactly this counter, but no such value
    /// was kept — the drop was unobservable.
    pub fn dropped_projectiles(&self) -> u64 {
        self.dropped_projectiles.load(Ordering::Relaxed)
    }

    /// Projectiles spent on a world obstacle.
    pub fn obstacle_hits(&self) -> u64 {
        self.obstacle_hits.load(Ordering::Relaxed)
    }

    pub fn current_tick(&self) -> Tick {
        self.current_tick
    }

    pub fn get_active_projectiles(&self) -> Vec<Projectile> {
        self.projectiles
            .read()
            .iter_ordered()
            .map(|(_, projectile)| projectile.clone())
            .collect()
    }
}
