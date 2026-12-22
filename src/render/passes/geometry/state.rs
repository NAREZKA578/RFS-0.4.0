//! The shared state of the geometry pass and the water textures it binds.

use crate::rhi::{
    DescriptorSet, DescriptorSetLayout, Extent2D, Format, Framebuffer, GraphicsPipeline,
};

use super::GeometryItem;
use super::GeometryPass;

/// Everything needed to record the pass, rebuilt when a resource changes.
pub struct GeometryPassState {
    pub pipeline: GraphicsPipeline,
    pub descriptor_layout: DescriptorSetLayout,
    /// One descriptor set per item, in the same order as `items`.
    ///
    /// Bug №654: this was one set for the whole pass, and the uniform behind
    /// it held one MVP for every item. The per-item model matrix had nowhere
    /// to go, so `GeometryItem::model` was a public field that changed
    /// nothing.
    pub descriptor_sets: Vec<DescriptorSet>,
    /// One uniform buffer per item, in the same order as `items`.
    pub uniform_buffers: Vec<crate::rhi::Buffer>,
    pub render_pass: crate::rhi::RenderPass,
    pub items: Vec<GeometryItem>,
    /// The depth image matching the current target size.
    ///
    /// Created on demand and rebuilt when the presentation extent changes. It
    /// has to be a real attachment: a depth test without one is not a "no
    /// depth", it is an invalid pipeline, and leaving it out entirely means a
    /// closed solid renders as an open shell with its far walls drawn over its
    /// near ones.
    pub depth_texture: Option<crate::rhi::Texture>,
    pub depth_view: Option<crate::rhi::TextureView>,
    pub depth_format: Format,
    /// The framebuffer for the swapchain image being rendered into.
    ///
    /// `None` means "the image the renderer acquires this frame", and is what a
    /// windowed run leaves it at. `Some` is the framebuffer currently bound,
    /// whether it was pinned by the caller or cached for the acquired image.
    pub framebuffer: Option<Framebuffer>,
    /// Whether `framebuffer` was chosen by the caller and must not be swapped
    /// out from under them.
    ///
    /// This has to be a separate flag rather than inferred from `framebuffer`
    /// being `Some`: the pass caches a framebuffer for the acquired image, so
    /// after the first frame `framebuffer` is always `Some`, and treating that
    /// as "pinned" leaves every frame drawing into whichever image happened to
    /// be first. The other images are then presented having never been written,
    /// which is a black or flickering window rather than an error.
    pub framebuffer_pinned: bool,
    /// Which swapchain image `framebuffer` was built for, so it is rebuilt when
    /// the renderer acquires a different one or resizes the chain.
    pub framebuffer_image: Option<u32>,
    /// The extent `framebuffer` was built for.
    ///
    /// Part of the cache key, and the reason this field exists. Keying the
    /// rebuild on the image index alone looks sufficient and is not: after a
    /// resize the renderer can acquire the same image number as last frame while
    /// the chain has different dimensions, so the cached framebuffer is returned
    /// with attachments sized for the previous window and nothing renders.
    pub framebuffer_extent: Option<Extent2D>,
    /// Which swapchain generation `framebuffer` was built for. Bug №289.
    ///
    /// The rest of the cache key — image index and extent — is not enough, and the
    /// failure it misses is a use-after-free rather than a stale draw. Destroying a
    /// swapchain destroys its image views, and a rebuild can produce a chain with
    /// the *same* extent and hand back the *same* image index. Every part of the key
    /// then matches while the framebuffer references destroyed views, so it is
    /// served from the cache and the driver reports
    /// `VUID-VkRenderPassBeginInfo-framebuffer-parameter` at the `beginRenderPass`,
    /// with nothing in the message pointing at the resize that caused it.
    pub framebuffer_generation: Option<u64>,
    /// Reused per-frame draw ordering buffer to avoid allocating on every execute.
    pub draw_order: Vec<(usize, bool)>,
    /// Optional graph-resource color target for composed/offscreen rendering.
    /// When set, resolve_target uses this named graph resource instead of swapchain.
    pub offscreen_color_target: Option<String>,
    /// Optional graph-resource depth target for composed/offscreen rendering.
    pub offscreen_depth_target: Option<String>,
    pub offscreen_color_view: Option<crate::rhi::TextureView>,
    pub offscreen_depth_view: Option<crate::rhi::TextureView>,
    /// Bug #802: cluster buffers auto-wired from graph resources on the active
    /// production geometry presentation path. GeometryPass does not yet consume
    /// clusters in its shaders; these handles make producer->consumer wiring real
    /// on this path and allow future consumption without another plumbing pass.
    pub cluster_lights_buffer: Option<crate::rhi::Buffer>,
    pub cluster_indices_buffer: Option<crate::rhi::Buffer>,
    pub cluster_counts_buffer: Option<crate::rhi::Buffer>,
    pub cluster_config: crate::render::passes::cluster::ClusterConfig,
    // There are deliberately no cached width/height fields used as the draw size.
    //
    // They used to exist, initialised to 0 and never assigned again, and the pass
    // fed them to `render_area`, the viewport and the scissor every frame. The
    // result was a pass that never knew what it was drawing into: the render area
    // fell back to the framebuffer's real size (so the clear covered the image)
    // while the viewport and scissor stayed zero-sized, which rasterised only a
    // corner of the swapchain and left the rest as undefined memory.
    //
    // A size captured at creation time is wrong the moment the window is resized
    // or moved to a display with a different scale factor, so the extent is read
    // from the live context instead. Keeping it out of the state also makes the
    // stale-size mistake impossible to reintroduce.
}

impl GeometryPassState {
    /// A state with the GPU objects supplied and every per-frame cache empty.
    ///
    /// Bug №300, requested by AGENT-SBF2. The reason this is a constructor rather
    /// than `#[derive(Default)]`: the five resources it takes deliberately do *not*
    /// implement `Default`, and that is correct. A default `GraphicsPipeline` or
    /// `DescriptorSetLayout` would be a resource with no backend, which is precisely
    /// the trap that already cost two separate incidents in this codebase — a
    /// `RenderPass` built by `Device::create_render_pass` that never reached the
    /// backend, and a blend attachment whose write mask defaulted to empty and so
    /// drew nothing while looking correct. Defaulting the fields would hand out more
    /// of exactly those.
    ///
    /// So the GPU objects stay required and only the caches default. The point is the
    /// one SBF2 asked for: adding a field now updates this one function instead of
    /// breaking every test that enumerates the struct.
    pub fn with_resources(
        pipeline: GraphicsPipeline,
        descriptor_layout: DescriptorSetLayout,
        descriptor_sets: Vec<DescriptorSet>,
        uniform_buffers: Vec<crate::rhi::Buffer>,
        render_pass: crate::rhi::RenderPass,
        items: Vec<GeometryItem>,
    ) -> Self {
        Self {
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            depth_format: GeometryPass::DEPTH_FORMAT,
            render_pass,
            items,
            depth_texture: None,
            depth_view: None,
            framebuffer: None,
            framebuffer_pinned: false,
            framebuffer_image: None,
            framebuffer_extent: None,
            framebuffer_generation: None,
            draw_order: Vec::new(),
            offscreen_color_target: None,
            offscreen_depth_target: None,
            offscreen_color_view: None,
            offscreen_depth_view: None,
            cluster_lights_buffer: None,
            cluster_indices_buffer: None,
            cluster_counts_buffer: None,
            cluster_config: crate::render::passes::cluster::ClusterConfig::default(),
        }
    }
}

/// The foam map and sampler the water shader samples, bound once with the
/// descriptor sets.
///
/// Bound once, not per frame: rewriting a descriptor set while an earlier
/// frame may still read it is a GPU race. A material that changes its foam
/// map after the pass exists keeps the old one until the match restarts,
/// which is the same lifetime the pipeline has.
pub struct WaterTextures {
    /// The material's own foam image, or the 1x1 white stand-in.
    pub foam: crate::rhi::Texture,
    pub foam_view: crate::rhi::TextureView,
    pub sampler: crate::rhi::Sampler,
    /// Whether `foam` is the stand-in (the material carried no map).
    pub fallback: bool,
}
