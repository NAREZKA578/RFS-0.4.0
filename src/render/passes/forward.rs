//! Forward Pass
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Draws the scene lit: the geometry, the lights, and the shadow map. It is the
//! forward path, and it is the consumer of the shadow map — without it the
//! shadow pass writes a picture nobody looks at.
//!
//! The lights come from the **clustering pass's own buffer**. That is the
//! whole point of the clustering: the clustering pass bins the lights into
//! the screen's clusters, and the indices it writes are indices into *that*
//! buffer. A forward pass with its own light buffer would have indices that
//! point at other lights, and the picture would be lit by whatever happened to
//! be at those places.
//!
//! The shadow is a **cascade**: a directional light's shadow is cut into
//! several maps by the distance from the camera, and the fragment picks the
//! map that covers its depth. The near cascade is detailed and the far one is
//! coarse, which is the whole reason a cascade exists.
//!
//! Two uniform blocks, because the two have different lifetimes: the camera
//! and the item's model matrix change per item, and the cascades and the grid
//! change per frame.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use glam::{Mat4, Vec3};

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::passes::base::BaseRenderPass;
use crate::render::passes::cluster::{ClusterConfig, MAX_LIGHTS_PER_CLUSTER};
use crate::render::passes::depth_target::DepthTarget;
use crate::render::passes::geometry::GeometryItem;
use crate::render::scene::Scene;
use crate::rhi::{
    Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout, DescriptorWrite,
    Framebuffer, FramebufferAttachment, FramebufferDesc, GraphicsPipeline, Offset2D, Rect2D,
};

/// The per-item uniform block, matching `forward.wgsl`'s `ItemUniforms`:
/// `mat4 view_projection` + `mat4 model` = 128 bytes.
const ITEM_UNIFORM_SIZE: u64 = 16 * 4 * 2;

/// The per-frame uniform block, matching `forward.wgsl`'s `FrameUniforms`:
/// `mat4 light_space[4]` + five `vec4` = 256 + 80 = 336 bytes.
///
/// The array of matrices is four `mat4`s, and a uniform array of matrices has
/// a stride of 64 bytes — the same as the matrix itself, so the offsets below
/// are the offsets in the shader.
const FRAME_UNIFORM_SIZE: u64 = 16 * 4 * 4 + 4 * 4 * 5;

/// The number of cascades the shader knows about.
///
/// The shader has four shadow map bindings, so it can name four cascades. The
/// light may have fewer: the count comes in the frame's uniform, and the
/// shader clamps to it, so a light with two cascades never sends a fragment to
/// a map that was never rendered.
pub const MAX_CASCADES: usize = 4;

/// Everything the pass needs to record, shared with the caller.
pub struct ForwardPassState {
    pub pipeline: GraphicsPipeline,
    pub descriptor_layout: DescriptorSetLayout,
    /// One descriptor set per item, in the same order as `items`.
    pub descriptor_sets: Vec<DescriptorSet>,
    /// One uniform buffer per item, in the same order as `items`.
    pub uniform_buffers: Vec<crate::rhi::Buffer>,
    /// The frame's uniform: the cascades, the grid, the ambient term.
    pub frame_uniform: crate::rhi::Buffer,
    pub items: Vec<GeometryItem>,
    pub render_pass: crate::rhi::RenderPass,
    /// The shadow maps the pass reads.
    ///
    /// The fragment picks the cascade by its depth, and the map has to be the
    /// one the shadow pass rendered into for that cascade — the two agree
    /// because they use the same matrix.
    pub shadow_views: Vec<crate::rhi::TextureView>,
    /// The comparison sampler the shadow maps are read with.
    ///
    /// A depth image may only be filtered by a comparison sampler, and the RHI
    /// refuses anything else (§683).
    pub shadow_sampler: Option<crate::rhi::Sampler>,
    /// The lights, from the clustering pass's buffer.
    pub lights_buffer: Option<crate::rhi::Buffer>,
    /// The cluster indices, from the clustering pass's buffer.
    pub cluster_indices_buffer: Option<crate::rhi::Buffer>,
    /// The grid the clusters are cut into. It has to be the clustering pass's
    /// own grid: the fragment computes the cluster's number from it, and the
    /// clustering pass wrote the light's index under that number.
    pub cluster_config: ClusterConfig,
    /// The light that casts the shadows: its index in the lights buffer.
    ///
    /// The other lights have no map, and a light with no map is not in shadow.
    pub shadow_light_index: u32,
    /// The camera's near and far planes.
    ///
    /// The cluster's slices and the cascades are cut in the distance between
    /// them, so the shader needs both to turn a depth into a slice.
    pub near: f32,
    pub far: f32,
    pub framebuffer: Option<Framebuffer>,
    pub framebuffer_pinned: bool,
    pub framebuffer_image: Option<u32>,
    pub framebuffer_extent: Option<(u32, u32)>,
    pub framebuffer_generation: Option<u64>,
    /// The generation of the shared depth the framebuffer was built with.
    pub framebuffer_depth_generation: Option<u64>,
    /// The depth the geometry is tested against, and the one the transparent
    /// and the water passes are tested against.
    ///
    /// It is the frame's shared depth, not the pass's own: the transparent
    /// objects and the water have to be in front of the *opaque* geometry, and
    /// a depth of their own would be a depth of nothing.
    pub depth: DepthTarget,
    /// Bug №806: bindings 2-8 (shadows/sampler/lights/clusters) change rarely;
    /// skip per-item-per-frame descriptor writes when unchanged.
    pub descriptors_dirty: bool,
    /// Bug #813: reusable per-frame command buffer to avoid allocations.
    command_scratch: Vec<Command>,
    /// Bug #813: reusable descriptor write scratch when descriptors are dirty.
    write_scratch: Vec<DescriptorWrite>,
    /// Optional graph resource name for offscreen color target. When set, resolve_target
    /// uses this graph texture instead of swapchain presentation images.
    offscreen_color_target: Option<String>,
    /// Optional graph resource name for offscreen depth target. When set with
    /// offscreen_color_target, uses this graph depth view instead of pass-owned depth.
    offscreen_depth_target: Option<String>,
    /// Cached color view for offscreen target change detection.
    offscreen_color_view: Option<crate::rhi::TextureView>,
    /// Cached depth view for offscreen target change detection.
    offscreen_depth_view: Option<crate::rhi::TextureView>,
    /// Expected color format for framebuffer/render-pass compatibility.
    color_format: crate::rhi::Format,
}
/// Shared handle to the pass state.
pub type SharedState = Arc<Mutex<ForwardPassState>>;

/// The light the pass lights the scene with.
///
/// The light's numbers live in the clustering pass's buffer, so this is only
/// the description of the light — what the caller writes into that buffer and
/// what the shadow's matrix is computed from.
///
/// Bug #129: this is re-exported from [`crate::render::lighting::light`], where
/// it is now the single definition. The forward pass still does not consume it
/// in its render path; the conversions on `Light` are the bridge.
pub use crate::render::lighting::light::ForwardLight;

/// Forward pass.
pub struct ForwardPass {
    base: BaseRenderPass,
    state: Option<SharedState>,
}

impl ForwardPass {
    /// Build a pass with no GPU objects yet.
    pub fn new() -> Self {
        let mut base = BaseRenderPass::new("forward");
        // The shadow map is produced by the shadow pass, and the pass has to
        // come after it: the map is the whole point of the shadow pass.
        base.add_dependency(
            "shadow",
            "shadow_map",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        // The clusters are produced by the clustering pass, and the pass reads
        // the light's index out of them.
        base.add_dependency(
            "cluster",
            "clusters",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_output("swapchain");
        Self { base, state: None }
    }

    /// Build a pass around a new shared state and return both.
    pub fn with_state(state: ForwardPassState) -> (Self, SharedState) {
        let mut base = BaseRenderPass::new("forward");
        base.add_dependency(
            "shadow",
            "shadow_map",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_dependency(
            "cluster",
            "clusters",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_output("swapchain");
        let shared: SharedState = Arc::new(Mutex::new(state));
        let pass = Self {
            base,
            state: Some(shared.clone()),
        };
        (pass, shared)
    }

    /// Build a forward pass with real GPU objects.
    pub fn create(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        color_format: crate::rhi::Format,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::error::RhiError;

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
            .map_err(|e| RhiError::BackendError(format!("the forward render pass: {e}")))?;

        Self::create_with_render_pass(device, items, color_format, render_pass, spirv)
    }

    /// The render pass for composing over an existing frame.
    ///
    /// Colour and depth are **loaded**, not cleared: the sky and the sea were
    /// drawn by earlier passes, and the forward pass adds the lit opaque scene
    /// on top of them, tested against the same depth. The colour is left
    /// readable for the post chain that samples it.
    pub fn composition_render_pass_desc(
        color_format: crate::rhi::Format,
        depth_format: crate::rhi::Format,
    ) -> crate::rhi::RenderPassDesc {
        crate::rhi::RenderPassDesc {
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
                    format: depth_format,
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
        }
    }

    /// [`Self::create`] over a render pass the caller built.
    ///
    /// The caller owns the pass when the frame's composition does: an
    /// offscreen forward target must end in the layout its consumers sample
    /// (`ShaderReadOnlyOptimal`), while the built-in pass ends in
    /// `ColorAttachmentOptimal` for a presentation it does not actually
    /// perform. Sharing one render pass with the composed geometry path is
    /// how the two agree without a second copy of the attachment description.
    pub fn create_with_render_pass(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        color_format: crate::rhi::Format,
        render_pass: crate::rhi::RenderPass,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            DepthStencilState, GraphicsPipelineDesc, InputAssemblyState, MultisampleState,
            PipelineShaderStage, RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        // The descriptor layout: the item's uniform, the frame's uniform, the
        // four cascade maps, the comparison sampler, the lights and the
        // cluster indices.
        let descriptor_layout = device
            .create_descriptor_set_layout(
                &crate::rhi::descriptor::layout::DescriptorSetLayoutDesc {
                    bindings: vec![
                        // 0: the item's uniform.
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 0,
                            ty: crate::rhi::DescriptorType::UniformBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::VERTEX
                                | crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        // 1: the frame's uniform.
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 1,
                            ty: crate::rhi::DescriptorType::UniformBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::VERTEX
                                | crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        // 2..=5: the cascade maps.
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 2,
                            ty: crate::rhi::DescriptorType::SampledTexture,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 3,
                            ty: crate::rhi::DescriptorType::SampledTexture,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 4,
                            ty: crate::rhi::DescriptorType::SampledTexture,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 5,
                            ty: crate::rhi::DescriptorType::SampledTexture,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        // 6: the comparison sampler.
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 6,
                            ty: crate::rhi::DescriptorType::Sampler,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        // 7: the lights.
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 7,
                            ty: crate::rhi::DescriptorType::StorageBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                        // 8: the cluster indices.
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 8,
                            ty: crate::rhi::DescriptorType::StorageBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::FRAGMENT,
                            immutable_samplers: None,
                        },
                    ],
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the forward descriptor layout: {e}")))?;

        // The comparison sampler: a depth image may only be filtered by one,
        // and the RHI refuses anything else for a depth view (§683).
        let shadow_sampler =
            device.create_sampler_from_desc(&crate::rhi::resource::SamplerDesc {
                mag_filter: crate::rhi::FilterMode::Linear,
                min_filter: crate::rhi::FilterMode::Linear,
                address_mode_u: crate::rhi::AddressMode::ClampToEdge,
                address_mode_v: crate::rhi::AddressMode::ClampToEdge,
                compare_enable: true,
                compare_op: crate::rhi::CompareOp::LessOrEqual,
                ..Default::default()
            })?;

        let frame_uniform = device
            .create_buffer(FRAME_UNIFORM_SIZE, crate::rhi::BufferUsage::UNIFORM, true)
            .map_err(|e| RhiError::BackendError(format!("the forward frame uniform: {e}")))?;

        let mut uniform_buffers = Vec::with_capacity(items.len());
        let mut descriptor_sets = Vec::with_capacity(items.len());
        for _ in 0..items.len() {
            let uniform = device
                .create_buffer(ITEM_UNIFORM_SIZE, crate::rhi::BufferUsage::UNIFORM, true)
                .map_err(|e| RhiError::BackendError(format!("the forward item uniform: {e}")))?;
            let set = device.create_descriptor_set(&descriptor_layout)?;
            device.write_descriptors(
                &set,
                &[
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(
                            uniform.clone(),
                            0,
                            ITEM_UNIFORM_SIZE,
                        )],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(
                            frame_uniform.clone(),
                            0,
                            FRAME_UNIFORM_SIZE,
                        )],
                    },
                ],
            )?;
            uniform_buffers.push(uniform);
            descriptor_sets.push(set);
        }

        // One module per stage: SPIR-V carries both entry points, DXIL not.
        let stages: crate::rhi::ShaderStages = spirv.into();
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.vertex,
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some("forward".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the forward shader module: {e}")))?;
        let fragment_module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.fragment,
                format: ShaderFormat::SpirV,
                entry_point: Some("fs_main".into()),
                name: Some("forward fragment".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the forward fragment module: {e}")))?;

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
            // The scene is opaque: the forward pass writes the colour, it does
            // not mix it. The blend state still has to declare the attachment
            // the render pass has, though — a pipeline whose colour blend
            // state declares no attachments against a render pass with one is
            // invalid, and an invalid pipeline draws nothing.
            color_blend_state: Some(crate::rhi::ColorBlendState {
                attachments: vec![crate::rhi::ColorBlendAttachment {
                    blend_enable: false,
                    color_write_mask: crate::rhi::ColorComponentFlags::R
                        | crate::rhi::ColorComponentFlags::G
                        | crate::rhi::ColorComponentFlags::B
                        | crate::rhi::ColorComponentFlags::A,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        desc.depth_stencil_state = Some(DepthStencilState::enabled());
        // №642: the refusal of the backend is a returned Err now, so the old
        // has_gpu_backing() guard has nothing to guard against — an Ok value
        // is one the backend built.
        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, &render_pass, &[&descriptor_layout])?;

        Ok(Self::with_state(ForwardPassState {
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            frame_uniform,
            items,
            render_pass,
            shadow_views: Vec::new(),
            shadow_sampler: Some(shadow_sampler),
            lights_buffer: None,
            cluster_indices_buffer: None,
            cluster_config: ClusterConfig::default(),
            shadow_light_index: 0,
            near: 0.1,
            far: 100.0,
            framebuffer: None,
            framebuffer_pinned: false,
            framebuffer_image: None,
            framebuffer_extent: None,
            framebuffer_generation: None,
            framebuffer_depth_generation: None,
            depth: DepthTarget::new(),
            descriptors_dirty: true,
            command_scratch: Vec::new(),
            write_scratch: Vec::new(),
            offscreen_color_target: None,
            offscreen_depth_target: None,
            offscreen_color_view: None,
            offscreen_depth_view: None,
            color_format,
        }))
    }

    /// The shadow maps the pass reads, one per cascade.
    ///
    /// The maps have to be the ones the shadow pass rendered into, in the same
    /// order: the fragment picks the cascade by its depth and the map has to
    /// be the one that covers that depth.
    pub fn set_shadow_maps(state: &SharedState, views: Vec<crate::rhi::TextureView>) {
        let Ok(mut state) = state.lock() else {
            return;
        };
        // Bug #806: only mark dirty when the actual shadow bindings change.
        if state.shadow_views != views {
            state.shadow_views = views;
            state.descriptors_dirty = true;
        }
    }

    /// Bug #851/#854: clear consumer API - copy all cascade shadow views from a
    /// producer ShadowPass. Mirror/other consumers can use this or `set_shadow_maps`.
    pub fn sync_shadow_maps_from(
        state: &SharedState,
        shadow: &crate::render::passes::shadow::SharedState,
    ) {
        let views = crate::render::passes::shadow::ShadowPass::shadow_views(shadow);
        if !views.is_empty() {
            Self::set_shadow_maps(state, views);
        }
    }

    /// Bug #854: clear consumer API - wire shadow cascade views from render-graph
    /// resources. Returns the number of depth views applied. Useful for explicit
    /// producer wiring/tests; execute() also auto-wires when shadow_views is empty.
    pub fn sync_shadow_maps_from_resources(
        state: &SharedState,
        resources: &HashMap<String, GraphResource>,
    ) -> usize {
        let views = Self::collect_shadow_views_from_resources(resources);
        if views.is_empty() {
            return 0;
        }
        let count = views.len();
        Self::set_shadow_maps(state, views);
        count
    }

    /// Bug #854: collect shadow depth views from graph resources using canonical
    /// and per-cascade names. This keeps auto-wire behavior consistent between
    /// ForwardPass and MirrorPass without making tests or callers depend on
    /// producer internals.
    pub fn collect_shadow_views_from_resources(
        resources: &HashMap<String, GraphResource>,
    ) -> Vec<crate::rhi::TextureView> {
        let mut wired: Vec<crate::rhi::TextureView> = Vec::new();
        for i in 0..MAX_CASCADES {
            let n0 = format!("shadow_map_{i}");
            let n1 = format!("shadow_map_cascade_{i}");
            let n2 = format!("shadow_cascade_{i}");
            let found = resources
                .get(&n0)
                .or_else(|| resources.get(&n1))
                .or_else(|| resources.get(&n2))
                .or_else(|| {
                    if i == 0 {
                        resources.get("shadow_map")
                    } else {
                        None
                    }
                });
            let Some(resource) = found else {
                break;
            };
            let is_depth = matches!(
                resource.format,
                crate::rhi::Format::D32_SFLOAT
                    | crate::rhi::Format::D32_SFLOAT_S8_UINT
                    | crate::rhi::Format::D24_UNORM_S8_UINT
                    | crate::rhi::Format::D16_UNORM
            );
            if !is_depth {
                break;
            }
            let Some(view) = resource.view.clone() else {
                break;
            };
            let dup = wired.last().is_some_and(|v| v == &view);
            if !dup {
                wired.push(view);
            }
        }
        wired
    }

    /// Configure offscreen graph-resource targets. When set, the pass renders into
    /// named graph resources instead of swapchain presentation images. Pass `None`
    /// to return to swapchain rendering.
    pub fn set_offscreen_targets(
        state: &SharedState,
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
            // The framebuffer is NOT dropped here: this path has no device to
            // release it with, and a dropped framebuffer stays in the backend's
            // teardown list (bug class №289). Clearing the views and the image
            // key is enough to make `resolve_target` rebuild it, and that path
            // releases the old one first.
            state.framebuffer_pinned = false;
            state.framebuffer_image = None;
            state.offscreen_color_view = None;
            state.offscreen_depth_view = None;
            state.framebuffer_depth_generation = None;
        }
    }

    /// The clustering pass's buffers: the lights and the cluster indices.
    ///
    /// The forward pass reads the light's numbers out of the **same** buffer
    /// the clustering binned from, because the indices in the cluster are
    /// indices into that buffer. A different buffer would give a picture lit by
    /// whatever happens to be at those places.
    pub fn set_cluster_buffers(
        state: &SharedState,
        lights: crate::rhi::Buffer,
        indices: crate::rhi::Buffer,
        config: ClusterConfig,
    ) {
        let Ok(mut state) = state.lock() else {
            return;
        };
        // Bug #806: bindings 7-8 point at these buffers; only dirty when the
        // actual buffer handles change, not on every frame's resubmit.
        let buffers_changed = state.lights_buffer.as_ref() != Some(&lights)
            || state.cluster_indices_buffer.as_ref() != Some(&indices);
        state.lights_buffer = Some(lights);
        state.cluster_indices_buffer = Some(indices);
        state.cluster_config = config;
        if buffers_changed {
            state.descriptors_dirty = true;
        }
    }

    /// Pin the framebuffer the scene is drawn into.
    pub fn set_framebuffer(state: &SharedState, framebuffer: Option<Framebuffer>) {
        if let Ok(mut state) = state.lock() {
            let pinned = framebuffer.is_some();
            state.framebuffer = framebuffer;
            state.framebuffer_pinned = pinned;
        }
    }

    /// The frame's shared depth: the one the opaque geometry's depth goes
    /// into, and the one the transparent objects and the water are tested
    /// against.
    ///
    /// The caller creates it and hands the same handle to every pass that
    /// needs it, because the passes cannot find each other's depth: the
    /// forward pass writes it, and the transparent and the water passes read
    /// it, and a pass that read a *different* depth would be testing against
    /// nothing.
    pub fn set_depth_target(state: &SharedState, depth: DepthTarget) {
        if let Ok(mut state) = state.lock() {
            state.depth = depth;
        }
    }

    /// Refresh the items' model matrices from the scene.
    ///
    /// The items are the meshes and they are built once; the transforms move
    /// every frame (a sailing hull, a shell marker). Without this the pass
    /// draws the scene as it stood when the pass was created, which is exactly
    /// what a live match is not. Returns how many items were refreshed.
    pub fn update_models(state: &SharedState, scene: &Scene) -> usize {
        let Ok(mut state) = state.lock() else {
            return 0;
        };
        let mut updated = 0;
        for item in &mut state.items {
            let Some(entity_id) = item.entity_id else {
                continue;
            };
            let Some(entity) = scene.get_entity(entity_id) else {
                continue;
            };
            let Some(transform) = entity.transform() else {
                continue;
            };
            item.model = transform.matrix();
            updated += 1;
        }
        updated
    }

    /// The camera's matrices, the cascades and the ambient term.
    ///
    /// The `light_space` matrices are the shadow pass's own: the fragment
    /// turns its world position into the light's space with them, and the
    /// shadow map holds the depth in that space, so the two have to be the
    /// same matrices.
    ///
    /// The `splits` are the distances at which the cascades end, and the
    /// `cascade_count` is how many of them there are.
    #[allow(clippy::too_many_arguments)]
    pub fn update_uniforms(
        state: &SharedState,
        device: &crate::rhi::Device,
        view: Mat4,
        projection: Mat4,
        light_space: &[Mat4],
        splits: &[f32],
        cascade_count: usize,
        shadow_light_index: u32,
        near: f32,
        far: f32,
        ambient: Vec3,
    ) -> bool {
        let Ok(state) = state.lock() else {
            return false;
        };
        let view_projection = projection * view;

        // The frame's uniform: the cascades, the grid, the ambient term.
        //
        // The floats and the integers share the buffer, and the integers are
        // written as the *bits* of a float: writing `1.0` puts 0x3F800000
        // there, and the shader would read 1065353216.
        let mut frame = [0u32; (FRAME_UNIFORM_SIZE / 4) as usize];
        for (index, matrix) in light_space.iter().take(MAX_CASCADES).enumerate() {
            let start = index * 16;
            for (offset, value) in matrix.to_cols_array().iter().enumerate() {
                frame[start + offset] = value.to_bits();
            }
        }
        // The grid: the tiles in x and y, the depth slices, the near plane.
        //
        // The offsets are the ones the shader's struct produces: the array of
        // matrices takes 4 * 64 bytes, and each `vec4` after it takes 16.
        let grid = [
            state.cluster_config.tiles_x as f32,
            state.cluster_config.tiles_y as f32,
            state.cluster_config.depth_slices as f32,
            near,
        ];
        for (offset, value) in grid.iter().enumerate() {
            frame[64 + offset] = value.to_bits();
        }
        // The planes: the far plane.
        let planes = [far, 0.0, 0.0, 0.0];
        for (offset, value) in planes.iter().enumerate() {
            frame[68 + offset] = value.to_bits();
        }
        // The splits: the distances at which the cascades end.
        for (offset, value) in splits.iter().take(4).enumerate() {
            frame[72 + offset] = value.to_bits();
        }
        // The ambient term.
        let ambient = [ambient.x, ambient.y, ambient.z, 1.0];
        for (offset, value) in ambient.iter().enumerate() {
            frame[76 + offset] = value.to_bits();
        }
        // The control: the light that casts the shadows, and the count again.
        frame[80] = shadow_light_index;
        // The shader indexes both the cascade map and its matrix with this
        // count: more cascades than either list has would sample a map that
        // was never rendered with a matrix that was never written.
        let cascade_count = cascade_count
            .min(light_space.len())
            .min(state.shadow_views.len().max(1))
            .min(MAX_CASCADES);
        frame[81] = cascade_count as u32;

        let mut ok = true;
        if device.upload_buffer(&state.frame_uniform, &frame).is_err() {
            ok = false;
        }

        for (index, item) in state.items.iter().enumerate() {
            let Some(buffer) = state.uniform_buffers.get(index) else {
                continue;
            };
            let mut data = [0u32; (ITEM_UNIFORM_SIZE / 4) as usize];
            for (offset, value) in view_projection.to_cols_array().iter().enumerate() {
                data[offset] = value.to_bits();
            }
            for (offset, value) in item.model.to_cols_array().iter().enumerate() {
                data[16 + offset] = value.to_bits();
            }
            if device.upload_buffer(buffer, &data).is_err() {
                ok = false;
            }
        }
        ok
    }
}

/// The framebuffer the scene is drawn into this frame.
fn resolve_target(
    state: &mut ForwardPassState,
    context: &RenderContext,
    device: &crate::rhi::Device,
    resources: &HashMap<String, GraphResource>,
) -> Option<Framebuffer> {
    if state.framebuffer_pinned {
        return state.framebuffer.clone();
    }

    // Offscreen graph-resource target path: explicit composition target.
    if let Some(color_name) = state.offscreen_color_target.clone() {
        let color_res = resources.get(&color_name)?;
        if color_res.format != state.color_format {
            crate::warn!(
                "forward",
                "offscreen color target {:?} format {:?} != pass format {:?}",
                color_name,
                color_res.format,
                state.color_format
            );
            return None;
        }
        let color_view = color_res.view.clone()?;
        let width = color_res.width;
        let height = color_res.height;
        if width == 0 || height == 0 {
            return None;
        }
        let depth_view = if let Some(depth_name) = state.offscreen_depth_target.as_ref() {
            let depth_res = resources.get(depth_name)?;
            if depth_res.width != width || depth_res.height != height {
                return None;
            }
            if !depth_res.format.is_depth() {
                crate::warn!(
                    "forward",
                    "offscreen depth target {:?} format {:?} is not a depth format",
                    depth_name,
                    depth_res.format
                );
                return None;
            }
            depth_res.view.clone()?
        } else {
            state.depth.view(device, width, height)?
        };
        let same = state.framebuffer_extent == Some((width, height))
            && state.offscreen_color_view.as_ref() == Some(&color_view)
            && state.offscreen_depth_view.as_ref() == Some(&depth_view);
        if same {
            if let Some(fb) = state.framebuffer.clone() {
                return Some(fb);
            }
        }
        let framebuffer = match device.create_gpu_framebuffer(&FramebufferDesc {
            render_pass: state.render_pass.clone(),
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
                    "forward",
                    "the offscreen framebuffer could not be created: {e}"
                );
                return None;
            }
        };
        if let Some(old) = state.framebuffer.take() {
            device.release_framebuffer(&old);
        }
        state.framebuffer = Some(framebuffer.clone());
        state.framebuffer_extent = Some((width, height));
        state.framebuffer_image = None;
        state.offscreen_color_view = Some(color_view);
        state.offscreen_depth_view = Some(depth_view);
        return Some(framebuffer);
    }

    let index = context.swapchain_image_index;
    let Some(view) = context.presentation_texture_views.get(index as usize) else {
        return None;
    };
    let (width, height) = context.drawable_size();
    if width == 0 || height == 0 {
        return None;
    }
    // A cache key change releases the old framebuffer instead of dropping it
    // (bug class №289: a dropped object lives until device teardown).
    if state.framebuffer_generation != Some(context.swapchain_generation) {
        if let Some(old) = state.framebuffer.take() {
            device.release_framebuffer(&old);
        }
        state.framebuffer_generation = Some(context.swapchain_generation);
    }
    if state.framebuffer_extent != Some((width, height)) {
        if let Some(old) = state.framebuffer.take() {
            device.release_framebuffer(&old);
        }
        state.framebuffer_extent = Some((width, height));
    }
    let Some(depth_view) = state.depth.view(device, width, height) else {
        return None;
    };
    let depth_generation = state.depth.generation();
    if state.framebuffer_depth_generation != Some(depth_generation) {
        if let Some(old) = state.framebuffer.take() {
            device.release_framebuffer(&old);
        }
        state.framebuffer_depth_generation = Some(depth_generation);
    }
    if state.framebuffer_image == Some(index) {
        if let Some(framebuffer) = state.framebuffer.clone() {
            return Some(framebuffer);
        }
    }
    let framebuffer = match device.create_gpu_framebuffer(&FramebufferDesc {
        render_pass: state.render_pass.clone(),
        attachments: vec![
            FramebufferAttachment {
                texture_view: view.clone(),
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
            crate::error!("forward", "the framebuffer could not be created: {e}");
            return None;
        }
    };
    // The cached slot may hold another acquired image's framebuffer; dropping
    // it would leave it in the backend list until device teardown, one per
    // image change (bug class №289).
    if let Some(old) = state.framebuffer.take() {
        device.release_framebuffer(&old);
    }
    state.framebuffer_image = Some(index);
    state.framebuffer = Some(framebuffer.clone());
    Some(framebuffer)
}

/// Whether the recorded frame attached the shared [`DepthTarget`].
///
/// A pinned framebuffer carries its own attachments, and the offscreen path
/// uses a graph depth view when one was named. Otherwise the depth attachment
/// is the shared target, and this pass wrote it.
fn attaches_shared_depth(pinned: bool, offscreen_depth: bool) -> bool {
    !pinned && !offscreen_depth
}

impl RenderPass for ForwardPass {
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
        // shadow maps and the clustering pass's buffers are set by the caller,
        // because only the caller knows which passes produced them.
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
            return PassOutcome::skipped("no items to draw");
        }
        // Without the shadow maps there is nothing to compare the fragment's
        // depth against, and the shadow map is the point of the pass.
        if state.shadow_views.is_empty() {
            // Bug №851/#854: auto-wire from graph resources when an explicit
            // set_shadow_maps call was not made. Supports canonical and per-cascade
            // resource naming so shadow producers can publish all cascades.
            let wired = Self::collect_shadow_views_from_resources(resources);
            if !wired.is_empty() && state.shadow_views != wired {
                crate::warn!(
                    "forward",
                    "shadow maps auto-wired from graph resources ({} cascade view(s)); \
                     explicit producer wiring/dependency is preferred for #851",
                    wired.len()
                );
                state.shadow_views = wired;
                state.descriptors_dirty = true;
            }
        }
        if state.shadow_views.is_empty() {
            return PassOutcome::skipped("no shadow map: the shadow pass has to run first");
        }
        // Bug #802/#1014: auto-wire cluster buffers and config from graph resources
        // when an explicit set_cluster_buffers call was not made. Config wiring
        // avoids stale grid dimensions on auto-wire.
        if state.lights_buffer.is_none() || state.cluster_indices_buffer.is_none() {
            let lights = resources
                .get("cluster_lights")
                .and_then(|r| r.buffer.clone());
            let indices = resources
                .get("clusters")
                .or_else(|| resources.get("cluster_indices"))
                .and_then(|r| r.buffer.clone());
            if let (Some(lights), Some(indices)) = (lights, indices) {
                let buffers_changed = state.lights_buffer.as_ref() != Some(&lights)
                    || state.cluster_indices_buffer.as_ref() != Some(&indices);
                state.lights_buffer = Some(lights);
                state.cluster_indices_buffer = Some(indices);
                if let Some(cfg_res) = resources.get("cluster_config") {
                    if cfg_res.width > 0 && cfg_res.height > 0 && cfg_res.depth > 0 {
                        state.cluster_config = ClusterConfig {
                            tiles_x: cfg_res.width,
                            tiles_y: cfg_res.height,
                            depth_slices: cfg_res.depth,
                        };
                    }
                }
                if buffers_changed {
                    state.descriptors_dirty = true;
                }
            }
        }
        // Without the clustering pass's buffers there are no lights to look
        // at: the indices in the cluster are indices into the lights buffer,
        // and without both of them the fragment has nothing to read.
        let Some(lights_buffer) = state.lights_buffer.clone() else {
            return PassOutcome::skipped("no lights: the clustering pass has to run first");
        };
        let Some(cluster_indices_buffer) = state.cluster_indices_buffer.clone() else {
            return PassOutcome::skipped("no clusters: the clustering pass has to run first");
        };
        let Some(shadow_sampler) = state.shadow_sampler.clone() else {
            return PassOutcome::skipped("no comparison sampler for the shadow map");
        };
        let device = context.device().clone();
        let Some(framebuffer) = resolve_target(&mut state, context, device.as_ref(), resources)
        else {
            return PassOutcome::skipped("no target for the acquired image");
        };

        // The size of the target, not of the window.
        let desc = framebuffer.desc();
        let (width, height) = (desc.width, desc.height);
        if width == 0 || height == 0 {
            return PassOutcome::skipped("the target has no size");
        }

        let mut commands = std::mem::take(&mut state.command_scratch);
        commands.clear();
        commands.reserve(9 + state.items.len() * 4);

        // The barrier before the shadow maps are read.
        //
        // The graph orders the passes, and an order is not a memory dependency:
        // without this the shader compares the fragment's depth against a map
        // that is still being written, and the shadow moves with the frame.
        let mut texture_barriers = Vec::new();
        for view in state.shadow_views.iter() {
            let texture = view.texture().clone();
            texture_barriers.push(crate::rhi::sync::barrier::TextureBarrier {
                texture,
                src_access: crate::rhi::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                dst_access: crate::rhi::AccessFlags::SHADER_READ,
                old_layout: crate::rhi::TextureLayout::DepthStencilReadOnlyOptimal,
                new_layout: crate::rhi::TextureLayout::DepthStencilReadOnlyOptimal,
                subresource_range: crate::rhi::sync::barrier::TextureSubresourceRange::depth(),
                // The shadow pass left the map in its attachment layout, so
                // the named old layout above is not necessarily true. The
                // tracker knows the real one per subresource, and this
                // barrier's job is the memory dependency, not a guessed
                // layout.
                auto_layout: true,
                ..Default::default()
            });
        }
        if !texture_barriers.is_empty() {
            commands.push(Command::PipelineBarrier(
                crate::rhi::sync::barrier::PipelineBarrier {
                    src_stage: crate::rhi::PipelineStage::LATE_FRAGMENT_TESTS,
                    dst_stage: crate::rhi::PipelineStage::FRAGMENT_SHADER,
                    memory_barriers: vec![],
                    buffer_barriers: vec![],
                    texture_barriers,
                },
            ));
        }

        commands.push(Command::BeginRenderPass(
            crate::rhi::command::pass::render::RenderPassBeginInfo {
                render_pass: state.render_pass.clone(),
                framebuffer: framebuffer.clone(),
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: crate::rhi::Extent2D { width, height },
                },
                clear_values: vec![
                    crate::rhi::ClearValue::color(0.02, 0.02, 0.03, 1.0),
                    crate::rhi::ClearValue::depth_stencil(1.0, 0),
                ],
            },
        ));
        commands.push(Command::SetViewport(crate::rhi::Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));
        commands.push(Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: crate::rhi::Extent2D { width, height },
        }));
        commands.push(Command::BindGraphicsPipeline(state.pipeline.clone()));

        let write_descriptors = state.descriptors_dirty;
        let mut any_write_failed = false;
        let first_shadow = state.shadow_views.first().cloned();
        let lights_size = lights_buffer.size();
        let cluster_size = cluster_indices_buffer.size();
        let mut write_scratch = std::mem::take(&mut state.write_scratch);
        for (index, item) in state.items.iter().enumerate() {
            let Some(descriptor_set) = state.descriptor_sets.get(index) else {
                continue;
            };
            // Bug №806/#813: bindings 2-8 are static until shadow/cluster resources change.
            // Skip per-item-per-frame descriptor writes when unchanged; reuse scratch when dirty.
            if write_descriptors {
                write_scratch.clear();
                write_scratch.reserve(4 + MAX_CASCADES);
                for cascade in 0..MAX_CASCADES {
                    let Some(view) = state
                        .shadow_views
                        .get(cascade)
                        .cloned()
                        .or_else(|| first_shadow.clone())
                    else {
                        continue;
                    };
                    write_scratch.push(DescriptorWrite {
                        dst_set: descriptor_set.clone(),
                        dst_binding: 2 + cascade as u32,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(view, None)],
                    });
                }
                write_scratch.push(DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 6,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Sampler(shadow_sampler.clone())],
                });
                write_scratch.push(DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 7,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(
                        lights_buffer.clone(),
                        0,
                        lights_size,
                    )],
                });
                write_scratch.push(DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 8,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(
                        cluster_indices_buffer.clone(),
                        0,
                        cluster_size,
                    )],
                });
                if let Err(e) = device.write_descriptors(descriptor_set, &write_scratch) {
                    crate::error!(
                        "forward",
                        "failed to write descriptors for item {}: {e}",
                        item.name
                    );
                    any_write_failed = true;
                    continue;
                }
            }
            commands.push(Command::BindDescriptorSets {
                pipeline: state.pipeline.clone(),
                first_set: 0,
                sets: vec![descriptor_set.clone()],
            });
            commands.push(Command::BindVertexBuffers {
                first_binding: 0,
                buffers: vec![((*item.vertex_buffer).clone(), 0)],
            });
            commands.push(Command::BindIndexBuffer {
                buffer: (*item.index_buffer).clone(),
                offset: 0,
                index_type: match item.index_type {
                    crate::render::meshes::IndexType::U16 => crate::rhi::IndexType::U16,
                    crate::render::meshes::IndexType::U32 => crate::rhi::IndexType::U32,
                    crate::render::meshes::IndexType::U8 => {
                        crate::warn!("forward", "{}: 8-bit indices are not supported", item.name);
                        continue;
                    }
                },
            });
            commands.push(Command::DrawIndexed {
                index_count: item.index_count,
                instance_count: 1,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            });
        }
        state.write_scratch = write_scratch;
        if write_descriptors && !any_write_failed {
            state.descriptors_dirty = false;
        }

        commands.push(Command::EndRenderPass);
        let mut record_failed = false;
        for command in commands.drain(..) {
            if !record_failed && !encoder.record(command) {
                crate::error!(
                    "forward",
                    "a command was rejected: the encoder is not recording"
                );
                record_failed = true;
            }
        }
        state.command_scratch = commands;
        if record_failed {
            return PassOutcome::skipped("the encoder rejected a command");
        }
        // The depth now holds the opaque geometry's, and the transparent and
        // the water passes are tested against it. Only when this pass really
        // used the shared depth: a pinned framebuffer carries its own, and an
        // offscreen frame with a graph depth view attached that instead. An
        // offscreen frame *without* one falls back to the shared depth, so it
        // must be marked too - the old condition keyed off the colour target
        // and skipped exactly that case, telling the readers there was nothing
        // to read.
        if attaches_shared_depth(
            state.framebuffer_pinned,
            state.offscreen_depth_target.is_some(),
        ) {
            state.depth.mark_written();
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

/// The number of slots a cluster holds, as the shader knows it.
///
/// The shader walks the slots of a cluster and skips the marked ones, so the
/// number has to be the same on both sides: a shader that walked more slots
/// than the buffer had would read past its end.
pub const SLOTS_PER_CLUSTER: u32 = MAX_LIGHTS_PER_CLUSTER;

#[cfg(test)]
mod tests {
    use super::attaches_shared_depth;

    /// The shared depth is marked written exactly when it was the depth
    /// attachment: the swapchain path always attaches it, the offscreen path
    /// only when the graph did not supply its own depth view, and a pinned
    /// framebuffer never does.
    #[test]
    fn the_shared_depth_is_marked_when_it_was_the_attachment() {
        assert!(
            attaches_shared_depth(false, false),
            "the swapchain path and offscreen-without-depth attach the shared depth"
        );
        assert!(
            !attaches_shared_depth(false, true),
            "a graph depth view is not the shared depth"
        );
        assert!(
            !attaches_shared_depth(true, false),
            "a pinned framebuffer carries its own depth"
        );
        assert!(!attaches_shared_depth(true, true));
    }
}
