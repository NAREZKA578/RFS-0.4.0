//! Presents a composed scene_color texture to the acquired swapchain image.
//!
//! Env-gated composition path helper: scene passes render into graph resources
//! (scene_color/scene_depth), then this pass blits scene_color to the swapchain.
//! The renderer still performs queue present. UI can overlay after this pass.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::render::core::context::RenderContext;
use crate::render::graph::node::PassOutcome;
use crate::render::graph::resource::GraphResource;
use crate::render::graph::RenderPass;
use crate::render::passes::base::BaseRenderPass;
use crate::render::scene::Scene;
use crate::rhi::descriptor::layout::{DescriptorBinding, DescriptorSetLayoutDesc};
use crate::rhi::{
    ClearValue, Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout,
    DescriptorType, DescriptorWrite, Extent2D, Framebuffer, FramebufferAttachment, FramebufferDesc,
    GraphicsPipeline, Offset2D, Rect2D, TextureLayout, TextureView, Viewport,
};

pub struct PresentSceneColorState {
    pub pipeline: GraphicsPipeline,
    pub render_pass: crate::rhi::RenderPass,
    pub descriptor_layout: DescriptorSetLayout,
    pub descriptor_set: Option<DescriptorSet>,
    pub source_resource: String,
    pub source_view: Option<TextureView>,
    pub framebuffers: HashMap<u32, Framebuffer>,
    pub framebuffer_extent: Option<(u32, u32)>,
    pub framebuffer_generation: Option<u64>,
}

pub type SharedState = Arc<Mutex<PresentSceneColorState>>;

pub struct PresentSceneColorPass {
    base: BaseRenderPass,
    state: Option<SharedState>,
    command_scratch: Vec<Command>,
}

impl Default for PresentSceneColorPass {
    fn default() -> Self {
        Self::new()
    }
}

impl PresentSceneColorPass {
    pub fn new() -> Self {
        let mut base = BaseRenderPass::new("present_scene_color");
        base.add_dependency(
            "geometry",
            "scene_color",
            crate::render::graph::types::ResourceUsage::Sampled,
        );
        base.add_output("swapchain");
        Self {
            base,
            state: None,
            command_scratch: Vec::new(),
        }
    }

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
                    final_layout: TextureLayout::PresentSrc,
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
            .map_err(|e| RhiError::BackendError(format!("present_scene_color render pass: {e}")))?;
        Self::create_with_render_pass(device, render_pass, spirv)
    }

    /// Build the pass with a caller-provided render pass. Useful for offscreen
    /// tests/readback (e.g. final_layout TransferSrcOptimal) while keeping the
    /// normal presentation path unchanged.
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
            name: Some("present_scene_color_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&ShaderModuleDesc {
            code: spirv.to_vec(),
            format: ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("present_scene_color_frag".to_string()),
        })?;

        let descriptor_layout = device.create_descriptor_set_layout(&DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty: DescriptorType::SampledTexture,
                count: 1,
                stages: ShaderStage::FRAGMENT,
                immutable_samplers: None,
            }],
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

        let mut pass = Self::new();
        let state = Arc::new(Mutex::new(PresentSceneColorState {
            pipeline,
            render_pass,
            descriptor_layout,
            descriptor_set: None,
            source_resource: "scene_color".to_string(),
            source_view: None,
            framebuffers: HashMap::new(),
            framebuffer_extent: None,
            framebuffer_generation: None,
        }));
        pass.state = Some(state.clone());
        Ok((pass, state))
    }

    pub fn state(&self) -> Option<SharedState> {
        self.state.clone()
    }

    fn resolve_target(
        state: &mut PresentSceneColorState,
        context: &RenderContext,
        device: &crate::rhi::Device,
    ) -> Option<Framebuffer> {
        let index = context.swapchain_image_index;
        let view = context
            .presentation_texture_views
            .get(index as usize)?
            .clone();
        let (width, height) = context.drawable_size();
        if width == 0 || height == 0 {
            return None;
        }
        let extent = (width, height);
        let gen = context.swapchain_generation;
        if state.framebuffer_extent == Some(extent) && state.framebuffer_generation == Some(gen) {
            if let Some(fb) = state.framebuffers.get(&index) {
                return Some(fb.clone());
            }
        } else if state.framebuffer_extent != Some(extent)
            || state.framebuffer_generation != Some(gen)
        {
            let old: Vec<_> = state.framebuffers.drain().map(|(_, fb)| fb).collect();
            for fb in &old {
                device.release_framebuffer(fb);
            }
            state.framebuffer_extent = Some(extent);
            state.framebuffer_generation = Some(gen);
        }
        let fb = device
            .create_gpu_framebuffer(&FramebufferDesc {
                render_pass: state.render_pass.clone(),
                attachments: vec![FramebufferAttachment {
                    texture_view: view,
                    layer: 0,
                    mip_level: 0,
                }],
                width,
                height,
                layers: 1,
            })
            .ok()?;
        state.framebuffers.insert(index, fb.clone());
        Some(fb)
    }
}

impl RenderPass for PresentSceneColorPass {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn dependencies(&self) -> &[crate::render::graph::node::PassDependency] {
        self.base.dependencies()
    }

    fn outputs(&self) -> &[String] {
        self.base.outputs()
    }

    fn is_enabled(&self) -> bool {
        self.base.is_enabled()
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.base.set_enabled(enabled);
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        _scene: &mut Scene,
        resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        let Some(shared) = self.state.as_ref() else {
            return PassOutcome::skipped("no state");
        };
        let Ok(mut state) = shared.lock() else {
            return PassOutcome::skipped("state lock poisoned");
        };
        let source_name = state.source_resource.clone();
        let (resolved_name, source_view) = if let Some(res) = resources.get(&source_name) {
            if let Some(view) = res.view.clone() {
                (source_name.as_str(), view)
            } else if source_name != "scene_color" {
                let Some(fallback) = resources.get("scene_color").and_then(|r| r.view.clone())
                else {
                    return PassOutcome::skipped(
                        "present source view missing (preferred and scene_color fallback)",
                    );
                };
                ("scene_color", fallback)
            } else {
                return PassOutcome::skipped("scene_color view missing");
            }
        } else if source_name != "scene_color" {
            let Some(fallback) = resources.get("scene_color").and_then(|r| r.view.clone()) else {
                return PassOutcome::skipped(
                    "present source missing (preferred and scene_color fallback)",
                );
            };
            ("scene_color", fallback)
        } else {
            return PassOutcome::skipped("scene_color resource missing");
        };
        let _ = resolved_name;

        let device = context.device().clone();
        let Some(framebuffer) = Self::resolve_target(&mut state, context, &device) else {
            return PassOutcome::skipped("no swapchain target");
        };
        let (width, height) = context.drawable_size();
        if width == 0 || height == 0 {
            return PassOutcome::skipped("zero drawable size");
        }

        if state.source_view.as_ref() != Some(&source_view) || state.descriptor_set.is_none() {
            if let Some(old) = state.descriptor_set.take() {
                device.release_descriptor_set(&old);
            }
            let set = match device.create_descriptor_set(&state.descriptor_layout) {
                Ok(s) => s,
                Err(e) => {
                    crate::error!("present_scene_color", "descriptor alloc failed: {e}");
                    return PassOutcome::skipped("descriptor alloc failed");
                }
            };
            if let Err(e) = device.write_descriptors(
                &set,
                &[DescriptorWrite {
                    dst_set: set.clone(),
                    dst_binding: 0,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Texture(source_view.clone(), None)],
                }],
            ) {
                crate::error!("present_scene_color", "descriptor write failed: {e}");
                device.release_descriptor_set(&set);
                return PassOutcome::skipped("descriptor write failed");
            }
            state.descriptor_set = Some(set);
            state.source_view = Some(source_view);
        }

        let Some(ds) = state.descriptor_set.clone() else {
            return PassOutcome::skipped("no descriptor set");
        };

        self.command_scratch.clear();
        self.command_scratch.push(Command::BeginRenderPass(
            crate::rhi::command::pass::render::RenderPassBeginInfo {
                render_pass: state.render_pass.clone(),
                framebuffer,
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: Extent2D { width, height },
                },
                clear_values: vec![ClearValue::color(0.0, 0.0, 0.0, 1.0)],
            },
        ));
        self.command_scratch
            .push(Command::BindGraphicsPipeline(state.pipeline.clone()));
        self.command_scratch.push(Command::BindDescriptorSets {
            pipeline: state.pipeline.clone(),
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
                return PassOutcome::skipped("encoder rejected command");
            }
        }
        PassOutcome::recorded()
    }
}
