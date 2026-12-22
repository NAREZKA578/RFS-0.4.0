//! Bloom post-process pass.
//!
//! Bug #852: graph-wired `postprocess_bloom` pass/resource.
//!
//! GPU path (separable, two passes):
//! - pass 1 (half resolution): samples composed `scene_color` (fallback
//!   `swapchain`/`final`), extracts bright pixels with threshold + soft knee
//!   and blurs them horizontally with a 9-tap Gaussian;
//! - pass 2 (full resolution): blurs the intermediate vertically with the same
//!   kernel and adds the result over the scene into `postprocess_bloom`.
//!
//! Residual: no mip chain/downsample-upsample pyramid, no HDR
//! exposure-aware tuning beyond threshold+intensity, no dedicated GPU
//! pixel-validation test for bloom, and no adaptive quality/perf controls.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::graph::types::ResourceUsage;
use crate::render::passes::base::BaseRenderPass;
use crate::render::scene::Scene;
use crate::rhi::descriptor::layout::{DescriptorBinding, DescriptorSetLayoutDesc};
use crate::rhi::{
    Buffer, BufferUsage, ClearValue, Command, CommandEncoder, DescriptorInfo, DescriptorSet,
    DescriptorSetLayout, DescriptorType, DescriptorWrite, Extent2D, Framebuffer,
    FramebufferAttachment, FramebufferDesc, GraphicsPipeline, Offset2D, Rect2D, ShaderStage,
    TextureLayout, TextureView, Viewport,
};

/// Configuration for the minimal bloom slice.
///
/// `threshold` controls bright extraction; `intensity` controls additive bloom
/// composite strength. Residual: no exposure-aware/HDR tuning, no radius/mip
/// controls (kernel is fixed single-pass).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PostProcessBloomConfig {
    pub threshold: f32,
    pub intensity: f32,
}

impl Default for PostProcessBloomConfig {
    fn default() -> Self {
        Self {
            threshold: 1.0,
            intensity: 0.15,
        }
    }
}

/// The descriptor bindings `bloom.wgsl` declares, in layout order.
///
/// One list serves both passes: the horizontal pass binds the scene at 0 and
/// 2, the vertical pass binds the intermediate at 0 and the scene at 2, so
/// every binding is always valid without a second layout.
///
/// Bug #372: the layout and the shader once drifted apart (the shader read
/// set 0 binding 2 that the layout did not declare). Both sides are pinned
/// by `the_descriptor_layout_matches_the_bloom_shader_bindings`.
fn bloom_descriptor_bindings() -> Vec<DescriptorBinding> {
    let binding = |binding: u32, ty: DescriptorType| DescriptorBinding {
        binding,
        ty,
        count: 1,
        stages: ShaderStage::FRAGMENT,
        immutable_samplers: None,
    };
    vec![
        binding(0, DescriptorType::SampledTexture),
        binding(1, DescriptorType::UniformBuffer),
        // The vertical pass composites over the scene, so it samples a second
        // image. The horizontal pass binds the same scene view here even
        // though it does not read it - one layout for the pair.
        binding(2, DescriptorType::SampledTexture),
    ]
}

/// Pack the two vec4s the bloom shader reads: `params` and `stage`.
fn bloom_uniform_bytes(params: [f32; 4], stage: [f32; 4]) -> [u8; 32] {
    let mut bytes = [0u8; 32];
    for (index, value) in params.iter().chain(stage.iter()).enumerate() {
        bytes[index * 4..(index + 1) * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

/// GPU state for the separable bloom chain.
///
/// Bug #852: one pipeline and one render-pass format serve both passes; what
/// differs is the descriptor set (source image + its uniform) and the
/// framebuffer. The horizontal pass renders into the half-resolution
/// intermediate, the vertical pass blurs that and composites over the scene
/// into the graph's output.
pub struct PostProcessBloomGpuState {
    pub pipeline: GraphicsPipeline,
    pub render_pass: crate::rhi::RenderPass,
    pub descriptor_layout: DescriptorSetLayout,
    /// Horizontal pass set: scene source at binding 0, its uniform, scene at 2.
    pub descriptor_set: Option<DescriptorSet>,
    /// Vertical pass set: intermediate at binding 0, its uniform, scene at 2.
    pub composite_descriptor_set: Option<DescriptorSet>,
    /// The intermediate view the composite set was written from, so a resize
    /// that recreates the intermediate cannot leave the set pointing at a
    /// released view.
    pub composite_view: Option<TextureView>,
    pub source_view: Option<TextureView>,
    pub framebuffer: Option<Framebuffer>,
    pub framebuffer_view: Option<TextureView>,
    pub framebuffer_extent: Option<(u32, u32)>,
    pub uniform_buffer: Buffer,
    /// Second uniform: the vertical stage's parameters.
    pub composite_uniform_buffer: Buffer,
    /// The half-resolution image the horizontal pass writes and the vertical
    /// pass reads. Owned by the pass and released with it.
    pub intermediate_texture: Option<crate::rhi::Texture>,
    pub intermediate_view: Option<TextureView>,
    pub intermediate_framebuffer: Option<Framebuffer>,
    pub intermediate_extent: Option<(u32, u32)>,
}

/// Shared state for the bloom scaffold/pass-through.
pub struct PostProcessBloomPassState {
    pub config: PostProcessBloomConfig,
    /// Graph-owned output texture view, if present.
    pub output_view: Option<TextureView>,
    /// Last size seen for the output contract.
    pub width: u32,
    pub height: u32,
    /// Dirty when output/resource binding must be refreshed.
    pub output_dirty: bool,
    /// Optional GPU pass-through state.
    pub gpu: Option<PostProcessBloomGpuState>,
}

impl PostProcessBloomPassState {
    pub fn new(config: PostProcessBloomConfig) -> Self {
        Self {
            config,
            output_view: None,
            width: 0,
            height: 0,
            output_dirty: true,
            gpu: None,
        }
    }
}

pub type SharedState = Arc<Mutex<PostProcessBloomPassState>>;

pub struct PostProcessBloomPass {
    base: BaseRenderPass,
    state: Option<SharedState>,
    command_scratch: Vec<Command>,
}

impl PostProcessBloomPass {
    /// Create a stub pass with no GPU pass-through. It will skip honestly.
    pub fn new() -> Self {
        let mut base = BaseRenderPass::new("postprocess_bloom");
        // Prefer composed scene_color input; main.rs may rewire dependencies.
        base.add_dependency("geometry", "scene_color", ResourceUsage::Sampled);
        base.add_output("postprocess_bloom");
        Self {
            base,
            state: Some(Arc::new(Mutex::new(PostProcessBloomPassState::new(
                PostProcessBloomConfig::default(),
            )))),
            command_scratch: Vec::new(),
        }
    }

    /// Create a pass with the minimal single-pass bloom GPU pipeline.
    ///
    /// `spirv` is expected to be a fullscreen bloom shader (e.g. bloom.spv)
    /// with vertex entry `vs_main`, fragment entry `fs_main`,
    /// `texture_2d<f32>` at group 0 binding 0, and a `BloomUniforms` uniform
    /// buffer at group 0 binding 1 (`vec4<f32>`: threshold, intensity, step_x,
    /// step_y). This records a real minimal bloom slice, not a full bloom chain.
    pub fn create(
        device: &crate::rhi::Device,
        color_format: crate::rhi::Format,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::error::RhiError;
        use crate::rhi::{LoadOp, StoreOp};

        let render_pass = device
            .create_gpu_render_pass(&crate::rhi::RenderPassDesc {
                attachments: vec![crate::rhi::AttachmentDescription {
                    format: color_format,
                    samples: crate::rhi::SampleCount::X1,
                    load_op: LoadOp::DontCare,
                    store_op: StoreOp::Store,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::ShaderReadOnlyOptimal,
                }],
                subpasses: vec![crate::rhi::SubpassDescription {
                    pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![crate::rhi::AttachmentReference {
                        attachment: 0,
                        layout: TextureLayout::ColorAttachmentOptimal,
                    }],
                    depth_stencil_attachment: None,
                    ..Default::default()
                }],
                dependencies: bloom_dependencies(),
            })
            .map_err(|e| RhiError::BackendError(format!("postprocess_bloom render pass: {e}")))?;

        Self::create_with_render_pass(device, render_pass, spirv)
    }

    pub fn create_with_render_pass(
        device: &crate::rhi::Device,
        render_pass: crate::rhi::RenderPass,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::pipeline::graphics::{BlendFactor, BlendOp, PrimitiveTopology};
        let stages = spirv.into();
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, GraphicsPipelineDesc,
            InputAssemblyState, MultisampleState, PipelineShaderStage, RasterizerState,
            ShaderFormat, ShaderModuleDesc,
        };

        let vert = device.create_shader_module(&ShaderModuleDesc {
            code: stages.vertex,
            format: ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("postprocess_bloom_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&ShaderModuleDesc {
            code: stages.fragment,
            format: ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("postprocess_bloom_frag".to_string()),
        })?;

        let descriptor_layout = device.create_descriptor_set_layout(&DescriptorSetLayoutDesc {
            bindings: bloom_descriptor_bindings(),
        })?;

        let pipeline_desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: ShaderStage::VERTEX,
                    module: vert,
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: ShaderStage::FRAGMENT,
                    module: frag,
                    entry_point: "fs_main".into(),
                },
            ],
            vertex_input_state: None,
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            rasterizer_state: Some(RasterizerState::default()),
            depth_stencil_state: None,
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    blend_enable: false,
                    src_color_blend_factor: BlendFactor::One,
                    dst_color_blend_factor: BlendFactor::Zero,
                    color_blend_op: BlendOp::Add,
                    src_alpha_blend_factor: BlendFactor::One,
                    dst_alpha_blend_factor: BlendFactor::Zero,
                    alpha_blend_op: BlendOp::Add,
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                }],
                ..Default::default()
            }),
            viewport_state: Default::default(),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
        };
        let pipeline =
            device.create_graphics_pipeline(&pipeline_desc, &render_pass, &[&descriptor_layout])?;

        const BLOOM_UNIFORM_SIZE: usize = 32; // vec4 params + vec4 stage
        let uniform_buffer =
            device.create_buffer(BLOOM_UNIFORM_SIZE as u64, BufferUsage::UNIFORM, true)?;
        let composite_uniform_buffer =
            device.create_buffer(BLOOM_UNIFORM_SIZE as u64, BufferUsage::UNIFORM, true)?;
        let default_config = PostProcessBloomConfig::default();
        device.upload_buffer(
            &uniform_buffer,
            &bloom_uniform_bytes(
                [default_config.threshold, default_config.intensity, 1.0, 1.0],
                [0.0, 0.0, 0.0, 0.0],
            ),
        )?;
        device.upload_buffer(
            &composite_uniform_buffer,
            &bloom_uniform_bytes(
                [default_config.threshold, default_config.intensity, 1.0, 1.0],
                [1.0, 0.0, 0.0, 0.0],
            ),
        )?;

        let mut pass = Self::new();
        let state = Arc::new(Mutex::new(PostProcessBloomPassState {
            config: default_config,
            output_view: None,
            width: 0,
            height: 0,
            output_dirty: true,
            gpu: Some(PostProcessBloomGpuState {
                pipeline,
                render_pass,
                descriptor_layout,
                descriptor_set: None,
                composite_descriptor_set: None,
                composite_view: None,
                source_view: None,
                framebuffer: None,
                framebuffer_view: None,
                framebuffer_extent: None,
                uniform_buffer,
                composite_uniform_buffer,
                intermediate_texture: None,
                intermediate_view: None,
                intermediate_framebuffer: None,
                intermediate_extent: None,
            }),
        }));
        pass.state = Some(state.clone());
        Ok((pass, state))
    }

    pub fn state(&self) -> Option<SharedState> {
        self.state.clone()
    }

    fn sync_output_from_resources(
        state: &mut PostProcessBloomPassState,
        resources: &HashMap<String, GraphResource>,
    ) -> bool {
        let Some(resource) = resources.get("postprocess_bloom") else {
            state.output_view = None;
            state.width = 0;
            state.height = 0;
            state.output_dirty = true;
            return false;
        };

        state.output_view = resource.view().cloned();
        state.width = resource.width;
        state.height = resource.height;
        state.output_dirty = false;
        state.output_view.is_some()
    }

    fn resolve_source_view(
        resources: &HashMap<String, GraphResource>,
    ) -> Option<(&str, TextureView)> {
        // Prefer explicit composed scene color, then swapchain/final fallbacks.
        for name in ["scene_color", "swapchain", "final"] {
            if let Some(res) = resources.get(name) {
                if let Some(view) = res.view().cloned() {
                    return Some((name, view));
                }
            }
        }
        None
    }

    fn resolve_output_framebuffer(
        state: &mut PostProcessBloomPassState,
        output_view: &TextureView,
        device: &crate::rhi::Device,
    ) -> Option<Framebuffer> {
        let (width, height) = (state.width, state.height);
        if width == 0 || height == 0 {
            return None;
        }
        let extent = (width, height);
        let gpu = state.gpu.as_mut()?;
        if gpu.framebuffer_extent == Some(extent)
            && gpu.framebuffer_view.as_ref() == Some(output_view)
        {
            if let Some(fb) = gpu.framebuffer.clone() {
                return Some(fb);
            }
        }

        if let Some(old) = gpu.framebuffer.take() {
            device.release_framebuffer(&old);
        }
        gpu.framebuffer_view = None;
        gpu.framebuffer_extent = None;

        let fb = device
            .create_gpu_framebuffer(&FramebufferDesc {
                render_pass: gpu.render_pass.clone(),
                attachments: vec![FramebufferAttachment {
                    texture_view: output_view.clone(),
                    layer: 0,
                    mip_level: 0,
                }],
                width,
                height,
                layers: 1,
            })
            .ok()?;
        gpu.framebuffer = Some(fb.clone());
        gpu.framebuffer_view = Some(output_view.clone());
        gpu.framebuffer_extent = Some(extent);
        Some(fb)
    }

    /// The half-resolution image the horizontal bloom pass writes into.
    ///
    /// Owned by the pass, rebuilt when the output extent changes, and released
    /// through the device (not merely dropped) for the same reason as the
    /// output framebuffer: a dropped handle waits in the backend's teardown
    /// list (bug class №289).
    fn resolve_intermediate(
        state: &mut PostProcessBloomPassState,
        device: &crate::rhi::Device,
    ) -> Option<(TextureView, Framebuffer)> {
        let (width, height) = (state.width, state.height);
        if width == 0 || height == 0 {
            return None;
        }
        let extent = ((width / 2).max(1), (height / 2).max(1));
        let gpu = state.gpu.as_mut()?;
        if gpu.intermediate_extent == Some(extent)
            && gpu.intermediate_view.is_some()
            && gpu.intermediate_framebuffer.is_some()
        {
            return Some((
                gpu.intermediate_view.clone()?,
                gpu.intermediate_framebuffer.clone()?,
            ));
        }
        if let Some(old) = gpu.intermediate_framebuffer.take() {
            device.release_framebuffer(&old);
        }
        if let Some(old) = gpu.intermediate_view.take() {
            device.release_texture_view(&old);
        }
        if let Some(old) = gpu.intermediate_texture.take() {
            device.release_texture(&old);
        }
        gpu.intermediate_extent = None;

        // The pipeline was built against the render pass's attachment format,
        // which is the format of the output view.
        let format = gpu
            .framebuffer_view
            .as_ref()
            .map(|view| view.format())
            .unwrap_or(crate::rhi::Format::RGBA8_UNORM);
        let texture = match device.create_texture(
            extent.0,
            extent.1,
            1,
            format,
            crate::rhi::TextureUsage::COLOR_ATTACHMENT | crate::rhi::TextureUsage::SAMPLED,
            1,
        ) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!("postprocess_bloom", "intermediate texture failed: {e}");
                return None;
            }
        };
        let view = match device.create_texture_view(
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
        ) {
            Ok(view) => view,
            Err(e) => {
                crate::error!("postprocess_bloom", "intermediate view failed: {e}");
                device.release_texture(&texture);
                return None;
            }
        };
        let framebuffer = match device.create_gpu_framebuffer(&FramebufferDesc {
            render_pass: gpu.render_pass.clone(),
            attachments: vec![FramebufferAttachment {
                texture_view: view.clone(),
                layer: 0,
                mip_level: 0,
            }],
            width: extent.0,
            height: extent.1,
            layers: 1,
        }) {
            Ok(framebuffer) => framebuffer,
            Err(e) => {
                crate::error!("postprocess_bloom", "intermediate framebuffer failed: {e}");
                device.release_texture_view(&view);
                device.release_texture(&texture);
                return None;
            }
        };
        gpu.intermediate_texture = Some(texture);
        gpu.intermediate_view = Some(view.clone());
        gpu.intermediate_framebuffer = Some(framebuffer.clone());
        gpu.intermediate_extent = Some(extent);
        Some((view, framebuffer))
    }
}

impl Default for PostProcessBloomPass {
    fn default() -> Self {
        Self::new()
    }
}

/// The subpass dependency that makes the bloom write visible to the next
/// pass that samples it.
///
/// The present pass reads `postprocess_bloom` right after this one in the same
/// command buffer. Execution order alone is not a memory dependency, and this
/// render pass has no external dependency of its own, so without this the
/// sample could read the previous frame's bloom. Bug №933 fixed the identical
/// shape for the geometry → present edge; this is the bloom half.
fn bloom_dependencies() -> Vec<crate::rhi::SubpassDependency> {
    vec![crate::rhi::SubpassDependency {
        src_subpass: 0,
        dst_subpass: crate::rhi::SubpassDependency::EXTERNAL,
        src_stage_mask: crate::rhi::PipelineStage::COLOR_ATTACHMENT_OUTPUT,
        dst_stage_mask: crate::rhi::PipelineStage::FRAGMENT_SHADER,
        src_access_mask: crate::rhi::AccessFlags::COLOR_ATTACHMENT_WRITE,
        dst_access_mask: crate::rhi::AccessFlags::SHADER_READ,
        dependency_flags: crate::rhi::DependencyFlags::empty(),
    }]
}

impl RenderPass for PostProcessBloomPass {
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
        resources: &mut HashMap<String, GraphResource>,
    ) {
        let Some(shared) = self.state.as_ref() else {
            return;
        };
        let Ok(mut state) = shared.lock() else {
            return;
        };
        state.output_dirty = true;
        if !Self::sync_output_from_resources(&mut state, resources) {
            crate::warn!("postprocess_bloom", "the output view is not available yet");
        }
    }

    fn resize(&mut self, width: u32, height: u32) {
        if let Some(shared) = self.state.as_ref() {
            if let Ok(mut state) = shared.lock() {
                if state.width != width || state.height != height {
                    state.width = width;
                    state.height = height;
                    state.output_dirty = true;
                    // The stale framebuffer is deliberately KEPT here: this
                    // method has no device, and dropping the handle instead
                    // of releasing it left one framebuffer per resize in the
                    // backend's teardown list for the whole session (bug
                    // class №289, caught by RFS_RESIZE_SELFCHECK).
                    // `resolve_output_framebuffer` sees the extent mismatch
                    // on the next execute and releases it there, where the
                    // device is.
                }
            }
        }
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        _scene: &mut Scene,
        resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        let pass_enabled = self.base.is_enabled();

        let Some(shared) = self.state.as_ref() else {
            return PassOutcome::skipped(
                "postprocess bloom scaffold has no state (GPU bloom not implemented, #852)",
            );
        };
        let Ok(mut state) = shared.lock() else {
            return PassOutcome::skipped("postprocess bloom state lock poisoned");
        };

        if (state.output_dirty || state.output_view.is_none())
            && !Self::sync_output_from_resources(&mut state, resources)
        {
            crate::warn!(
                "postprocess_bloom",
                "the output view is still unavailable; the pass will skip"
            );
        }

        let Some(output_view) = state.output_view.clone() else {
            return PassOutcome::skipped(
                "postprocess bloom output resource unavailable (graph contract present, GPU bloom not implemented, #852)",
            );
        };

        let Some((_source_name, source_view)) = Self::resolve_source_view(resources) else {
            return PassOutcome::skipped(
                "postprocess bloom input unavailable (no scene_color/swapchain/final view, #852)",
            );
        };

        if state.gpu.is_none() {
            return PassOutcome::skipped(
                "postprocess bloom GPU state unavailable; minimal bloom pass-through not initialized (#852)",
            );
        }

        // Kept before `source_view` moves into the cached GPU state: the
        // barrier below needs the texture, not just the view.
        let source_texture = source_view.texture().clone();
        let device = context.device().clone();
        let Some(framebuffer) = Self::resolve_output_framebuffer(&mut state, &output_view, &device)
        else {
            return PassOutcome::skipped("postprocess bloom output framebuffer unavailable (#852)");
        };

        let (width, height) = (state.width, state.height);
        if width == 0 || height == 0 {
            return PassOutcome::skipped("postprocess bloom output size is zero (#852)");
        }

        let config = state.config;
        let effective_intensity = if pass_enabled { config.intensity } else { 0.0 };
        // Bug #852: the horizontal pass needs its own target. Half the output's
        // size: the blur is low-frequency by nature, and a quarter of the
        // pixels is the standard trade. It is created and released here, with
        // the same lifecycle as the output framebuffer.
        let Some((intermediate_view, intermediate_framebuffer)) =
            Self::resolve_intermediate(&mut state, &device)
        else {
            return PassOutcome::skipped(
                "postprocess bloom intermediate target unavailable (#852)",
            );
        };
        let intermediate_extent = state
            .gpu
            .as_ref()
            .and_then(|gpu| gpu.intermediate_extent)
            .unwrap_or(((width / 2).max(1), (height / 2).max(1)));

        let Some(gpu) = state.gpu.as_mut() else {
            return PassOutcome::skipped("postprocess bloom GPU state unavailable (#852)");
        };
        let sets_stale = gpu.source_view.as_ref() != Some(&source_view)
            || gpu.composite_view.as_ref() != Some(&intermediate_view)
            || gpu.descriptor_set.is_none()
            || gpu.composite_descriptor_set.is_none();
        if sets_stale {
            for old in [
                gpu.descriptor_set.take(),
                gpu.composite_descriptor_set.take(),
            ]
            .into_iter()
            .flatten()
            {
                device.release_descriptor_set(&old);
            }
            let horizontal = match device.create_descriptor_set(&gpu.descriptor_layout) {
                Ok(set) => set,
                Err(e) => {
                    crate::error!("postprocess_bloom", "descriptor alloc failed: {e}");
                    return PassOutcome::skipped(
                        "postprocess bloom descriptor alloc failed (#852)",
                    );
                }
            };
            let composite = match device.create_descriptor_set(&gpu.descriptor_layout) {
                Ok(set) => set,
                Err(e) => {
                    crate::error!("postprocess_bloom", "descriptor alloc failed: {e}");
                    device.release_descriptor_set(&horizontal);
                    return PassOutcome::skipped(
                        "postprocess bloom descriptor alloc failed (#852)",
                    );
                }
            };
            let writes = |set: &DescriptorSet,
                          source: &TextureView,
                          uniform: &Buffer|
             -> Vec<DescriptorWrite> {
                vec![
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(source.clone(), None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(uniform.clone(), 0, 32)],
                    },
                    // The horizontal pass never reads the scene here, but the
                    // binding must hold a valid view: the source is the honest
                    // stand-in.
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 2,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(source_view.clone(), None)],
                    },
                ]
            };
            let horizontal_writes = writes(&horizontal, &source_view, &gpu.uniform_buffer);
            let composite_writes = writes(
                &composite,
                &intermediate_view,
                &gpu.composite_uniform_buffer,
            );
            let mut failed = false;
            for (set, write_list) in [
                (&horizontal, horizontal_writes),
                (&composite, composite_writes),
            ] {
                if let Err(e) = device.write_descriptors(set, &write_list) {
                    crate::error!("postprocess_bloom", "descriptor write failed: {e}");
                    failed = true;
                    break;
                }
            }
            if failed {
                device.release_descriptor_set(&horizontal);
                device.release_descriptor_set(&composite);
                return PassOutcome::skipped("postprocess bloom descriptor write failed (#852)");
            }
            gpu.descriptor_set = Some(horizontal);
            gpu.composite_descriptor_set = Some(composite);
            gpu.source_view = Some(source_view.clone());
            gpu.composite_view = Some(intermediate_view.clone());
        }

        // Update bloom params every frame (threshold/intensity may change).
        let params = [
            config.threshold,
            effective_intensity,
            1.0 / width.max(1) as f32,
            1.0 / height.max(1) as f32,
        ];
        if device
            .upload_buffer(&gpu.uniform_buffer, &bloom_uniform_bytes(params, [0.0; 4]))
            .is_err()
            || device
                .upload_buffer(
                    &gpu.composite_uniform_buffer,
                    &bloom_uniform_bytes(params, [1.0, 0.0, 0.0, 0.0]),
                )
                .is_err()
        {
            return PassOutcome::skipped("postprocess bloom uniform upload failed (#852)");
        }

        let (Some(horizontal_set), Some(composite_set)) = (
            gpu.descriptor_set.clone(),
            gpu.composite_descriptor_set.clone(),
        ) else {
            return PassOutcome::skipped("postprocess bloom descriptor set unavailable (#852)");
        };
        let pipeline = gpu.pipeline.clone();
        let render_pass = gpu.render_pass.clone();

        self.command_scratch.clear();
        // The source is sampled: it must be in ShaderReadOnlyOptimal before
        // the draw. Every other sampling pass (fxaa, the bloom/dof/motion-blur
        // postprocess effects) states this; this pass trusted the producer.
        if let Some((old_layout, src_stage, src_access)) =
            crate::render::passes::fxaa::sample_transition_barrier(
                device.texture_layout(&source_texture),
            )
        {
            self.command_scratch.push(Command::PipelineBarrier(
                crate::rhi::sync::barrier::PipelineBarrier {
                    src_stage,
                    dst_stage: crate::rhi::PipelineStage::FRAGMENT_SHADER,
                    memory_barriers: vec![],
                    buffer_barriers: vec![],
                    texture_barriers: vec![crate::rhi::sync::barrier::TextureBarrier {
                        texture: source_texture,
                        src_access,
                        dst_access: crate::rhi::AccessFlags::SHADER_READ,
                        old_layout,
                        new_layout: TextureLayout::ShaderReadOnlyOptimal,
                        // The tracker is the authority on the real old layout.
                        auto_layout: true,
                        ..Default::default()
                    }],
                },
            ));
        }
        // One render-pass recording, used twice: the horizontal pass into the
        // half-resolution intermediate and the vertical composite into the
        // graph's output. They differ only in target, extent and descriptor.
        let record_pass = |commands: &mut Vec<Command>,
                           framebuffer: Framebuffer,
                           extent: (u32, u32),
                           set: DescriptorSet| {
            let (pass_width, pass_height) = extent;
            commands.push(Command::BeginRenderPass(
                crate::rhi::command::pass::render::RenderPassBeginInfo {
                    render_pass: render_pass.clone(),
                    framebuffer,
                    render_area: Rect2D {
                        offset: Offset2D { x: 0, y: 0 },
                        extent: Extent2D {
                            width: pass_width,
                            height: pass_height,
                        },
                    },
                    clear_values: vec![ClearValue::color(0.0, 0.0, 0.0, 1.0)],
                },
            ));
            commands.push(Command::BindGraphicsPipeline(pipeline.clone()));
            commands.push(Command::BindDescriptorSets {
                pipeline: pipeline.clone(),
                first_set: 0,
                sets: vec![set],
            });
            commands.push(Command::SetViewport(Viewport {
                x: 0.0,
                y: 0.0,
                width: pass_width as f32,
                height: pass_height as f32,
                min_depth: 0.0,
                max_depth: 1.0,
            }));
            commands.push(Command::SetScissor(Rect2D {
                offset: Offset2D { x: 0, y: 0 },
                extent: Extent2D {
                    width: pass_width,
                    height: pass_height,
                },
            }));
            commands.push(Command::Draw {
                vertex_count: 3,
                instance_count: 1,
                first_vertex: 0,
                first_instance: 0,
            });
            commands.push(Command::EndRenderPass);
        };
        record_pass(
            &mut self.command_scratch,
            intermediate_framebuffer,
            intermediate_extent,
            horizontal_set,
        );
        record_pass(
            &mut self.command_scratch,
            framebuffer,
            (width, height),
            composite_set,
        );

        for cmd in self.command_scratch.drain(..) {
            if !encoder.record(cmd) {
                return PassOutcome::skipped("postprocess bloom encoder rejected command (#852)");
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The uniform bytes are the two vec4s in declaration order: a packing
    /// mistake (stage written over params or reversed) would be caught here
    /// rather than by a bloom that silently does nothing.
    #[test]
    fn the_uniform_bytes_are_the_two_vec4s_in_order() {
        let bytes = bloom_uniform_bytes([1.0, 2.0, 3.0, 4.0], [5.0, 6.0, 7.0, 8.0]);
        let read = |i: usize| f32::from_le_bytes(bytes[i * 4..(i + 1) * 4].try_into().unwrap());
        let values: Vec<f32> = (0..8).map(read).collect();
        assert_eq!(values, vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
    }

    /// Bug #372: the descriptor layout and the shader drifted apart once (the
    /// shader read set 0 binding 2 that the layout did not declare). The WGSL
    /// is what the committed SPIR-V is compiled from, so pin the Rust layout
    /// to the bindings the shader declares.
    #[test]
    fn the_descriptor_layout_matches_the_bloom_shader_bindings() {
        let source = include_str!("../../../assets/shaders/bloom.wgsl");
        let mut declared: Vec<(u32, DescriptorType)> = Vec::new();
        for line in source.lines() {
            let line = line.trim();
            let Some(rest) = line.strip_prefix("@group(0) @binding(") else {
                continue;
            };
            let Some((number, tail)) = rest.split_once(')') else {
                continue;
            };
            let number: u32 = number.parse().expect("the binding number");
            let ty = if tail.contains("texture_2d") {
                DescriptorType::SampledTexture
            } else if tail.contains("var<uniform>") {
                DescriptorType::UniformBuffer
            } else if tail.contains("sampler") {
                DescriptorType::Sampler
            } else {
                panic!("unrecognised descriptor kind: {line}");
            };
            declared.push((number, ty));
        }
        declared.sort_by_key(|(number, _)| *number);
        let layout: Vec<(u32, DescriptorType)> = bloom_descriptor_bindings()
            .into_iter()
            .map(|binding| (binding.binding, binding.ty))
            .collect();
        assert_eq!(
            declared, layout,
            "bloom.wgsl and the Rust descriptor layout must declare the same bindings"
        );
    }

    // The old `the_bloom_pass_makes_its_write_visible_to_the_present` only
    // re-asserted the constants of `bloom_dependencies()` against themselves;
    // it could not catch a wrong dependency. The behavioural proof is the GPU
    // pixel test (Tool/client_tests/tests/postprocess_bloom_pixels.rs), which
    // reads back what the two recorded passes actually produced.
}
