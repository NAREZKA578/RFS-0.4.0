//! Bug №882: the sim crate's public physics surface is declared as a library
//! API. This test is a downstream consumer: it imports only `rfs_sim`'s public
//! surface and exercises the entries the dead-path audit named
//! (`ShipPhysics::apply_impulse`, `ShipPhysics::get_draft`), so they are
//! reachable and behave - not merely `pub`.
//!
//! The authoritative tick is not this path: it resolves ram contacts and
//! wave motion itself, so nothing here pretends to be a game integration.

use rfs_core::math::Vec3f;
use rfs_sim::physics::{ShipPhysics, ShipPhysicsConfig, ShipPhysicsState};

#[test]
fn the_declared_physics_api_is_usable_from_outside_the_crate() {
    let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
    physics.set_state(ShipPhysicsState {
        position: Vec3f::new(0.0, 2.0, 0.0),
        ..Default::default()
    });
    // The default waterline is 5 m and the hull sits 2 m up, so 3 m are wet.
    assert!(
        (physics.get_draft() - 3.0).abs() < 1e-6,
        "draft = {}",
        physics.get_draft()
    );

    physics.apply_impulse(
        Vec3f::new(1_000_000.0, 0.0, 0.0),
        Vec3f::new(0.0, -2.0, 0.0),
    );
    let state = physics.get_state();
    assert!(
        state.velocity.x > 0.0,
        "the impulse did not move the hull: {:?}",
        state.velocity
    );
    assert!(state.angular_velocity.is_finite());
}

#[test]
fn the_physics_api_refuses_a_non_finite_contact_point() {
    let mut physics = ShipPhysics::new(ShipPhysicsConfig::default());
    physics.apply_impulse(
        Vec3f::new(1_000_000.0, 0.0, 0.0),
        Vec3f::new(f32::NAN, 0.0, 0.0),
    );
    let state = physics.get_state();
    assert_eq!(state.velocity, Vec3f::ZERO);
    assert!(
        state.angular_velocity.is_finite(),
        "a bad contact point poisoned the state: {:?}",
        state.angular_velocity
    );
}
