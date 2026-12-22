//! One frame: UI sync, camera and audio, the input packet, the sea and the
//! scene mirror, every pass's uniforms, then the draw.

use std::time::Instant;

use glam::{Mat4, Quat, Vec3};
use rfs_client::audio::{AudioGroup, Listener};
use rfs_client::net::{input_packet_due, input_packet_with_station, INPUT_HEARTBEAT_INTERVAL};
use rfs_client::render::passes::geometry::GeometryPass;
use rfs_client::render::passes::ClusterPass;
use rfs_client::render::passes::{
    ForwardPass, MirrorPass, ParticlePass, ShadowPass, TransparentPass, WaterPass,
};
use rfs_client::render::ui::{MenuInput, Screen, StationRow};
use rfs_core::packet::StationInteraction;
use winit::event_loop::EventLoopWindowTarget;

use super::menu::apply_menu_command;
use super::scene::feed_hud;
use super::state::App;
use rfs_core::entity::EntityId;

pub(super) fn about_to_wait(app: &mut App, control_flow: &EventLoopWindowTarget<()>) {
    super::session::poll(app);
    super::stats::resize_before_draw(app);
    draw_frame(app, control_flow);
    super::stats::report(app);
    if let Some(limit) = app.frame_limit {
        if app.frames_done >= limit {
            control_flow.exit();
        }
    }
    super::stats::resize_after_frame(app, control_flow);
}

/// The frame autoplay presses Play on: late enough that the first frame
/// is drawn and the menu is settled.
const AUTOPLAY_AT_FRAME: u32 = 5;

fn draw_frame(app: &mut App, control_flow: &EventLoopWindowTarget<()>) {
    let App {
        window,
        renderer,
        rig,
        menu_screen,
        ui_model,
        controller,
        world_view,
        net_bridge,
        audio,
        audio_block,
        ship_id,
        camera_id,
        sun_id,
        geometry_state,
        forward_state,
        mirror_state,
        water_state,
        transparent_state,
        shadow_state,
        cluster_state,
        particle_system,
        particle_pass_state,
        frames_done,
        startup,
        startup_reported,
        last_frame_time,
        water_update_reported,
        last_input_tick,
        last_input_sent_at,
        pending_station_action,
        last_sent_forward,
        world_taken_over,
        camera_lock,
        left_dragging,
        last_cursor,
        mouse_captured,
        mouse_capture_unavailable,
        autoplay,
        autoplay_throttle,
        dump_scene_color_path,
        dump_presented_path,
        dump_frame,
        forward_mode,
        ..
    } = app;

    let frame_no = *frames_done + 1;
    // dt once per frame, before the minimised-window gate below: the audio
    // mixer must keep running when there is no swapchain to draw into.
    // Clamp it so a dragged or minimised window does not teleport the camera
    // when it comes back.
    let dt = last_frame_time
        .elapsed()
        .min(std::time::Duration::from_millis(100));
    *last_frame_time = Instant::now();
    // A minimised window has no swapchain: skip drawing until restored.
    let extent = renderer.presentation_extent();
    if extent.width != 0 && extent.height != 0 {
        // The panel is in physical pixels and the pass draws
        // in the same space, so one extent feeds both.
        menu_screen.set_screen_size(extent.width as f32, extent.height as f32);
        if menu_screen.picker_open() {
            // The rows are the snapshot's own station list, so
            // a post taken or destroyed while the picker is
            // open re-seats the highlight instead of offering
            // a stale choice.
            let rows: Vec<StationRow> = world_view
                .as_ref()
                .map(|view| {
                    view.our_stations()
                        .iter()
                        .map(|station| StationRow {
                            id: station.id,
                            label: format!(
                                "{:?} #{} · {}{}",
                                station.station_type,
                                station.id,
                                if station.occupied { "occupied" } else { "free" },
                                if station.operational {
                                    ""
                                } else {
                                    " · offline"
                                }
                            ),
                            enabled: station.operational && !station.occupied,
                        })
                        .collect()
                })
                .unwrap_or_default();
            menu_screen.set_station_rows(rows);
        }
        match ui_model.lock() {
            Ok(mut model) => {
                menu_screen.sync(&mut model);
                if let Some(view) = world_view.as_ref() {
                    feed_hud(&mut model.hud, view, menu_screen.compass_at_top());
                }
            }
            Err(poisoned) => menu_screen.sync(&mut poisoned.into_inner()),
        }

        // dt was computed before the gate: the controller is the single
        // camera writer, and the audio mixer below runs even without a
        // swapchain.
        // The loading tip and the menu's small clock. The
        // model was synced just above, so the rotation lands
        // on the next frame — one frame of lag is invisible
        // and keeps the sync path free of time.
        menu_screen.update(dt.as_secs_f32());
        // A connected client is a view of the server's sea, not
        // an independent clock. Until the link is up, the local
        // dt keeps the menu water alive.
        let server_wave_time = net_bridge
            .as_ref()
            .filter(|bridge| bridge.is_connected())
            .map(|bridge| bridge.client().server_time());
        // Stage III / 6.4: one authoritative roll per match.
        // Until it arrives the sea and the haze stay exactly
        // as they were before weather existed.
        let weather = net_bridge
            .as_ref()
            .filter(|bridge| bridge.is_connected())
            .and_then(|bridge| bridge.client().weather());
        controller.enabled = menu_screen.screen() == Screen::Playing;
        if !controller.enabled {
            *left_dragging = false;
        }

        // Grab the pointer only while the game owns the view:
        // menus need an ordinary cursor, play wants FPS look.
        // `has_focus` keeps a background window from stealing
        // the cursor; losing focus releases it in the handler.
        let wants_mouse = controller.enabled && !*camera_lock && window.has_focus();
        if wants_mouse && !*mouse_captured && !*mouse_capture_unavailable {
            match window.set_cursor_grab(winit::window::CursorGrabMode::Confined) {
                Ok(()) => {
                    *mouse_captured = true;
                    window.set_cursor_visible(false);
                    *last_cursor = None;
                    *left_dragging = false;
                }
                Err(e) => {
                    // Some platforms refuse confinement. The
                    // left-button drag below still works; say
                    // so once instead of retrying every frame.
                    *mouse_capture_unavailable = true;
                    eprintln!(
                        "[main] cursor capture unavailable ({e}); \
                         hold the left button to look"
                    );
                }
            }
        } else if !wants_mouse && *mouse_captured {
            *mouse_captured = false;
            let _ = window.set_cursor_grab(winit::window::CursorGrabMode::None);
            window.set_cursor_visible(true);
            *left_dragging = false;
            *last_cursor = None;
        }
        controller.update_with_mode(dt);
        if *camera_lock {
            controller.yaw = 0.0;
            controller.pitch = 0.0;
        }

        // The settings screen owns the bus table; the engine
        // consumes it. Copy only what changed.
        for group in AudioGroup::ALL {
            let settings = menu_screen.mixer().settings(group);
            if audio.mixer().settings(group) != settings {
                audio.mixer_mut().set_muted(group, settings.muted());
                audio.mixer_mut().set_volume(group, settings.volume());
            }
        }
        audio.set_listener(Listener {
            position: controller.camera().position(),
            forward: controller.camera().forward(),
            up: controller.camera().up(),
        });

        // Server input rides the observed tick: one packet
        // per server tick, the cadence the stress bots use.
        // A player holding no keys still sends the packet —
        // the server would otherwise time a silent one out.
        if menu_screen.screen() == Screen::Playing {
            if let Some(bridge) = net_bridge.as_ref() {
                if bridge.is_connected() {
                    let tick = (bridge.client().server_tick().0 & 0xFFFF_FFFF) as u32;
                    if input_packet_due(
                        tick,
                        *last_input_tick,
                        last_input_sent_at.elapsed(),
                        INPUT_HEARTBEAT_INTERVAL,
                    ) {
                        *last_input_tick = tick;
                        *last_input_sent_at = Instant::now();
                        let mut movement = controller.movement();
                        // The acceptance hook: a connected
                        // run with the throttle set holds
                        // ahead without a keyboard. It touches
                        // only the packet's forward axis —
                        // the camera stays wherever the run
                        // left it.
                        if *world_taken_over && *autoplay_throttle > 0.0 {
                            movement.forward = true;
                        }
                        // Bug №783: name the wire value where it
                        // is built; change-only, so a steady
                        // held-ahead run prints once.
                        let forward = if movement.forward { 1.0 } else { 0.0 }
                            + if movement.backward { -1.0 } else { 0.0 };
                        if (*last_sent_forward - forward).abs() > f32::EPSILON {
                            *last_sent_forward = forward;
                            println!("[main] frame {}: input forward {forward:+.1}", *frames_done);
                        }
                        // One-shot: consumed by this packet,
                        // and only when we actually hold a
                        // post to act at.
                        let station_interaction =
                            pending_station_action.take().and_then(|(action, value)| {
                                world_view.as_ref().and_then(|view| view.our_station()).map(
                                    |station| StationInteraction {
                                        station_id: EntityId::new(station),
                                        action,
                                        value,
                                    },
                                )
                            });
                        bridge.client().send_input(input_packet_with_station(
                            tick,
                            dt.as_secs_f32(),
                            &movement,
                            station_interaction,
                        ));
                    }
                }
            }
        }

        // The server world rides on: the sea's window slides
        // under our hull (so a connected client walking a
        // kilometre-scale world keeps the sea), and the pool
        // entities get their transforms rewritten — the
        // pass's per-frame matrix refresh carries them to the
        // GPU. This must run BEFORE `ocean.update`, which
        // uploads the grid from the centre it now has. The
        // showcase scene keeps the sea at the origin.
        if *world_taken_over {
            if let (Some(view), Some(ocean)) = (world_view.as_mut(), rig.ocean.as_mut()) {
                let focus = view
                    .anchor()
                    .unwrap_or_else(|| controller.camera().position());
                ocean.ocean_mut().recenter_toward(focus);
                view.sync(&mut rig.scene);
            }
        }

        // Start the frame before any upload: `begin_frame`
        // acquires the swapchain image, and the acquire waits
        // for this frame slot's fence (Баг №282). The
        // host-visible writes below (ocean, model matrices,
        // uniforms, particles) must not land while the
        // submission that last used this slot is still
        // reading them. `render_frame` records and presents
        // the rest; if it is skipped, `cancel_frame` drains
        // the acquire.
        let frame_begun = renderer.begin_frame(&mut rig.scene);

        // One clock, then one mesh upload. Stamping the server
        // time and advancing the local dt are mutually
        // exclusive, so the drawn surface cannot run ahead of
        // the hull's authoritative heave.
        if let Some(ocean) = rig.ocean.as_mut() {
            // Installing the same roll twice is a no-op; a new
            // one rebuilds the grid even inside one server tick.
            ocean.set_weather(weather);
            ocean.advance_or_stamp(dt, server_wave_time);
            if let Err(e) = ocean.update(renderer.device()) {
                if !*water_update_reported {
                    eprintln!("[main] ocean update failed: {e}");
                    *water_update_reported = true;
                }
            }
        }

        // The scene mirror, from the controller's state.
        let aspect = extent.width as f32 / extent.height.max(1) as f32;
        rfs_client::render::game_loop::sync_camera_mirror(
            &mut rig.scene,
            *camera_id,
            controller,
            aspect,
        );

        // Buoyancy: the hull follows the height and slope of
        // the water under it. Relative to the *base*
        // transform, never to the previous frame — adding a
        // displacement to the current position integrates it
        // into a drift that outruns the sea.
        // The hull's water point. `build_scene` bakes the model's centring
        // into its mesh, so this is where the ship is actually drawn - the
        // height and normal below are sampled in the same frame as the
        // picture, not at the model's authoring origin.
        let base = rig.ship_base_position;
        let authored_rotation = rig.ship_base_rotation;
        let (lift, tilt) = match rig.ocean.as_ref() {
            Some(ocean) => {
                let surface = ocean.ocean().height_at(base.x, base.z);
                let level = ocean.ocean().level();
                let normal = ocean.ocean().normal_at(base.x, base.z);
                let tilt = Quat::IDENTITY.slerp(Quat::from_rotation_arc(Vec3::Y, normal), 0.55);
                ((surface - level) * 0.85, tilt)
            }
            None => (0.0, Quat::IDENTITY),
        };
        if let Some(id) = *ship_id {
            for entity in rig.scene.entities_mut() {
                if entity.id() != id {
                    continue;
                }
                if let Some(transform) = entity.transform_mut() {
                    transform.set_position(base + Vec3::Y * lift);
                    transform.set_rotation(authored_rotation * tilt);
                }
            }
        }
        let moved = GeometryPass::update_models(geometry_state, &rig.scene);
        // Under forward+ geometry has no items at all: it draws
        // only the sky, and the lit scene is forward's.
        debug_assert!(
            moved > 0 || *forward_mode,
            "the scene's transforms did not reach the pass"
        );

        // View/projection straight from the controller's
        // camera, which resize already rebuilt for the new
        // aspect: one source of pixels-are-not-stretched.
        let view = controller.camera().view_matrix();
        let projection = controller.camera().projection_matrix();
        // Bug #802/#851/#854: feed per-frame inputs to graph-wired passes.
        // Cluster gets scene lights + camera uniforms; shadow gets model/light updates.
        let near_plane = 0.1f32;
        let far_plane = 1000.0f32;
        // The sun's matrix is one value: the shadow pass writes
        // the map with it and the forward pass reads the map
        // with it. Computing it twice is how the two drift.
        //
        // The scene light has to travel with the action. It is
        // positional (the clustering and the forward shader
        // attenuate by distance), so a fixed origin leaves a
        // match anchored kilometres away unlit. Placing it on
        // the shadow matrix's own light point keeps the lit
        // direction and the shadows agreeing.
        let light_dir = Vec3::new(-0.3, -1.0, -0.2).normalize();
        let target = controller.camera().position();
        let light_pos = target - light_dir * 200.0;
        if let Some(entity) = rig.scene.get_entity_mut(*sun_id) {
            if let Some(transform) = entity.transform_mut() {
                transform.set_position(light_pos);
            }
        }
        if let Some(cluster_state) = cluster_state.as_ref() {
            let light_count = ClusterPass::lights_from_scene(&rig.scene).len() as u32;
            ClusterPass::update_uniforms(
                cluster_state,
                renderer.device(),
                view,
                projection,
                light_count,
                near_plane,
                far_plane,
                extent.width.max(1),
                extent.height.max(1),
            );
            let _ =
                ClusterPass::update_lights_from_scene(cluster_state, renderer.device(), &rig.scene);
        }
        let light_view = Mat4::look_at_rh(light_pos, target, Vec3::Y);
        let light_proj = Mat4::orthographic_rh(-120.0, 120.0, -120.0, 120.0, 1.0, 500.0);
        let light_matrix = light_proj * light_view;
        if let Some(shadow_state) = shadow_state.as_ref() {
            ShadowPass::update_models(shadow_state, renderer.device(), &rig.scene);
            let _ = ShadowPass::update_light(shadow_state, renderer.device(), &[light_matrix]);
        }
        // Forward+ (env-gated): the same matrices the shadow
        // map was written with, one cascade, the far plane as
        // its split, and the sun as the shadow-casting light.
        if let Some(forward_state) = forward_state.as_ref() {
            // The scene moves; the item list does not. Refresh
            // the models before the uniforms carry them.
            ForwardPass::update_models(forward_state, &rig.scene);
            let _ = ForwardPass::update_uniforms(
                forward_state,
                renderer.device(),
                view,
                projection,
                &[light_matrix],
                &[far_plane],
                1,
                0,
                near_plane,
                far_plane,
                // The same ambient the geometry path's shader
                // has always used (see its uniform block):
                // 0.02 left everything facing away from the
                // sun black and made the two paths disagree.
                Vec3::new(0.18, 0.20, 0.24),
            );
        }
        // The mirror camera: the same scene reflected about
        // the sea, with its own lights and cluster grid.
        if let Some(mirror_state) = mirror_state.as_ref() {
            if let Some(shadow_state) = shadow_state.as_ref() {
                MirrorPass::sync_shadow_maps_from(mirror_state, shadow_state);
            }
            let lights = ClusterPass::lights_from_scene(&rig.scene);
            let _ = MirrorPass::update_lights(mirror_state, renderer.device(), &lights);
            // The reflected scene moves too: its items are
            // built once, the transforms are not.
            MirrorPass::update_models(mirror_state, &rig.scene);
            let _ = MirrorPass::update_uniforms(
                mirror_state,
                renderer.device(),
                view,
                projection,
                &[light_matrix],
                &[far_plane],
                1,
                0,
                lights.len() as u32,
                near_plane,
                far_plane,
                // The mirror lights the same scene, so it
                // shares the forward ambient; a darker
                // reflection would read as a second sun.
                Vec3::new(0.18, 0.20, 0.24),
            );
        }
        // The transparent objects' uniforms: the same camera
        // and the same frame.
        if let Some(transparent_state) = transparent_state.as_ref() {
            // The item list is built once; the transforms are
            // not. Carry them to the uniform buffers before
            // they are uploaded.
            TransparentPass::update_models(transparent_state, &rig.scene);
            let _ = TransparentPass::update_uniforms(
                transparent_state,
                renderer.device(),
                view,
                projection,
            );
        }
        // The water's uniforms: the same camera the opaque
        // picture used, and the wave clock the sea is drawn by.
        if let Some(water_state) = water_state.as_ref() {
            let water_time = rig
                .ocean
                .as_ref()
                .map_or(0.0, |ocean| ocean.ocean().waves().time());
            let _ = WaterPass::update_uniforms(
                water_state,
                renderer.device(),
                view,
                projection,
                water_time,
            );
        }
        // The wake's focus point: the showcase hull's
        // waterline normally, our server hull's drawn
        // position once the connection owns the picture.
        let wake_focus = if *world_taken_over {
            world_view
                .as_ref()
                .and_then(|view| view.anchor())
                .unwrap_or(base + Vec3::Y * lift)
        } else {
            base + Vec3::Y * lift
        };
        // The water material lives on the ocean entity, which
        // is also what tells the pass to use the water
        // pipeline. The borrow ends before `render_frame`
        // needs the scene mutably.
        let uniforms_ok = {
            let water_material = rig
                .water_id
                .and_then(|id| rig.scene.get_entity(id))
                .and_then(|entity| {
                    entity
                        .get_component::<rfs_client::render::scene::components::MaterialComponent>()
                })
                .and_then(|component| component.get_water());
            let waves = rig.ocean.as_ref().map(|ocean| ocean.ocean().waves());
            let wave_time = waves.map_or(0.0, |waves| waves.time());
            GeometryPass::update_uniforms_with_weather(
                geometry_state,
                renderer.device(),
                view,
                projection,
                wave_time,
                water_material,
                waves,
                Some(wake_focus),
                weather,
            )
        };
        // The particles ride the same frame: the wake sits at
        // the hull's waterline point, the system ages and
        // uploads its live particles, and the pass gets the same
        // camera the geometry pass used. A pass that cannot
        // upload its camera uniforms must not draw stale
        // billboards, so the frame waits for both.
        let particles_ready = match (particle_system.as_ref(), particle_pass_state.as_ref()) {
            (Some(system), Some(pass_state)) => {
                if let Ok(mut system) = system.lock() {
                    if let Some(wake) = system.get_emitter_mut(super::particles::WAKE_EMITTER) {
                        wake.set_position(wake_focus);
                        wake.set_emitting(menu_screen.screen() == Screen::Playing);
                    }
                    system.update(dt);
                }
                ParticlePass::update_uniforms(pass_state, renderer.device(), view, projection)
            }
            _ => true,
        };
        if frame_no == *dump_frame {
            renderer.set_debug_dumps(
                dump_scene_color_path.as_ref().map(std::path::PathBuf::from),
                dump_presented_path.as_ref().map(std::path::PathBuf::from),
                Some(frame_no),
            );
        }
        if frame_begun && uniforms_ok && particles_ready {
            renderer.render_frame(&mut rig.scene);
        } else if frame_begun {
            // The acquire happened but this frame will not be
            // recorded: drain it so the next acquire of the
            // slot is legal.
            renderer.cancel_frame();
            eprintln!("[main] update_uniforms failed -> frame skipped (no render_frame)");
        }
    }
    // Mix exactly the audio real time says elapsed since
    // the last frame: a fixed block per frame would
    // underrun the device below 100 fps and overfill it
    // above. The device thread drains at its own rate and
    // resamples; this side only keeps the ring fed. This
    // runs outside the extent gate: a minimised window has
    // no swapchain but the sound device still drains, and
    // starving it because nothing is drawn would play DC
    // (or silence) instead of the mix.
    let audio_frames = ((dt.as_secs_f32() * rfs_client::audio::SAMPLE_RATE as f32) as usize)
        .min(super::state::AUDIO_MAX_BLOCK_FRAMES);
    if audio_frames > 0 {
        audio.mix(audio_frames, &mut audio_block[..audio_frames * 2]);
    }
    *frames_done = frame_no;
    if !*startup_reported {
        *startup_reported = true;
        println!(
            "[main] first frame after {:.0} ms",
            startup.elapsed().as_secs_f64() * 1000.0
        );
    }
    // Autoplay: press Play, then Join, a few frames apart, so
    // the browser is actually on screen for a frame between
    // them. The same `handle` -> `apply_menu_command` path a
    // real key press takes, so the diagnostic exercises the
    // production wiring, not a shortcut.
    if *autoplay && frame_no == AUTOPLAY_AT_FRAME && menu_screen.screen() == Screen::MainMenu {
        if let Some(command) = menu_screen.handle(MenuInput::Activate) {
            if apply_menu_command(command, rig, menu_screen, net_bridge, renderer) {
                control_flow.exit();
            }
        }
    }
    if *autoplay
        && frame_no == AUTOPLAY_AT_FRAME + 2
        && menu_screen.screen() == Screen::ServerBrowser
    {
        if let Some(command) = menu_screen.handle(MenuInput::Activate) {
            if apply_menu_command(command, rig, menu_screen, net_bridge, renderer) {
                control_flow.exit();
            }
        }
    }
}
