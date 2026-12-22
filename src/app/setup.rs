//! Starting the client: the window and RHI device, the scene, the menu, the
//! render graph, the camera and the sound engine.
//!
//! Everything here runs once, before the event loop takes over; the result is
//! the [`App`] the loop mutates.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use glam::Vec3;
use rfs_client::audio::{default_output, AudioEngine, ProceduralBank};
use rfs_client::net_world::ServerWorldView;
use rfs_client::render::game_loop::{build_scene, mirror_camera};
use rfs_client::render::scene::components::Transform;
use rfs_client::render::ui::{MenuModifiers, MenuScreen, UiModel};
use rfs_client::render::{CameraController, Renderer};
use rhi::{validation_error_count, validation_layer_active, RhiConfig, RhiError, RhiResult};
use winit::event_loop::EventLoop;
use winit::raw_window_handle::HasWindowHandle;

use super::commands::configured_servers;
use super::graph::GraphHandles;
use super::menu::{load_settings, SETTINGS_PATH};
use super::state::{App, TITLE};

impl App {
    pub(crate) fn build(event_loop: &EventLoop<()>, boot: Instant) -> RhiResult<Self> {
        // ---------------------------------------------------------- the window
        let window = winit::window::WindowBuilder::new()
            .with_title(TITLE)
            .with_inner_size(winit::dpi::LogicalSize::new(1280, 720))
            // The menu layouts are built for at least this much: below it the
            // browser's details panel and the pause nav would run past the edge.
            .with_min_inner_size(winit::dpi::LogicalSize::new(960, 640))
            .build(event_loop)
            .map_err(|e| RhiError::BackendError(format!("window: {e}")))?;

        // raw-window-handle 0.6 hands back a generic handle; on Windows the
        // HINSTANCE only lives on the window handle.
        let window_handle = window
            .window_handle()
            .map_err(|e| RhiError::BackendError(format!("window handle: {e}")))?;
        let (hwnd, hinstance) = match window_handle.as_raw() {
            winit::raw_window_handle::RawWindowHandle::Win32(win32) => (
                win32.hwnd.get() as u64,
                win32.hinstance.map(|h| h.get() as u64).ok_or_else(|| {
                    RhiError::BackendError("Win32 window handle carries no HINSTANCE".into())
                })?,
            ),
            other => {
                return Err(RhiError::BackendError(format!(
                    "expected a Win32 window handle, got {other:?}"
                )));
            }
        };

        // The window argument is unused by `new`: the surface is attached
        // afterwards from the handles.
        // `RFS_GPU` is a case-insensitive adapter-name substring, for choosing
        // between two discrete cards (or forcing the integrated one for a test).
        // With no override the renderer ranks adapters itself and prefers a
        // discrete GPU over an integrated one.
        let preferred_gpu = std::env::var("RFS_GPU")
            .ok()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        // Which RHI backend to run. Vulkan is the default because it is the one
        // that renders the whole frame today; the D3D paths are selectable so
        // their presentation can be exercised on a real window instead of only
        // through backend tests.
        let requested_api = match std::env::var("RFS_RHI").as_deref() {
            Ok("d3d12") => rhi::GraphicsApi::Direct3D12,
            Ok("d3d11") => rhi::GraphicsApi::Direct3D11,
            _ => rhi::GraphicsApi::Vulkan,
        };
        println!("[main] RHI backend: {requested_api:?}");
        // Whether the per-stage DXIL assets are the ones to feed the passes.
        // Both D3D backends take DXBC/DXIL containers only - D3D11's
        // create_shader_module refuses SPIR-V outright - so the switch is about
        // the API family, not just D3D12.
        let use_dxil = matches!(
            requested_api,
            rhi::GraphicsApi::Direct3D12 | rhi::GraphicsApi::Direct3D11
        );
        let mut renderer = Renderer::new(
            std::ptr::null_mut(),
            RhiConfig {
                validation: true,
                preferred_gpu,
                api: requested_api,
                ..RhiConfig::default()
            },
        )?;
        // The loader log only says the layer was inserted; the request becomes a
        // fact after the instance exists. A zero error count means nothing without
        // this line, so print both before any frame is trusted.
        println!(
            "[main] Vulkan validation: requested=true active={} errors={}",
            validation_layer_active(),
            validation_error_count()
        );
        let size = window.inner_size();
        println!(
            "[main] startup: device {:.0} ms",
            boot.elapsed().as_secs_f64() * 1000.0
        );
        renderer.attach_presentation(hinstance, hwnd, size.width.max(1), size.height.max(1))?;
        println!(
            "[main] startup: presentation {:.0} ms",
            boot.elapsed().as_secs_f64() * 1000.0
        );
        // The window exists but would stay blank until the loop runs: show the
        // phase in it (title + a brightening clear) so a slow start is visibly
        // working rather than apparently hung.
        window.set_title("RFS - loading: presentation");
        if let Err(e) = renderer.present_loading(0.25) {
            eprintln!("[main] loading frame failed: {e}");
        }

        // Failure here would leave every present-reading pass drawing nothing;
        // attach_presentation publishes the typed views (Bug #645).
        let typed_views = renderer.context().presentation_texture_views.len();
        if typed_views == 0 {
            return Err(RhiError::BackendError(
                "attach_presentation must publish the typed presentation views; it left 0 \
                 of them, so every pass that needs a typed view will return before drawing"
                    .into(),
            ));
        }
        println!("[main] typed presentation views: {typed_views}");

        let Some(format) = renderer.presentation_format() else {
            return Err(RhiError::BackendError(
                "the surface format cannot be expressed by the RHI".into(),
            ));
        };

        // ------------------------------------------------------------ the scene
        let model_path = std::env::var("RFS_MODEL")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|_| std::path::PathBuf::from("Model/TestModel/EXPLOSIVE.glb"));
        let mut rig = build_scene(renderer.device(), Some(&model_path));
        println!(
            "[main] startup: scene {:.0} ms",
            boot.elapsed().as_secs_f64() * 1000.0
        );
        window.set_title("RFS - loading: scene");
        if let Err(e) = renderer.present_loading(0.6) {
            eprintln!("[main] loading frame failed: {e}");
        }
        for note in &rig.notes {
            println!("[main] {note}");
        }
        let ship_id = rig.ship_id;
        let camera_id = rig.camera_id;

        // The scene's sun. Without one the cluster pass honestly skips itself
        // ("no lights to cluster") and the shadow pass has no scene light to aim
        // from; this is the same direction the shadow matrices below are built
        // for, so the two cannot disagree about where the light comes from.
        // The sun follows the action (see the per-frame placement below); its id
        // is kept so the loop can move it. A fixed origin does not work: the
        // server world anchor runs to kilometres along X, far outside the light's
        // radius, and forward lighting then attenuates to zero.
        let sun_id = {
            let sun = rfs_client::render::Light::new(
                "sun",
                rfs_client::render::lighting::light::LightType::Directional,
            )
            .with_radius(2000.0)
            .with_intensity(1.5)
            .with_color(Vec3::new(1.0, 0.98, 0.92));
            let mut entity = rfs_client::render::Entity::new("sun");
            entity.add_component(rfs_client::render::scene::components::LightComponent::new(
                sun,
            ));
            // A transform component is what `ClusterPass::lights_from_scene` reads
            // the light's position from, and `transform_mut` does not create one:
            // without this line the light stayed at the `Light`'s own default
            // (0, 0, 0), kilometres from a server-world camera, and lit no cluster.
            entity.add_component(Transform::with_position(Vec3::new(0.0, 200.0, 0.0)));
            rig.scene.add_entity(entity)
        };

        // Which of the two demo map squares the M key shows. The pass item lists
        // are built once from what is visible, so a startup choice must be applied
        // before that build (a scripted run cannot press keys); the key still
        // cycles it afterwards.
        let mut map_is_land = false;
        match std::env::var("RFS_MAP").as_deref() {
            Ok("land") => {
                map_is_land = true;
                rfs_client::render::game_loop::switch_map(
                    &mut rig.scene,
                    rig.map_water_id,
                    rig.map_land_id,
                    true,
                );
                println!("[main] map: land (RFS_MAP)");
            }
            Ok("water") => {
                rfs_client::render::game_loop::switch_map(
                    &mut rig.scene,
                    rig.map_water_id,
                    rig.map_land_id,
                    false,
                );
                println!("[main] map: water (RFS_MAP)");
            }
            _ => {}
        }

        // The server world's scene pool, attached BEFORE the geometry pass takes
        // its items: the pass builds one draw item per entity exactly once, so a
        // pool entity that missed that build could never be drawn. Idle slots
        // park at zero scale - degenerate triangles, no rasterizer work - and
        // the first snapshot claims them (`net_world` documents the contract).
        let player_name = std::env::var("RFS_PLAYER").unwrap_or_else(|_| "Player".to_string());
        let world_view = match ServerWorldView::attach(
            &mut rig.scene,
            renderer.device(),
            rig.ship_mesh.as_ref(),
            &player_name,
        ) {
            Ok(view) => {
                println!("[main] server world pool attached ({player_name})");
                Some(view)
            }
            Err(e) => {
                eprintln!("[main] the server world pool could not attach: {e}");
                None
            }
        };

        // The menu is the first screen. Its slider starts at 50%, and the sea has
        // to start at the same value or the first Settings visit would jump the
        // water.
        let mut menu_screen = MenuScreen::new();
        // The interface lays out in logical coordinates; the swapchain is
        // physical. Set before the first size so the first frame is already
        // correct on a scaled display (1.0 on a normal one).
        menu_screen.set_dpi_scale(window.scale_factor() as f32);
        // The player's saved choices, over the defaults. Loaded before the ocean is
        // scaled below, so a saved wave height is the one the first frame shows.
        load_settings(&mut menu_screen, std::path::Path::new(SETTINGS_PATH));
        menu_screen.set_servers(configured_servers());
        if let Some(ocean) = rig.ocean.as_mut() {
            ocean
                .ocean_mut()
                .waves_mut()
                .set_height_scale(menu_screen.wave_height() * super::menu::WAVE_HEIGHT_SCALE);
        }
        let ui_model = Arc::new(Mutex::new(UiModel::new()));
        menu_screen.set_screen_size(
            renderer.presentation_extent().width as f32,
            renderer.presentation_extent().height as f32,
        );
        match ui_model.lock() {
            Ok(mut model) => menu_screen.sync(&mut model),
            Err(poisoned) => menu_screen.sync(&mut poisoned.into_inner()),
        }

        // Production default: compose scene_color offscreen and blit to swapchain
        // via PresentSceneColorPass. Set RFS_LEGACY_GEOMETRY_PRESENT=1 (or
        // RFS_COMPOSE_SCENE_COLOR=0) to force the legacy geometry->swapchain path.
        // Decided before the item list because it also decides whether the sea is
        // drawn by geometry (legacy) or by its own pass (composed).
        let legacy_geometry_present = std::env::var_os("RFS_LEGACY_GEOMETRY_PRESENT").is_some()
            || matches!(
                std::env::var("RFS_COMPOSE_SCENE_COLOR").as_deref(),
                Ok("0") | Ok("false") | Ok("off")
            );

        // The legacy/composed switch also decides the frame's owner:
        // Forward+ is the main scene path, `RFS_GEOMETRY_PATH=1` restores the
        // older geometry-owned frame.
        let forward_mode = std::env::var_os("RFS_GEOMETRY_PATH").is_none();

        // ------------------------------------------------------- the render graph
        let GraphHandles {
            geometry_state,
            forward_state,
            mirror_state,
            water_state,
            transparent_state,
            shadow_state,
            cluster_state,
            particle_system,
            particle_pass_state,
        } = super::graph::wire(
            &mut renderer,
            &mut rig,
            &menu_screen,
            &ui_model,
            &window,
            boot,
            format,
            use_dxil,
            forward_mode,
            legacy_geometry_present,
        )?;

        // -------------------------------------------------------- the controller
        // The controller owns its camera (Box); the scene mirror is rebuilt from
        // it every frame. The initial aspect comes from the live extent.
        let extent = renderer.presentation_extent();
        let initial_aspect = extent.width as f32 / extent.height.max(1) as f32;
        let controller = CameraController::new(Box::new(mirror_camera(
            rfs_client::render::game_loop::camera_start(),
            0.0,
            0.0,
            initial_aspect,
        )));

        // ------------------------------------------------------ the diagnostics
        let frame_limit = env_u32("RFS_FRAME_LIMIT");
        let dump_scene_color_path = std::env::var("RFS_DUMP_SCENE_COLOR").ok();
        let dump_presented_path = std::env::var("RFS_DUMP_PRESENTED").ok();
        let dump_frame = env_u32("RFS_DUMP_FRAME").unwrap_or_else(|| frame_limit.unwrap_or(1));
        if let Some(path) = &dump_scene_color_path {
            println!("[main] scene_color dump scheduled for frame {dump_frame} -> {path}");
        }
        if let Some(path) = &dump_presented_path {
            println!("[main] presented dump scheduled for frame {dump_frame} -> {path}");
        }
        // Diagnostics hook for scripted captures: ignore camera input so a
        // screenshot always shows the start pose, whatever keys the desktop is
        // sending. Menu navigation still works; only the in-game camera is pinned.
        //
        // Invariant (BUG #799 / net_world pool): parked server-world pool slots sit at
        // origin with zero scale and must survive the build-time frustum cull in
        // `items_for_scene`. The deterministic start pose (`camera_start`, looking at
        // origin) keeps that pool inside the first item build; changing it without
        // preserving this contract can silently drop all server-world rendering.
        let camera_lock = std::env::var_os("RFS_CAMERA_LOCK").is_some();
        if camera_lock {
            println!("[main] camera locked to the start pose");
        }
        let resize_steps: Option<usize> = env_u32("RFS_RESIZE_SELFCHECK").map(|v| v as usize);
        if let Some(steps) = resize_steps {
            println!("[main] resize self-check: {steps} steps");
        }
        // Diagnostics hook for the connection smoke run: activate the menu's
        // Play item a few frames in, so an unattended run reaches the server
        // the way a player would. Nothing else is scripted — whatever happens
        // after (accept, refuse, silence) is the honest wire behavior.
        let autoplay = std::env::var_os("RFS_AUTOPLAY").is_some();
        if autoplay {
            println!("[main] autoplay: the menu's Play will activate itself");
        }
        // The acceptance hook for the connection: while the server world owns
        // the picture, the input packet's forward axis is forced on, so the
        // server throttles the hull the client's player rides without anyone
        // touching the keyboard (a camera-lock run stays fully unattended). It
        // touches only the packet — never the camera.
        let autoplay_throttle = env_f32("RFS_AUTOPLAY_THROTTLE");
        if autoplay_throttle > 0.0 {
            println!("[main] autoplay throttle: the connected hull holds ahead");
        }
        if let Some(limit) = frame_limit {
            println!("[main] frame limit: {limit}");
        }

        // Sound: the engine runs from the first frame, through the real WASAPI
        // device on Windows (the null device, with a printed reason, when it
        // cannot open). `audio_block` is sized for the longest block one frame
        // may mix: the same 100 ms clamp the frame's dt gets.
        let audio = AudioEngine::new(Box::new(ProceduralBank::default()), default_output());
        let audio_block = vec![0.0f32; super::state::AUDIO_MAX_BLOCK_FRAMES * 2];

        Ok(App {
            window,
            renderer,
            rig,
            menu_screen,
            ui_model,
            controller,
            world_view,
            net_bridge: None,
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
            forward_mode,
            map_is_land,
            frame_limit,
            dump_scene_color_path,
            dump_presented_path,
            dump_frame,
            camera_lock,
            resize_steps,
            autoplay,
            autoplay_throttle,
            frames_done: 0,
            startup: Instant::now(),
            startup_reported: false,
            resize_step: 0,
            baseline_objects: None,
            left_dragging: false,
            last_cursor: None,
            cursor_pos: None,
            mouse_captured: false,
            mouse_capture_unavailable: false,
            last_frame_time: Instant::now(),
            water_update_reported: false,
            last_input_tick: 0,
            last_input_sent_at: Instant::now(),
            pending_station_action: None,
            last_sent_forward: -999.0,
            world_taken_over: false,
            camera_intro_done: false,
            interface_modifiers: MenuModifiers::NONE,
        })
    }
}

fn env_u32(name: &str) -> Option<u32> {
    std::env::var(name).ok().and_then(|v| v.parse().ok())
}

/// A float from the environment, `0.0` when absent or unparsable. The
/// acceptance hooks read booleans from presence and levels from values.
fn env_f32(name: &str) -> f32 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0.0)
}
