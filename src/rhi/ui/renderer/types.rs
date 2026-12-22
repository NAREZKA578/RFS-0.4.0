//! The renderer's value types: the public target, configuration and counters,
//! the vertex layout, and the buffer-sizing constants built around them.

use crate::types::Format;

/// Bytes of uniform data the UI shader reads: one column-major `mat4x4`.
pub(super) const UI_UNIFORM_SIZE: u64 = 16 * 4;

/// Smallest vertex buffer to allocate, so the first few frames of a busy HUD
/// do not each trigger a reallocation.
pub(super) const MIN_VERTEX_CAPACITY: usize = 4096;
pub(super) const MIN_INDEX_CAPACITY: usize = 6144;

/// Where the UI should draw this frame.
///
/// The renderer has no window and no swapchain of its own: it is handed the
/// image the caller acquired, which is the only way to draw into the image that
/// is about to be presented.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiRenderTarget {
    /// Swapchain image handle.
    pub image: u64,
    /// Image view handle for `image`.
    pub view: u64,
    /// Format the surface negotiated. The pipeline is built for this.
    pub format: Format,
    pub width: u32,
    pub height: u32,
}

/// Tunables for the renderer.
#[derive(Debug, Clone)]
pub struct UiRendererConfig {
    /// Vertices per buffer allocation, before growth.
    pub initial_vertex_capacity: usize,
    /// Indices per buffer allocation, before growth.
    pub initial_index_capacity: usize,
    /// Record a debug label around the UI pass.
    pub debug_label: bool,
}

impl Default for UiRendererConfig {
    fn default() -> Self {
        Self {
            initial_vertex_capacity: MIN_VERTEX_CAPACITY,
            initial_index_capacity: MIN_INDEX_CAPACITY,
            debug_label: false,
        }
    }
}

/// Per-frame counters.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct UiRenderStats {
    pub commands_processed: u32,
    pub elements_rendered: u32,
    pub vertices: u32,
    pub triangles: u32,
    pub batches: u32,
    pub draw_calls: u32,
    /// Commands that produced no geometry because the feature is not built yet.
    pub skipped: u32,
}

/// A vertex as the UI pipeline declares it: 48 bytes, `#[repr(C)]`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[repr(C)]
pub struct UiVertex {
    pub position: [f32; 2],
    pub tex_coords: [f32; 2],
    pub color: [f32; 4],
    /// Geometry-shader parameters for the rounded-rectangle SDF:
    /// `[half_width, half_height, corner_radius, 0]`.
    ///
    /// Text and image quads carry zeros here; only the untextured geometry
    /// shader reads them, so the other pipelines are untouched by the field.
    pub params: [f32; 4],
}

impl Default for UiVertex {
    fn default() -> Self {
        Self {
            position: [0.0; 2],
            tex_coords: [0.0; 2],
            color: [1.0; 4],
            params: [0.0; 4],
        }
    }
}
