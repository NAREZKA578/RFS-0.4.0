//! Bug №339: `collect_damage` keeps read guards only while it reads. The
//! old shadowed `ships` guard stayed alive until the end of the function,
//! so the projectile write below ran with the ships read lock still held.
//! A thread holding the projectile read lock and asking for the ships
//! write lock then deadlocked with it. This pins the lock order by making
//! exactly that request, with a deadline instead of a hang.

use super::*;

use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn collect_damage_releases_the_ships_guard_before_it_writes_projectiles() {
    let sim = Arc::new(TickSystem::new());
    // One recorded collision is enough to drive the pass to the projectile
    // write: the shell is spent where it hit, whether or not the projectile
    // row is still there to be priced.
    sim.collisions.write().push(CollisionEvent {
        tick: Tick(1),
        projectile: EntityId::new(9),
        target: EntityId::new(1),
        target_kind: CollisionTarget::Ship,
        position: Vec3f::ZERO,
        normal: Vec3f::new(0.0, 1.0, 0.0),
        velocity: Vec3f::new(0.0, 0.0, 1.0),
        penetration: 0.0,
    });

    // The test thread plays the rival lock order: it holds the projectile
    // read lock (so the damage pass cannot finish its write) and then asks
    // for the ships write lock.
    let projectiles = sim.projectiles.read();
    // Occupy the ships write lock first, so the worker has to queue for its
    // ships read: its progress is then observable instead of a race.
    let ships_write = sim.ships.write();

    let worker = {
        let sim = Arc::clone(&sim);
        std::thread::spawn(move || {
            let mut result = TickResult {
                tick: Tick(1),
                ship_updates: Vec::new(),
                projectile_updates: Vec::new(),
                collisions: Vec::new(),
                events: Vec::new(),
            };
            sim.collect_damage(&mut result);
        })
    };

    // The worker is parked on the ships read by now (the work before it is
    // a handful of instructions).
    std::thread::sleep(Duration::from_millis(100));
    // Release the write: the queued reader is served first, and the worker
    // runs to the projectile write, which this thread still blocks.
    drop(ships_write);

    let deadline = Instant::now() + Duration::from_secs(2);
    let mut acquired = false;
    while Instant::now() < deadline {
        if let Some(guard) = sim.ships.try_write_for(Duration::from_millis(50)) {
            drop(guard);
            acquired = true;
            break;
        }
    }
    drop(projectiles);
    worker
        .join()
        .expect("the damage pass finished once the projectile lock was free");
    assert!(
        acquired,
        "collect_damage kept the ships read guard while waiting for the \
         projectile write (Bug №339)"
    );
}
