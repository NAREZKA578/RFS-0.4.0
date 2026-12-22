//! The damage queue: pricing collisions, applying last tick's fallout, and
//! the events that report it.

use std::collections::HashMap;
use std::sync::Arc;

use rfs_core::entity::EntityId;
use rfs_core::math::Vec3f;
use rfs_ship::ship::Ship;

use crate::ballistics::RICOCHET_ELASTICITY;
use crate::world::CommandBuffer;
use crate::world_position::WorldPosition;

use super::events::{CollisionTarget, GameEvent, TickResult};
use super::geometry::distance_point_to_bounds;
use super::projectiles::Projectile;
use super::TickSystem;

/// Bug №607: how hard an explosive hit sets the struck compartment alight.
///
/// The live fire model — spread, decay, and the `FireStarted` /
/// `FireExtinguished` events — all existed and ticked, but nothing on the live
/// path ever raised `fire_intensity` above zero: every ignition call lived in a
/// test. An explosive shell now lights the compartment it lands in. 0.5 is one
/// half of full intensity: below it a hit does not instantly disable a station
/// (`ship/src/station.rs` reads `fire_intensity > 0.5` as "out of action"), and
/// it is inside `set_fire`'s `[0, 1]` clamp.
pub const FIRE_INTENSITY_ON_EXPLOSIVE_HIT: f32 = 0.5;

/// Bug №664 (remainder): how far a bouncing shell is pushed back out along the
/// struck face. Enough that the next tick's flight starts outside the hull (a
/// sweep that begins on the face reads as a second collision), short enough
/// that the reflection reads as "came off the armour", not "was teleported".
pub const RICOCHET_EJECT_OFFSET: f32 = 1.0;

/// Bug №664 (remainder): one hull impact the model priced as a ricochet, with
/// the shell alive to reflect. Priced in `collect_damage` (where the model
/// runs), executed in `apply_pending_damage` (where the projectile list can be
/// mutated). The bounce reuses the same shell, so the client sees one tracer
/// coming off the plate, not a shell disappearing and another spawning.
#[derive(Debug, Clone)]
pub struct RicochetBounce {
    pub position: Vec3f,
    pub velocity: Vec3f,
    pub previous_count: u32,
}

#[derive(Debug, Clone)]
pub struct PendingDamage {
    pub target: EntityId,
    /// What caused the damage. A shell names the shell; a ram names the ship
    /// that hit. The two are the same damage system (the same compartment
    /// graph does the work) but they are different events to a client, and a
    /// single `projectile` field could not say which.
    pub source: DamageSource,
    pub damage: f32,
    pub penetration: f32,
    pub position: Vec3f,
    pub normal: Vec3f,
    /// Bug №607: whether the shell that produced this entry was explosive, and
    /// so should set the struck compartment on fire when the damage lands.
    pub incendiary: bool,
    /// Bug №664 (remainder): when the hit was priced as a ricochet and the
    /// shell has bounce budget left, this carries the follow-up flight —
    /// position, velocity, and how many bounces preceded. `None` means the
    /// shell is spent where it struck.
    pub ricochet_bounce: Option<RicochetBounce>,
}

/// What produced a piece of damage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DamageSource {
    /// A shell: the id names the projectile.
    Projectile(EntityId),
    /// A ramming ship: the id names the ship that hit.
    Ram(EntityId),
}

impl TickSystem {
    pub(super) fn collect_damage(&self, result: &mut TickResult) {
        // Snapshot everything first, then mutate: short separate locks in a
        // fixed order (collisions -> projectiles), no nesting. Damage itself
        // is NOT applied here — it lands at the next tick boundary
        // (see apply_pending_damage).
        // Read guards, not copies (Bug №611): this pass reads the projectile list
        // and the collision history, and cloned both every tick. Both guards are
        // released before the projectile list is mutated below, so the write
        // still happens with nothing held.
        let collisions = self.collisions.read();
        if collisions.is_empty() {
            return;
        }

        let projectiles = self.projectiles.read();
        // One id index for the whole pass: the old code scanned the projectile
        // list linearly for every collision, twice over (direct hit + splash).
        let projectiles_by_id: HashMap<EntityId, &Projectile> = projectiles
            .iter()
            .map(|(_, projectile)| (projectile.entity_id, projectile))
            .collect();
        // Bug №664: the model needs the struck ship's declared armor, so a
        // third read guard joins the queue (still only reads, released below
        // before the projectile write).
        let ships = self.ships.read();

        let mut pending: Vec<PendingDamage> = Vec::new();
        let mut obstacle_hits = 0u64;
        for collision in collisions.iter() {
            let Some(proj) = projectiles_by_id.get(&collision.projectile).copied() else {
                continue;
            };
            match collision.target_kind {
                CollisionTarget::Ship => {
                    // Bug №664: the declared shell numbers used to land raw;
                    // calculate_penetration / calculate_damage existed but only
                    // the tests called them. The model runs here: the struck
                    // ship's declared plate, the incidence angle from the
                    // actual impact geometry, and the flight distance the
                    // projectile already accumulated. A shell with no
                    // registered config, or a target whose ship object is gone,
                    // keeps the raw legacy number.
                    let armor = ships
                        .get(collision.target)
                        .map(|s| s.config().armor_thickness);
                    let (damage, ricochet_bounce) =
                        match (self.ballistics.get_config(proj.projectile_type), armor) {
                            (Some(config), Some(armor)) => {
                                // The struck hull face is the armor plate, so
                                // the incidence angle between the shell path
                                // and the surface is the plate angle the
                                // thickness roll divides by.
                                let impact_angle = collision
                                    .velocity
                                    .normalize()
                                    .dot(collision.normal)
                                    .abs()
                                    .clamp(0.0, 1.0)
                                    .acos();
                                let penetration = self.ballistics.calculate_penetration(
                                    config,
                                    collision.velocity,
                                    collision.normal,
                                    armor,
                                    impact_angle,
                                );
                                // Bug №664 (remainder): a shell priced as a
                                // ricochet is spent as damage but lives on,
                                // reflected. Two gates beyond the model itself:
                                // blast shells explode on contact and never
                                // bounce, and the config caps the count per
                                // shell (`max_ricochets`).
                                let bounce = if penetration.ricochet
                                    && proj.explosion_radius.is_finite()
                                    && proj.explosion_radius <= 0.0
                                    && proj.ricochet_count < self.ballistics.config().max_ricochets
                                {
                                    Some(RicochetBounce {
                                        position: collision.position
                                            + collision.normal * RICOCHET_EJECT_OFFSET,
                                        velocity: self.ballistics.simulate_ricochet(
                                            collision.velocity,
                                            collision.normal,
                                            RICOCHET_ELASTICITY,
                                        ),
                                        previous_count: proj.ricochet_count,
                                    })
                                } else {
                                    None
                                };
                                (
                                    self.ballistics.calculate_damage(
                                        config,
                                        &penetration,
                                        proj.distance_traveled,
                                    ),
                                    bounce,
                                )
                            }
                            _ => (proj.damage, None),
                        };
                    pending.push(PendingDamage {
                        target: collision.target,
                        source: DamageSource::Projectile(collision.projectile),
                        damage,
                        penetration: proj.penetration,
                        position: collision.position,
                        normal: collision.normal,
                        // Bug №607: only an explosive shell starts a fire, and
                        // only on the ship it actually struck.
                        incendiary: proj.explosion_radius.is_finite()
                            && proj.explosion_radius > 0.0,
                        ricochet_bounce,
                    });
                }
                CollisionTarget::Obstacle(_) => {
                    // Not queued as damage. `apply_pending_damage` looks the
                    // target up among ships and would silently drop it, so
                    // queueing it here would cost a lookup to achieve nothing
                    // - and the silence is the problem, not the cost. Nothing
                    // tracks structure health (the world is static by the
                    // owner's decision), so a rock cannot be hurt; what *is*
                    // real is the shell being spent on it, and that has to be
                    // countable rather than invisible. Same lesson as Bug
                    // #196, where a missing counter made dropped shots
                    // impossible to see.
                    obstacle_hits += 1;
                    // Bug №307: and countable is not enough — the client has to
                    // see that the shot ended HERE, or the shell simply
                    // disappears at the rock from the player's side.
                    result.events.push(GameEvent::ProjectileImpact {
                        projectile: collision.projectile,
                        position: collision.position,
                        normal: collision.normal,
                    });
                }
            }
        }
        if obstacle_hits > 0 {
            self.obstacle_hits
                .fetch_add(obstacle_hits, std::sync::atomic::Ordering::Relaxed);
        }

        // Bug №155: explosive shells splash into NEIGHBOURING ships. The hit
        // ship takes the full blast via the direct entry above; everyone else
        // inside explosion_radius takes falling damage from the burst point.
        let has_splash = collisions.iter().any(|c| {
            projectiles_by_id
                .get(&c.projectile)
                .is_some_and(|p| p.explosion_radius.is_finite())
        });
        if has_splash {
            // Reuse the guard already held. `ordered_ships()` would take a
            // SECOND read lock while this one is alive (deadlock against a
            // waiting writer), and the old shadowing kept the first guard
            // alive through the projectile/registry writes below because
            // `drop(ships)` dropped the shadowing Vec, not the guard.
            let splash_ships: Vec<Arc<Ship>> = ships.values_ordered().cloned().collect();
            for collision in collisions.iter() {
                let Some(proj) = projectiles_by_id.get(&collision.projectile).copied() else {
                    continue;
                };
                if proj.explosion_radius.is_nan() || proj.explosion_radius <= 0.0 {
                    continue;
                }
                for ship in &splash_ships {
                    if ship.entity_id() == collision.target || ship.entity_id() == proj.owner {
                        continue;
                    }
                    let dist = distance_point_to_bounds(collision.position, &ship.bounds());
                    if !dist.is_finite() || dist > proj.explosion_radius {
                        continue;
                    }
                    let factor = (1.0 - dist / proj.explosion_radius).clamp(0.0, 1.0);
                    let splash = proj.damage * factor * 0.5;
                    if splash > 0.0 && splash.is_finite() {
                        pending.push(PendingDamage {
                            target: ship.entity_id(),
                            source: DamageSource::Projectile(collision.projectile),
                            damage: splash,
                            penetration: 0.0,
                            position: collision.position,
                            normal: collision.normal,
                            // Bug №607: splash reaches a neighbour's hull, but
                            // the recorded point is on the ship the shell
                            // struck, so it does not name a compartment here —
                            // a blast lights the ship it hit, not the ones
                            // nearby. (`hit_compartment` would be `None`.)
                            incendiary: false,
                            // Bug №664 (remainder): the blast's direct hit owns
                            // the shell's ricochet route, if any — a splash
                            // entry describes damage to a neighbour, not a
                            // second flight for the shell.
                            ricochet_bounce: None,
                        });
                    }
                }
            }
        }

        // A shell that hit *anything* is spent, and "hit" is decided by the
        // collision list - not by `pending`.
        //
        // Driving it from `pending` looks equivalent until a collision
        // produces no damage entry, which is exactly what an obstacle is: no
        // ship to damage, so nothing queued, so the shell survived the rock it
        // had just struck. The early return below made that reachable.
        //
        // Bug №664 (remainder): the exception is a shell the model priced as
        // a ricochet with bounce budget left. It is spent as damage but keeps
        // flying, reflected — removed from the world here, it would read as a
        // shell vanishing into its own bounce.
        let bouncing: Vec<EntityId> = pending
            .iter()
            .filter_map(|hit| {
                hit.ricochet_bounce.as_ref()?;
                match hit.source {
                    DamageSource::Projectile(id) => Some(id),
                    // A ram has no shell to keep flying.
                    DamageSource::Ram(_) => None,
                }
            })
            .collect();
        let spent: Vec<EntityId> = collisions
            .iter()
            .filter(|c| !bouncing.contains(&c.projectile))
            .map(|c| c.projectile)
            .collect();
        // Bug №611: the read guards are dropped before the projectile list is
        // mutated, so the write never happens with a read guard on the same
        // lock. `spent` is what the old snapshot was cloned for.
        drop(ships);
        drop(projectiles);
        drop(collisions);

        if !spent.is_empty() {
            self.projectiles
                .write()
                .retain(|_, p| !spent.contains(&p.entity_id));
            // The shells are gone: their identities must be too. The projectile
            // guard is already dropped, so the registry and the table are never
            // held at the same time.
            let mut registry = self.registry.write();
            for id in &spent {
                registry.despawn(*id);
            }
        }

        if pending.is_empty() {
            return;
        }

        self.pending_damage.write().extend(pending);
    }

    /// Applies last tick's collision fallout to the settled state and emits
    /// the ShipHit events for THIS tick (plan §5.1).
    pub(super) fn apply_pending_damage(&self, result: &mut TickResult) {
        let pending: Vec<PendingDamage> = std::mem::take(&mut *self.pending_damage.write());
        if pending.is_empty() {
            return;
        }

        // Stage II: ricochets are collected while the ships guard is held and
        // applied only after it is dropped — projectiles may not be written
        // while ships are held (Bug №611's lock order).
        let mut bounce_commands: CommandBuffer<(EntityId, RicochetBounce)> =
            CommandBuffer::default();
        let ships = self.ships.write();
        for hit in pending {
            if let Some(ship) = ships.get(hit.target) {
                // Bug №607: the blast reports every compartment it reached, so
                // an explosive hit can light the one that took the most. The
                // point-in-box `hit_compartment` below cannot serve this — a
                // shell fired from outside stops on the hull box, which is far
                // larger than any compartment, so it names none.
                let inflicted = ship.apply_damage(hit.damage, hit.position);

                // Bug №161: hit_compartment was always None — the shell hit a
                // ship but the event never told the client which compartment.
                let hit_compartment = ship.get_compartment_at(ship.world_to_local(hit.position));

                // Bug №272: the same information, but into the ship LAYER, so
                // it survives a lost event packet. Events went unreliable
                // because they carry no state — but this normal and this
                // compartment were the only parts of a hit that no layer
                // carried, so without this the impact effect and the
                // survivability feedback would depend on a packet that can be
                // dropped. Everything else the event reports is already in a
                // layer and needed no change.
                ship.note_hit(
                    self.current_tick.value(),
                    hit.position,
                    hit.normal,
                    hit_compartment,
                    hit.damage,
                );

                match hit.source {
                    DamageSource::Projectile(projectile) => {
                        result.events.push(GameEvent::ShipHit {
                            target: hit.target,
                            projectile,
                            position: hit.position,
                            normal: hit.normal,
                            damage: hit.damage,
                            penetration: hit.penetration,
                            hit_compartment,
                        })
                    }
                    // A ram is the same damage through the same compartment
                    // graph, but a different source: the client has to be able
                    // to tell a hull from a shell. A hull that hurt itself is
                    // not its own rammer, so that hit is applied above but not
                    // reported as a ram between two hulls.
                    DamageSource::Ram(rammer) if rammer != hit.target => {
                        result.events.push(GameEvent::ShipRam {
                            rammer,
                            target: hit.target,
                            position: hit.position,
                            normal: hit.normal,
                            damage: hit.damage,
                        })
                    }
                    DamageSource::Ram(_) => {}
                }

                // Bug №607: an explosive hit lights the compartment the blast
                // reached hardest. `ignite_compartment` returns true only for a
                // compartment that was not already burning, so a second shell
                // into a live fire does not spam `FireStarted`.
                if hit.incendiary {
                    if let Some(&(compartment, _)) =
                        inflicted.iter().max_by(|a, b| a.1.total_cmp(&b.1))
                    {
                        if ship.ignite_compartment(compartment, FIRE_INTENSITY_ON_EXPLOSIVE_HIT) {
                            result.events.push(GameEvent::FireStarted {
                                compartment,
                                intensity: FIRE_INTENSITY_ON_EXPLOSIVE_HIT,
                            });
                        }
                    }
                }
            }

            // Bug №664 (remainder): the reflection this impact priced. The
            // bounce is collected here — where the ship write guard is held —
            // and applied below, after the guard is down: the projectile list
            // may not be written while `ships` is held (Bug №611's rule).
            if let Some(bounce) = hit.ricochet_bounce {
                if let DamageSource::Projectile(id) = hit.source {
                    bounce_commands.push((id, bounce));
                }
            }
        }
        drop(ships);

        // The same shell, alive and reflected: restart the sweep from the
        // eject point with the reflected velocity. `prev_position` follows so
        // the next tick's hit test sweeps out of the hull, not from inside it,
        // and the bounce count is bumped against the config's ceiling.
        if !bounce_commands.is_empty() {
            let mut projectiles = self.projectiles.write();
            for (entity_id, bounce) in bounce_commands.drain() {
                if let Some(proj) = projectiles.get_mut(entity_id) {
                    // A bounce is an external position correction: re-ingest
                    // the f32 eject point as the new f64 authority, then keep
                    // accumulating from there.
                    proj.position_exact = WorldPosition::from_vec3(bounce.position);
                    proj.prev_position_exact = proj.position_exact;
                    proj.position = bounce.position;
                    proj.prev_position = bounce.position;
                    proj.velocity = bounce.velocity;
                    proj.ricochet_count = bounce.previous_count + 1;
                }
            }
        }
    }
}
