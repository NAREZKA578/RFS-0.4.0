//! The server session: the bridge's events, the world takeover and the
//! stand-down when the link ends.
//!
//! The bridge runs on its own thread; this module only reacts to what it
//! reports and to the snapshots it coalesces.

use std::time::Instant;

use glam::Vec3;
use rfs_client::audio::sounds_for_event;
use rfs_client::net::NetUpdate;
use rfs_client::net_world::SERVER_WAKE_RADIUS;
use rfs_client::render::game_loop::mirror_camera;

use super::particles::{particle_burst_for_event, IMPACT_EMITTER};
use super::scene::{
    place_camera_at_anchor, set_showcase_ship_scale, set_water_wake_radius,
    stand_down_server_world, ANCHOR_CAMERA_PITCH,
};
use super::state::App;

/// Drain the bridge once per frame: events, chat, sound and particle bursts,
/// the first snapshot (the takeover), and the stand-down when it is gone.
pub(super) fn poll(app: &mut App) {
    let App {
        renderer,
        rig,
        menu_screen,
        controller,
        world_view,
        net_bridge,
        audio,
        particle_system,
        last_input_tick,
        last_input_sent_at,
        world_taken_over,
        camera_intro_done,
        ..
    } = app;

    // The server bridge first: its events decide whether the
    // connecting panel becomes the game, an error line, or a
    // lost-connection panel. Polled before the UI sync, so a
    // screen change renders on this very frame.
    let mut retire_bridge = false;
    if let Some(bridge) = net_bridge.as_mut() {
        for update in bridge.poll() {
            match update {
                NetUpdate::Connected { server_tick } => {
                    // Not into the game yet: the loading
                    // screen stays until the world arrives
                    // (the reference flow — connect, load the
                    // map, then drop in). The bar's stage
                    // moves; the next stage is a snapshot.
                    menu_screen.set_status_line("SERVER ACCEPTED — LOADING WORLD...");
                    menu_screen.set_progress(0.55);
                    *last_input_tick = 0;
                    *last_input_sent_at = Instant::now();
                    println!("[main] server accepted us, world tick {server_tick}");
                }
                NetUpdate::Failed(reason) => {
                    // The failure dialog replaces the
                    // takeover; Return goes back to the
                    // browser.
                    // The row the attempt was for is not
                    // live: hide it from Internet, keep it
                    // as a record in the other tabs.
                    menu_screen.mark_selected_server_offline();
                    menu_screen.connect_failed(&format!("Could not connect: {reason}"));
                    eprintln!("[main] connect failed: {reason}");
                    retire_bridge = true;
                }
                NetUpdate::Lost(reason) => {
                    // A live link died. The failure dialog
                    // reopens wherever we were (in play or in
                    // pause) with the reason, and Return
                    // goes back to the browser.
                    menu_screen.connection_lost(&format!("Connection lost: {reason}"));
                    eprintln!("[main] connection lost: {reason}");
                    retire_bridge = true;
                }
                NetUpdate::CommandResult {
                    command_id,
                    success,
                    error,
                } => {
                    // A refused command used to vanish here;
                    // its reason is the only thing the UI
                    // can tell the player.
                    if let Some(line) =
                        rfs_client::net::command_failure_line(command_id, success, error.as_deref())
                    {
                        eprintln!("[main] {line}");
                        menu_screen.push_chat_log(format!("[SERVER] {line}"));
                    }
                }
                NetUpdate::Announcement(text) => {
                    println!("[server] {text}");
                }
            }
        }
        // Chat and announcements also go to the on-screen log:
        // the console line is for the operator, the overlay is
        // for the player.
        for line in bridge.take_chat_lines() {
            menu_screen.push_chat_log(line);
        }
        // The same events feed the mixer and the particle
        // bursts: a hit is heard and seen where it happened.
        for event in bridge.take_game_events() {
            for spec in sounds_for_event(&event) {
                audio.play(spec);
            }
            if let Some((position, count)) = particle_burst_for_event(&event) {
                if let Some(system) = particle_system.as_ref() {
                    if let Ok(mut system) = system.lock() {
                        if let Some(emitter) = system.get_emitter_mut(IMPACT_EMITTER) {
                            emitter.set_position(position);
                            emitter.burst(count);
                        }
                    }
                }
            }
        }
        // The world arrives through the coalesced slot, not
        // the event queue. The first snapshot is what the
        // loading screen has been waiting for — and this is
        // also where connecting finally becomes visible:
        // the snapshot's entities are mapped into the scene
        // pool, the showcase ship stands down, the sea gets
        // a server-scale wake collar, and the camera moves
        // to our hull. (`connect_succeeded` only acts from
        // Connecting.)
        if !retire_bridge && bridge.is_connected() {
            if let Some(state) = bridge.take_latest_state() {
                // Our identity on the wire: the server
                // echoes the ConnectAccept id in every
                // player's `player_id`. That — not the
                // display name, which the server shares
                // among connections — binds the camera
                // anchor to our own hull.
                if let Some(view) = world_view.as_mut() {
                    if let Some(id) = bridge.client().connection_id() {
                        view.set_connection_id(id);
                    }
                }
                let applied = match (
                    world_view.as_mut(),
                    rig.ocean.as_ref().map(|ocean| ocean.ocean()),
                ) {
                    (Some(view), Some(ocean)) => {
                        view.apply(&state, ocean);
                        view.sync(&mut rig.scene);
                        true
                    }
                    (Some(_), None) => {
                        // No sea, no client-space mapping to
                        // draw against; the log already said
                        // the ocean failed to build.
                        false
                    }
                    (None, _) => false,
                };
                if applied {
                    *world_taken_over = true;
                    menu_screen.connect_succeeded();
                    // The camera frames our hull exactly
                    // once — the intro — and then rides it:
                    // every applied snapshot re-anchors the
                    // camera to the hull's newest drawn
                    // position, because the hull sails and a
                    // one-shot teleport would leave it
                    // watching an empty patch of sea while
                    // the ship runs away in the picture.
                    let extent = renderer.presentation_extent();
                    let aspect = extent.width as f32 / extent.height.max(1) as f32;
                    if !*camera_intro_done {
                        if let Some(anchor) = world_view.as_ref().and_then(|view| view.anchor()) {
                            let position = place_camera_at_anchor(
                                controller,
                                anchor,
                                0.0,
                                ANCHOR_CAMERA_PITCH,
                                aspect,
                            );
                            controller.yaw = 0.0;
                            controller.pitch = ANCHOR_CAMERA_PITCH;
                            *camera_intro_done = true;
                            println!("[main] server world took over: camera -> {position:?}");
                        }
                    } else if let Some(anchor) = world_view.as_ref().and_then(|view| view.anchor())
                    {
                        // The ride: the offset stays fixed in
                        // world axes, so the camera trails the
                        // hull at the same distance and heading
                        // no matter how far it sails. The
                        // player's look angles are preserved —
                        // the view turns where they look, from
                        // a position that follows the hull.
                        // (`RFS_CAMERA_LOCK` zeroes the angles
                        // every frame on its own.)
                        let yaw = controller.yaw;
                        let pitch = controller.pitch;
                        place_camera_at_anchor(controller, anchor, yaw, pitch, aspect);
                    }
                    // The showcase ship stands down: the
                    // server's hulls own the picture now.
                    // Buoyancy owns position and rotation,
                    // so collapsing the scale is the whole
                    // hide; the base scale restores it.
                    set_showcase_ship_scale(rig, Vec3::ZERO);
                    // A hull at server scale churns a wider
                    // collar than the showcase model. The
                    // water shader reads the radius from the
                    // material's wake uniform.
                    set_water_wake_radius(rig, SERVER_WAKE_RADIUS);
                }
            }
        }
    }
    if retire_bridge {
        if let Some(bridge) = net_bridge.as_mut() {
            bridge.shutdown();
        }
        *net_bridge = None;
    }
    // The session is over, however it ended — Cancel, Quit
    // to Menu, a failed attempt, a lost link. If the server
    // world had taken the picture over, it stands down now:
    // the pool parks, the showcase ship's scale comes back
    // (buoyancy kept position and rotation correct all
    // along), and the wake collar returns to the showcase
    // hull's own.
    if *world_taken_over && net_bridge.is_none() {
        stand_down_server_world(world_view, rig);
        // The showcase scene and its camera are one picture:
        // restoring the ship at the origin while leaving the
        // camera at the server anchor would put the menu in
        // front of empty sea. Rebuild the start pose for the
        // current aspect, exactly as the first frame did.
        let extent = renderer.presentation_extent();
        let aspect = extent.width as f32 / extent.height.max(1) as f32;
        *controller.camera_mut() = Box::new(mirror_camera(
            rfs_client::render::game_loop::camera_start(),
            0.0,
            0.0,
            aspect,
        ));
        controller.yaw = 0.0;
        controller.pitch = 0.0;
        *world_taken_over = false;
        *camera_intro_done = false;
        println!("[main] server world stood down: the showcase scene is back");
    }
}
