//! The main loop's particle emitters and the server-event to burst mapping.

use glam::{Vec2, Vec3, Vec4};
use rfs_client::render::particles::{ParticleEmitter, ParticleEmitterConfig};
use rfs_client::render::EmitterShape;
use rfs_core::packet::GameEvent;

/// How many live particles the main loop's system can hold. Two emitters share
/// it: the wake's steady trail and the impact bursts; the system drops the
/// excess rather than reading past the buffer.
pub(super) const PARTICLE_CAPACITY: u32 = 2048;
/// The wake emitter's slot, and the impact emitter's, in the system.
pub(super) const WAKE_EMITTER: usize = 0;
pub(super) const IMPACT_EMITTER: usize = 1;

/// The wake: a steady spray where our hull meets the sea.
///
/// It emits only while the game owns the picture, and the emitter's position is
/// the hull's drawn waterline point every frame, so the trail cannot detach from
/// the ship. The colour is sea foam, the velocity mostly upward with a wide
/// horizontal spread, and gravity pulls the droplets back.
pub(super) fn wake_emitter() -> ParticleEmitter {
    ParticleEmitter::new(ParticleEmitterConfig {
        name: "wake".into(),
        max_particles: 512,
        emission_rate: 24.0,
        particle_lifetime: 1.2,
        particle_lifetime_variation: 0.4,
        particle_size: Vec2::new(0.5, 0.5),
        particle_size_variation: Vec2::new(0.2, 0.2),
        particle_color: Vec4::new(0.85, 0.92, 1.0, 0.8),
        particle_color_variation: Vec4::ZERO,
        particle_velocity: Vec3::new(0.0, 0.8, 0.0),
        particle_velocity_variation: Vec3::new(1.2, 0.5, 1.2),
        emitter_shape: EmitterShape::Sphere,
        emitter_size: Vec3::new(0.6, 0.2, 1.5),
        gravity: Vec3::new(0.0, -0.4, 0.0),
        drag: 1.2,
        ..Default::default()
    })
}

/// The impact: a short-lived burst at a hit, a ram or a sinking hull.
///
/// `emission_rate` is zero on purpose: this emitter is a delivery point for
/// [`ParticleEmitter::burst`], not a fountain, so it makes particles only when
/// a server event asks it to.
pub(super) fn impact_emitter() -> ParticleEmitter {
    ParticleEmitter::new(ParticleEmitterConfig {
        name: "impact".into(),
        max_particles: 512,
        emission_rate: 0.0,
        particle_lifetime: 0.8,
        particle_lifetime_variation: 0.3,
        particle_size: Vec2::new(0.35, 0.35),
        particle_size_variation: Vec2::new(0.15, 0.15),
        particle_color: Vec4::new(1.0, 0.55, 0.2, 1.0),
        particle_color_variation: Vec4::ZERO,
        particle_velocity: Vec3::ZERO,
        particle_velocity_variation: Vec3::new(4.0, 3.0, 4.0),
        emitter_shape: EmitterShape::Sphere,
        emitter_size: Vec3::new(0.3, 0.3, 0.3),
        gravity: Vec3::new(0.0, -2.0, 0.0),
        drag: 0.8,
        ..Default::default()
    })
}

/// The burst one server event asks for: where, and how many particles.
///
/// `None` means the event has no place or no impact (chat, a station change):
/// guessing a position for it would put smoke somewhere nothing happened.
pub(super) fn particle_burst_for_event(event: &GameEvent) -> Option<(Vec3, u32)> {
    let point = |p: rfs_core::math::Vec3f| Vec3::new(p.x, p.y, p.z);
    match event {
        GameEvent::ShipHit {
            position, damage, ..
        } => Some((
            point(*position),
            16 + (*damage * 0.1).clamp(0.0, 32.0) as u32,
        )),
        GameEvent::ShipRam {
            position, damage, ..
        } => Some((
            point(*position),
            24 + (*damage * 0.1).clamp(0.0, 32.0) as u32,
        )),
        GameEvent::ShipSunk { position, .. } => Some((point(*position), 48)),
        GameEvent::ProjectileFired { position, .. } => Some((point(*position), 5)),
        GameEvent::ProjectileImpact { position, .. } => Some((point(*position), 14)),
        _ => None,
    }
}

#[cfg(test)]
mod particle_event_tests {
    use super::*;
    use rfs_core::entity::EntityId;
    use rfs_core::math::Vec3f;
    use rfs_core::packet::ChatChannel;

    #[test]
    fn a_hull_hit_bursts_at_the_impact_and_grows_with_damage() {
        let event = GameEvent::ShipHit {
            target: EntityId::new(10),
            projectile: EntityId::new(20),
            position: Vec3f::new(1.0, 2.0, 3.0),
            normal: Vec3f::UP,
            damage: 500.0,
            penetration: 0.0,
            hit_compartment: None,
        };
        let (position, count) = particle_burst_for_event(&event).expect("a hit bursts");
        assert_eq!(position, Vec3::new(1.0, 2.0, 3.0));
        assert!(count > 16, "damage must add particles: {count}");
    }

    #[test]
    fn a_chat_line_makes_no_particles() {
        let event = GameEvent::ChatReceived {
            player: EntityId::new(1),
            message: "all hands".into(),
            channel: ChatChannel::All,
        };
        assert_eq!(particle_burst_for_event(&event), None);
    }
}
