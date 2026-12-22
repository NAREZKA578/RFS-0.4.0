//! HDR Effect
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Exposure, a tone-mapping curve and gamma, as a real fullscreen pass.
//!
//! Honest history (Bug №204): the former placeholder "tone-mapped" by copying
//! frames through the silent `copy_texture` encoder stub. It now runs the
//! `tonemap.wgsl` shader: the source is read with `textureLoad`, exposed, put
//! through the configured curve (linear, Reinhard, ACES or filmic) and gamma
//! corrected into the output view. A disabled effect is still an honest no-op.

use super::{same_view, HDRConfig, ToneMapping};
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

/// The tone-map shader, compiled from `assets/shaders/tonemap.wgsl` by the
/// same generator that produces every other committed `.spv`.
const TONEMAP_SHADER: &[u8] = include_bytes!("../../../assets/shaders/tonemap.spv");

/// `vec4<f32>`: exposure, gamma, curve, unused.
const UNIFORM_SIZE: u64 = 16;

struct HdrGpu {
    pipeline: GraphicsPipeline,
    descriptor_layout: DescriptorSetLayout,
    render_pass: RenderPass,
    format: Format,
    uniform: crate::rhi::Buffer,
    /// Rebuilt only when the images change: one descriptor set or framebuffer
    /// per frame would be one Vulkan object per frame (bug class №289).
    cache: Option<HdrCache>,
}

struct HdrCache {
    /// The exact views the descriptor and the framebuffer name. Compared
    /// through `same_view`, whose derived equality includes the backend view
    /// handle: a recreated view of the same texture has identical fields but
    /// another handle, and the cached objects would keep the old one.
    input_view: TextureView,
    output_view: TextureView,
    extent: (u32, u32),
    set: DescriptorSet,
    framebuffer: Framebuffer,
}

/// HDR effect
pub struct HDREffect {
    config: HDRConfig,
    enabled: bool,
    gpu: Option<HdrGpu>,
}

/// The uniform payload the shader reads: exposure, gamma, the curve's index.
fn uniform_bytes(config: &HDRConfig) -> [u8; UNIFORM_SIZE as usize] {
    let curve = match config.tone_mapping {
        ToneMapping::Linear => 0.0,
        ToneMapping::Reinhard => 1.0,
        ToneMapping::ACES => 2.0,
        ToneMapping::Filmic => 3.0,
    };
    let params = [config.exposure, config.gamma, curve, 0.0];
    let mut bytes = [0u8; UNIFORM_SIZE as usize];
    for (index, value) in params.iter().enumerate() {
        bytes[index * 4..(index + 1) * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

impl HDREffect {
    pub fn new(config: HDRConfig) -> Self {
        Self {
            config,
            enabled: true,
            gpu: None,
        }
    }

    pub fn config(&self) -> &HDRConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut HDRConfig {
        &mut self.config
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Prepare the tone-map pipeline for `output_format`, the colour
    /// attachment it renders into.
    ///
    /// The *input* may have another format (HDR scene colour into an LDR
    /// target is the normal case); only the written image has to match the
    /// pipeline, and `apply` refuses a mismatch instead of trusting the
    /// caller.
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
                // Every pixel of the target is written.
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
            code: TONEMAP_SHADER.to_vec(),
            format: crate::rhi::ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("tonemap_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&crate::rhi::ShaderModuleDesc {
            code: TONEMAP_SHADER.to_vec(),
            format: crate::rhi::ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("tonemap_frag".to_string()),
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

        self.gpu = Some(HdrGpu {
            pipeline,
            descriptor_layout,
            render_pass,
            format: output_format,
            uniform,
            cache: None,
        });
        Ok(())
    }

    /// Apply the tone map from `input` into `output`.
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
                "HDR is not initialized: no tone-map pipeline exists for this format".into(),
            ));
        };
        if output.format() != gpu.format {
            return Err(RhiError::NotSupported(format!(
                "HDR was prepared for {:?} and the output is {:?}; a pipeline \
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
            gpu.cache = Some(HdrCache {
                input_view: input.clone(),
                output_view: output.clone(),
                extent,
                set,
                framebuffer,
            });
        }
        let cache = gpu.cache.as_ref().expect("just ensured");

        // The configuration is live: `config_mut` may change it between
        // frames, and the shader reads the buffer, not baked constants.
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
                    "HDR: the encoder rejected a command; it is not recording".into(),
                ));
            }
        }
        Ok(())
    }

    /// Resize: the cache is dropped and its objects are released here.
    ///
    /// The saved format is part of the comparison: a target that changed
    /// format needs a new render pass and pipeline, not just a new
    /// framebuffer. Keeping the old pipeline made every later `apply` refuse
    /// with a format mismatch.
    pub fn resize(
        &mut self,
        device: &Arc<Device>,
        context: &RenderContext,
        output_format: Format,
    ) -> RhiResult<()> {
        let format_changed = self
            .gpu
            .as_ref()
            .is_some_and(|gpu| gpu.format != output_format);
        if format_changed {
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

impl Default for HDREffect {
    fn default() -> Self {
        Self::new(HDRConfig::default())
    }
}
