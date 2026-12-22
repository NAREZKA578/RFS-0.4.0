//! Water Render Pass
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Draws the water surface: a mesh displaced by waves, with the reflection
//! and the refraction mixed by the Fresnel term, and a normal map that breaks
//! up the surface.
//!
//! What this pass used to be: a `water_pipeline` that was `None` forever, a
//! normal map and a foam texture that were `None` forever, texture views
//! built without the device - so with no native handle - and an `execute`
//! whose drawing loop was a list of the things it would do "for now, just a
//! placeholder". It opened a render pass, drew nothing, and reported that it
//! had recorded work.
//!
//! The reflection and the refraction are **inputs**: the scene seen from the
//! mirrored camera, and the scene under the water. Who renders them is the
//! caller's business - a pass cannot render the scene, it can only draw what
//! it is given - so they are set on the pass, and the pass refuses to draw a
//! surface it cannot shade honestly.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use glam::{Mat4, Vec3};

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::passes::base::BaseRenderPass;
use crate::render::passes::depth_target::DepthTarget;
use crate::render::passes::geometry::GeometryItem;
use crate::render::scene::Scene;
use crate::rhi::{
    Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout, DescriptorWrite,
    Framebuffer, FramebufferAttachment, FramebufferDesc, GraphicsPipeline, Offset2D, Rect2D,
};

/// The uniform block, matching the canonical water shader source in `assets/shaders/`:
/// `mat4 view_proj` + `mat4 model` + `time` + `wave_scale` + `wave_speed` +
/// `wave_height` = 144 bytes.
const UNIFORM_SIZE: u64 = 16 * 4 * 2 + 4 * 4;

/// The size of the generated normal map.
const NORMAL_MAP_SIZE: u32 = 64;

/// Canonical water config and reflection quality (#122).
///
/// The pass uses the shared `render::water` config type to avoid a parallel
/// config/type system. Pass-specific reflection resolution is derived from the
/// canonical `quality` + `reflection_enabled` fields via
/// `WaterConfig::reflection_quality()`.
pub use crate::render::water::{ReflectionQuality, WaterConfig};

/// The wave method the shader implements.
///
/// Canonical definition lives in `render::water::waves::WaveMethod` (#122);
/// this pass re-exports it to avoid a parallel type system.
pub use crate::render::water::waves::WaveMethod;

/// Everything the pass needs to record, shared with the caller.
pub struct WaterPassState {
    pub pipeline: GraphicsPipeline,
    /// The pipeline for the shared-depth mode.
    ///
    /// A second one, because a pipeline belongs to a render pass and the two
    /// modes are two render passes: the standalone one clears the colour and
    /// the depth and writes the depth, and the shared one loads both and
    /// writes neither.
    pub shared_pipeline: Option<GraphicsPipeline>,
    pub descriptor_layout: DescriptorSetLayout,
    /// One descriptor set per item.
    pub descriptor_sets: Vec<DescriptorSet>,
    /// One uniform buffer per item.
    pub uniform_buffers: Vec<crate::rhi::Buffer>,
    pub items: Vec<GeometryItem>,
    pub render_pass: crate::rhi::RenderPass,
    /// The render pass for the shared-depth mode.
    pub shared_render_pass: Option<crate::rhi::RenderPass>,
    /// The same pass for a colour image that arrives readable.
    pub shared_render_pass_readable: Option<crate::rhi::RenderPass>,
    /// The variant the cached shared framebuffer was built with: the
    /// `BeginRenderPass` must use exactly this one, or its initial layout
    /// disagrees with the image's real layout.
    shared_pass_in_use: Option<crate::rhi::RenderPass>,
    /// Where the water is drawn: the pass's own image.
    pub output_texture: Option<crate::rhi::Texture>,
    pub output_view: Option<crate::rhi::TextureView>,
    pub depth_texture: Option<crate::rhi::Texture>,
    pub depth_view: Option<crate::rhi::TextureView>,
    /// The frame's shared depth, when the caller gave one.
    ///
    /// The water is then tested against the **opaque** geometry's depth,
    /// which is the whole point: a water surface behind a wall must not be
    /// drawn over the wall.
    pub depth_target: Option<DepthTarget>,
    /// The wave normals, generated once.
    pub normal_map: Option<crate::rhi::Texture>,
    pub normal_map_view: Option<crate::rhi::TextureView>,
    /// The scene seen from the mirrored camera.
    pub reflection_view: Option<crate::rhi::TextureView>,
    /// The mirror's live reflection view. A resize rebuilds the mirror's
    /// target in the middle of a frame; this slot is how the new view reaches
    /// this pass's descriptor before it draws in that same frame.
    reflection_source: Option<Arc<Mutex<Option<crate::rhi::TextureView>>>>,
    /// The scene seen through the water.
    pub refraction_view: Option<crate::rhi::TextureView>,
    pub config: WaterConfig,
    /// The framebuffer the water is drawn into, in the standalone mode.
    pub framebuffer: Option<Framebuffer>,
    pub framebuffer_pinned: bool,
    /// The framebuffer the water is drawn into, in the shared-depth mode.
    ///
    /// A separate one: the standalone framebuffer holds the water's own
    /// image and the water's own depth, and the shared one holds the image
    /// the renderer acquired and the frame's shared depth. They are different
    /// pictures, and a framebuffer's attachments must all be the size of the
    /// render area вЂ” so they cannot be the same framebuffer.
    pub shared_framebuffer: Option<Framebuffer>,
    /// The generation of the shared depth the shared framebuffer was built
    /// with.
    pub shared_framebuffer_depth_generation: Option<u64>,
    /// Swapchain image index the shared framebuffer was built for (#981).
    shared_framebuffer_image: Option<u32>,
    /// Swapchain generation the shared framebuffer was built for (#981).
    shared_framebuffer_swapchain_generation: Option<u64>,
    /// The three sampled inputs last written into the descriptor sets.
    /// Rewriting them every frame was pure churn: they change on auto-wire or
    /// resize, not on every frame, and `write_descriptors` is a device call.
    written_inputs: Option<(
        Option<crate::rhi::TextureView>,
        Option<crate::rhi::TextureView>,
        Option<crate::rhi::TextureView>,
    )>,
    /// Drawable extent the shared framebuffer was built for (#981).
    shared_framebuffer_extent: Option<(u32, u32)>,
    /// Which shared pass variant the cached framebuffer was built with.
    shared_framebuffer_readable: Option<bool>,
    /// Optional graph resource names for offscreen composition targets.
    offscreen_color_target: Option<String>,
    offscreen_depth_target: Option<String>,
    offscreen_color_view: Option<crate::rhi::TextureView>,
    offscreen_depth_view: Option<crate::rhi::TextureView>,
    offscreen_extent: Option<(u32, u32)>,
}

/// Shared handle to the pass state.
pub type SharedState = Arc<Mutex<WaterPassState>>;

/// The water pass.
pub struct WaterPass {
    base: BaseRenderPass,
    config: WaterConfig,
    state: Option<SharedState>,
    /// Scratch command buffer reused across frames to avoid per-frame allocations (#813).
    scratch_commands: Vec<Command>,
}

impl WaterPass {
    /// Build a pass with no GPU objects yet.
    pub fn new(config: WaterConfig) -> Self {
        let mut base = BaseRenderPass::new("water");
        // The water is drawn over the picture the opaque pass produced, so the
        // pass comes after it, and the depth it is tested against is the
        // opaque pass's depth.
        //
        // The dependency names the pass that writes the depth, because the
        // graph orders by that name. The resource name is not in the graph's
        // catalogue, so nothing is created for it вЂ” the ordering is the point.
        base.add_dependency(
            "forward",
            "shared_depth",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        // Reflection input produced upstream (e.g. mirror pass). Optional at runtime;
        // execute auto-wires from graph resources when present (#808).
        base.add_dependency(
            "mirror",
            "reflection",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_output("water");
        Self {
            base,
            config,
            state: None,
            scratch_commands: Vec::new(),
        }
    }

    /// Build a pass around a new shared state and return both.
    pub fn with_state(state: WaterPassState) -> (Self, SharedState) {
        let mut base = BaseRenderPass::new("water");
        base.add_dependency(
            "forward",
            "shared_depth",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_dependency(
            "mirror",
            "reflection",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_output("water");
        let config = state.config.clone();
        let shared: SharedState = Arc::new(Mutex::new(state));
        let pass = Self {
            base,
            config,
            state: Some(shared.clone()),
            scratch_commands: Vec::new(),
        };
        (pass, shared)
    }

    /// The configuration the pass was built with.
    pub fn config(&self) -> &WaterConfig {
        &self.config
    }

    /// Build a water pass with real GPU objects.
    ///
    /// `items` are the scene's water surfaces вЂ” the same meshes the geometry
    /// pass draws, cloned вЂ” because the water is geometry.
    pub fn create(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        config: WaterConfig,
        color_format: crate::rhi::Format,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, DepthStencilState,
            GraphicsPipelineDesc, InputAssemblyState, MultisampleState, PipelineShaderStage,
            RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        let resolution = config.reflection_quality().resolution().max(256);
        let config = config;

        // The image the water is drawn into, and the depth it is tested
        // against.
        let output_texture = device
            .create_texture(
                resolution,
                resolution,
                1,
                color_format,
                crate::rhi::TextureUsage::COLOR_ATTACHMENT
                    | crate::rhi::TextureUsage::SAMPLED
                    | crate::rhi::TextureUsage::TRANSFER_SRC,
                1,
            )
            .map_err(|e| RhiError::BackendError(format!("the water's output texture: {e}")))?;
        let output_view = device
            .create_texture_view(
                &output_texture,
                &crate::rhi::TextureViewDesc {
                    texture: output_texture.clone(),
                    format: None,
                    view_type: crate::rhi::TextureViewType::D2,
                    aspects: crate::rhi::TextureAspectFlags::COLOR,
                    base_mip_level: 0,
                    mip_level_count: 1,
                    base_array_layer: 0,
                    array_layer_count: 1,
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the water's output view: {e}")))?;

        let depth_texture = device
            .create_texture(
                resolution,
                resolution,
                1,
                crate::rhi::Format::D32_SFLOAT,
                crate::rhi::TextureUsage::DEPTH_STENCIL_ATTACHMENT,
                1,
            )
            .map_err(|e| RhiError::BackendError(format!("the water's depth texture: {e}")))?;
        let depth_view = device
            .create_texture_view(
                &depth_texture,
                &crate::rhi::TextureViewDesc {
                    texture: depth_texture.clone(),
                    format: None,
                    view_type: crate::rhi::TextureViewType::D2,
                    aspects: crate::rhi::TextureAspectFlags::DEPTH,
                    base_mip_level: 0,
                    mip_level_count: 1,
                    base_array_layer: 0,
                    array_layer_count: 1,
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the water's depth view: {e}")))?;

        // The wave normals, generated from the same height field the vertex
        // stage displaces the surface by, so the normals agree with the waves.
        let (normal_map, normal_map_view) = create_normal_map(device, &config)?;

        let render_pass = device
            .create_gpu_render_pass(&crate::rhi::RenderPassDesc {
                attachments: vec![
                    crate::rhi::AttachmentDescription {
                        format: color_format,
                        samples: crate::rhi::SampleCount::X1,
                        load_op: crate::rhi::LoadOp::Clear,
                        store_op: crate::rhi::StoreOp::Store,
                        stencil_load_op: crate::rhi::LoadOp::DontCare,
                        stencil_store_op: crate::rhi::StoreOp::DontCare,
                        initial_layout: crate::rhi::TextureLayout::Undefined,
                        final_layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                    },
                    crate::rhi::AttachmentDescription {
                        format: crate::rhi::Format::D32_SFLOAT,
                        samples: crate::rhi::SampleCount::X1,
                        load_op: crate::rhi::LoadOp::Clear,
                        store_op: crate::rhi::StoreOp::Store,
                        stencil_load_op: crate::rhi::LoadOp::DontCare,
                        stencil_store_op: crate::rhi::StoreOp::DontCare,
                        initial_layout: crate::rhi::TextureLayout::Undefined,
                        final_layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    },
                ],
                subpasses: vec![crate::rhi::SubpassDescription {
                    pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![crate::rhi::AttachmentReference {
                        attachment: 0,
                        layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                    }],
                    depth_stencil_attachment: Some(crate::rhi::AttachmentReference {
                        attachment: 1,
                        layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    }),
                    ..Default::default()
                }],
                dependencies: vec![],
            })
            .map_err(|e| RhiError::BackendError(format!("the water render pass: {e}")))?;

        // The shared-depth render pass.
        //
        // - the colour is **loaded**, not cleared: the opaque picture is
        //   already in it, and clearing it would throw the picture away and
        //   draw the water over black;
        // - the depth is **loaded** too, and the water does not write it: the
        //   water is tested against the opaque geometry's depth, and a water
        //   surface that wrote depth would hide the transparent objects
        //   behind it, and the depth would no longer be the opaque
        //   geometry's.
        let shared_render_pass = device
            .create_gpu_render_pass(&crate::rhi::RenderPassDesc {
                attachments: vec![
                    crate::rhi::AttachmentDescription {
                        format: color_format,
                        samples: crate::rhi::SampleCount::X1,
                        load_op: crate::rhi::LoadOp::Load,
                        store_op: crate::rhi::StoreOp::Store,
                        stencil_load_op: crate::rhi::LoadOp::DontCare,
                        stencil_store_op: crate::rhi::StoreOp::DontCare,
                        // The default variant: the colour arrives as a colour
                        // attachment (the forward pass leaves it so).
                        initial_layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                        final_layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                    },
                    crate::rhi::AttachmentDescription {
                        format: crate::rhi::Format::D32_SFLOAT,
                        samples: crate::rhi::SampleCount::X1,
                        load_op: crate::rhi::LoadOp::Load,
                        store_op: crate::rhi::StoreOp::Store,
                        stencil_load_op: crate::rhi::LoadOp::DontCare,
                        stencil_store_op: crate::rhi::StoreOp::DontCare,
                        initial_layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                        // The attachment stays writable, and the *pipeline* is
                        // the one that does not write: the RHI's attachment
                        // reference has no "read only" flag, and a subpass that
                        // names a read-only layout without the flag is a
                        // validation error.
                        final_layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    },
                ],
                subpasses: vec![crate::rhi::SubpassDescription {
                    pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![crate::rhi::AttachmentReference {
                        attachment: 0,
                        layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                    }],
                    depth_stencil_attachment: Some(crate::rhi::AttachmentReference {
                        attachment: 1,
                        layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    }),
                    ..Default::default()
                }],
                dependencies: vec![],
            })
            .map_err(|e| {
                RhiError::BackendError(format!("the water shared-depth render pass: {e}"))
            })?;

        // The same pass for a colour image that arrives readable (after the
        // opaque composition, whose producers end in ShaderReadOnlyOptimal).
        // Two variants of one pass, chosen per frame from the backend's
        // tracked layout; initial/final layouts are not part of a pipeline's
        // render-pass compatibility, so the shared pipelines serve both.
        let shared_render_pass_readable = device
            .create_gpu_render_pass(&crate::rhi::RenderPassDesc {
                attachments: vec![
                    crate::rhi::AttachmentDescription {
                        format: color_format,
                        samples: crate::rhi::SampleCount::X1,
                        load_op: crate::rhi::LoadOp::Load,
                        store_op: crate::rhi::StoreOp::Store,
                        stencil_load_op: crate::rhi::LoadOp::DontCare,
                        stencil_store_op: crate::rhi::StoreOp::DontCare,
                        initial_layout: crate::rhi::TextureLayout::ShaderReadOnlyOptimal,
                        final_layout: crate::rhi::TextureLayout::ShaderReadOnlyOptimal,
                    },
                    crate::rhi::AttachmentDescription {
                        format: crate::rhi::Format::D32_SFLOAT,
                        samples: crate::rhi::SampleCount::X1,
                        load_op: crate::rhi::LoadOp::Load,
                        store_op: crate::rhi::StoreOp::Store,
                        stencil_load_op: crate::rhi::LoadOp::DontCare,
                        stencil_store_op: crate::rhi::StoreOp::DontCare,
                        initial_layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                        final_layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    },
                ],
                subpasses: vec![crate::rhi::SubpassDescription {
                    pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![crate::rhi::AttachmentReference {
                        attachment: 0,
                        layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                    }],
                    depth_stencil_attachment: Some(crate::rhi::AttachmentReference {
                        attachment: 1,
                        layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    }),
                    ..Default::default()
                }],
                dependencies: vec![],
            })
            .map_err(|e| {
                RhiError::BackendError(format!("the water shared-depth readable render pass: {e}"))
            })?;

        let framebuffer = device
            .create_gpu_framebuffer(&FramebufferDesc {
                render_pass: render_pass.clone(),
                attachments: vec![
                    FramebufferAttachment {
                        texture_view: output_view.clone(),
                        layer: 0,
                        mip_level: 0,
                    },
                    FramebufferAttachment {
                        texture_view: depth_view.clone(),
                        layer: 0,
                        mip_level: 0,
                    },
                ],
                width: resolution,
                height: resolution,
                layers: 1,
            })
            .map_err(|e| RhiError::BackendError(format!("the water framebuffer: {e}")))?;

        // The descriptor layout: the uniform and the three textures.
        let descriptor_layout = device
            .create_descriptor_set_layout(
                &crate::rhi::descriptor::layout::DescriptorSetLayoutDesc {
                    bindings: vec![
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 0,
                            ty: crate::rhi::DescriptorType::UniformBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::VERTEX
                                | crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 1,
                            ty: crate::rhi::DescriptorType::SampledTexture,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        // Binding 2 is deliberately absent: the shader reads
                        // the one colour image it is given (see water.wgsl).
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 3,
                            ty: crate::rhi::DescriptorType::SampledTexture,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                    ],
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the water descriptor layout: {e}")))?;

        // A 1x1 black stand-in for the colour inputs. The real reflection and
        // refraction arrive through `set_textures`, but a sampled binding that
        // is never written is `VkImageView 0x0` at the draw, which validation
        // reports as an invalid descriptor (and a driver may fault on). Every
        // set is complete from birth; the stand-in is overwritten as soon as a
        // real input exists.
        let fallback = device
            .create_texture(
                1,
                1,
                1,
                crate::rhi::Format::RGBA8_UNORM,
                crate::rhi::TextureUsage::SAMPLED | crate::rhi::TextureUsage::TRANSFER_DST,
                1,
            )
            .and_then(|texture| {
                device.upload_texture(&texture, &[0, 0, 0, 255])?;
                device.create_texture_view(
                    &texture,
                    &crate::rhi::TextureViewDesc {
                        texture: texture.clone(),
                        format: None,
                        view_type: crate::rhi::TextureViewType::D2,
                        aspects: crate::rhi::TextureAspectFlags::COLOR,
                        base_mip_level: 0,
                        mip_level_count: 1,
                        base_array_layer: 0,
                        array_layer_count: 1,
                    },
                )
            })
            .map_err(|e| RhiError::BackendError(format!("the water colour stand-in: {e}")))?;

        let mut uniform_buffers = Vec::with_capacity(items.len());
        let mut descriptor_sets = Vec::with_capacity(items.len());
        for _ in 0..items.len() {
            let uniform = device
                .create_buffer(UNIFORM_SIZE, crate::rhi::BufferUsage::UNIFORM, true)
                .map_err(|e| RhiError::BackendError(format!("the water uniform buffer: {e}")))?;
            let set = device.create_descriptor_set(&descriptor_layout)?;
            // Bindings 1..=3 are the water shader's sampled inputs; binding 3
            // is the generated normal map, which exists here already.
            device.write_descriptors(
                &set,
                &[
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(uniform.clone(), 0, UNIFORM_SIZE)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(fallback.clone(), None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 3,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(normal_map_view.clone(), None)],
                    },
                ],
            )?;
            uniform_buffers.push(uniform);
            descriptor_sets.push(set);
        }

        // One module per stage: SPIR-V carries both entry points, DXIL not.
        let stages = spirv.into();
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.vertex,
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some("water".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the water shader module: {e}")))?;
        let fragment_module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.fragment,
                format: ShaderFormat::SpirV,
                entry_point: Some("fs_main".into()),
                name: Some("water fragment".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the water fragment module: {e}")))?;

        let mut desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::FRAGMENT,
                    module: fragment_module,
                    entry_point: "fs_main".into(),
                },
            ],
            vertex_input_state: Some(crate::render::passes::geometry::vertex_input_state()),
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            rasterizer_state: Some(RasterizerState::double_sided()),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
            // The water is translucent: the shader writes an alpha of 0.85, and
            // the blend is what shows the scene through it.
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    blend_enable: true,
                    src_color_blend_factor: crate::rhi::pipeline::graphics::BlendFactor::SrcAlpha,
                    dst_color_blend_factor:
                        crate::rhi::pipeline::graphics::BlendFactor::OneMinusSrcAlpha,
                    color_blend_op: crate::rhi::pipeline::graphics::BlendOp::Add,
                    src_alpha_blend_factor: crate::rhi::pipeline::graphics::BlendFactor::One,
                    dst_alpha_blend_factor:
                        crate::rhi::pipeline::graphics::BlendFactor::OneMinusSrcAlpha,
                    alpha_blend_op: crate::rhi::pipeline::graphics::BlendOp::Add,
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        desc.depth_stencil_state = Some(DepthStencilState::less_equal());
        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, &render_pass, &[&descriptor_layout])?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the water graphics pipeline was not created on the device".into(),
            ));
        }

        // The shared-depth pipeline: the depth is tested against the opaque
        // geometry's and not written. A second one, because a pipeline belongs
        // to a render pass, and the shared-depth mode is a different render
        // pass with a different depth state.
        desc.depth_stencil_state = Some(DepthStencilState::read_only());
        let shared_pipeline = device
            .create_gpu_graphics_pipeline(&desc, &shared_render_pass, &[&descriptor_layout])
            .map_err(|e| RhiError::BackendError(format!("the water shared-depth pipeline: {e}")))?;
        if !shared_pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the water shared-depth graphics pipeline was not created on the device".into(),
            ));
        }

        Ok(Self::with_state(WaterPassState {
            written_inputs: None,
            pipeline,
            shared_pipeline: Some(shared_pipeline),
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            items,
            render_pass,
            shared_render_pass: Some(shared_render_pass),
            shared_render_pass_readable: Some(shared_render_pass_readable),
            shared_pass_in_use: None,
            output_texture: Some(output_texture),
            output_view: Some(output_view),
            depth_texture: Some(depth_texture),
            depth_view: Some(depth_view),
            depth_target: None,
            normal_map: Some(normal_map),
            normal_map_view: Some(normal_map_view),
            reflection_view: None,
            reflection_source: None,
            refraction_view: None,
            config,
            framebuffer: Some(framebuffer),
            framebuffer_pinned: false,
            shared_framebuffer: None,
            shared_framebuffer_depth_generation: None,
            shared_framebuffer_image: None,
            shared_framebuffer_swapchain_generation: None,
            shared_framebuffer_extent: None,
            shared_framebuffer_readable: None,
            offscreen_color_target: None,
            offscreen_depth_target: None,
            offscreen_color_view: None,
            offscreen_depth_view: None,
            offscreen_extent: None,
        }))
    }

    /// The frame's shared depth.
    ///
    /// The water is then tested against the **opaque** geometry's depth, which
    /// is the whole point: a water surface behind a wall must not be drawn
    /// over the wall. A depth of its own is a depth of nothing вЂ” the pass
    /// would clear it to the far plane, and the water would be in front of
    /// everything.
    pub fn set_depth_target(state: &SharedState, depth: DepthTarget) {
        if let Ok(mut state) = state.lock() {
            state.depth_target = Some(depth);
        }
    }

    /// Configure offscreen graph-resource targets for shared-depth composition.
    pub fn set_offscreen_targets(
        state: &SharedState,
        device: &crate::rhi::Device,
        color_target: Option<String>,
        depth_target: Option<String>,
    ) {
        let Ok(mut state) = state.lock() else {
            return;
        };
        let changed = state.offscreen_color_target != color_target
            || state.offscreen_depth_target != depth_target;
        state.offscreen_color_target = color_target;
        state.offscreen_depth_target = depth_target;
        if changed {
            // The device is here, so the cached framebuffer is released now
            // instead of dropped. Dropping the wrapper leaves it in the
            // backend's teardown list for the whole session (bug class №289).
            if let Some(old) = state.shared_framebuffer.take() {
                device.release_framebuffer(&old);
            }
            state.shared_framebuffer_depth_generation = None;
            state.shared_framebuffer_image = None;
            state.shared_framebuffer_swapchain_generation = None;
            state.shared_framebuffer_extent = None;
            state.shared_framebuffer_readable = None;
            state.offscreen_color_view = None;
            state.offscreen_depth_view = None;
            state.offscreen_extent = None;
        }
    }

    /// The scene seen from the mirrored camera, and the scene under the water.
    ///
    /// Both are inputs: who renders them is the caller's business, and the
    /// pass refuses to draw without a reflection rather than shading the water
    /// with whatever the driver left in an unbound texture.
    pub fn set_textures(
        state: &SharedState,
        device: &crate::rhi::Device,
        reflection: Option<crate::rhi::TextureView>,
        refraction: Option<crate::rhi::TextureView>,
    ) {
        let Ok(mut state) = state.lock() else {
            return;
        };
        state.reflection_view = reflection.clone();
        state.refraction_view = refraction.clone();
        let normal_map = state.normal_map_view.clone();
        let effective_refraction = refraction.clone().or_else(|| reflection.clone());
        let mut all_written = true;
        for set in state.descriptor_sets.iter() {
            for (binding, texture) in [(1u32, reflection.clone()), (3, normal_map.clone())] {
                let Some(texture) = texture else {
                    continue;
                };
                if !texture.has_gpu_backing() {
                    crate::error!(
                        "water",
                        "binding {binding} would get a texture view with no GPU backing"
                    );
                    all_written = false;
                    continue;
                }
                // A swallowed failure here leaves the binding at its birth
                // value (a null view), and the draw then samples nothing with
                // no line saying why. The error is what names it.
                if let Err(e) = device.write_descriptors(
                    set,
                    &[DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: binding,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(texture, None)],
                    }],
                ) {
                    crate::error!("water", "writing sampled binding {binding} failed: {e}");
                    all_written = false;
                }
            }
        }
        // These are the inputs `execute` must not rewrite: the sampled images
        // do not depend on the window size, and a rewrite at resize is the one
        // thing that touches binding 2 after creation (the resize race).
        if all_written {
            state.written_inputs = Some((reflection, effective_refraction, normal_map));
        }
    }

    /// Share the mirror's live reflection view with this pass.
    ///
    /// Called once at setup. From then on the mirror publishes a new view into
    /// the slot whenever a resize rebuilds its target, and `execute` refreshes
    /// from it before the descriptor inputs are compared.
    pub fn set_reflection_source(
        state: &SharedState,
        source: Arc<Mutex<Option<crate::rhi::TextureView>>>,
    ) {
        if let Ok(mut state) = state.lock() {
            state.reflection_source = Some(source);
        }
    }

    /// Pin the framebuffer the water is drawn into.
    pub fn set_framebuffer(state: &SharedState, framebuffer: Option<Framebuffer>) {
        if let Ok(mut state) = state.lock() {
            let pinned = framebuffer.is_some();
            state.framebuffer = framebuffer;
            state.framebuffer_pinned = pinned;
        }
    }

    /// The camera matrices and the wave parameters.
    pub fn update_uniforms(
        state: &SharedState,
        device: &crate::rhi::Device,
        view: Mat4,
        projection: Mat4,
        time: f32,
    ) -> bool {
        let Ok(state) = state.lock() else {
            return false;
        };
        let config = state.config.clone();
        let view_proj = projection * view;
        let mut ok = true;
        for (index, item) in state.items.iter().enumerate() {
            let Some(buffer) = state.uniform_buffers.get(index) else {
                continue;
            };
            let mut data = [0f32; 36];
            data[..16].copy_from_slice(&view_proj.to_cols_array());
            data[16..32].copy_from_slice(&item.model.to_cols_array());
            data[32] = time;
            data[33] = config.wave_scale;
            data[34] = config.wave_speed;
            data[35] = config.wave_height;
            if device.upload_buffer(buffer, &data).is_err() {
                ok = false;
            }
        }
        ok
    }
}

/// The generated wave normals.
///
/// The normals come from the same height field the vertex stage displaces the
/// surface by, so they agree with the waves. A noise texture would not.
fn create_normal_map(
    device: &crate::rhi::Device,
    config: &WaterConfig,
) -> crate::rhi::error::RhiResult<(crate::rhi::Texture, crate::rhi::TextureView)> {
    let size = NORMAL_MAP_SIZE as usize;
    let mut pixels = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let u = x as f32 / size as f32;
            let v = y as f32 / size as f32;
            let height = |u: f32, v: f32| {
                (u * config.wave_scale * 16.0).sin() * config.wave_height
                    + (v * config.wave_scale * 27.2).sin() * config.wave_height * 0.6
            };
            let dx = (height(u + 0.01, v) - height(u - 0.01, v)) / 0.02;
            let dy = (height(u, v + 0.01) - height(u, v - 0.01)) / 0.02;
            let normal = Vec3::new(-dx, 1.0, -dy).normalize();
            let offset = (y * size + x) * 4;
            pixels[offset] = ((normal.x * 0.5 + 0.5) * 255.0) as u8;
            pixels[offset + 1] = ((normal.y * 0.5 + 0.5) * 255.0) as u8;
            pixels[offset + 2] = ((normal.z * 0.5 + 0.5) * 255.0) as u8;
            pixels[offset + 3] = 255;
        }
    }
    let texture = device
        .create_texture(
            NORMAL_MAP_SIZE,
            NORMAL_MAP_SIZE,
            1,
            crate::rhi::Format::RGBA8_UNORM,
            crate::rhi::TextureUsage::SAMPLED | crate::rhi::TextureUsage::TRANSFER_DST,
            1,
        )
        .map_err(|e| {
            crate::rhi::error::RhiError::BackendError(format!(
                "the water's normal map texture: {e}"
            ))
        })?;
    device.upload_texture(&texture, &pixels).map_err(|e| {
        crate::rhi::error::RhiError::BackendError(format!("the water's normal map: {e}"))
    })?;
    let view = device
        .create_texture_view(
            &texture,
            &crate::rhi::TextureViewDesc {
                texture: texture.clone(),
                format: None,
                view_type: crate::rhi::TextureViewType::D2,
                aspects: crate::rhi::TextureAspectFlags::COLOR,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: 1,
            },
        )
        .map_err(|e| {
            crate::rhi::error::RhiError::BackendError(format!("the water's normal map view: {e}"))
        })?;
    Ok((texture, view))
}

/// The framebuffer the water is drawn into in the shared-depth mode.
///
/// The water is drawn into the image the renderer acquired вЂ” the same image
/// the opaque pass drew into вЂ” and against the frame's shared depth. The
/// water's own image is a different size (it is the reflection's size), and a
/// framebuffer's attachments must all be the size of the render area, so the
/// two cannot be one framebuffer.
///
/// A pinned framebuffer wins, as it does everywhere else: the caller said
/// exactly where to draw, and the framebuffer it pinned was built for the
/// shared-depth render pass.
///
/// The framebuffer is cached and rebuilt when the shared depth is: a
/// framebuffer holds the depth's *view*, and a view of a destroyed image is
/// not a view of anything.
fn resolve_shared_target(
    state: &mut WaterPassState,
    context: &RenderContext,
    device: &crate::rhi::Device,
    resources: &HashMap<String, GraphResource>,
) -> Option<Framebuffer> {
    if state.framebuffer_pinned {
        return state.framebuffer.clone();
    }

    if let Some(color_name) = state.offscreen_color_target.clone() {
        let color_res = resources.get(&color_name)?;
        let color_view = color_res.view.clone()?;
        let width = color_res.width;
        let height = color_res.height;
        if width == 0 || height == 0 {
            return None;
        }
        // Which shared pass matches the colour image's actual layout. The
        // tracker only answers for what was submitted, so inside a frame it
        // describes the *previous* frame's producer: choosing from it picks
        // the variant that was right last time. The readable variant is used
        // unconditionally here and `execute` transitions the image to its
        // initial layout (through `auto_layout`, which reads this list's
        // overlay, not the stale durable state).
        let readable = true;
        let render_pass = if readable {
            state.shared_render_pass_readable.clone()
        } else {
            state.shared_render_pass.clone()
        }?;
        // Remember the choice: the BeginRenderPass must use the same variant
        // the framebuffer was built with.
        state.shared_pass_in_use = Some(render_pass.clone());
        let depth_view = if let Some(depth_name) = state.offscreen_depth_target.as_ref() {
            let depth_res = resources.get(depth_name)?;
            if depth_res.width != width || depth_res.height != height {
                return None;
            }
            depth_res.view.clone()?
        } else {
            let target = state.depth_target.clone()?;
            // The documented gate: an image nobody wrote has no layout and
            // no contents, and attaching it as a depth test is a test
            // against nothing.
            if !target.is_written() {
                return None;
            }
            target.view(device, width, height)?
        };
        let same = state.offscreen_extent == Some((width, height))
            && state.offscreen_color_view.as_ref() == Some(&color_view)
            && state.offscreen_depth_view.as_ref() == Some(&depth_view)
            && state.shared_framebuffer_readable == Some(readable);
        if same {
            if let Some(fb) = state.shared_framebuffer.clone() {
                return Some(fb);
            }
        }
        let framebuffer = match device.create_gpu_framebuffer(&FramebufferDesc {
            render_pass,
            attachments: vec![
                FramebufferAttachment {
                    texture_view: color_view.clone(),
                    layer: 0,
                    mip_level: 0,
                },
                FramebufferAttachment {
                    texture_view: depth_view.clone(),
                    layer: 0,
                    mip_level: 0,
                },
            ],
            width,
            height,
            layers: 1,
        }) {
            Ok(framebuffer) => framebuffer,
            Err(e) => {
                crate::error!(
                    "water",
                    "the offscreen framebuffer could not be created: {e}"
                );
                return None;
            }
        };
        if let Some(old) = state.shared_framebuffer.take() {
            device.release_framebuffer(&old);
        }
        state.shared_framebuffer = Some(framebuffer.clone());
        state.offscreen_extent = Some((width, height));
        state.shared_framebuffer_readable = Some(readable);
        state.offscreen_color_view = Some(color_view);
        state.offscreen_depth_view = Some(depth_view);
        return Some(framebuffer);
    }

    let target = state.depth_target.clone()?;
    // Same gate as the offscreen path: only a written depth is readable.
    if !target.is_written() {
        return None;
    }
    let index = context.swapchain_image_index;
    let view = context
        .presentation_texture_views
        .get(index as usize)?
        .clone();
    let (width, height) = context.drawable_size();
    if width == 0 || height == 0 {
        return None;
    }
    let Some(depth_view) = target.view(device, width, height) else {
        return None;
    };
    let depth_generation = target.generation();
    let swapchain_generation = context.swapchain_generation;
    let extent = (width, height);
    // Same choice as the offscreen path: the pass must match the image's
    // actual layout.
    let readable = matches!(
        device.texture_layout(view.texture()),
        Some(crate::rhi::TextureLayout::ShaderReadOnlyOptimal)
    );
    let Some(render_pass) = (if readable {
        state.shared_render_pass_readable.clone()
    } else {
        state.shared_render_pass.clone()
    }) else {
        return None;
    };
    state.shared_pass_in_use = Some(render_pass.clone());
    let cache_valid = state.shared_framebuffer.is_some()
        && state.shared_framebuffer_depth_generation == Some(depth_generation)
        && state.shared_framebuffer_image == Some(index)
        && state.shared_framebuffer_swapchain_generation == Some(swapchain_generation)
        && state.shared_framebuffer_extent == Some(extent)
        && state.shared_framebuffer_readable == Some(readable);
    if cache_valid {
        return state.shared_framebuffer.clone();
    }
    // Bug #981: invalidate on any key change (image index, extent, swapchain
    // generation, or shared depth generation) to avoid stale framebuffer reuse.
    // Released, not dropped: the backend keeps a dropped object until device
    // teardown, so every invalidation would leak one (bug class №289).
    if let Some(old) = state.shared_framebuffer.take() {
        device.release_framebuffer(&old);
    }
    state.shared_framebuffer_depth_generation = Some(depth_generation);
    state.shared_framebuffer_image = Some(index);
    state.shared_framebuffer_swapchain_generation = Some(swapchain_generation);
    state.shared_framebuffer_extent = Some(extent);
    state.shared_framebuffer_readable = Some(readable);
    let framebuffer = match device.create_gpu_framebuffer(&FramebufferDesc {
        render_pass,
        attachments: vec![
            FramebufferAttachment {
                texture_view: view,
                layer: 0,
                mip_level: 0,
            },
            FramebufferAttachment {
                texture_view: depth_view,
                layer: 0,
                mip_level: 0,
            },
        ],
        width,
        height,
        layers: 1,
    }) {
        Ok(framebuffer) => framebuffer,
        Err(e) => {
            crate::error!("water", "the framebuffer could not be created: {e}");
            return None;
        }
    };
    state.shared_framebuffer = Some(framebuffer.clone());
    Some(framebuffer)
}

impl RenderPass for WaterPass {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn dependencies(&self) -> &[PassDependency] {
        self.base.dependencies()
    }

    fn outputs(&self) -> &[String] {
        self.base.outputs()
    }

    fn initialize(
        &mut self,
        _device: &crate::rhi::Device,
        _context: &RenderContext,
        _resources: &mut HashMap<String, GraphResource>,
    ) {
        // Everything the pass needs was built with the device in `create`. The
        // reflection and the refraction are set by the caller, because only the
        // caller knows what the scene looked like from the mirrored camera.
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        _scene: &mut Scene,
        resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        if !self.base.is_enabled() {
            return PassOutcome::skipped("disabled");
        }
        let Some(state) = self.state.as_ref() else {
            return PassOutcome::skipped("the pass has no state");
        };
        let Ok(mut state) = state.lock() else {
            return PassOutcome::skipped("the state lock is poisoned");
        };
        if state.items.is_empty() {
            return PassOutcome::skipped("no water surface to draw");
        }
        let device = context.device().clone();
        // The mirror rebuilds its reflection on a resize in the middle of a
        // frame. The shared slot is the only in-frame source of the new view;
        // refreshing here lets the input write below re-point binding 1 before
        // this pass draws, instead of sampling a destroyed image.
        let reflection_source = state.reflection_source.clone();
        if let Some(source) = reflection_source.as_ref() {
            if let Ok(current) = source.lock() {
                if let Some(view) = current.as_ref() {
                    state.reflection_view = Some(view.clone());
                }
            }
        }
        // Bug #808: wire real inputs from render-graph resources when the caller
        // has not set them explicitly. This makes execute not a stub when inputs
        // are present in the graph.
        if state.reflection_view.is_none() {
            if let Some(view) = resources
                .get("reflection")
                .or_else(|| resources.get("mirror_reflection"))
                .and_then(|r| r.view.clone())
            {
                state.reflection_view = Some(view);
            }
        }
        if state.refraction_view.is_none() {
            if let Some(view) = resources
                .get("refraction")
                .or_else(|| resources.get("scene_color"))
                .or_else(|| resources.get("color"))
                .and_then(|r| r.view.clone())
            {
                state.refraction_view = Some(view);
            }
        }
        let reflections_enabled = state.config.reflection_quality() != ReflectionQuality::None;
        // Bug #808: reflection/refraction inputs may be missing in production.
        // Prefer the real reflection when enabled; otherwise degrade to any
        // available color input so the shader receives valid textures and
        // mix(refraction, reflection, fresnel) stays defined. This is a small
        // runtime wiring/feature-gate improvement; full production reflection/
        // refraction render targets remain residual.
        let effective_reflection = if reflections_enabled {
            state
                .reflection_view
                .clone()
                .or_else(|| state.refraction_view.clone())
        } else {
            state
                .refraction_view
                .clone()
                .or_else(|| state.reflection_view.clone())
        };
        let effective_refraction = state
            .refraction_view
            .clone()
            .or_else(|| effective_reflection.clone());
        // Without any color input the shader has nothing valid to sample.
        if effective_reflection.is_none() && effective_refraction.is_none() {
            return PassOutcome::skipped(if reflections_enabled {
                "no reflection/refraction input: reflection enabled but no color source to sample"
            } else {
                "no reflection/refraction input: reflections disabled and no color source to sample"
            });
        }
        // Write the sampled inputs only when they differ from the last write:
        // they change on auto-wire or resize, not every frame, and
        // `write_descriptors` is a device call.
        let inputs = (
            effective_reflection,
            effective_refraction,
            state.normal_map_view.clone(),
        );
        if (inputs.0.is_some() || inputs.1.is_some())
            && state.written_inputs.as_ref() != Some(&inputs)
        {
            let reflection = inputs.0.clone().or_else(|| inputs.1.clone());
            let mut all_written = true;
            for set in state.descriptor_sets.iter() {
                for (binding, texture) in [(1u32, reflection.as_ref()), (3, inputs.2.as_ref())] {
                    let Some(texture) = texture else {
                        continue;
                    };
                    if !texture.has_gpu_backing() {
                        crate::error!(
                            "water",
                            "binding {binding} would get a texture view with no GPU backing"
                        );
                        continue;
                    }
                    if let Err(e) = device.write_descriptors(
                        set,
                        &[DescriptorWrite {
                            dst_set: set.clone(),
                            dst_binding: binding,
                            dst_array_element: 0,
                            descriptors: vec![DescriptorInfo::Texture(texture.clone(), None)],
                        }],
                    ) {
                        // A failed write leaves the binding at whatever it was
                        // (a null view at birth): the draw then samples garbage
                        // and validation names the descriptor, not this line.
                        crate::error!("water", "writing sampled binding {binding} failed: {e}");
                        all_written = false;
                    }
                }
            }
            if all_written {
                state.written_inputs = Some(inputs);
            }
        }
        // The shared-depth mode: the water is drawn over the picture the
        // opaque pass produced, and tested against the opaque geometry's depth.
        //
        // The water's **own** depth would be a depth of nothing: the pass
        // would clear it to the far plane, and the water would be in front of
        // every wall in the scene.
        // The same rule `resolve_shared_target` applies: an offscreen colour
        // and depth pair is the shared mode too. It used to be only
        // `depth_target`, which the production loop never sets, so the water
        // drew into its own unread image instead of the frame.
        let shared = state.offscreen_depth_target.is_some() || state.depth_target.is_some();

        // The target.
        //
        // In the shared mode the water is drawn into the image the renderer
        // acquired вЂ” the same image the opaque pass drew into, and the same
        // depth. The water's own image is a different size (it is the
        // reflection's size), and a framebuffer's attachments must all be the
        // size of the render area, so the two cannot share one framebuffer.
        let (framebuffer, render_pass, pipeline, width, height) = if shared {
            let Some(framebuffer) =
                resolve_shared_target(&mut state, context, device.as_ref(), resources)
            else {
                return PassOutcome::skipped("no target for the acquired image");
            };
            let Some(render_pass) = state
                .shared_pass_in_use
                .clone()
                .or_else(|| state.shared_render_pass.clone())
            else {
                return PassOutcome::skipped("the shared-depth render pass is missing");
            };
            let Some(pipeline) = state.shared_pipeline.clone() else {
                return PassOutcome::skipped("the shared-depth pipeline is missing");
            };
            let (width, height) = {
                let desc = framebuffer.desc();
                (desc.width, desc.height)
            };
            (framebuffer, render_pass, pipeline, width, height)
        } else {
            let Some(framebuffer) = state.framebuffer.clone() else {
                return PassOutcome::skipped("no framebuffer");
            };
            let resolution = state
                .output_texture
                .as_ref()
                .map(|texture| (texture.width(), texture.height()))
                .unwrap_or((0, 0));
            let (width, height) = resolution;
            (
                framebuffer,
                state.render_pass.clone(),
                state.pipeline.clone(),
                width,
                height,
            )
        };
        if width == 0 || height == 0 {
            return PassOutcome::skipped("the target has no size");
        }

        self.scratch_commands.clear();
        self.scratch_commands.reserve(8 + state.items.len() * 4);
        if shared {
            // The barrier between the opaque pass and this one.
            //
            // The order of the passes is not a memory dependency: the forward
            // pass wrote the depth and the colour, and without this the water
            // pass would read them without being guaranteed to see them. A
            // render pass's own dependencies do not cover the gap between two
            // render passes вЂ” the second pass's "external" subpass
            // dependencies would, and this render pass declares none.
            //
            // So the barrier is **before** the render pass starts: inside a
            // render pass instance a barrier needs a self-dependency, and the
            // render pass has none.
            //
            // The colour barrier is the readable variant's initial layout:
            // that pass begins in `SHADER_READ_ONLY`, and the image's producer
            // may have left it a colour attachment. The old layout comes from
            // the tracker via `auto_layout`.
            let texture_barriers = crate::render::passes::shared_color_transition(
                framebuffer
                    .desc()
                    .attachments
                    .first()
                    .map(|a| &a.texture_view),
                state.shared_framebuffer_readable == Some(true),
            );
            self.scratch_commands.push(Command::PipelineBarrier(
                crate::rhi::sync::barrier::PipelineBarrier {
                    src_stage: crate::rhi::PipelineStage::COLOR_ATTACHMENT_OUTPUT
                        | crate::rhi::PipelineStage::LATE_FRAGMENT_TESTS
                        // The old layout may be SHADER_READ_ONLY (that is
                        // exactly the readable case), and SHADER_READ is only
                        // legal from a shader stage.
                        | crate::rhi::PipelineStage::FRAGMENT_SHADER,
                    dst_stage: crate::rhi::PipelineStage::COLOR_ATTACHMENT_OUTPUT
                        | crate::rhi::PipelineStage::FRAGMENT_SHADER
                        | crate::rhi::PipelineStage::EARLY_FRAGMENT_TESTS,
                    memory_barriers: vec![crate::rhi::sync::barrier::MemoryBarrier {
                        src_access: crate::rhi::AccessFlags::COLOR_ATTACHMENT_WRITE
                            | crate::rhi::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                        dst_access: crate::rhi::AccessFlags::COLOR_ATTACHMENT_READ
                            | crate::rhi::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
                    }],
                    buffer_barriers: vec![],
                    texture_barriers,
                },
            ));
        }
        let clear_values = if shared {
            // The load operations ignore the clear values, and a render pass
            // with a load operation has nothing to clear.
            Vec::new()
        } else {
            vec![
                crate::rhi::ClearValue::color(0.0, 0.0, 0.0, 0.0),
                crate::rhi::ClearValue::depth_stencil(1.0, 0),
            ]
        };
        self.scratch_commands.push(Command::BeginRenderPass(
            crate::rhi::command::pass::render::RenderPassBeginInfo {
                render_pass,
                framebuffer,
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: crate::rhi::Extent2D { width, height },
                },
                clear_values,
            },
        ));
        self.scratch_commands
            .push(Command::SetViewport(crate::rhi::Viewport {
                x: 0.0,
                y: 0.0,
                width: width as f32,
                height: height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }));
        self.scratch_commands.push(Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: crate::rhi::Extent2D { width, height },
        }));
        self.scratch_commands
            .push(Command::BindGraphicsPipeline(pipeline.clone()));

        for (index, item) in state.items.iter().enumerate() {
            let Some(descriptor_set) = state.descriptor_sets.get(index) else {
                continue;
            };
            self.scratch_commands.push(Command::BindDescriptorSets {
                pipeline: pipeline.clone(),
                first_set: 0,
                sets: vec![descriptor_set.clone()],
            });
            self.scratch_commands.push(Command::BindVertexBuffers {
                first_binding: 0,
                buffers: vec![((*item.vertex_buffer).clone(), 0)],
            });
            self.scratch_commands.push(Command::BindIndexBuffer {
                buffer: (*item.index_buffer).clone(),
                offset: 0,
                index_type: match item.index_type {
                    crate::render::meshes::IndexType::U16 => crate::rhi::IndexType::U16,
                    crate::render::meshes::IndexType::U32 => crate::rhi::IndexType::U32,
                    crate::render::meshes::IndexType::U8 => {
                        crate::warn!("water", "{}: 8-bit indices are not supported", item.name);
                        continue;
                    }
                },
            });
            self.scratch_commands.push(Command::DrawIndexed {
                index_count: item.index_count,
                instance_count: 1,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            });
        }

        self.scratch_commands.push(Command::EndRenderPass);
        for command in self.scratch_commands.drain(..) {
            if !encoder.record(command) {
                crate::error!(
                    "water",
                    "a command was rejected: the encoder is not recording"
                );
                return PassOutcome::skipped("the encoder rejected a command");
            }
        }
        PassOutcome::recorded()
    }

    fn is_enabled(&self) -> bool {
        self.base.is_enabled()
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.base.set_enabled(enabled);
    }
}

impl Default for WaterPass {
    fn default() -> Self {
        Self::new(WaterConfig::default())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::*;
    use crate::rhi::backend::common::BackendResource;
    use crate::rhi::{GraphicsApi, PhysicalDevice, PhysicalDeviceType, Queue, QueueFlags};

    /// What the backend was asked to release.
    #[derive(Default)]
    struct Releases {
        framebuffers: AtomicUsize,
    }

    /// A device with no GPU that records framebuffer releases, so a dropped
    /// handle shows up as a missing count.
    struct CountingBackend {
        releases: Arc<Releases>,
    }

    impl BackendResource for CountingBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }

        fn release_framebuffer(&self, _framebuffer: &Framebuffer) {
            self.releases.framebuffers.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counting_device() -> (Arc<crate::rhi::Device>, Arc<Releases>) {
        let releases = Arc::new(Releases::default());
        let device = Arc::new(crate::rhi::Device::from_parts(
            PhysicalDevice {
                name: "water framebuffer test".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: PhysicalDeviceType::Cpu,
                features: Default::default(),
                limits: Default::default(),
                memory_properties: Default::default(),
                queue_families: Vec::new(),
            },
            vec![Queue {
                family_index: 0,
                index: 0,
                flags: QueueFlags::GRAPHICS,
            }],
            Box::new(CountingBackend {
                releases: releases.clone(),
            }),
        ));
        (device, releases)
    }

    fn empty_state() -> WaterPassState {
        WaterPassState {
            pipeline: GraphicsPipeline::new(Default::default()),
            shared_pipeline: None,
            descriptor_layout: DescriptorSetLayout::new(Default::default()),
            descriptor_sets: Vec::new(),
            uniform_buffers: Vec::new(),
            items: Vec::new(),
            render_pass: crate::rhi::RenderPass::new(Default::default()),
            shared_render_pass: None,
            shared_render_pass_readable: None,
            shared_pass_in_use: None,
            output_texture: None,
            output_view: None,
            depth_texture: None,
            depth_view: None,
            depth_target: None,
            normal_map: None,
            normal_map_view: None,
            reflection_view: None,
            reflection_source: None,
            refraction_view: None,
            config: WaterConfig::default(),
            framebuffer: None,
            framebuffer_pinned: false,
            shared_framebuffer: Some(Framebuffer::new(Default::default())),
            shared_framebuffer_depth_generation: Some(1),
            shared_framebuffer_image: Some(0),
            shared_framebuffer_swapchain_generation: Some(1),
            written_inputs: None,
            shared_framebuffer_extent: Some((64, 64)),
            shared_framebuffer_readable: Some(false),
            offscreen_color_target: Some("color".to_string()),
            offscreen_depth_target: None,
            offscreen_color_view: None,
            offscreen_depth_view: None,
            offscreen_extent: None,
        }
    }

    /// Bug №363 (the surviving shape): the cached shared framebuffer is
    /// replaced when the composition target changes, and the old one must go
    /// through the device instead of being dropped into the backend's
    /// teardown list. The same target must leave it alone.
    #[test]
    fn changing_offscreen_targets_releases_the_cached_shared_framebuffer() {
        let (device, releases) = counting_device();
        let shared: SharedState = Arc::new(Mutex::new(empty_state()));

        WaterPass::set_offscreen_targets(&shared, &device, Some("color".to_string()), None);
        assert_eq!(
            releases.framebuffers.load(Ordering::SeqCst),
            0,
            "an unchanged target keeps the cached framebuffer"
        );

        WaterPass::set_offscreen_targets(&shared, &device, Some("other".to_string()), None);
        assert_eq!(
            releases.framebuffers.load(Ordering::SeqCst),
            1,
            "a changed target must release the old framebuffer through the device"
        );
        assert!(shared
            .lock()
            .expect("the state lock")
            .shared_framebuffer
            .is_none());

        WaterPass::set_offscreen_targets(&shared, &device, Some("other".to_string()), None);
        assert_eq!(
            releases.framebuffers.load(Ordering::SeqCst),
            1,
            "nothing new is cached, so nothing new is released"
        );
    }
}
