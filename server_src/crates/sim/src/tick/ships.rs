//! Hull integration and the ship table: sailing the physics, merging its pose
//! back, keeping hulls in the world, and retiring them.

use rayon::prelude::*;
use std::collections::HashMap;
use std::sync::Arc;

use rfs_core::entity::EntityId;
use rfs_core::math::{Quatf, Vec3f};
use rfs_core::time::{GameTime, FIXED_DT};
use rfs_ship::ship::{state_mobility_factors, FloodingLoad, Ship, ShipState};

use crate::ecs::ComponentMask;
use crate::physics::{yaw_heading, ShipPhysics, ShipPhysicsConfig, ShipPhysicsState};
use crate::world::CommandBuffer;

use super::damage::DamageSource;
use super::events::{GameEvent, ShipUpdate, TickResult};
use super::TickSystem;

/// How far inside the map face a ship's centre is kept.
///
/// Not zero: a ship clamped exactly onto the boundary is outside on the next
/// floating-point step, so it would be clamped again every tick and the velocity
/// damping would fire forever.
pub const SHIP_BOUNDS_MARGIN: f32 = 1.0;

/// Bug №743: the pose one ship hands its integrator for this tick — the
/// hull's truth as the ship record holds it, plus the helm the crew set.
/// Plain data so the protocol between the two parallel phases needs neither
/// guards nor locks.
#[derive(Clone, Copy)]
struct HullSeed {
    position: Vec3f,
    rotation: Quatf,
    velocity: Vec3f,
    angular_velocity: Vec3f,
    throttle: f32,
    rudder: f32,
    /// Stage III / 6.1: machinery health travels with the pose, so the
    /// physics phase never has to reach back into the ships table.
    propulsion: f32,
    steering: f32,
    /// Stage III / 6.2: shipped water travels with the pose. Phase 2 owns the
    /// physics guard and must not reach back into the ships table for it.
    flooding_mass: f32,
    flooding_com: Vec3f,
}

/// The helm FACTOR (−1..=1) the physics integrator expects, from the ship
/// record's rudder value.
///
/// `ShipState.rudder_angle` is NOT a factor: `Ship::set_rudder` clamps it to
/// ±[`rfs_ship::ship::ShipConfig::turn_rate`] (the hull's turn limit, in its
/// own units), so a slow hull tops out at ±0.2 while a nimble one can reach
/// ±2. `ShipPhysics::update` takes a factor and multiplies it by its own
/// `max_rudder_angle`, so the conversion has to divide by the same limit the
/// ship clamp used. The limit rule mirrors `Ship::set_rudder` exactly: a
/// non-finite turn rate falls back to 1, and a zero (or negative) one leaves
/// no helm authority, so the factor is 0.
fn rudder_factor(rudder_angle: f32, turn_rate: f32) -> f32 {
    let limit = if turn_rate.is_finite() {
        turn_rate.abs()
    } else {
        1.0
    };
    if !rudder_angle.is_finite() || limit <= 0.0 {
        return 0.0;
    }
    (rudder_angle / limit).clamp(-1.0, 1.0)
}

impl HullSeed {
    fn from_state(state: &ShipState, load: FloodingLoad, turn_rate: f32) -> Self {
        let (propulsion, steering) = state_mobility_factors(state);
        Self {
            position: state.transform.position,
            rotation: state.transform.rotation,
            velocity: state.velocity,
            angular_velocity: state.angular_velocity,
            throttle: state.throttle,
            // The record stores an angle bounded by turn_rate; the integrator
            // wants a −1..1 factor. Normalizing here is the boundary between
            // the two conventions.
            rudder: rudder_factor(state.rudder_angle, turn_rate),
            propulsion,
            steering,
            flooding_mass: load.water_mass,
            flooding_com: load.center_of_mass,
        }
    }
}

/// Bug №743: copy the integrator's recomputed hull onto the ship record, as
/// one merged write. `heading` and `speed` stop being independent quantities:
/// heading is the forward direction of the ACTUAL rotation (heel and trim are
/// real now), speed is the length of the ACTUAL velocity — the arcade model
/// kept pocket copies of both and could disagree with what it was moving.
fn install_hull_motion(state: &mut ShipState, motion: ShipPhysicsState) {
    // A sinking hull is descending under the sinking clock, but the
    // hydrostatic integrator still floats it back to the waterline and would
    // overwrite that descent every tick (the wreck hovered at y ≈ -0.03
    // instead of going down). While the ship is going down, keep the lower of
    // the two heights: the integrator may not lift a sinking hull.
    let descending_y = state.transform.position.y;
    state.transform.position = motion.position;
    if state.is_sinking {
        state.transform.position.y = descending_y.min(motion.position.y);
    }
    state.transform.rotation = motion.rotation;
    state.velocity = motion.velocity;
    state.angular_velocity = motion.angular_velocity;
    state.heading = yaw_heading(motion.rotation);
    state.speed = motion.velocity.length();
}

impl TickSystem {
    /// Keeps every ship inside the loaded map.
    ///
    /// Two things are corrected: the position, and the velocity component that
    /// was carrying it out. Moving the position without stopping the velocity is
    /// the version that leaves a ship pinned against the boundary at full speed,
    /// which reads as a collision bug rather than a wall.
    ///
    /// Clamps by a small margin rather than exactly to the face: a ship parked
    /// exactly on the boundary is outside on the next floating-point step, so it
    /// would oscillate.
    ///
    /// Bug №308: the clamp looks at the ship's CENTRE, and that is the
    /// documented model: a hull may cross the face of the world, because
    /// telling "leaning against the world" from "half out of it" needs a
    /// contact model this pass does not have, and inventing one is the
    /// owner's call. A hull that is entirely outside is not a separate case —
    /// its centre is outside too, and the centre is what gets brought back.
    pub(super) fn hold_ships_in_bounds(&self) {
        let world = self.world.read();
        let Some(slot) = world.as_ref() else {
            return;
        };
        let map = &slot.map;
        let margin = SHIP_BOUNDS_MARGIN;
        // Bug №611: this used to clone the whole map — obstacles included — and
        // then build an inset map with `obstacles: Vec::new()`, so the clone's
        // entire payload was discarded one line later. `clamp_point` only reads
        // `bounds`, which is two `Vec3f`; it now takes them directly.
        let inset = rfs_core::math::Bounds::new(
            map.bounds.min + Vec3f::new(margin, margin, margin),
            map.bounds.max - Vec3f::new(margin, margin, margin),
        );

        // Stage II: the ordered world view, never raw `HashMap::values()`. A
        // per-ship clamp is commutative today, but an unsorted traversal is a
        // determinism trap the moment one hull depends on another's clamp.
        for ship in self.ordered_ships() {
            let mut state = ship.get_state();
            let (position, moved) = crate::map::clamp_point_into(&inset, state.transform.position);
            if !moved {
                continue;
            }
            // Remove only the component of the velocity pointing back out of the
            // volume. Done per axis from the raw components because `Vec3f` has no
            // element setter, and rebuilding the whole vector from a copied array
            // is clearer than three conditional assignments to a field.
            let outside = [
                state.transform.position.x - position.x,
                state.transform.position.y - position.y,
                state.transform.position.z - position.z,
            ];
            let v = [state.velocity.x, state.velocity.y, state.velocity.z];
            let mut damped = v;
            for axis in 0..3 {
                if (outside[axis] > 0.0 && v[axis] > 0.0) || (outside[axis] < 0.0 && v[axis] < 0.0)
                {
                    damped[axis] = 0.0;
                }
            }
            state.transform.position = position;
            state.velocity = Vec3f::new(damped[0], damped[1], damped[2]);
            ship.apply_state(state);
        }
    }

    pub(super) fn update_ships_parallel(
        &self,
        pre_sinking: &HashMap<EntityId, bool>,
        result: &mut TickResult,
    ) {
        let ships = self.ships.read();

        // Phase 1 (the ships read guard only). Bug №153: the pre-tick state is
        // captured so flooding/occupancy transitions are detected
        // edge-triggered — the old code never emitted
        // CompartmentFlooded/StationOccupied/StationVacated at all.
        //
        // Bug №743: `Ship::update` no longer moves the hull — the arcade mover
        // handed over to `ShipPhysics` (see ship.rs): what runs here is
        // compartments/stations/sinking. What leaves this phase is the pose
        // the integrator pushes its forces against.
        let mut updates: Vec<(EntityId, ShipState, ShipState, HullSeed)> = ships
            .par_iter()
            .map(|(id, ship)| {
                let prev = ship.get_state();
                let mut ship_state = prev.clone();
                ship.update(FIXED_DT, &mut ship_state);
                // Stage III / 6.2: the load is taken from the tick copy the
                // pumping/flooding pass just wrote, not from a stale snapshot.
                let seed = HullSeed::from_state(
                    &ship_state,
                    ship.flooding_load_from(&ship_state),
                    ship.config().turn_rate,
                );
                (id, prev, ship_state, seed)
            })
            .collect();
        // Stage II: rayon's indexed collect preserves input order, and the
        // component table is already sorted. Sort explicitly anyway: the
        // serial merge must not inherit a new ordering if the table changes.
        updates.sort_unstable_by_key(|(id, _, _, _)| id.0);

        // Stage III / 6.4: weather is a multiplier on the machinery the crew
        // already has, applied AFTER the deterministic collect so no rayon
        // closure closes over match state. `None` ships the replay behaviour
        // verbatim; calm weather is the same factor of one.
        if let Some(weather) = self.weather {
            let (propulsion, steering) = weather.mobility_multipliers();
            for (_, _, _, seed) in &mut updates {
                seed.propulsion *= propulsion;
                seed.steering *= steering;
            }
        }

        drop(ships);

        // Phase 2 (the physics write guard only). The parking_lot guard is not
        // Send, so it must not live across a rayon closure — the phases shake
        // hands through the collected Vecs instead, one guard at a time. A
        // missing map entry (a ship raced in through a path that keeps the old
        // code's contract) simply produces no motion; the record keeps its own
        // pose verbatim.
        let seeds: HashMap<EntityId, HullSeed> = updates
            .iter()
            .map(|(id, _, _, seed)| (*id, *seed))
            .collect();
        // Stage III / 6.3: one clock for the whole tick. Reading it outside
        // the rayon closure keeps every hull on the same wave even if its
        // integrator was created on an earlier tick.
        let ocean = self.effective_ocean();
        let sim_time = GameTime::from_tick(self.current_tick).time;
        let mut physics = self.ship_physics.write();
        let motions: Vec<(EntityId, ShipPhysicsState)> = physics
            .par_iter_mut()
            .filter_map(|(id, p)| {
                let seed = *seeds.get(&id)?;
                p.set_pose(
                    seed.position,
                    seed.rotation,
                    seed.velocity,
                    seed.angular_velocity,
                );
                p.set_mobility(seed.propulsion, seed.steering);
                p.set_flooding_load(seed.flooding_mass, seed.flooding_com);
                if let Some(spec) = &ocean {
                    p.set_ocean(spec.clone());
                    p.set_ocean_time(sim_time);
                } else {
                    p.clear_ocean();
                }
                p.update(FIXED_DT, seed.throttle, seed.rudder);
                Some((id, p.get_state()))
            })
            .collect();
        drop(physics);
        let motions: HashMap<EntityId, ShipPhysicsState> = motions.into_iter().collect();

        // Phase 3 (the ships write guard only): the serial merge verbatim.
        let ships = self.ships.write();
        // Stage II: deferred removals are an explicit command buffer. They are
        // applied only after this guard is down, because `retire_ship` also
        // owns physics, shells and outstanding damage.
        let mut retire_commands: CommandBuffer<EntityId> = CommandBuffer::default();
        for (id, prev, mut state, _seed) in updates {
            // Bug №57: a ship that finished sinking leaves the simulation —
            // the old code kept it around forever with an empty sink-timer
            // body.
            if state.has_sunk {
                // Stage II: only RECORD the death here, in submission order.
                retire_commands.push(id);
                result.events.push(GameEvent::ShipSunk {
                    ship: id,
                    position: state.transform.position,
                });
                continue;
            }
            if let Some(ship) = ships.get(id) {
                // Bug №743: the integrator's pose is the hull's truth; the
                // ship record takes it as one merged write so no mid-tick
                // reader can see the two halves disagree.
                if let Some(motion) = motions.get(&id) {
                    install_hull_motion(&mut state, motion.clone());
                }
                // Bug №701: the loss of a hull is fixed when `is_sinking` flips
                // — by `check_sinking` in the update below, or earlier in the
                // same tick by `apply_health_damage` (№191's guard). Edge
                // taken against the PRE-TICK capture (see the comment in
                // `tick`), per №153's rule; the ~30 s of drift that
                // `sink_timer` runs must not ring the event again. A ship
                // cannot reach `has_sunk` on the crossing tick itself (the
                // timer starts at 30 s), so the removal branch above never
                // needs to raise this for the crew.
                if !pre_sinking.get(&id).copied().unwrap_or(false) && state.is_sinking {
                    result
                        .events
                        .push(GameEvent::ShipSinkingStarted { ship: id });
                }
                Self::emit_state_transitions(&prev, &state, &mut result.events);
                ship.apply_state(state);
                result.ship_updates.push(ShipUpdate {
                    entity_id: id,
                    transform: ship.transform(),
                    velocity: ship.velocity(),
                    angular_velocity: ship.angular_velocity(),
                    health: ship.health(),
                    fuel: ship.fuel(),
                    speed: ship.speed(),
                    heading: ship.heading(),
                    rudder_angle: ship.rudder_angle(),
                    throttle: ship.throttle(),
                });
            }
        }
        drop(ships);
        for id in retire_commands.drain() {
            self.retire_ship(id);
        }
    }

    /// Stage II: one removal path for a hull and everything that depends on
    /// it.
    ///
    /// Sinking used to drop the ship record and its physics entry by hand while
    /// leaving shells the dead ship had fired in flight and damage those shells
    /// had already queued. That is a zombie: the owner is gone but its shots
    /// keep hitting the world for another 12 seconds. Every store is touched
    /// here, under short locks in the documented order, so a manual removal
    /// cannot forget one of them again.
    pub fn retire_ship(&self, entity_id: EntityId) {
        // Stage II / 5.2: the registry is the authority on whether this handle
        // still names an entity. A stale generation must not remove the rows a
        // newer ship at the same slot now owns.
        if !self.registry.write().despawn(entity_id) {
            return;
        }
        let removed_ship = self.ships.write().remove(entity_id).is_some();
        self.ship_physics.write().remove(entity_id);

        // Ordered identities: despawning feeds the registry's LIFO free list,
        // so a hash-order walk would make future `spawn()` indices depend on the
        // process's random hash seed. The set still answers membership for the
        // pending-damage filter below.
        let mut removed_projectiles = std::collections::BTreeSet::new();
        {
            let mut projectiles = self.projectiles.write();
            projectiles.retain(|id, projectile| {
                if projectile.owner == entity_id {
                    removed_projectiles.insert(id);
                    false
                } else {
                    true
                }
            });
        }
        // Outside the projectile guard: the registry is taken before the
        // dependent tables are filtered, never while one is held. Ascending id
        // order is part of the replay contract.
        for id in &removed_projectiles {
            self.registry.write().despawn(*id);
        }

        if removed_ship || !removed_projectiles.is_empty() {
            let mut pending = self.pending_damage.write();
            pending.retain(|hit| {
                if hit.target == entity_id {
                    return false;
                }
                match hit.source {
                    DamageSource::Projectile(projectile) => {
                        !removed_projectiles.contains(&projectile)
                    }
                    DamageSource::Ram(rammer) => rammer != entity_id,
                }
            });
        }
    }

    /// Bug №153: fire each CompartmentFlooded/StationOccupied/StationVacated
    /// exactly once, on the crossing edge, never on every tick.
    fn emit_state_transitions(prev: &ShipState, next: &ShipState, out: &mut Vec<GameEvent>) {
        // Bug №612: this built a fresh `HashMap<EntityId, bool>` per ship per
        // tick out of `prev.compartment_states` — which is already keyed by
        // entity id — and then read it back with `get`. One allocation per ship
        // per tick to look up what a map lookup answers directly. The station
        // loop below was already doing the direct lookup; this is the same thing.
        // Stage II: HashMap iteration is randomized per process. A replay of
        // the same tick could otherwise publish the same events in a different
        // order, which is a different result sequence for determinism tests.
        let mut compartments: Vec<_> = next.compartment_states.iter().collect();
        compartments.sort_unstable_by_key(|(cid, _)| **cid);
        for (cid, c) in compartments {
            let was_flooded = prev
                .compartment_states
                .get(cid)
                .map(|p| p.is_flooded())
                .unwrap_or(false);
            if !was_flooded && c.is_flooded() {
                out.push(GameEvent::CompartmentFlooded {
                    compartment: *cid,
                    water_level: c.water_level,
                });
            }
        }
        let mut stations: Vec<_> = next.station_states.iter().collect();
        stations.sort_unstable_by_key(|(sid, _)| **sid);
        for (sid, s) in stations {
            let prev_occ = prev.station_states.get(sid).and_then(|x| x.occupant);
            match (prev_occ, s.occupant) {
                (None, Some(p)) => out.push(GameEvent::StationOccupied {
                    station: *sid,
                    player: p,
                }),
                (Some(p), None) => out.push(GameEvent::StationVacated {
                    station: *sid,
                    player: p,
                }),
                _ => {}
            }
        }
    }

    pub fn add_ship(&self, ship: Ship) {
        // Stage II / 5.2: registering the identity comes before installing any
        // component row. A ship that cannot be adopted (a stale generated id)
        // must not overwrite the rows of the entity currently at that slot.
        let id = ship.entity_id();
        {
            let mut registry = self.registry.write();
            if !registry.adopt(id) {
                return;
            }
            registry.add_component(id, ComponentMask::HULL.union(ComponentMask::PHYSICS));
        }
        // Bug №743: the integrator is born with its ship, configured from the
        // ship class the loader built it from.
        let mut physics = ShipPhysics::new(ShipPhysicsConfig::from_ship_config(ship.config()));
        if let Some(spec) = &self.ocean {
            physics.set_ocean(spec.clone());
        }
        physics.set_ocean_time(GameTime::from_tick(self.current_tick).time);
        self.ship_physics.write().insert(id, physics);
        self.ships.write().insert(id, Arc::new(ship));
    }

    // Bug №876: no server_src caller today; kept per the dead-is-not-removed
    // policy (see also №605). Now an alias, not a second removal policy.
    #[allow(dead_code)]
    pub fn remove_ship(&self, entity_id: EntityId) {
        self.retire_ship(entity_id);
    }

    pub fn get_ship(&self, entity_id: EntityId) -> Option<Arc<Ship>> {
        self.ships.read().get(entity_id).cloned()
    }

    /// The f64 world authority for one hull, when it has a physics record.
    ///
    /// The replication path reads this so a ship's wire pose is quantized from
    /// the authority, not from a value already rounded to f32.
    pub fn ship_position_exact(
        &self,
        entity_id: EntityId,
    ) -> Option<rfs_core::world_position::WorldPosition> {
        self.ship_physics
            .read()
            .get(entity_id)
            .map(|physics| physics.authority())
    }

    /// Bug №701: a ship the server could still bind respawned crew to.
    ///
    /// The lower entity id wins so the fallback target does not depend on
    /// HashMap iteration order — the sim exists to be deterministic, and a
    /// respawn that lands on a different hull between identical runs is not
    /// that. A ship that is gone under (`is_sinking`) or has lost its hull is
    /// not a candidate even though it is still in the map for another few
    /// seconds.
    pub fn first_alive_ship(&self) -> Option<Arc<Ship>> {
        self.ships
            .read()
            .iter()
            .filter(|(_, ship)| ship.is_operational())
            .min_by_key(|(id, _)| id.0)
            .map(|(_, ship)| ship.clone())
    }
}
