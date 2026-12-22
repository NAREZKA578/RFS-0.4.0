//! What the game's events sound like.
//!
//! The mapping is exhaustive on purpose: a new `GameEvent` variant cannot be
//! added without deciding whether it is heard, and the compiler is the one
//! asking.

use glam::Vec3;
use rfs_core::packet::{ChatChannel, GameEvent};

use super::engine::SoundId;
use super::{AudioGroup, SoundSpec};

/// The sound ids the default bank names.
///
/// Constants rather than a registry: the bank and this mapping are the only
/// two things that must agree, and a number nobody reuses is the whole
/// contract between them.
pub mod ids {
    use super::SoundId;

    pub const SHIP_HIT: SoundId = 1;
    pub const SHIP_SUNK: SoundId = 2;
    pub const FIRE_STARTED: SoundId = 3;
    pub const FIRE_OUT: SoundId = 4;
    pub const PROJECTILE_FIRED: SoundId = 5;
    pub const PROJECTILE_IMPACT: SoundId = 6;
    pub const STATION_TAKEN: SoundId = 7;
    pub const STATION_LEFT: SoundId = 8;
    pub const PLAYER_DIED: SoundId = 9;
    pub const ANNOUNCEMENT: SoundId = 10;
    pub const CHAT: SoundId = 11;
    pub const RAM: SoundId = 12;
    pub const SINKING: SoundId = 13;
    pub const WATER: SoundId = 14;
    pub const PLAYER_SPAWNED: SoundId = 15;
}

/// The sounds one server event makes.
///
/// A list, not one sound: today every arm names one, but a hit that later
/// grows a splash or a hull groan must not change the callers' shape.
pub fn sounds_for_event(event: &GameEvent) -> Vec<SoundSpec> {
    match event {
        // Positional events name a place, so the spatialiser has something
        // to do; the rest are heard from the player's own post.
        GameEvent::ShipHit {
            position, damage, ..
        } => vec![SoundSpec::new(ids::SHIP_HIT, AudioGroup::Weapons)
            .at(Vec3::from(*position))
            .with_gain((0.4 + damage / 250.0).clamp(0.4, 1.0))
            .with_priority(8)],
        GameEvent::ShipSunk { position, .. } => {
            vec![SoundSpec::new(ids::SHIP_SUNK, AudioGroup::Weapons)
                .at(Vec3::from(*position))
                .with_priority(9)]
        }
        GameEvent::ShipRam { position, .. } => vec![SoundSpec::new(ids::RAM, AudioGroup::Weapons)
            .at(Vec3::from(*position))
            .with_priority(8)],
        GameEvent::ProjectileFired { position, .. } => {
            vec![SoundSpec::new(ids::PROJECTILE_FIRED, AudioGroup::Weapons)
                .at(Vec3::from(*position))]
        }
        GameEvent::ProjectileImpact { position, .. } => {
            vec![SoundSpec::new(ids::PROJECTILE_IMPACT, AudioGroup::Weapons)
                .at(Vec3::from(*position))]
        }
        // The crossing is a world fact, not a place: the crew hears it.
        GameEvent::ShipSinkingStarted { .. } => {
            vec![SoundSpec::new(ids::SINKING, AudioGroup::Water).with_priority(7)]
        }
        GameEvent::FireStarted { .. } => vec![SoundSpec::new(ids::FIRE_STARTED, AudioGroup::Sfx)],
        GameEvent::FireExtinguished { .. } => {
            vec![SoundSpec::new(ids::FIRE_OUT, AudioGroup::Sfx)]
        }
        GameEvent::CompartmentFlooded { .. }
        | GameEvent::CompartmentSealed { .. }
        | GameEvent::CompartmentBreached { .. }
        | GameEvent::BulkheadStateChanged { .. }
        | GameEvent::PumpStateChanged { .. } => vec![SoundSpec::new(ids::WATER, AudioGroup::Water)],
        GameEvent::StationOccupied { .. } => {
            vec![SoundSpec::new(ids::STATION_TAKEN, AudioGroup::Ui)]
        }
        GameEvent::StationVacated { .. } => {
            vec![SoundSpec::new(ids::STATION_LEFT, AudioGroup::Ui)]
        }
        GameEvent::PlayerSpawned { .. } => {
            vec![SoundSpec::new(ids::PLAYER_SPAWNED, AudioGroup::Ui)]
        }
        GameEvent::PlayerDied { .. } => {
            vec![SoundSpec::new(ids::PLAYER_DIED, AudioGroup::Voice).with_priority(6)]
        }
        // The operator's words are for everyone, and they interrupt.
        GameEvent::Announcement { .. } => {
            vec![SoundSpec::new(ids::ANNOUNCEMENT, AudioGroup::Chat).with_priority(7)]
        }
        GameEvent::ChatReceived { channel, .. } => {
            // Team traffic is voice-like; everything else is chat.
            let group = if matches!(channel, ChatChannel::Team) {
                AudioGroup::Voice
            } else {
                AudioGroup::Chat
            };
            vec![SoundSpec::new(ids::CHAT, group)]
        }
        // Read on the scoreboard, not heard.
        GameEvent::TeamScoreChanged { .. } | GameEvent::MatchStateChanged { .. } => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::Vec3;

    #[test]
    fn a_hit_names_the_weapons_bus_at_its_position() {
        let position = Vec3::new(3.0, 1.0, -7.0);
        let sounds = sounds_for_event(&GameEvent::ShipHit {
            target: rfs_core::entity::EntityId::new(1),
            projectile: rfs_core::entity::EntityId::new(2),
            position: rfs_core::math::Vec3f::new(position.x, position.y, position.z),
            normal: rfs_core::math::Vec3f::ZERO,
            damage: 250.0,
            penetration: 1.0,
            hit_compartment: None,
        });
        assert_eq!(sounds.len(), 1);
        assert_eq!(sounds[0].group, AudioGroup::Weapons);
        assert_eq!(sounds[0].position, Some(position));
        assert_eq!(sounds[0].gain, 1.0, "a big hit is capped at full scale");
    }

    #[test]
    fn match_and_team_state_is_silent() {
        assert!(sounds_for_event(&GameEvent::TeamScoreChanged { team: 0, score: 3 }).is_empty());
        assert!(sounds_for_event(&GameEvent::MatchStateChanged {
            state: rfs_core::packet::MatchState::InProgress
        })
        .is_empty());
    }

    #[test]
    fn the_operators_announcement_is_unpositioned_and_interrupts() {
        let sounds = sounds_for_event(&GameEvent::Announcement {
            text: "server stops in 10 s".into(),
        });
        assert_eq!(sounds.len(), 1);
        assert_eq!(sounds[0].group, AudioGroup::Chat);
        assert_eq!(sounds[0].position, None);
        assert!(sounds[0].priority > 0);
    }

    #[test]
    fn chat_routes_team_traffic_to_voice() {
        let author = rfs_core::entity::EntityId::new(7);
        let all = sounds_for_event(&GameEvent::ChatReceived {
            player: author,
            message: "hello".into(),
            channel: ChatChannel::All,
        });
        assert_eq!(all[0].group, AudioGroup::Chat);
        let team = sounds_for_event(&GameEvent::ChatReceived {
            player: author,
            message: "hello".into(),
            channel: ChatChannel::Team,
        });
        assert_eq!(team[0].group, AudioGroup::Voice);
    }
}
