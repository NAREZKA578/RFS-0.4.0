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
use crate::render::passes::fxaa::sample_transition_barrier;
use crate::render::scene::Scene;
use crate::rhi::descriptor::layout::{DescriptorBinding, DescriptorSetLayoutDesc};
use crate::rhi::sync::barrier::{PipelineBarrier, TextureBarrier};
use crate::rhi::{
    AccessFlags, ClearValue, Command, CommandEncoder, DescriptorInfo, DescriptorSet,
    DescriptorSetLayout, DescriptorType, DescriptorWrite, Extent2D, Framebuffer,
    FramebufferAttachment, FramebufferDesc, GraphicsPipeline, Offset2D, PipelineStage, Rect2D,
    TextureLayout, TextureView, Viewport,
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
                dependencies: present_dependencies(),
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
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let stages = spirv.into();
        use crate::rhi::pipeline::graphics::{BlendFactor, BlendOp, PrimitiveTopology};
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, GraphicsPipelineDesc,
            InputAssemblyState, MultisampleState, PipelineShaderStage, RasterizerState,
            ShaderFormat, ShaderModuleDesc, ShaderStage,
        };

        let vert = device.create_shader_module(&ShaderModuleDesc {
            code: stages.vertex,
            format: ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("present_scene_color_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&ShaderModuleDesc {
            code: stages.fragment,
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

    /// The image to present, in fallback order: the configured source first,
    /// then the composed colour producers.
    ///
    /// `written_this_frame` decides, not the presence of a view. The FXAA
    /// toggle only flips the pass's `enabled`; `final` keeps its view, so a
    /// view-based choice would present an image nobody wrote (Bug №852).
    /// When FXAA is off the last real colour is bloom's output if bloom ran,
    /// otherwise scene_color. Turning FXAA back on marks `final` again and the
    /// configured source wins on the next frame.
    fn resolve_source(
        preferred: &str,
        resources: &HashMap<String, GraphResource>,
    ) -> Option<(String, TextureView)> {
        let mut candidates: Vec<&str> = vec![preferred];
        for fallback in ["postprocess_bloom", "scene_color"] {
            if !candidates.contains(&fallback) {
                candidates.push(fallback);
            }
        }
        for name in candidates {
            let Some(resource) = resources.get(name) else {
                continue;
            };
            if !resource.written_this_frame {
                continue;
            }
            if let Some(view) = resource.view.clone() {
                return Some((name.to_string(), view));
            }
        }
        None
    }
}

/// The dependency that makes the presented frame visible to the UI pass.
///
/// The UI composites over the swapchain image right after this pass in the
/// same command buffer, and its render pass *loads* what is already there.
/// Execution order alone is not a memory dependency, so without this the
/// load could see the previous frame (the same shape Bug №933 fixed for
/// geometry).
fn present_dependencies() -> Vec<crate::rhi::SubpassDependency> {
    use crate::rhi::{AccessFlags, DependencyFlags, PipelineStage, SubpassDependency};
    vec![SubpassDependency {
        src_subpass: 0,
        dst_subpass: SubpassDependency::EXTERNAL,
        src_stage_mask: PipelineStage::COLOR_ATTACHMENT_OUTPUT,
        dst_stage_mask: PipelineStage::COLOR_ATTACHMENT_OUTPUT | PipelineStage::FRAGMENT_SHADER,
        src_access_mask: AccessFlags::COLOR_ATTACHMENT_WRITE,
        dst_access_mask: AccessFlags::COLOR_ATTACHMENT_READ | AccessFlags::SHADER_READ,
        dependency_flags: DependencyFlags::empty(),
    }]
}

/// The barrier that moves a sampled source into the sampler's layout before
/// the draw, or `None` when it is already readable.
///
/// The present pass samples whatever wrote the frame's last colour image. With
/// bloom and FXAA switched off that is `scene_color`, still left as a colour
/// attachment by the geometry pass; sampling it without a transition is a
/// layout violation (`VUID-vkCmdDraw-None-09600`). The facts come from the
/// backend's tracker, exactly as the FXAA and bloom passes do it: the pass only
/// knows where the image should be, the tracker knows where it is.
fn source_barrier(texture: &crate::rhi::Texture, layout: Option<TextureLayout>) -> Option<Command> {
    let (old_layout, src_stage, src_access) = sample_transition_barrier(layout)?;
    Some(Command::PipelineBarrier(PipelineBarrier {
        src_stage,
        dst_stage: PipelineStage::FRAGMENT_SHADER,
        memory_barriers: vec![],
        buffer_barriers: vec![],
        texture_barriers: vec![TextureBarrier {
            texture: texture.clone(),
            src_access,
            dst_access: AccessFlags::SHADER_READ,
            old_layout,
            new_layout: TextureLayout::ShaderReadOnlyOptimal,
            // The tracker is the authority on the current layout; the pass
            // only knows where it should be.
            auto_layout: true,
            ..Default::default()
        }],
    }))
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
        // The graph skips disabled nodes, but a direct caller must get the same
        // answer as every other pass gives.
        if !self.base.is_enabled() {
            return PassOutcome::skipped("disabled");
        }
        let Some(shared) = self.state.as_ref() else {
            return PassOutcome::skipped("no state");
        };
        let Ok(mut state) = shared.lock() else {
            return PassOutcome::skipped("state lock poisoned");
        };
        let source_name = state.source_resource.clone();
        let Some((resolved_name, source_view)) = Self::resolve_source(&source_name, resources)
        else {
            return PassOutcome::skipped(
                "no present source was written this frame (final/postprocess_bloom/scene_color)",
            );
        };
        if resolved_name != source_name {
            // A silent fallback hides that the configured source is missing;
            // the diagnostics table collapses repeats of this line.
            crate::warn!(
                "present_scene_color",
                "the preferred source `{source_name}` is unavailable; presenting `{resolved_name}`"
            );
        }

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
        // The source is sampled by the draw: whatever produced it may have
        // left it a colour attachment (scene_color with bloom and FXAA off).
        // The tracker's answer drives the transition, so no layout is guessed.
        let source_texture = resources
            .get(&resolved_name)
            .and_then(|r| r.texture.as_ref());
        if let Some(barrier) = source_texture
            .and_then(|texture| source_barrier(texture, device.texture_layout(texture)))
        {
            self.command_scratch.push(barrier);
        }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::graph::ResourceUsage;
    use crate::rhi::{Format, TextureDesc, TextureUsage};

    /// A graph resource with a texture and view, so only the per-frame
    /// written mark decides what is presented.
    fn source(name: &str, written: bool) -> GraphResource {
        let texture = crate::rhi::Texture::new(TextureDesc {
            width: 64,
            height: 64,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::SAMPLED | TextureUsage::COLOR_ATTACHMENT,
            ..Default::default()
        });
        let view = texture.create_default_view();
        let mut resource = GraphResource::new_texture(
            name.to_string(),
            64,
            64,
            Format::RGBA8_UNORM,
            ResourceUsage::Sampled,
        );
        resource.texture = Some(texture);
        resource.view = Some(view);
        resource.written_this_frame = written;
        resource
    }

    fn map(entries: &[(&str, bool)]) -> HashMap<String, GraphResource> {
        entries
            .iter()
            .map(|(name, written)| ((*name).to_string(), source(name, *written)))
            .collect()
    }

    /// Bug №852 (H1): switching FXAA off disables its pass but leaves `final`
    /// and its view in the graph. Present must not keep sampling `final`.
    #[test]
    fn a_switched_off_fxaa_does_not_leave_the_present_on_final() {
        let resources = map(&[
            ("final", false),
            ("postprocess_bloom", true),
            ("scene_color", true),
        ]);
        let (name, _) = PresentSceneColorPass::resolve_source("final", &resources)
            .expect("bloom was written this frame");
        assert_eq!(name, "postprocess_bloom");
    }

    #[test]
    fn without_bloom_the_present_reads_scene_color() {
        let resources = map(&[
            ("final", false),
            ("postprocess_bloom", false),
            ("scene_color", true),
        ]);
        let (name, _) = PresentSceneColorPass::resolve_source("final", &resources)
            .expect("scene_color was written this frame");
        assert_eq!(name, "scene_color");
    }

    #[test]
    fn re_enabling_fxaa_returns_the_present_to_final() {
        let mut resources = map(&[
            ("final", false),
            ("postprocess_bloom", true),
            ("scene_color", true),
        ]);
        assert_eq!(
            PresentSceneColorPass::resolve_source("final", &resources).map(|(name, _)| name),
            Some("postprocess_bloom".to_string())
        );
        resources
            .get_mut("final")
            .expect("final resource")
            .written_this_frame = true;
        assert_eq!(
            PresentSceneColorPass::resolve_source("final", &resources).map(|(name, _)| name),
            Some("final".to_string())
        );
    }

    #[test]
    fn the_configured_source_wins_until_its_producer_is_switched_off() {
        let mut resources = map(&[
            ("final", true),
            ("postprocess_bloom", true),
            ("scene_color", true),
        ]);
        assert_eq!(
            PresentSceneColorPass::resolve_source("final", &resources).map(|(name, _)| name),
            Some("final".to_string())
        );

        // The `final` view stays; only the FXAA producer's answer changes.
        // The old view-based choice would still present `final`.
        resources
            .get_mut("final")
            .expect("final resource")
            .written_this_frame = false;
        assert_eq!(
            PresentSceneColorPass::resolve_source("final", &resources).map(|(name, _)| name),
            Some("postprocess_bloom".to_string())
        );
    }

    #[test]
    fn a_view_nobody_wrote_is_never_presented() {
        let resources = map(&[
            ("final", false),
            ("postprocess_bloom", false),
            ("scene_color", false),
        ]);
        assert!(PresentSceneColorPass::resolve_source("final", &resources).is_none());
    }

    /// The source is sampled by the present draw, so a colour attachment (the
    /// layout `scene_color` keeps when bloom and FXAA are off) must be moved to
    /// the sampler's layout first; an already readable image gets no barrier.
    #[test]
    fn the_present_transitions_its_source_to_sampled() {
        let texture = crate::rhi::Texture::new(TextureDesc {
            width: 4,
            height: 4,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::SAMPLED | TextureUsage::COLOR_ATTACHMENT,
            ..Default::default()
        });
        let barrier = source_barrier(&texture, Some(TextureLayout::ColorAttachmentOptimal))
            .expect("a colour attachment is not readable");
        match barrier {
            Command::PipelineBarrier(barrier) => {
                assert_eq!(barrier.texture_barriers.len(), 1);
                let barrier = &barrier.texture_barriers[0];
                assert_eq!(
                    barrier.new_layout,
                    TextureLayout::ShaderReadOnlyOptimal,
                    "the source must end where the sampler descriptor declares it"
                );
                assert!(
                    barrier.auto_layout,
                    "the old layout must come from the tracker, not a guess"
                );
            }
            _ => panic!("expected a pipeline barrier"),
        }
        assert!(
            source_barrier(&texture, Some(TextureLayout::ShaderReadOnlyOptimal)).is_none(),
            "an image already readable must not get a redundant barrier"
        );
    }

    #[test]
    fn the_present_makes_its_write_visible_to_the_ui() {
        let dependencies = present_dependencies();
        assert_eq!(dependencies.len(), 1);
        let dependency = &dependencies[0];
        assert_eq!(dependency.src_subpass, 0);
        assert_eq!(
            dependency.dst_subpass,
            crate::rhi::SubpassDependency::EXTERNAL,
            "the consumer is outside this render pass"
        );
        assert_eq!(
            dependency.src_access_mask,
            crate::rhi::AccessFlags::COLOR_ATTACHMENT_WRITE
        );
        assert!(dependency
            .dst_access_mask
            .contains(crate::rhi::AccessFlags::SHADER_READ));
    }
}
