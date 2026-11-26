//! Bloom post-process pass.
//!
//! Bug #852: graph-wired `postprocess_bloom` pass/resource. This is a minimal
//! real bloom slice, not a complete bloom system.
//!
//! Current GPU path (single fullscreen pass):
//! - samples composed `scene_color` (fallback `swapchain`/`final`)
//! - extracts bright pixels with threshold + soft knee
//! - applies a small fixed 13-tap kernel blur (integer textureLoad taps)
//! - additively composites bloom over scene into `postprocess_bloom`
//!
//! Honest residual (#852 still Не сделано): no separable multi-pass blur chain,
//! no mip chain/downsample-upsample bloom pyramid, no HDR exposure/bloom tuning
//! beyond threshold+intensity, no dedicated GPU pixel-validation test for bloom,
//! and no adaptive quality/perf controls.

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
    FramebufferAttachment, FramebufferDesc, GraphicsPipeline, Offset2D, Rect2D, TextureLayout,
    TextureView, Viewport,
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

/// GPU state for the minimal single-pass bloom slice.
pub struct PostProcessBloomGpuState {
    pub pipeline: GraphicsPipeline,
    pub render_pass: crate::rhi::RenderPass,
    pub descriptor_layout: DescriptorSetLayout,
    pub descriptor_set: Option<DescriptorSet>,
    pub source_view: Option<TextureView>,
    pub framebuffer: Option<Framebuffer>,
    pub framebuffer_view: Option<TextureView>,
    pub framebuffer_extent: Option<(u32, u32)>,
    pub uniform_buffer: Buffer,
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
        spirv: &[u8],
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
                dependencies: vec![],
            })
            .map_err(|e| RhiError::BackendError(format!("postprocess_bloom render pass: {e}")))?;

        Self::create_with_render_pass(device, render_pass, spirv)
    }

    pub fn create_with_render_pass(
        device: &crate::rhi::Device,
        render_pass: crate::rhi::RenderPass,
        spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::pipeline::graphics::{BlendFactor, BlendOp, PrimitiveTopology};
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, GraphicsPipelineDesc,
            InputAssemblyState, MultisampleState, PipelineShaderStage, RasterizerState,
            ShaderFormat, ShaderModuleDesc, ShaderStage,
        };

        let vert = device.create_shader_module(&ShaderModuleDesc {
            code: spirv.to_vec(),
            format: ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("postprocess_bloom_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&ShaderModuleDesc {
            code: spirv.to_vec(),
            format: ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("postprocess_bloom_frag".to_string()),
        })?;

        let descriptor_layout = device.create_descriptor_set_layout(&DescriptorSetLayoutDesc {
            bindings: vec![
                DescriptorBinding {
                    binding: 0,
                    ty: DescriptorType::SampledTexture,
                    count: 1,
                    stages: ShaderStage::FRAGMENT,
                    immutable_samplers: None,
                },
                DescriptorBinding {
                    binding: 1,
                    ty: DescriptorType::UniformBuffer,
                    count: 1,
                    stages: ShaderStage::FRAGMENT,
                    immutable_samplers: None,
                },
            ],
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

        const BLOOM_UNIFORM_SIZE: usize = 16; // vec4<f32>: threshold, intensity, step_x, step_y
        let uniform_buffer =
            device.create_buffer(BLOOM_UNIFORM_SIZE as u64, BufferUsage::UNIFORM, true)?;
        let default_config = PostProcessBloomConfig::default();
        let initial_uniform: [f32; 4] =
            [default_config.threshold, default_config.intensity, 1.0, 1.0];
        let mut uniform_bytes = [0u8; BLOOM_UNIFORM_SIZE];
        for (i, f) in initial_uniform.iter().enumerate() {
            uniform_bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_le_bytes());
        }
        device.upload_buffer(&uniform_buffer, &uniform_bytes)?;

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
                source_view: None,
                framebuffer: None,
                framebuffer_view: None,
                framebuffer_extent: None,
                uniform_buffer,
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

    fn resolve_source_view<'a>(
        resources: &'a HashMap<String, GraphResource>,
    ) -> Option<(&'a str, TextureView)> {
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
}

impl Default for PostProcessBloomPass {
    fn default() -> Self {
        Self::new()
    }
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
        let _ = Self::sync_output_from_resources(&mut state, resources);
    }

    fn resize(&mut self, width: u32, height: u32) {
        if let Some(shared) = self.state.as_ref() {
            if let Ok(mut state) = shared.lock() {
                if state.width != width || state.height != height {
                    state.width = width;
                    state.height = height;
                    state.output_dirty = true;
                    if let Some(gpu) = state.gpu.as_mut() {
                        gpu.framebuffer = None;
                        gpu.framebuffer_view = None;
                        gpu.framebuffer_extent = None;
                    }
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

        if state.output_dirty || state.output_view.is_none() {
            let _ = Self::sync_output_from_resources(&mut state, resources);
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
        let Some(gpu) = state.gpu.as_mut() else {
            return PassOutcome::skipped("postprocess bloom GPU state unavailable (#852)");
        };
        if gpu.source_view.as_ref() != Some(&source_view) || gpu.descriptor_set.is_none() {
            if let Some(old) = gpu.descriptor_set.take() {
                device.release_descriptor_set(&old);
            }
            let set = match device.create_descriptor_set(&gpu.descriptor_layout) {
                Ok(s) => s,
                Err(e) => {
                    crate::error!("postprocess_bloom", "descriptor alloc failed: {e}");
                    return PassOutcome::skipped(
                        "postprocess bloom descriptor alloc failed (#852)",
                    );
                }
            };
            if let Err(e) = device.write_descriptors(
                &set,
                &[
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(source_view.clone(), None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(
                            gpu.uniform_buffer.clone(),
                            0,
                            16,
                        )],
                    },
                ],
            ) {
                crate::error!("postprocess_bloom", "descriptor write failed: {e}");
                device.release_descriptor_set(&set);
                return PassOutcome::skipped("postprocess bloom descriptor write failed (#852)");
            }
            gpu.descriptor_set = Some(set);
            gpu.source_view = Some(source_view);
        }

        // Update bloom params every frame (threshold/intensity may change).
        let uniform: [f32; 4] = [config.threshold, effective_intensity, 1.0, 1.0];
        let mut uniform_bytes = [0u8; 16];
        for (i, f) in uniform.iter().enumerate() {
            uniform_bytes[i * 4..(i + 1) * 4].copy_from_slice(&f.to_le_bytes());
        }
        if device
            .upload_buffer(&gpu.uniform_buffer, &uniform_bytes)
            .is_err()
        {
            return PassOutcome::skipped("postprocess bloom uniform upload failed (#852)");
        }

        let Some(ds) = gpu.descriptor_set.clone() else {
            return PassOutcome::skipped("postprocess bloom descriptor set unavailable (#852)");
        };
        let pipeline = gpu.pipeline.clone();
        let render_pass = gpu.render_pass.clone();

        self.command_scratch.clear();
        self.command_scratch.push(Command::BeginRenderPass(
            crate::rhi::command::pass::render::RenderPassBeginInfo {
                render_pass,
                framebuffer,
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: Extent2D { width, height },
                },
                clear_values: vec![ClearValue::color(0.0, 0.0, 0.0, 1.0)],
            },
        ));
        self.command_scratch
            .push(Command::BindGraphicsPipeline(pipeline.clone()));
        self.command_scratch.push(Command::BindDescriptorSets {
            pipeline,
            first_set: 0,
            sets: vec![ds],
        });
        self.command_scratch.push(Command::SetViewport(Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));
        self.command_scratch.push(Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D { width, height },
        }));
        self.command_scratch.push(Command::Draw {
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        });
        self.command_scratch.push(Command::EndRenderPass);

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
