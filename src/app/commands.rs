//! The server link and the commands the player can ask it for: connecting,
//! the browser's server list, station controls, chat and votes.

use rfs_client::net::{resolve_server_addr, NetBridge, NetBridgeConfig, DEFAULT_SERVER_ADDR};
use rfs_client::net_world::ServerWorldView;
use rfs_client::render::ui::ServerEntry;
use rfs_core::entity::EntityId;
use rfs_core::packet::{ChatChannel, ServerCommand, StationAction};
use winit::keyboard::{KeyCode, PhysicalKey};

/// Build the server-link configuration from the environment and start it.
///
/// `RFS_SERVER` (`host:port`, default 127.0.0.1:7777), `RFS_PLAYER`,
/// `RFS_TOKEN` (empty or unset is the unsigned dialect; the shipped
/// `server_config.json` runs unsigned, and a keyed server wants the same
/// secret here — see `server_src/README.md`).
pub(super) fn start_net_bridge(address: &str) -> Result<NetBridge, String> {
    let server_addr = resolve_server_addr(address)?;
    let config = NetBridgeConfig {
        server_addr,
        player_name: std::env::var("RFS_PLAYER").unwrap_or_else(|_| "Player".to_string()),
        auth_token: std::env::var("RFS_TOKEN")
            .ok()
            .map(|token| token.trim().to_string())
            .filter(|token| !token.is_empty()),
    };
    NetBridge::start(config)
}

/// Build the browser's server list from the environment.
///
/// There is no master-server query in this project: the client has exactly
/// the server it was told about. The display fields are optional and fall
/// back to the project's own names, so `RFS_SERVER` alone still produces a
/// complete, honest row.
pub(super) fn configured_servers() -> Vec<ServerEntry> {
    let address = std::env::var("RFS_SERVER").unwrap_or_else(|_| DEFAULT_SERVER_ADDR.to_string());
    let mut entry = ServerEntry::new(&address);
    if let Ok(name) = std::env::var("RFS_SERVER_NAME") {
        if !name.trim().is_empty() {
            entry = entry.with_name(name.trim());
        }
    }
    if let Ok(map) = std::env::var("RFS_MAP") {
        if !map.trim().is_empty() {
            entry = entry.with_map(map.trim());
        }
    }
    if let Ok(mode) = std::env::var("RFS_GAMEMODE") {
        if !mode.trim().is_empty() {
            entry = entry.with_mode(mode.trim());
        }
    }
    let players = std::env::var("RFS_SERVER_PLAYERS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0);
    let max_players = std::env::var("RFS_SERVER_MAX_PLAYERS")
        .ok()
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(64);
    let ping = std::env::var("RFS_SERVER_PING")
        .ok()
        .and_then(|value| value.parse::<u32>().ok());
    entry = entry.with_players(players, max_players).with_ping(ping);
    // A configured address is not a running server: ask it. No answer means
    // the row is marked offline, and the Internet tab stops claiming it.
    let token = std::env::var("RFS_TOKEN")
        .ok()
        .map(|token| token.trim().to_string())
        .filter(|token| !token.is_empty());
    if let Ok(addr) = resolve_server_addr(&address) {
        let alive =
            rfs_net::probe::probe_server(addr, token.as_deref(), rfs_net::probe::PROBE_TIMEOUT)
                .is_some();
        entry = entry.with_offline(!alive);
        println!(
            "[main] server probe {address}: {}",
            if alive {
                "answered"
            } else {
                "no answer; marked offline"
            }
        );
    }
    vec![entry]
}

/// The station action a key press asks for, if any.
///
/// One-shot by design: the caller stores the answer and sends it with exactly
/// one input packet. `value` is only meaningful for `SetAmmoType`, where it
/// names the shell (the station validates it again on the server).
pub(super) fn station_action_for_key(key: PhysicalKey) -> Option<(StationAction, f32)> {
    let PhysicalKey::Code(code) = key else {
        return None;
    };
    match code {
        KeyCode::KeyF => Some((StationAction::Fire, 0.0)),
        KeyCode::KeyR => Some((StationAction::Reload, 0.0)),
        KeyCode::KeyP => Some((StationAction::PumpWater, 0.0)),
        KeyCode::KeyX => Some((StationAction::ExtinguishFire, 0.0)),
        KeyCode::KeyB => Some((StationAction::SealBulkhead, 0.0)),
        KeyCode::KeyN => Some((StationAction::OpenBulkhead, 0.0)),
        // The server clamps the amount to its per-action ceiling anyway; ask
        // for the ceiling so one key press is one useful repair.
        KeyCode::KeyY => Some((StationAction::Repair, 25.0)),
        KeyCode::Digit1 => Some((StationAction::SetAmmoType, 0.0)),
        KeyCode::Digit2 => Some((StationAction::SetAmmoType, 1.0)),
        KeyCode::Digit3 => Some((StationAction::SetAmmoType, 2.0)),
        KeyCode::Digit4 => Some((StationAction::SetAmmoType, 3.0)),
        KeyCode::Digit5 => Some((StationAction::SetAmmoType, 4.0)),
        KeyCode::Digit6 => Some((StationAction::SetAmmoType, 5.0)),
        KeyCode::Digit7 => Some((StationAction::SetAmmoType, 6.0)),
        _ => None,
    }
}

/// Send one typed line: plain text is chat, `/vote <connection>` is a kick
/// vote against the player behind that connection id.
pub(super) fn send_chat_line(
    bridge: Option<&NetBridge>,
    view: Option<&ServerWorldView>,
    line: &str,
) {
    let Some(bridge) = bridge else {
        return;
    };
    let Some(command) = chat_command(line, |connection| {
        view.and_then(|view| view.player_entity(connection))
    }) else {
        return;
    };
    bridge.client().send_command(command);
}

/// The command one typed line means.
///
/// `resolve` maps a connection id to a player entity; `None` means that
/// player is not in view, and then the vote is not sent at all rather than
/// sent against a guessed entity.
pub(super) fn chat_command(
    line: &str,
    resolve: impl Fn(u32) -> Option<u64>,
) -> Option<ServerCommand> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    if let Some(target) = line.strip_prefix("/vote ") {
        let connection = target.trim().parse::<u32>().ok()?;
        let entity = resolve(connection)?;
        return Some(ServerCommand::VoteKick {
            initiator: EntityId::nil(),
            target: EntityId::new(entity),
        });
    }
    Some(ServerCommand::ChatMessage {
        player: EntityId::nil(),
        message: line.to_string(),
        channel: ChatChannel::All,
    })
}

#[cfg(test)]
mod station_key_tests {
    use super::*;

    #[test]
    fn the_station_keys_are_one_shot_actions() {
        let key = |code| station_action_for_key(PhysicalKey::Code(code));
        assert_eq!(key(KeyCode::KeyF), Some((StationAction::Fire, 0.0)));
        assert_eq!(key(KeyCode::KeyR), Some((StationAction::Reload, 0.0)));
        assert_eq!(key(KeyCode::KeyP), Some((StationAction::PumpWater, 0.0)));
        assert_eq!(
            key(KeyCode::KeyX),
            Some((StationAction::ExtinguishFire, 0.0))
        );
        assert_eq!(key(KeyCode::KeyB), Some((StationAction::SealBulkhead, 0.0)));
        assert_eq!(key(KeyCode::KeyN), Some((StationAction::OpenBulkhead, 0.0)));
        assert_eq!(key(KeyCode::KeyY), Some((StationAction::Repair, 25.0)));
        // The ammo keys name the shell by its wire number.
        assert_eq!(
            key(KeyCode::Digit1),
            Some((StationAction::SetAmmoType, 0.0))
        );
        assert_eq!(
            key(KeyCode::Digit7),
            Some((StationAction::SetAmmoType, 6.0))
        );
        // Movement keys stay with the camera.
        assert_eq!(key(KeyCode::KeyW), None);
        // A key without a code maps to nothing.
        assert_eq!(
            station_action_for_key(PhysicalKey::Unidentified(
                winit::keyboard::NativeKeyCode::Unidentified
            )),
            None
        );
    }

    #[test]
    fn a_typed_line_becomes_a_chat_or_a_vote_command() {
        let resolve = |connection: u32| (connection == 7).then_some(1_000_007u64);
        match chat_command("  all hands  ", resolve) {
            Some(ServerCommand::ChatMessage {
                message,
                channel,
                player,
            }) => {
                assert_eq!(message, "all hands");
                assert_eq!(channel, ChatChannel::All);
                assert_eq!(player, EntityId::nil(), "the server names the author");
            }
            other => panic!("expected chat, got {other:?}"),
        }
        match chat_command("/vote 7", resolve) {
            Some(ServerCommand::VoteKick { target, initiator }) => {
                assert_eq!(target, EntityId::new(1_000_007));
                assert_eq!(initiator, EntityId::nil(), "the server names the voter");
            }
            other => panic!("expected a vote, got {other:?}"),
        }
        assert!(
            chat_command("/vote 8", resolve).is_none(),
            "an unknown target is not guessed"
        );
        assert!(chat_command("/vote banana", resolve).is_none());
        assert!(chat_command("   ", resolve).is_none());
    }
}
