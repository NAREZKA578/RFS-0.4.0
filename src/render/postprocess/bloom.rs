//! Bloom Effect
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The manager-level bloom: threshold, a small-kernel blur and an additive
//! composite in one fullscreen pass. It runs its own single-pass shader
//! (`assets/shaders/bloom_effect.wgsl` → `bloom_effect.spv`), with its own
//! pipeline, uniform and target cache.
//!
//! Honest history (Bug №204): the former module only looked assembled — real
//! target textures, `None` pipelines, placeholder functions calling the silent
//! encoder stubs, and a pass-through copy pretending the blur chain ran.
//!
//! What this is not: the multi-pass mip chain. `BloomConfig::blur_passes` and
//! `blur_radius` are kept for it, and the shader's fixed kernel is the whole
//! of the blur today.

use super::{same_view, BloomConfig};
use crate::render::core::RenderContext;
use crate::render::passes::fxaa::sample_transition_barrier;
use crate::rhi::sync::barrier::{PipelineBarrier, TextureBarrier};
use crate::rhi::{
    AccessFlags, Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout,
    DescriptorWrite, Device, Format, Framebuffer, FramebufferAttachment, FramebufferDesc,
    GraphicsPipeline, Offset2D, PipelineStage, Rect2D, RenderPass, RhiError, RhiResult,
    TextureLayout, TextureView, Viewport,
};
use std::sync::Arc;

/// The effect's own single-pass bloom shader.
///
/// Bug #852 follow-up: it is deliberately NOT the graph pass's shader. The
/// effect records one pass into one target; the graph slice records a
/// horizontal pass into an intermediate and a vertical composite. One shared
/// shader could only fit one of the two descriptor layouts.
const BLOOM_SHADER: &[u8] = include_bytes!("../../../assets/shaders/bloom_effect.spv");

/// `vec4<f32>`: threshold, intensity, step_x, step_y.
const UNIFORM_SIZE: u64 = 16;

struct BloomGpu {
    pipeline: GraphicsPipeline,
    descriptor_layout: DescriptorSetLayout,
    render_pass: RenderPass,
    format: Format,
    uniform: crate::rhi::Buffer,
    cache: Option<BloomCache>,
}

struct BloomCache {
    /// The exact views the descriptor and the framebuffer name, compared
    /// through `same_view`: its derived equality includes the backend view
    /// handle, so a recreated view has identical fields but does not match,
    /// and the cached objects would otherwise keep the old one.
    input_view: TextureView,
    output_view: TextureView,
    extent: (u32, u32),
    set: DescriptorSet,
    framebuffer: Framebuffer,
}

/// Fluent builder for a bloom effect, kept for callers that configure it in
/// one expression.
pub struct BloomEffectBuilder {
    config: BloomConfig,
    enabled: bool,
}

impl BloomEffectBuilder {
    pub fn new() -> Self {
        Self {
            config: BloomConfig::default(),
            enabled: true,
        }
    }

    pub fn with_threshold(mut self, threshold: f32) -> Self {
        self.config.threshold = threshold;
        self
    }

    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.config.intensity = intensity;
        self
    }

    pub fn with_blur_passes(mut self, blur_passes: u32) -> Self {
        self.config.blur_passes = blur_passes;
        self
    }

    pub fn with_blur_radius(mut self, blur_radius: f32) -> Self {
        self.config.blur_radius = blur_radius;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn build(self) -> BloomEffect {
        let mut effect = BloomEffect::new(self.config);
        effect.set_enabled(self.enabled);
        effect
    }
}

impl Default for BloomEffectBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Bloom effect
pub struct BloomEffect {
    config: BloomConfig,
    enabled: bool,
    gpu: Option<BloomGpu>,
}

fn uniform_bytes(config: &BloomConfig) -> [u8; UNIFORM_SIZE as usize] {
    // The kernel is one texel wide today; the step fields exist because the
    // shader reads them, not because a multi-pass chain sets them yet.
    let params = [config.threshold, config.intensity, 1.0, 1.0];
    let mut bytes = [0u8; UNIFORM_SIZE as usize];
    for (index, value) in params.iter().enumerate() {
        bytes[index * 4..(index + 1) * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

impl BloomEffect {
    pub fn new(config: BloomConfig) -> Self {
        Self {
            config,
            enabled: true,
            gpu: None,
        }
    }

    pub fn config(&self) -> &BloomConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut BloomConfig {
        &mut self.config
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Prepare the bloom pipeline for `output_format`, the colour attachment
    /// it renders into (the input may have another format).
    pub fn initialize(
        &mut self,
        device: &Arc<Device>,
        _context: &RenderContext,
        output_format: Format,
    ) -> RhiResult<()> {
        if self.gpu.is_some() {
            return Ok(());
        }
        let render_pass = device.create_gpu_render_pass(&crate::rhi::RenderPassDesc {
            attachments: vec![crate::rhi::AttachmentDescription {
                format: output_format,
                samples: crate::rhi::SampleCount::X1,
                load_op: crate::rhi::LoadOp::DontCare,
                store_op: crate::rhi::StoreOp::Store,
                stencil_load_op: crate::rhi::LoadOp::DontCare,
                stencil_store_op: crate::rhi::StoreOp::DontCare,
                initial_layout: TextureLayout::Undefined,
                final_layout: TextureLayout::ColorAttachmentOptimal,
            }],
            subpasses: vec![crate::rhi::SubpassDescription {
                pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                color_attachments: vec![crate::rhi::AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![],
        })?;

        let vert = device.create_shader_module(&crate::rhi::ShaderModuleDesc {
            code: BLOOM_SHADER.to_vec(),
            format: crate::rhi::ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("bloom_effect_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&crate::rhi::ShaderModuleDesc {
            code: BLOOM_SHADER.to_vec(),
            format: crate::rhi::ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("bloom_effect_frag".to_string()),
        })?;
        let descriptor_layout = device.create_descriptor_set_layout(
            &crate::rhi::descriptor::layout::DescriptorSetLayoutDesc {
                bindings: vec![
                    crate::rhi::descriptor::layout::DescriptorBinding {
                        binding: 0,
                        ty: crate::rhi::DescriptorType::SampledTexture,
                        count: 1,
                        stages: crate::rhi::ShaderStage::FRAGMENT,
                        immutable_samplers: None,
                    },
                    crate::rhi::descriptor::layout::DescriptorBinding {
                        binding: 1,
                        ty: crate::rhi::DescriptorType::UniformBuffer,
                        count: 1,
                        stages: crate::rhi::ShaderStage::FRAGMENT,
                        immutable_samplers: None,
                    },
                ],
            },
        )?;

        use crate::rhi::pipeline::graphics::{BlendFactor, BlendOp, PrimitiveTopology};
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, GraphicsPipelineDesc,
            InputAssemblyState, MultisampleState, PipelineShaderStage, RasterizerState,
        };
        let pipeline = device.create_graphics_pipeline(
            &GraphicsPipelineDesc {
                shader_stages: vec![
                    PipelineShaderStage {
                        stage: crate::rhi::ShaderStage::VERTEX,
                        module: vert,
                        entry_point: "vs_main".into(),
                    },
                    PipelineShaderStage {
                        stage: crate::rhi::ShaderStage::FRAGMENT,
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
            },
            &render_pass,
            &[&descriptor_layout],
        )?;

        let uniform = device.create_buffer(UNIFORM_SIZE, crate::rhi::BufferUsage::UNIFORM, true)?;
        device.upload_buffer(&uniform, &uniform_bytes(&self.config))?;

        self.gpu = Some(BloomGpu {
            pipeline,
            descriptor_layout,
            render_pass,
            format: output_format,
            uniform,
            cache: None,
        });
        Ok(())
    }

    /// Apply the bloom from `input` into `output`.
    pub fn apply(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &RenderContext,
        input: &TextureView,
        output: &TextureView,
    ) -> RhiResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let device = context.device();
        let Some(gpu) = self.gpu.as_mut() else {
            return Err(RhiError::NotSupported(
                "bloom is not initialized: no pipeline exists for this format".into(),
            ));
        };
        if output.format() != gpu.format {
            return Err(RhiError::NotSupported(format!(
                "bloom was prepared for {:?} and the output is {:?}; a pipeline \
                 against a different target format is undefined behaviour",
                gpu.format,
                output.format()
            )));
        }
        let input_texture = input.texture().clone();
        let output_texture = output.texture().clone();
        let extent = (
            output_texture.desc().width.max(1),
            output_texture.desc().height.max(1),
        );

        let matches = gpu.cache.as_ref().is_some_and(|cache| {
            same_view(&cache.input_view, input)
                && same_view(&cache.output_view, output)
                && cache.extent == extent
        });
        if !matches {
            if let Some(old) = gpu.cache.take() {
                device.release_framebuffer(&old.framebuffer);
                device.release_descriptor_set(&old.set);
            }
            let set = device.create_descriptor_set(&gpu.descriptor_layout)?;
            device.write_descriptors(
                &set,
                &[
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(input.clone(), None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(
                            gpu.uniform.clone(),
                            0,
                            UNIFORM_SIZE,
                        )],
                    },
                ],
            )?;
            let framebuffer = device.create_gpu_framebuffer(&FramebufferDesc {
                render_pass: gpu.render_pass.clone(),
                attachments: vec![FramebufferAttachment {
                    texture_view: output.clone(),
                    layer: 0,
                    mip_level: 0,
                }],
                width: extent.0,
                height: extent.1,
                layers: 1,
            })?;
            gpu.cache = Some(BloomCache {
                input_view: input.clone(),
                output_view: output.clone(),
                extent,
                set,
                framebuffer,
            });
        }
        let cache = gpu.cache.as_ref().expect("just ensured");

        // The configuration is live between frames.
        device.upload_buffer(&gpu.uniform, &uniform_bytes(&self.config))?;

        let mut commands = Vec::with_capacity(8);
        if let Some((old_layout, src_stage, src_access)) =
            sample_transition_barrier(device.texture_layout(&input_texture))
        {
            commands.push(Command::PipelineBarrier(PipelineBarrier {
                src_stage,
                dst_stage: PipelineStage::FRAGMENT_SHADER,
                memory_barriers: vec![],
                buffer_barriers: vec![],
                texture_barriers: vec![TextureBarrier {
                    texture: input_texture,
                    src_access,
                    dst_access: AccessFlags::SHADER_READ,
                    old_layout,
                    new_layout: TextureLayout::ShaderReadOnlyOptimal,
                    // Build-time snapshot is only a fallback: the tracker
                    // knows where the image really is when this records.
                    auto_layout: true,
                    ..Default::default()
                }],
            }));
        }
        commands.push(Command::BeginRenderPass(
            crate::rhi::command::pass::render::RenderPassBeginInfo {
                render_pass: gpu.render_pass.clone(),
                framebuffer: cache.framebuffer.clone(),
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: crate::rhi::Extent2D {
                        width: extent.0,
                        height: extent.1,
                    },
                },
                clear_values: vec![crate::rhi::ClearValue::color(0.0, 0.0, 0.0, 0.0)],
            },
        ));
        commands.push(Command::SetViewport(Viewport {
            x: 0.0,
            y: 0.0,
            width: extent.0 as f32,
            height: extent.1 as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));
        commands.push(Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: crate::rhi::Extent2D {
                width: extent.0,
                height: extent.1,
            },
        }));
        commands.push(Command::BindGraphicsPipeline(gpu.pipeline.clone()));
        commands.push(Command::BindDescriptorSets {
            pipeline: gpu.pipeline.clone(),
            first_set: 0,
            sets: vec![cache.set.clone()],
        });
        commands.push(Command::Draw {
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        });
        commands.push(Command::EndRenderPass);

        for command in commands {
            if !encoder.record(command) {
                return Err(RhiError::BackendError(
                    "bloom: the encoder rejected a command; it is not recording".into(),
                ));
            }
        }
        Ok(())
    }

    /// Resize: the cache is dropped and its objects are released here.
    ///
    /// A changed target format rebuilds the whole GPU state: the render pass
    /// and pipeline declare the attachment format, so dropping only the
    /// framebuffer would make every later `apply` refuse.
    pub fn resize(
        &mut self,
        device: &Arc<Device>,
        context: &RenderContext,
        output_format: Format,
    ) -> RhiResult<()> {
        if self
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.format != output_format)
        {
            if let Some(gpu) = self.gpu.take() {
                if let Some(old) = gpu.cache {
                    device.release_framebuffer(&old.framebuffer);
                    device.release_descriptor_set(&old.set);
                }
                device.release_graphics_pipeline(&gpu.pipeline);
                device.release_descriptor_set_layout(&gpu.descriptor_layout);
                device.release_render_pass(&gpu.render_pass);
                device.release_buffer(&gpu.uniform);
            }
            self.initialize(device, context, output_format)?;
            return Ok(());
        }
        if let Some(gpu) = self.gpu.as_mut() {
            if let Some(old) = gpu.cache.take() {
                device.release_framebuffer(&old.framebuffer);
                device.release_descriptor_set(&old.set);
            }
        } else {
            self.initialize(device, context, output_format)?;
        }
        Ok(())
    }
}

impl Default for BloomEffect {
    fn default() -> Self {
        Self::new(BloomConfig::default())
    }
}
