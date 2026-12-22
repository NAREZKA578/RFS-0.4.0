//! Construction and external configuration of the geometry pass.

use crate::render::graph::node::PassDependency;
use crate::rhi::{Format, Framebuffer};

use super::state::GeometryPassState;
use super::GeometryPass;
use super::SharedState;

impl GeometryPass {
    pub fn new() -> Self {
        let mut dependencies = Vec::new();
        // Bug #802: active production geometry presentation path consumes cluster
        // buffers when shader wiring is complete. Declare cluster dependency so
        // graph ordering is explicit and symmetric with ForwardPass. Current state:
        // buffers are auto-wired/stored; shader consumption remains residual.
        dependencies.push(PassDependency::new(
            "cluster",
            "clusters",
            crate::render::graph::types::ResourceUsage::Storage,
        ));
        Self {
            state: None,
            water_pipeline: None,
            sky_pipeline: None,
            water_textures: None,
            name: "geometry".to_string(),
            dependencies,
            outputs: vec!["swapchain".to_string()],
            enabled: true,
            command_scratch: Vec::new(),
        }
    }

    /// Build a pass around a new shared state and return both.
    ///
    /// The caller keeps the handle; the pass keeps its own copy. The two are
    /// deliberately separate: the pass must not be able to observe itself, and
    /// the caller must not be able to record commands behind the graph's back.
    pub fn with_state(state: GeometryPassState) -> (Self, SharedState) {
        let shared: SharedState = std::sync::Arc::new(std::sync::Mutex::new(state));
        // Bug #802: keep dependency declaration symmetric with new()/ForwardPass.
        let dependencies = vec![PassDependency::new(
            "cluster",
            "clusters",
            crate::render::graph::types::ResourceUsage::Storage,
        )];
        let pass = Self {
            state: Some(shared.clone()),
            water_pipeline: None,
            sky_pipeline: None,
            water_textures: None,
            name: "geometry".to_string(),
            dependencies,
            outputs: vec!["swapchain".to_string()],
            enabled: true,
            command_scratch: Vec::new(),
        };
        (pass, shared)
    }

    /// The depth format this pass renders with. `D32_SFLOAT` is the cheapest
    /// depth format that is guaranteed to be supported as an attachment.
    pub const DEPTH_FORMAT: Format = Format::D32_SFLOAT;

    pub fn state(&self) -> Option<SharedState> {
        self.state.clone()
    }

    /// Point the pass at a specific framebuffer.
    ///
    /// This is a pin: the pass keeps this framebuffer whatever image the
    /// renderer acquires. Pass `None` to hand control back to the acquired
    /// image, which is what a windowed run wants.
    ///
    /// `width` and `height` are accepted for call-site compatibility but ignored.
    /// The viewport, scissor and render area now come from the live render
    /// context every frame, because a size handed in here goes stale the moment
    /// the window is resized or changes scale factor. Offscreen callers pass the
    /// size of the framebuffer they built, which is what `context.resolution`
    /// already reports.
    pub fn set_framebuffer(
        state: &SharedState,
        framebuffer: Option<Framebuffer>,
        _width: u32,
        _height: u32,
    ) {
        if let Ok(mut state) = state.lock() {
            let pinned = framebuffer.is_some();
            state.framebuffer = framebuffer;
            state.framebuffer_pinned = pinned;
            state.framebuffer_image = None;
        }
    }

    /// Hand the pass back to the image the renderer acquires each frame.
    pub fn clear_framebuffer_pin(state: &SharedState) {
        if let Ok(mut state) = state.lock() {
            // Not dropped here: this has no device, and a dropped framebuffer
            // waits for teardown (bug class №289). `resolve_target` releases
            // the old one when the cleared keys make it rebuild.
            state.framebuffer_pinned = false;
            state.framebuffer_image = None;
        }
    }

    /// Configure offscreen graph-resource targets for composed rendering.
    /// When set, resolve_target renders into named graph resources instead of swapchain.
    pub fn set_offscreen_targets(
        state: &SharedState,
        color_target: Option<String>,
        depth_target: Option<String>,
    ) {
        if let Ok(mut state) = state.lock() {
            let changed = state.offscreen_color_target != color_target
                || state.offscreen_depth_target != depth_target;
            state.offscreen_color_target = color_target;
            state.offscreen_depth_target = depth_target;
            if changed {
                // Same as `clear_framebuffer_pin`: no device here, so the old
                // framebuffer is left for `resolve_target` to release (№289).
                state.framebuffer_pinned = false;
                state.framebuffer_image = None;
                state.framebuffer_extent = None;
                state.framebuffer_generation = None;
                state.offscreen_color_view = None;
                state.offscreen_depth_view = None;
            }
        }
    }

    /// Wire cluster buffers into the active production geometry presentation path.
    ///
    /// Bug #802: GeometryPass does not yet consume clusters in shaders, but this
    /// keeps the producer->consumer plumbing explicit and symmetric with ForwardPass.
    /// Auto-wiring from graph resources also occurs during execute.
    pub fn set_cluster_buffers(
        state: &SharedState,
        lights: crate::rhi::Buffer,
        indices: crate::rhi::Buffer,
        counts: Option<crate::rhi::Buffer>,
        config: crate::render::passes::cluster::ClusterConfig,
    ) {
        if let Ok(mut state) = state.lock() {
            state.cluster_lights_buffer = Some(lights);
            state.cluster_indices_buffer = Some(indices);
            state.cluster_counts_buffer = counts;
            state.cluster_config = config;
        }
    }
}

impl Default for GeometryPass {
    fn default() -> Self {
        Self::new()
    }
}
