//! Geometry pass — the first pass in the render layer that recorded real GPU
//! work, at a time when every other pass recorded nothing (#186), so nothing
//! reached the GPU before this one. The transparent, water, lighting and UI
//! passes record real work as well now; the pieces still missing are tracked
//! individually, not by this sentence. This one records the full sequence a
//! real frame needs:
//!
//! ```text
//! BeginRenderPass -> BindGraphicsPipeline -> BindDescriptorSets
//!   -> BindVertexBuffers -> BindIndexBuffer -> SetViewport -> SetScissor
//!   -> DrawIndexed -> EndRenderPass
//! ```
//!
//! All of those variants are already translatable to Vulkan
//! (`backend/vulkan/record.rs`); what was missing was anything that emitted
//! them. With the graph now actually submitting (#209), this is the piece that
//! makes a frame appear.
//!
//! The pass is split by concern:
//!
//! - `items`: turning a [`Scene`] into drawable [`GeometryItem`]s.
//! - `state`: the shared [`GeometryPassState`] and the water textures.
//! - `pass`: construction and external configuration of [`GeometryPass`].
//! - `pipeline`: graphics pipelines, render passes and the constructors.
//! - `target`: resolving the framebuffer for the current frame.
//! - `uniforms`: uniform layout, per-item buffers and the per-frame upload.
//! - `record`: the `RenderPass::execute` command recording.
//!
//! [`Scene`]: crate::render::scene::Scene

mod items;
mod pass;
mod pipeline;
mod record;
mod state;
mod target;
mod uniforms;

use crate::render::graph::node::PassDependency;
use crate::rhi::command::commands::Command;
use crate::rhi::GraphicsPipeline;

pub use items::{GeometryItem, SceneItems};
pub use state::{GeometryPassState, WaterTextures};
pub use uniforms::{
    build_uniforms, geometry_shader_vertex_input_state, vertex_input_state, water_fog_density,
};

/// Shared handle to the pass state.
///
/// The graph owns the pass as a `Box<dyn RenderPass>`, so the caller has no way
/// to reach into it to update the MVP or repoint the framebuffer. Sharing the
/// state is what makes the pass drivable from outside the graph, without a
/// downcast and without a bespoke trait method for each field.
pub type SharedState = std::sync::Arc<std::sync::Mutex<GeometryPassState>>;

pub struct GeometryPass {
    state: Option<SharedState>,
    /// A second pipeline for entities carrying a `MaterialComponent` whose
    /// `WaterMaterial` is set.
    ///
    /// It shares the vertex layout, the render pass and the uniform layout
    /// with `state.pipeline`; only the shader differs. Keeping it on the pass
    /// rather than in `GeometryPassState` leaves the state's public struct
    /// literal (used by tests and examples) unchanged.
    water_pipeline: Option<GraphicsPipeline>,
    /// A fullscreen gradient drawn before the items. Depth test is off, so it
    /// only fills the pixels no item covers: the sky.
    sky_pipeline: Option<GraphicsPipeline>,
    /// The water shader's sampled map, kept alive for the descriptor sets that
    /// name it. `None` until a water-aware constructor binds one.
    water_textures: Option<WaterTextures>,
    name: String,
    dependencies: Vec<PassDependency>,
    outputs: Vec<String>,
    enabled: bool,
    /// Reused command buffer to avoid per-frame allocation in execute (#813).
    command_scratch: Vec<Command>,
}
