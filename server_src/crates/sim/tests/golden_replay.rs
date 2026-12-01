//! Stage II: a persisted replay oracle.
//!
//! The in-module determinism test compares two runs in one process. That
//! catches hash-order leaks, but it does not catch a change that is identical
//! in both runs — a reordered schedule, a different integrator, a changed
//! publication path. This test fingerprints the whole published result stream
//! and checks it against a checked-in digest, so any such change is a RED test
//! until the digest is deliberately updated.

use rfs_core::entity::EntityId;
use rfs_core::math::Vec3f;
use rfs_core::packet::ProjectileType;
use rfs_core::time::Tick;
use rfs_damage::DamageSystem;
use rfs_ship::ship::{Ship, ShipConfig};
use rfs_sim::tick::{Projectile, TickResult};
use rfs_sim::{Schedule, TickSystem, WorldPosition};
use std::sync::Arc;

const GOLDEN: &str = include_str!("golden_replay.txt");
const TICKS: usize = 60;

fn fnv(hash: &mut u64, bytes: &[u8]) {
    for byte in bytes {
        *hash ^= u64::from(*byte);
        *hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
}

fn script(insertion_order: [u64; 3]) -> String {
    let mut sim = TickSystem::new();
    for id in insertion_order {
        sim.add_ship(Ship::new(
            ShipConfig::default(),
            EntityId::new(id),
            Arc::new(DamageSystem::new()),
        ));
    }
    for (id, x, vx) in [
        (100, -260.0, 400.0),
        (101, -40.0, -350.0),
        (102, 310.0, 250.0),
    ] {
        let position = Vec3f::new(x, 0.0, 0.0);
        sim.fire_projectile(Projectile {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position,
            prev_position: position,
            position_exact: WorldPosition::from_vec3(position),
            prev_position_exact: WorldPosition::from_vec3(position),
            velocity: Vec3f::new(vx, 0.0, 0.0),
            spawn_tick: Tick(0),
            lifetime: 0.0,
            max_lifetime: 600.0,
            distance_traveled: 0.0,
            owner: EntityId::new(999),
            weapon: EntityId::new(2001),
            damage: 100.0,
            penetration: 50.0,
            explosion_radius: 0.0,
            ricochet_count: 0,
        })
        .expect("the scripted shell was accepted");
    }

    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    fnv(&mut hash, Schedule::canonical().fingerprint().as_bytes());
    for index in 0..TICKS {
        let result: TickResult = sim.tick();
        assert_eq!(
            result.tick.0,
            (index + 1) as u64,
            "the schedule skipped a tick"
        );
        fnv(&mut hash, format!("{result:?}").as_bytes());
    }
    format!("{hash:016x}")
}

fn persisted_digest() -> &'static str {
    let line = GOLDEN
        .lines()
        .find(|line| line.starts_with("digest="))
        .expect("the golden file has no digest line");
    line.trim_start_matches("digest=").trim()
}

#[test]
fn the_persisted_replay_matches_the_canonical_schedule() {
    assert_eq!(
        script([4, 1, 9]),
        persisted_digest(),
        "the published result stream changed; update the golden only if the new behaviour is intended"
    );
}

#[test]
fn insertion_order_does_not_change_the_replayed_stream() {
    assert_eq!(script([4, 1, 9]), script([9, 4, 1]));
}
