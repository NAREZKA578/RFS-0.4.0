//! Depth of Field Effect
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! A real depth-driven blur: the circle of confusion comes from the linear
//! depth of each pixel against the focal plane, and the colour is averaged over
//! a golden-angle spiral whose radius is that CoC. The effect keeps its enable
//! knob (disabled by default, the original intent); a disabled effect is an
//! honest no-op.
//!
//! Honest history (Bug №204): the former placeholder "applied" DoF by copying
//! frames through the silent `copy_texture` encoder stub.

use super::{same_view, DepthOfFieldConfig};
use crate::render::core::RenderContext;
use crate::render::passes::fxaa::{depth_transition_barrier, sample_transition_barrier};
use crate::rhi::sync::barrier::{PipelineBarrier, TextureBarrier};
use crate::rhi::{
    AccessFlags, Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout,
    DescriptorWrite, Device, Format, Framebuffer, FramebufferAttachment, FramebufferDesc,
    GraphicsPipeline, Offset2D, PipelineStage, Rect2D, RenderPass, RhiError, RhiResult,
    TextureLayout, TextureView, Viewport,
};
use std::sync::Arc;

/// The DoF shader, compiled from `assets/shaders/dof.wgsl`.
const DOF_SHADER: &[u8] = include_bytes!("../../../assets/shaders/dof.spv");

/// `vec4 params` + `vec4 planes` = 32 bytes.
const UNIFORM_SIZE: u64 = 32;

struct DofGpu {
    pipeline: GraphicsPipeline,
    descriptor_layout: DescriptorSetLayout,
    render_pass: RenderPass,
    format: Format,
    uniform: crate::rhi::Buffer,
    /// Rebuilt only when the images change: one set/framebuffer per frame
    /// would be one Vulkan object per frame (bug class №289).
    cache: Option<DofCache>,
}

struct DofCache {
    /// The exact views the descriptor and the framebuffer name, compared
    /// through `same_view`: its derived equality includes the backend view
    /// handle, so a recreated view has identical fields but does not match,
    /// and the cached objects would otherwise keep the old one.
    input_view: TextureView,
    depth_view: TextureView,
    output_view: TextureView,
    extent: (u32, u32),
    set: DescriptorSet,
    framebuffer: Framebuffer,
}

/// Depth of Field effect
pub struct DepthOfFieldEffect {
    config: DepthOfFieldConfig,
    enabled: bool,
    /// The planes the depth is linearised with. Defaults match the live main
    /// loop's camera; a caller with another projection sets its own.
    near: f32,
    far: f32,
    gpu: Option<DofGpu>,
}

fn uniform_bytes(config: &DepthOfFieldConfig, near: f32, far: f32) -> [u8; UNIFORM_SIZE as usize] {
    let values = [
        config.focus_distance,
        config.focus_range,
        config.blur_radius,
        config.sample_count as f32,
        near,
        far,
        0.0,
        0.0,
    ];
    let mut bytes = [0u8; UNIFORM_SIZE as usize];
    for (index, value) in values.iter().enumerate() {
        bytes[index * 4..(index + 1) * 4].copy_from_slice(&value.to_le_bytes());
    }
    bytes
}

impl DepthOfFieldEffect {
    pub fn new(config: DepthOfFieldConfig) -> Self {
        Self {
            config,
            enabled: false, // Disabled by default (performance intensive)
            near: 0.1,
            far: 1000.0,
            gpu: None,
        }
    }

    pub fn config(&self) -> &DepthOfFieldConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut DepthOfFieldConfig {
        &mut self.config
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// The near/far planes of the projection the depth comes from.
    pub fn set_projection(&mut self, near: f32, far: f32) {
        if near.is_finite() && far.is_finite() && near > 0.0 && far > near {
            self.near = near;
            self.far = far;
        }
    }

    /// Prepare the blur pipeline for `output_format`, the colour attachment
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
                // Every pixel is written.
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
            code: DOF_SHADER.to_vec(),
            format: crate::rhi::ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("dof_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&crate::rhi::ShaderModuleDesc {
            code: DOF_SHADER.to_vec(),
            format: crate::rhi::ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("dof_frag".to_string()),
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
                        ty: crate::rhi::DescriptorType::SampledTexture,
                        count: 1,
                        stages: crate::rhi::ShaderStage::FRAGMENT,
                        immutable_samplers: None,
                    },
                    crate::rhi::descriptor::layout::DescriptorBinding {
                        binding: 2,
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
        device.upload_buffer(&uniform, &uniform_bytes(&self.config, self.near, self.far))?;

        self.gpu = Some(DofGpu {
            pipeline,
            descriptor_layout,
            render_pass,
            format: output_format,
            uniform,
            cache: None,
        });
        Ok(())
    }

    /// Apply the blur from `input` (with `depth`) into `output`.
    pub fn apply(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &RenderContext,
        input: &TextureView,
        depth: &TextureView,
        output: &TextureView,
    ) -> RhiResult<()> {
        if !self.enabled {
            return Ok(());
        }
        let device = context.device();
        let Some(gpu) = self.gpu.as_mut() else {
            return Err(RhiError::NotSupported(
                "depth of field is not initialized: no pipeline exists for this format".into(),
            ));
        };
        if output.format() != gpu.format {
            return Err(RhiError::NotSupported(format!(
                "DoF was prepared for {:?} and the output is {:?}; a pipeline \
                 against a different target format is undefined behaviour",
                gpu.format,
                output.format()
            )));
        }
        let input_texture = input.texture().clone();
        let depth_texture = depth.texture().clone();
        let output_texture = output.texture().clone();
        let extent = (
            output_texture.desc().width.max(1),
            output_texture.desc().height.max(1),
        );

        let matches = gpu.cache.as_ref().is_some_and(|cache| {
            same_view(&cache.input_view, input)
                && same_view(&cache.depth_view, depth)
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
                        descriptors: vec![DescriptorInfo::Texture(depth.clone(), None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 2,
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
            gpu.cache = Some(DofCache {
                input_view: input.clone(),
                depth_view: depth.clone(),
                output_view: output.clone(),
                extent,
                set,
                framebuffer,
            });
        }
        let cache = gpu.cache.as_ref().expect("just ensured");

        // The configuration is live between frames.
        device.upload_buffer(
            &gpu.uniform,
            &uniform_bytes(&self.config, self.near, self.far),
        )?;

        let mut commands = Vec::with_capacity(10);
        // Both inputs are sampled: they must be readable. The colour image
        // samples from `SHADER_READ_ONLY`; the depth image's descriptor
        // declares the DEPTH_STENCIL_READ_ONLY layout, so it gets its own
        // barrier. The old layouts are the backend's tracked facts.
        for (texture, is_depth) in [(&input_texture, false), (&depth_texture, true)] {
            let facts = if is_depth {
                depth_transition_barrier(device.texture_layout(texture))
            } else {
                sample_transition_barrier(device.texture_layout(texture))
            };
            if let Some((old_layout, src_stage, src_access)) = facts {
                let (dst_stage, dst_access, new_layout) = if is_depth {
                    (
                        PipelineStage::EARLY_FRAGMENT_TESTS | PipelineStage::FRAGMENT_SHADER,
                        AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ | AccessFlags::SHADER_READ,
                        TextureLayout::DepthStencilReadOnlyOptimal,
                    )
                } else {
                    (
                        PipelineStage::FRAGMENT_SHADER,
                        AccessFlags::SHADER_READ,
                        TextureLayout::ShaderReadOnlyOptimal,
                    )
                };
                commands.push(Command::PipelineBarrier(PipelineBarrier {
                    src_stage,
                    dst_stage,
                    memory_barriers: vec![],
                    buffer_barriers: vec![],
                    texture_barriers: vec![TextureBarrier {
                        texture: texture.clone(),
                        src_access,
                        dst_access,
                        old_layout,
                        new_layout,
                        // Build-time snapshot is only a fallback: the tracker
                        // knows where the image really is when this records.
                        auto_layout: true,
                        ..Default::default()
                    }],
                }));
            }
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
                    "DoF: the encoder rejected a command; it is not recording".into(),
                ));
            }
        }
        Ok(())
    }

    /// Resize: the cache is dropped and its objects are released here.
    ///
    /// A changed target format rebuilds the whole GPU state: the render pass
    /// and pipeline declare the attachment format.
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

impl Default for DepthOfFieldEffect {
    fn default() -> Self {
        Self::new(DepthOfFieldConfig::default())
    }
}
