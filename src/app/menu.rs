//! The menu's side effects: the command handler, settings persistence and the
//! key vocabulary the interface understands.

use rfs_client::net::{NetBridge, DEFAULT_SERVER_ADDR};
use rfs_client::render::game_loop::SceneRig;
use rfs_client::render::ui::{MenuCommand, MenuKey, MenuScreen};
use rfs_client::render::Renderer;
use rfs_core::entity::EntityId;
use rfs_core::packet::ServerCommand;
use winit::keyboard::{Key, NamedKey};

use super::commands::{configured_servers, start_net_bridge};

/// Where the client's settings live: next to the server's own config
/// convention, in the working directory.
pub(super) const SETTINGS_PATH: &str = "rfs_client_settings.json";

/// The settings slider's `0..=1` maps to a multiplier on the authored waves.
pub(super) const WAVE_HEIGHT_SCALE: f32 = 1.5;

/// Translate the keys a menu understands into the interface's key vocabulary.
/// Escape is `Escape` here; the caller only asks while a menu is open, because
/// in play Escape pauses instead.
pub(super) fn key_to_menu_key(key: &Key) -> Option<MenuKey> {
    match key {
        Key::Named(NamedKey::ArrowUp) => Some(MenuKey::Up),
        Key::Named(NamedKey::ArrowDown) => Some(MenuKey::Down),
        Key::Named(NamedKey::ArrowLeft) => Some(MenuKey::Left),
        Key::Named(NamedKey::ArrowRight) => Some(MenuKey::Right),
        Key::Named(NamedKey::Enter) => Some(MenuKey::Enter),
        Key::Named(NamedKey::Space) => Some(MenuKey::Space),
        Key::Named(NamedKey::Escape) => Some(MenuKey::Escape),
        Key::Named(NamedKey::Tab) => Some(MenuKey::Tab),
        Key::Named(NamedKey::Backspace) => Some(MenuKey::Backspace),
        Key::Named(NamedKey::Delete) => Some(MenuKey::Delete),
        Key::Named(NamedKey::Home) => Some(MenuKey::Home),
        Key::Named(NamedKey::End) => Some(MenuKey::End),
        _ => None,
    }
}

/// Apply the effects that live outside the menu state machine. Returns
/// whether the application should quit.
pub(super) fn apply_menu_command(
    command: MenuCommand,
    rig: &mut SceneRig,
    menu_screen: &mut MenuScreen,
    net: &mut Option<NetBridge>,
    renderer: &mut Renderer,
) -> bool {
    match command {
        MenuCommand::WaveHeightChanged(value) => {
            if let Some(ocean) = rig.ocean.as_mut() {
                ocean
                    .ocean_mut()
                    .waves_mut()
                    .set_height_scale(value * WAVE_HEIGHT_SCALE);
            }
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        MenuCommand::Quit => true,
        MenuCommand::RefreshServers => {
            menu_screen.set_servers(configured_servers());
            println!(
                "[main] server browser refreshed: {} server(s)",
                menu_screen.servers().len()
            );
            false
        }
        MenuCommand::StartGame => {
            // The screen is already on the loading screen (the state machine
            // moved before returning the command). The selected browser row
            // is the destination; without one, fall back to `RFS_SERVER` so
            // a diagnostic path still reaches the local server.
            let selected = menu_screen.selected_server().cloned();
            let address = selected
                .as_ref()
                .map(|server| server.address.clone())
                .unwrap_or_else(|| {
                    std::env::var("RFS_SERVER").unwrap_or_else(|_| DEFAULT_SERVER_ADDR.to_string())
                });
            if let Some(server) = selected.as_ref() {
                menu_screen.set_loading_details(&server.map, &server.mode, &server.name);
            } else {
                menu_screen.set_loading_name(&address);
            }
            match start_net_bridge(&address) {
                Ok(bridge) => {
                    menu_screen.set_progress(0.10);
                    println!("[main] connecting to {address}...");
                    *net = Some(bridge);
                }
                Err(e) => {
                    // The failure dialog keeps the reason on screen and one
                    // way back to the browser.
                    // The row the attempt was for is not live: hide it from
                    // Internet, keep it as a record in the other tabs.
                    menu_screen.mark_selected_server_offline();
                    menu_screen.connect_failed(&format!("Cannot start: {e}"));
                    eprintln!("[main] {e}");
                }
            }
            false
        }
        MenuCommand::CancelConnect | MenuCommand::QuitToMenu => {
            // Leaving the session (or the attempt): stop the link. The
            // worker disconnects and joins before this returns.
            if let Some(bridge) = net.as_mut() {
                bridge.shutdown();
            }
            *net = None;
            false
        }
        MenuCommand::EnterStation(id) => {
            if let Some(bridge) = net.as_ref() {
                bridge.client().send_command(ServerCommand::EnterStation {
                    player: EntityId::nil(),
                    station: EntityId::new(id),
                });
            }
            false
        }
        // The bus table lives on the screen; the sound engine reads it from
        // there, so the command needs no effect of its own beyond surviving
        // the next launch.
        MenuCommand::GroupVolumeChanged(_group) => {
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        // The screen already speaks the new language; there is no settings
        // file to persist it into yet, so the owner only records the event.
        MenuCommand::LanguageChanged(locale) => {
            println!("[main] interface language: {:?}", locale);
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        // The screen owns the choice and the HUD is fed from it every frame,
        // so there is nothing to apply here; it is persisted like the rest.
        MenuCommand::CompassAnchorChanged(top) => {
            println!("[main] compass: {}", if top { "top" } else { "bottom" });
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        // The video tab's switches reach the passes that draw the frame: a
        // pass switched off records nothing and says why in the graph summary.
        MenuCommand::SetFxaaEnabled(enabled) => {
            if set_pass_enabled(renderer.render_graph_mut(), "fxaa", enabled) {
                println!(
                    "[main] fxaa {}",
                    if enabled { "enabled" } else { "disabled" }
                );
            }
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        MenuCommand::SetBloomEnabled(enabled) => {
            if set_pass_enabled(renderer.render_graph_mut(), "postprocess_bloom", enabled) {
                println!(
                    "[main] bloom {}",
                    if enabled { "enabled" } else { "disabled" }
                );
            }
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        MenuCommand::ThemeChanged(theme) => {
            println!("[main] interface theme: {theme:?}");
            save_settings(menu_screen, std::path::Path::new(SETTINGS_PATH));
            false
        }
        MenuCommand::Resume | MenuCommand::OpenSettings | MenuCommand::Back => false,
    }
}

/// Switch one graph pass on or off. Returns whether the pass exists.
///
/// Split from the menu handling so the "the switch reaches the pass" half is
/// testable without a GPU: the menu's own half is covered by the screen's
/// tests, and this is the seam between them.
pub(super) fn set_pass_enabled(
    graph: &mut rfs_client::render::RenderGraph,
    name: &str,
    enabled: bool,
) -> bool {
    match graph.get_pass_mut(name) {
        Some(pass) => {
            pass.set_enabled(enabled);
            true
        }
        None => false,
    }
}

/// Load the player's settings file over the screen's defaults.
///
/// A missing file is the first run, not an error. A broken one is reported
/// and skipped: a corrupt settings file must not stop the game.
pub(super) fn load_settings(menu: &mut MenuScreen, path: &std::path::Path) {
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    // A UTF-8 BOM is what several Windows editors put in front of a JSON file;
    // serde_json refuses it. It is not content, so it is stripped, not
    // reported.
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    match serde_json::from_str::<rfs_client::render::ui::SettingsSnapshot>(text) {
        Ok(snapshot) => {
            menu.apply_settings(&snapshot);
            println!("[main] settings loaded from {}", path.display());
        }
        Err(e) => eprintln!(
            "[main] {} is not usable ({e}); defaults kept",
            path.display()
        ),
    }
}

/// Persist the screen's settings. A failure is reported, never fatal.
pub(super) fn save_settings(menu: &MenuScreen, path: &std::path::Path) {
    match serde_json::to_string_pretty(&menu.settings_snapshot()) {
        Ok(text) => {
            if let Err(e) = std::fs::write(path, text) {
                eprintln!("[main] cannot write {}: {e}", path.display());
            }
        }
        Err(e) => eprintln!("[main] cannot encode the settings: {e}"),
    }
}

#[cfg(test)]
mod settings_switches_tests {
    use super::*;
    use rfs_client::audio::AudioGroup;
    use rfs_client::render::graph::node::RenderPassNode;
    use rfs_client::render::passes::FxaaPass;
    use rfs_client::render::ui::{Locale, SettingsSnapshot};

    /// The video tab's switches reach the passes that draw the frame.
    #[test]
    fn the_video_switches_reach_the_pass() {
        let mut graph = rfs_client::render::RenderGraph::new();
        graph.add_pass(RenderPassNode::new("fxaa", Box::new(FxaaPass::new())));
        graph.add_pass(RenderPassNode::new(
            "postprocess_bloom",
            Box::new(rfs_client::render::passes::PostProcessBloomPass::new()),
        ));

        assert!(set_pass_enabled(&mut graph, "fxaa", false));
        assert!(!graph.get_pass_mut("fxaa").expect("fxaa").enabled);
        assert!(set_pass_enabled(&mut graph, "fxaa", true));
        assert!(graph.get_pass_mut("fxaa").expect("fxaa").enabled);
        assert!(set_pass_enabled(&mut graph, "postprocess_bloom", false));
        assert!(
            !graph
                .get_pass_mut("postprocess_bloom")
                .expect("bloom")
                .enabled
        );

        // A pass that is not in this frame is an honest `false`, not a panic.
        assert!(!set_pass_enabled(&mut graph, "no_such_pass", true));
    }

    /// The settings really survive a file: written, read back, fields
    /// restored, and a BOM (what several Windows editors add) tolerated.
    #[test]
    fn settings_survive_a_file_round_trip() {
        let dir = std::env::temp_dir().join(format!("rfs-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("settings.json");

        let mut screen = MenuScreen::new();
        screen.apply_settings(&SettingsSnapshot {
            locale: Locale::Russian,
            wave_height: 0.9,
            fxaa_enabled: false,
            bloom_enabled: false,
            compass_at_top: true,
            volumes: vec![("master".into(), 0.5)],
            // The snapshot grows with the UI; the fields this test does not
            // pin keep their defaults instead of breaking the build.
            ..SettingsSnapshot::default()
        });
        save_settings(&screen, &path);

        let mut loaded = MenuScreen::new();
        load_settings(&mut loaded, &path);
        assert_eq!(loaded.locale(), Locale::Russian);
        assert!((loaded.wave_height() - 0.9).abs() < 1e-6);
        assert!(loaded.compass_at_top());
        assert!(!loaded.fxaa_enabled());
        assert!((loaded.mixer().settings(AudioGroup::Master).volume() - 0.5).abs() < 1e-6);

        // The same file with a UTF-8 BOM still loads.
        let text = std::fs::read_to_string(&path).expect("read back");
        std::fs::write(&path, format!("\u{feff}{text}")).expect("write with BOM");
        let mut bom_loaded = MenuScreen::new();
        load_settings(&mut bom_loaded, &path);
        assert_eq!(
            bom_loaded.locale(),
            Locale::Russian,
            "the BOM broke the load"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
