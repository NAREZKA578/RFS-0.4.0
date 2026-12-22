//! The application state the event loop carries between events.
//!
//! One struct instead of the dozens of captured locals the old single
//! closure held: the render handles, the scene, the menu, the server link and
//! the loop bookkeeping. Modules own the behaviour (`impl App` blocks) while
//! this file owns the shape.

use std::sync::{Arc, Mutex};
use std::time::Instant;

use rfs_client::audio::AudioEngine;
use rfs_client::net::NetBridge;
use rfs_client::net_world::ServerWorldView;
use rfs_client::render::game_loop::{mirror_camera, SceneRig};
use rfs_client::render::particles::ParticleSystem;
use rfs_client::render::passes::cluster::SharedState as ClusterState;
use rfs_client::render::passes::forward::SharedState as ForwardState;
use rfs_client::render::passes::geometry::SharedState as GeometryState;
use rfs_client::render::passes::mirror::MirrorPassState;
use rfs_client::render::passes::particles::SharedState as ParticlePassState;
use rfs_client::render::passes::shadow::SharedState as ShadowState;
use rfs_client::render::passes::transparent::SharedState as TransparentState;
use rfs_client::render::passes::water::SharedState as WaterState;
use rfs_client::render::ui::{MenuModifiers, MenuScreen, UiModel};
use rfs_client::render::{CameraController, Renderer};
use rfs_core::packet::StationAction;
use winit::window::Window;

/// The window title: what the menu and the in-game controls are.
pub(super) const TITLE: &str =
    "RFS - menu: arrows/Enter, play: mouse looks + WASD/QE + arrows, Esc pauses";

/// The longest audio block one frame may mix: the same 100 ms clamp the
/// frame's dt gets, at the engine's sample rate.
pub(super) const AUDIO_MAX_BLOCK_FRAMES: usize = 4800;

pub(crate) struct App {
    // Window, renderer and the scene it draws.
    pub(super) window: Window,
    pub(super) renderer: Renderer,
    pub(super) rig: SceneRig,
    pub(super) menu_screen: MenuScreen,
    pub(super) ui_model: Arc<Mutex<UiModel>>,
    pub(super) controller: CameraController,
    pub(super) world_view: Option<ServerWorldView>,
    pub(super) net_bridge: Option<NetBridge>,
    pub(super) audio: AudioEngine,
    pub(super) audio_block: Vec<f32>,

    // Scene entity ids the loop keeps addressing.
    pub(super) ship_id: Option<usize>,
    pub(super) camera_id: usize,
    pub(super) sun_id: usize,

    // Pass states the per-frame update drives.
    pub(super) geometry_state: GeometryState,
    pub(super) forward_state: Option<ForwardState>,
    pub(super) mirror_state: Option<Arc<Mutex<MirrorPassState>>>,
    pub(super) water_state: Option<WaterState>,
    pub(super) transparent_state: Option<TransparentState>,
    pub(super) shadow_state: Option<ShadowState>,
    pub(super) cluster_state: Option<ClusterState>,
    pub(super) particle_system: Option<Arc<Mutex<ParticleSystem>>>,
    pub(super) particle_pass_state: Option<ParticlePassState>,

    // Loop bookkeeping and diagnostics.
    pub(super) forward_mode: bool,
    pub(super) map_is_land: bool,
    pub(super) frame_limit: Option<u32>,
    pub(super) dump_scene_color_path: Option<String>,
    pub(super) dump_presented_path: Option<String>,
    pub(super) dump_frame: u32,
    pub(super) camera_lock: bool,
    pub(super) resize_steps: Option<usize>,
    pub(super) autoplay: bool,
    pub(super) autoplay_throttle: f32,
    pub(super) frames_done: u32,
    pub(super) startup: Instant,
    pub(super) startup_reported: bool,
    pub(super) resize_step: usize,
    pub(super) baseline_objects: Option<usize>,
    pub(super) left_dragging: bool,
    pub(super) last_cursor: Option<(f64, f64)>,
    pub(super) cursor_pos: Option<(f64, f64)>,
    pub(super) mouse_captured: bool,
    pub(super) mouse_capture_unavailable: bool,
    pub(super) last_frame_time: Instant,
    pub(super) water_update_reported: bool,
    pub(super) last_input_tick: u32,
    pub(super) last_input_sent_at: Instant,
    pub(super) pending_station_action: Option<(StationAction, f32)>,
    pub(super) last_sent_forward: f32,
    pub(super) world_taken_over: bool,
    pub(super) camera_intro_done: bool,
    pub(super) interface_modifiers: MenuModifiers,
}

/// Replace the controller's camera with one rebuilt for the new aspect,
/// keeping the state the player has moved to. The controller has no aspect
/// setter: the camera is boxed and `PerspectiveCamera` carries the aspect only
/// at construction.
pub(super) fn rebuild_controller_camera(
    controller: &mut CameraController,
    width: u32,
    height: u32,
) {
    let aspect = width as f32 / height.max(1) as f32;
    let camera = controller.camera().position();
    *controller.camera_mut() = Box::new(mirror_camera(
        camera,
        controller.yaw,
        controller.pitch,
        aspect,
    ));
}
