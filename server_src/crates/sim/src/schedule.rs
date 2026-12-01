//! Stage II: the named, ordered simulation schedule.
//!
//! The tick used to be seven calls in a row. That worked, but the order lived
//! in the source text: nothing named it, nothing could assert it, and a future
//! edit could silently move a pass without any test noticing. This module makes
//! the order a value. [`crate::tick::TickSystem::tick`] walks that value instead
//! of calling the passes by hand, so a replay is defined by the schedule and
//! not by the current layout of a function body.
//!
//! Stage II / 5.2 adds each pass's read/write mask. The order is still the
//! authoritative sequential one; declaring the accesses is what lets a future
//! parallel scheduler prove that two passes do not race without guessing from
//! the names.

use crate::ecs::{StageAccess, SystemDescriptor, SystemScheduler};

/// One pass of a simulation tick, in the order the authoritative result needs
/// them.
///
/// The order is a contract, not a preference: collision fallout found by
/// `DetectCollisions` is collected by `CollectDamage` and applied at the NEXT
/// tick's `ApplyPendingDamage`. Moving any of those three changes the game, not
/// just the debug string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickStage {
    /// Snapshot the pre-tick sinking flags before any damage lands.
    CaptureSinkingEdges,
    /// Apply the damage collected by the previous tick.
    ApplyPendingDamage,
    /// Update hull state and hand poses to the hydrostatic integrators.
    UpdateShips,
    /// Keep hull centres inside the loaded world.
    HoldShipsInBounds,
    /// Hull against hull, then hull against structure.
    ResolveShipContacts,
    /// Fly shells and publish their new positions.
    AdvanceProjectiles,
    /// Sweep shells against the world and the fleet.
    DetectCollisions,
    /// Queue the damage found this tick for the next tick boundary.
    CollectDamage,
}

impl TickStage {
    /// The canonical order. Appending a stage requires an explicit decision:
    /// this array is the single source of truth for a tick.
    pub const ALL: [Self; 8] = [
        Self::CaptureSinkingEdges,
        Self::ApplyPendingDamage,
        Self::UpdateShips,
        Self::HoldShipsInBounds,
        Self::ResolveShipContacts,
        Self::AdvanceProjectiles,
        Self::DetectCollisions,
        Self::CollectDamage,
    ];

    /// Stable name used by diagnostics and by the golden replay fingerprint.
    pub const fn name(self) -> &'static str {
        match self {
            Self::CaptureSinkingEdges => "capture_sinking_edges",
            Self::ApplyPendingDamage => "apply_pending_damage",
            Self::UpdateShips => "update_ships",
            Self::HoldShipsInBounds => "hold_ships_in_bounds",
            Self::ResolveShipContacts => "resolve_ship_contacts",
            Self::AdvanceProjectiles => "advance_projectiles",
            Self::DetectCollisions => "detect_collisions",
            Self::CollectDamage => "collect_damage",
        }
    }

    /// What this pass reads and writes, in ECS component terms.
    ///
    /// These are declarations about the schedule, not a claim that the pass is
    /// parallel. Published buffers (`COLLISION`, `EVENT`) are modelled as
    /// component classes too: a stage that writes one cannot be treated as a
    /// reader. `TickSystem` validates these declarations on every tick.
    pub const fn access(self) -> StageAccess {
        use crate::ecs::ComponentMask as C;
        match self {
            Self::CaptureSinkingEdges => StageAccess::new(C::HULL_STATE, C::EMPTY),
            Self::ApplyPendingDamage => StageAccess::new(
                C::HULL_STATE.union(C::DAMAGE).union(C::PROJECTILE),
                C::HULL_STATE
                    .union(C::DAMAGE)
                    .union(C::PROJECTILE)
                    .union(C::EVENT),
            ),
            // Retiring a hull during this pass also removes its shells and
            // filters the damage they queued; declaring only hull writes would
            // let a future scheduler fuse this pass with the projectile and
            // damage stages.
            Self::UpdateShips => StageAccess::new(
                C::HULL_STATE
                    .union(C::PHYSICS)
                    .union(C::DAMAGE)
                    .union(C::PROJECTILE),
                C::HULL_STATE
                    .union(C::PHYSICS)
                    .union(C::DAMAGE)
                    .union(C::PROJECTILE)
                    .union(C::EVENT),
            ),
            Self::HoldShipsInBounds => {
                StageAccess::new(C::HULL.union(C::HULL_STATE), C::HULL_STATE)
            }
            Self::ResolveShipContacts => StageAccess::new(
                C::HULL.union(C::HULL_STATE).union(C::OBSTACLE),
                C::HULL_STATE.union(C::DAMAGE),
            ),
            Self::AdvanceProjectiles => StageAccess::new(C::PROJECTILE, C::PROJECTILE),
            // The ship sweep reads each hull's world bounds before testing the
            // shell's swept segment, so the hull-state component is a reader
            // here, not just the obstacle/projectile tables.
            Self::DetectCollisions => StageAccess::new(
                C::PROJECTILE
                    .union(C::HULL)
                    .union(C::HULL_STATE)
                    .union(C::OBSTACLE),
                C::COLLISION,
            ),
            Self::CollectDamage => StageAccess::new(
                C::COLLISION
                    .union(C::PROJECTILE)
                    .union(C::HULL)
                    .union(C::HULL_STATE),
                C::PROJECTILE.union(C::DAMAGE).union(C::EVENT),
            ),
        }
    }
}

/// The scheduler view of the canonical stages.
///
/// Kept as a function rather than a global so every caller gets its own value
/// and no test can mutate another test's declaration.
pub fn canonical_scheduler() -> SystemScheduler {
    SystemScheduler::new(
        TickStage::ALL
            .iter()
            .map(|stage| SystemDescriptor {
                name: stage.name(),
                access: stage.access(),
            })
            .collect(),
    )
}

/// An explicit sequence of passes. Production always uses [`Self::canonical`];
/// tests may build another order to prove the tick actually obeys the schedule
/// they were given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Schedule {
    stages: &'static [TickStage],
}

impl Schedule {
    /// The one order the authoritative simulation runs in.
    pub const fn canonical() -> Self {
        Self {
            stages: &TickStage::ALL,
        }
    }

    /// A caller-supplied order. Duplicate stages are a caller bug and are
    /// rejected by [`Self::is_well_formed`] rather than silently running twice.
    pub const fn from_stages(stages: &'static [TickStage]) -> Self {
        Self { stages }
    }

    pub fn stages(self) -> impl Iterator<Item = TickStage> + 'static {
        self.stages.iter().copied()
    }

    /// Every canonical stage appears exactly once. A schedule that forgets a
    /// pass or runs one twice is not a tick.
    pub fn is_well_formed(self) -> bool {
        if self.stages.len() != TickStage::ALL.len() {
            return false;
        }
        TickStage::ALL
            .iter()
            .all(|stage| self.stages.iter().filter(|seen| *seen == stage).count() == 1)
    }

    /// Stable textual fingerprint of the order, independent of `Debug`.
    pub fn fingerprint(self) -> String {
        self.stages()
            .map(TickStage::name)
            .collect::<Vec<_>>()
            .join(",")
    }
}

impl Default for Schedule {
    fn default() -> Self {
        Self::canonical()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_schedule_runs_every_stage_exactly_once() {
        let schedule = Schedule::canonical();
        assert!(schedule.is_well_formed());
        assert_eq!(schedule.stages().count(), TickStage::ALL.len());
    }

    #[test]
    fn a_stage_cannot_be_forgotten_or_run_twice() {
        let missing = Schedule::from_stages(&TickStage::ALL[..7]);
        assert!(!missing.is_well_formed());

        const REPEATED: [TickStage; 8] = [
            TickStage::CaptureSinkingEdges,
            TickStage::CaptureSinkingEdges,
            TickStage::ApplyPendingDamage,
            TickStage::UpdateShips,
            TickStage::HoldShipsInBounds,
            TickStage::ResolveShipContacts,
            TickStage::AdvanceProjectiles,
            TickStage::DetectCollisions,
        ];
        assert!(!Schedule::from_stages(&REPEATED).is_well_formed());
    }

    #[test]
    fn stage_names_are_stable_and_distinct() {
        let names: Vec<&str> = TickStage::ALL.iter().map(|s| s.name()).collect();
        assert_eq!(
            names,
            vec![
                "capture_sinking_edges",
                "apply_pending_damage",
                "update_ships",
                "hold_ships_in_bounds",
                "resolve_ship_contacts",
                "advance_projectiles",
                "detect_collisions",
                "collect_damage",
            ],
            "a renamed stage silently invalidates every golden replay"
        );
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), TickStage::ALL.len());
    }

    #[test]
    fn every_stage_declares_its_component_access() {
        use crate::ecs::ComponentMask as C;

        let scheduler = canonical_scheduler();
        assert_eq!(scheduler.systems().len(), TickStage::ALL.len());

        for (stage, system) in TickStage::ALL.iter().zip(scheduler.systems()) {
            assert_eq!(system.name, stage.name());
            assert!(
                !stage.access().touched().is_empty(),
                "{} declared no component access",
                stage.name()
            );
            assert_eq!(scheduler.access(stage.name()), Some(stage.access()));
        }

        assert_eq!(
            TickStage::AdvanceProjectiles.access().writes,
            C::PROJECTILE,
            "the projectile stage must declare its write"
        );
        assert_eq!(
            TickStage::DetectCollisions.access().writes,
            C::COLLISION,
            "collision detection publishes the collision buffer"
        );
        assert!(
            TickStage::AdvanceProjectiles
                .access()
                .conflicts_with(TickStage::DetectCollisions.access()),
            "a writer and a reader of the same table cannot share a stage"
        );
        assert!(
            TickStage::ResolveShipContacts
                .access()
                .writes
                .contains(C::DAMAGE),
            "ram damage is queued by the contact stage"
        );
        assert!(
            TickStage::ResolveShipContacts
                .access()
                .reads
                .contains(C::OBSTACLE),
            "structure contacts read the map's obstacles"
        );
        assert!(
            TickStage::CollectDamage
                .access()
                .reads
                .contains(C::COLLISION),
            "damage collection consumes the collision buffer"
        );
        assert!(
            TickStage::CollectDamage.access().writes.contains(C::EVENT),
            "obstacle impacts are published as events"
        );
        assert!(
            TickStage::ApplyPendingDamage
                .access()
                .reads
                .contains(C::PROJECTILE),
            "a ricochet reads the shell it reflects"
        );
        assert!(
            TickStage::ApplyPendingDamage
                .access()
                .writes
                .contains(C::DAMAGE),
            "applying the queue drains the damage component"
        );
        assert!(
            TickStage::UpdateShips
                .access()
                .reads
                .contains(C::PROJECTILE)
                && TickStage::UpdateShips
                    .access()
                    .writes
                    .contains(C::PROJECTILE),
            "retiring a hull walks and removes the shells it owned"
        );
        assert!(
            TickStage::UpdateShips.access().writes.contains(C::DAMAGE),
            "retiring a hull filters the damage its shells queued"
        );
        assert!(
            TickStage::DetectCollisions
                .access()
                .reads
                .contains(C::HULL_STATE),
            "collision tests read the live hull pose"
        );
        assert!(
            TickStage::UpdateShips
                .access()
                .conflicts_with(TickStage::AdvanceProjectiles.access()),
            "a stage that retires shells cannot fuse with the one that flies them"
        );
        assert!(
            TickStage::UpdateShips
                .access()
                .conflicts_with(TickStage::CollectDamage.access()),
            "a stage that filters damage cannot fuse with the one that queues it"
        );
        assert!(
            TickStage::DetectCollisions
                .access()
                .conflicts_with(TickStage::UpdateShips.access()),
            "collision detection reads hull state that retirement writes"
        );
        assert!(
            scheduler.can_run_in_parallel("capture_sinking_edges", "advance_projectiles"),
            "two independent tables were declared as conflicting"
        );
    }

    #[test]
    fn the_canonical_schedule_satisfies_the_scheduler_contract() {
        let scheduler = canonical_scheduler();
        assert_eq!(
            scheduler.validate_stages(
                TickStage::ALL
                    .iter()
                    .map(|stage| (stage.name(), stage.access()))
            ),
            Ok(())
        );
    }
}
