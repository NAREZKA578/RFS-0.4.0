//! Determinism and the schedule contract.

use super::*;

use crate::ecs::ComponentMask;

/// Stage II: identical inputs must publish an identical result sequence.
/// The ships are inserted in different orders into two fresh systems, so
/// any remaining dependence on `HashMap` iteration changes the output.
#[test]
fn identical_inputs_publish_identical_tick_results() {
    let run = || {
        let mut sim = TickSystem::new();
        for (id, x) in [(3, -300.0), (1, 0.0), (2, 300.0)] {
            let ship = rfs_ship::ship::Ship::new(
                rfs_ship::ship::ShipConfig::default(),
                EntityId::new(id),
                std::sync::Arc::new(rfs_damage::DamageSystem::new()),
            );
            let mut state = ship.get_state();
            state.transform.position = Vec3f::new(x, 0.0, 0.0);
            ship.apply_state(state);
            sim.add_ship(ship);
        }
        for (id, x) in [(700, -80.0), (701, 220.0)] {
            sim.fire_projectile(Projectile {
                entity_id: EntityId::new(id),
                position: Vec3f::new(x, 0.0, 0.0),
                prev_position: Vec3f::new(x, 0.0, 0.0),
                velocity: Vec3f::new(400.0, 0.0, 0.0),
                owner: EntityId::new(999),
                ..shell(id)
            })
            .expect("the shell was accepted");
        }
        (0..5)
            .map(|_| sim.tick())
            .map(|result| format!("{result:?}"))
            .collect::<Vec<_>>()
    };

    let first = run();
    let second = run();
    assert_eq!(
        first, second,
        "the same input produced two different result sequences"
    );
}

/// Stage II: the named order is the one that actually runs. Swapping two
/// adjacent stages must change the published results; if the tick were
/// still a hardcoded sequence, both runs would agree.
#[test]
fn the_named_schedule_is_what_the_tick_runs() {
    const REORDERED: [TickStage; 8] = [
        TickStage::CaptureSinkingEdges,
        TickStage::ApplyPendingDamage,
        TickStage::UpdateShips,
        TickStage::HoldShipsInBounds,
        TickStage::ResolveShipContacts,
        TickStage::AdvanceProjectiles,
        // Damage collection before collision detection: this tick's hit is
        // seen one tick late.
        TickStage::CollectDamage,
        TickStage::DetectCollisions,
    ];

    let run = |schedule: Option<Schedule>| {
        let mut sim = TickSystem::new();
        for id in [1, 2] {
            let ship = rfs_ship::ship::Ship::new(
                rfs_ship::ship::ShipConfig::default(),
                EntityId::new(id),
                std::sync::Arc::new(rfs_damage::DamageSystem::new()),
            );
            sim.add_ship(ship);
        }
        sim.fire_projectile(Projectile {
            entity_id: EntityId::new(700),
            position: Vec3f::new(-60.0, 0.0, 0.0),
            prev_position: Vec3f::new(-80.0, 0.0, 0.0),
            velocity: Vec3f::new(400.0, 0.0, 0.0),
            ..shell(700)
        })
        .expect("the shell was accepted");
        (0..4)
            .map(|_| match schedule {
                Some(schedule) => sim.tick_with_schedule(schedule),
                None => sim.tick(),
            })
            .map(|result| format!("{result:?}"))
            .collect::<Vec<_>>()
    };

    let canonical = run(None);
    assert_eq!(canonical, run(Some(Schedule::canonical())));
    assert_ne!(
        canonical,
        run(Some(Schedule::from_stages(&REORDERED))),
        "the tick ignored the schedule it was given"
    );
}

/// Stage II: `is_well_formed` is a runtime gate, not only a helper exercised
/// in isolation. A schedule that drops a stage or runs one twice must be
/// refused before any pass touches the simulation.
#[test]
fn a_malformed_schedule_is_refused_by_the_tick() {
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
    for schedule in [
        Schedule::from_stages(&TickStage::ALL[..7]),
        Schedule::from_stages(&REPEATED),
    ] {
        // Keep the simulation alive across the panic so the assertions can
        // prove the refusal happened before any pass touched it.
        let mut sim = TickSystem::new();
        assert_eq!(sim.current_tick, Tick(0));
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            sim.tick_with_schedule(schedule);
        }));
        assert!(outcome.is_err(), "a malformed schedule silently ticked");
        assert_eq!(
            sim.current_tick,
            Tick(0),
            "a refused schedule advanced the clock"
        );
    }
}

/// Stage II: a well-formed schedule can still be refused when the
/// scheduler's contract drifts from the stage's own declaration. That
/// refusal must also happen before the clock advances.
#[test]
fn a_scheduler_contract_refusal_leaves_the_tick_untouched() {
    use crate::ecs::{StageAccess, SystemScheduler};

    let mut sim = TickSystem::new();
    let mut systems = canonical_scheduler().systems().to_vec();
    systems[0].access = StageAccess::new(ComponentMask::EMPTY, ComponentMask::EMPTY);
    sim.scheduler = SystemScheduler::new(systems);

    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        sim.tick();
    }));
    assert!(
        outcome.is_err(),
        "a mismatched scheduler contract was accepted"
    );
    assert_eq!(
        sim.current_tick,
        Tick(0),
        "a refused scheduler contract advanced the clock"
    );
}
