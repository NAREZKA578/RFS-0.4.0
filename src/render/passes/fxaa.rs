//! FXAA-style edge smoothing as a real graph pass.
//!
//! Reads a finished colour image (the bloom output when the bloom slice runs,
//! otherwise the geometry's `scene_color`) and writes `final`, the image the
//! present pass blits to the swapchain. The UI draws after it, so text is
//! never filtered by an anti-aliasing meant for the 3D picture.
//!
//! The pass owns its GPU objects the same way the bloom slice does: one
//! pipeline, one sampled-texture descriptor per source image, and a
//! framebuffer per (output view, extent). Everything it cannot do is refused
//! with a reason instead of drawing something stale.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::graph::types::ResourceUsage;
use crate::render::passes::base::BaseRenderPass;
use crate::render::scene::Scene;
use crate::rhi::sync::barrier::{PipelineBarrier, TextureBarrier};
use crate::rhi::{
    AccessFlags, Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout,
    DescriptorWrite, Framebuffer, FramebufferAttachment, FramebufferDesc, GraphicsPipeline,
    Offset2D, PipelineStage, Rect2D, TextureLayout, TextureView, Viewport,
};

/// The input this pass prefers, in order. The first one the graph actually
/// wrote this frame is sampled. A view is not enough: the bloom resource keeps
/// its view while the bloom pass is switched off (Bug №852), and sampling it
/// then reads an image nobody wrote. The target itself is never a source:
/// sampling an image the same pass writes is a feedback loop the driver
/// refuses.
const SOURCE_ORDER: [&str; 2] = ["postprocess_bloom", "scene_color"];
/// The graph resource this pass writes.
const TARGET: &str = "final";

/// GPU objects of one built pass.
pub struct FxaaGpuState {
    pub pipeline: GraphicsPipeline,
    pub render_pass: crate::rhi::RenderPass,
    pub descriptor_layout: DescriptorSetLayout,
    /// The set names one source view; rewritten when the source changes.
    pub descriptor_set: Option<DescriptorSet>,
    pub source_view: Option<TextureView>,
    /// The source image itself, so the pass can ask the backend its layout
    /// instead of assuming one.
    pub source_texture: Option<crate::rhi::Texture>,
    pub framebuffer: Option<Framebuffer>,
    pub framebuffer_view: Option<TextureView>,
    pub framebuffer_extent: Option<(u32, u32)>,
}

/// Shared pass state.
pub struct FxaaPassState {
    pub width: u32,
    pub height: u32,
    pub gpu: Option<FxaaGpuState>,
}

pub type SharedState = Arc<Mutex<FxaaPassState>>;

/// The pass.
pub struct FxaaPass {
    base: BaseRenderPass,
    state: Option<SharedState>,
    command_scratch: Vec<Command>,
}

impl FxaaPass {
    /// A pass with no GPU objects: it skips every frame with a reason.
    pub fn new() -> Self {
        let mut base = BaseRenderPass::new("fxaa");
        base.add_dependency("geometry", "scene_color", ResourceUsage::Sampled);
        base.add_output(TARGET);
        Self {
            base,
            state: None,
            command_scratch: Vec::new(),
        }
    }

    /// Build the pass with real GPU objects.
    ///
    /// `color_format` is the format of `final` (the presentation format in the
    /// live path). `spirv` is `fxaa.spv`: `vs_main`/`fs_main`, one
    /// `texture_2d<f32>` at group 0 binding 0.
    pub fn create(
        device: &crate::rhi::Device,
        color_format: crate::rhi::Format,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let stages = spirv.into();
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, GraphicsPipelineDesc,
            InputAssemblyState, LoadOp, MultisampleState, PipelineShaderStage, RasterizerState,
            ShaderFormat, ShaderModuleDesc, ShaderStage, StoreOp, SubpassDescription,
        };

        let render_pass = device
            .create_gpu_render_pass(&crate::rhi::RenderPassDesc {
                attachments: vec![crate::rhi::AttachmentDescription {
                    format: color_format,
                    samples: crate::rhi::SampleCount::X1,
                    // The whole target is written every frame: no Load.
                    load_op: LoadOp::DontCare,
                    store_op: StoreOp::Store,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: crate::rhi::TextureLayout::Undefined,
                    // The present pass samples `final`, never attaches it.
                    final_layout: crate::rhi::TextureLayout::ShaderReadOnlyOptimal,
                }],
                subpasses: vec![SubpassDescription {
                    pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![crate::rhi::AttachmentReference {
                        attachment: 0,
                        layout: crate::rhi::TextureLayout::ColorAttachmentOptimal,
                    }],
                    depth_stencil_attachment: None,
                    ..Default::default()
                }],
                dependencies: vec![],
            })
            .map_err(|e| RhiError::BackendError(format!("fxaa render pass: {e}")))?;

        let vert = device.create_shader_module(&ShaderModuleDesc {
            code: stages.vertex,
            format: ShaderFormat::SpirV,
            entry_point: Some("vs_main".to_string()),
            name: Some("fxaa_vert".to_string()),
        })?;
        let frag = device.create_shader_module(&ShaderModuleDesc {
            code: stages.fragment,
            format: ShaderFormat::SpirV,
            entry_point: Some("fs_main".to_string()),
            name: Some("fxaa_frag".to_string()),
        })?;

        let descriptor_layout = device.create_descriptor_set_layout(
            &crate::rhi::descriptor::layout::DescriptorSetLayoutDesc {
                bindings: vec![crate::rhi::descriptor::layout::DescriptorBinding {
                    binding: 0,
                    ty: crate::rhi::DescriptorType::SampledTexture,
                    count: 1,
                    stages: ShaderStage::FRAGMENT,
                    immutable_samplers: None,
                }],
            },
        )?;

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
            // Vertex-less: the triangle comes from the vertex index.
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
                    src_color_blend_factor: crate::rhi::pipeline::graphics::BlendFactor::One,
                    dst_color_blend_factor: crate::rhi::pipeline::graphics::BlendFactor::Zero,
                    color_blend_op: crate::rhi::pipeline::graphics::BlendOp::Add,
                    src_alpha_blend_factor: crate::rhi::pipeline::graphics::BlendFactor::One,
                    dst_alpha_blend_factor: crate::rhi::pipeline::graphics::BlendFactor::Zero,
                    alpha_blend_op: crate::rhi::pipeline::graphics::BlendOp::Add,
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

        let state = Arc::new(Mutex::new(FxaaPassState {
            width: 0,
            height: 0,
            gpu: Some(FxaaGpuState {
                pipeline,
                render_pass,
                descriptor_layout,
                descriptor_set: None,
                source_view: None,
                source_texture: None,
                framebuffer: None,
                framebuffer_view: None,
                framebuffer_extent: None,
            }),
        }));
        Ok((
            Self {
                base: {
                    let mut base = BaseRenderPass::new("fxaa");
                    base.add_dependency("geometry", "scene_color", ResourceUsage::Sampled);
                    base.add_output(TARGET);
                    base
                },
                state: Some(state.clone()),
                command_scratch: Vec::new(),
            },
            state,
        ))
    }

    /// The source the graph wrote this frame, in [`SOURCE_ORDER`], with its
    /// image and view. `written_this_frame` is the producer's answer, not the
    /// presence of a view: the bloom pass can be toggled off while its
    /// resource stays alive (Bug №852). The image is required as well: without
    /// it the pass cannot ask the backend for the layout it must transition
    /// from, and guessing one is the `oldLayout` mismatch class of bug №650.
    pub(crate) fn resolve_source(
        resources: &HashMap<String, GraphResource>,
    ) -> Option<(&'static str, crate::rhi::Texture, TextureView)> {
        for name in SOURCE_ORDER {
            if let Some(resource) = resources.get(name) {
                if !resource.written_this_frame {
                    continue;
                }
                if let (Some(texture), Some(view)) =
                    (resource.texture.clone(), resource.view.clone())
                {
                    return Some((name, texture, view));
                }
            }
        }
        None
    }

    /// The `final` target: its view and extent, refreshed from the graph.
    fn resolve_target(
        state: &mut FxaaPassState,
        resources: &HashMap<String, GraphResource>,
    ) -> Option<(TextureView, u32, u32)> {
        let resource = resources.get(TARGET)?;
        let view = resource.view.clone()?;
        if resource.width == 0 || resource.height == 0 {
            return None;
        }
        state.width = resource.width;
        state.height = resource.height;
        Some((view, resource.width, resource.height))
    }
}

impl Default for FxaaPass {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderPass for FxaaPass {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn dependencies(&self) -> &[crate::render::graph::node::PassDependency] {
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
        // Every object is built in `create`; the graph resources are resolved
        // per frame because their views are rebuilt on resize.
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
        let Some(shared) = self.state.as_ref() else {
            return PassOutcome::skipped("the pass has no state (GPU objects not built)");
        };
        let Ok(mut state) = shared.lock() else {
            return PassOutcome::skipped("the state lock is poisoned");
        };
        let device = context.device().clone();

        let Some((source_name, source_texture, source_view)) = Self::resolve_source(resources)
        else {
            return PassOutcome::skipped(
                "no colour source was written this frame (postprocess_bloom/scene_color)",
            );
        };
        // The sources this pass accepts end their producing pass in
        // ShaderReadOnlyOptimal; the swapchain image does not, and sampling it
        // would be a layout violation, so it is refused by name.
        if source_name == "swapchain" {
            return PassOutcome::skipped("the swapchain image is not a legal FXAA source");
        }
        let Some((target_view, width, height)) = Self::resolve_target(&mut state, resources) else {
            return PassOutcome::skipped("the `final` target is not available");
        };

        let Some(gpu) = state.gpu.as_mut() else {
            return PassOutcome::skipped("the pass has no GPU objects");
        };

        // The descriptor set names one source view; rewrite it only when the
        // source changed (a resize rebuilds graph views).
        if gpu.source_view.as_ref() != Some(&source_view) || gpu.descriptor_set.is_none() {
            if let Some(old) = gpu.descriptor_set.take() {
                device.release_descriptor_set(&old);
            }
            let set = match device.create_descriptor_set(&gpu.descriptor_layout) {
                Ok(set) => set,
                Err(e) => return PassOutcome::skipped(format!("descriptor set: {e}")),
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
                device.release_descriptor_set(&set);
                return PassOutcome::skipped(format!("descriptor write: {e}"));
            }
            gpu.descriptor_set = Some(set);
            gpu.source_view = Some(source_view.clone());
            gpu.source_texture = Some(source_texture.clone());
        }
        let Some(descriptor_set) = gpu.descriptor_set.clone() else {
            return PassOutcome::skipped("no descriptor set");
        };

        // One framebuffer per (target view, extent); the old one is released
        // where the device is, never merely dropped (bug class №289).
        if gpu.framebuffer_view.as_ref() != Some(&target_view)
            || gpu.framebuffer_extent != Some((width, height))
            || gpu.framebuffer.is_none()
        {
            if let Some(old) = gpu.framebuffer.take() {
                device.release_framebuffer(&old);
            }
            let framebuffer = match device.create_gpu_framebuffer(&FramebufferDesc {
                render_pass: gpu.render_pass.clone(),
                attachments: vec![FramebufferAttachment {
                    texture_view: target_view.clone(),
                    layer: 0,
                    mip_level: 0,
                }],
                width,
                height,
                layers: 1,
            }) {
                Ok(framebuffer) => framebuffer,
                Err(e) => return PassOutcome::skipped(format!("framebuffer: {e}")),
            };
            gpu.framebuffer = Some(framebuffer);
            gpu.framebuffer_view = Some(target_view);
            gpu.framebuffer_extent = Some((width, height));
        }
        let Some(framebuffer) = gpu.framebuffer.clone() else {
            return PassOutcome::skipped("no framebuffer");
        };

        let mut commands = std::mem::take(&mut self.command_scratch);
        commands.clear();
        commands.reserve(8);
        // The source is sampled: it must be in `ShaderReadOnlyOptimal`. The
        // old layout is whatever the backend actually holds (bug №650's
        // rule) — a producer's render pass normally left it readable, and an
        // uploaded image may still be elsewhere. No guess, no barrier when
        // there is nothing to move.
        if let Some(texture) = gpu.source_texture.as_ref() {
            if let Some((old_layout, src_stage, src_access)) =
                sample_transition_barrier(device.texture_layout(texture))
            {
                commands.push(Command::PipelineBarrier(PipelineBarrier {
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
                        // The backend's tracker is the authority on where the
                        // image is; the pass only knows where it should be.
                        auto_layout: true,
                        ..Default::default()
                    }],
                }));
            }
        }
        commands.push(Command::BeginRenderPass(
            crate::rhi::command::pass::render::RenderPassBeginInfo {
                render_pass: gpu.render_pass.clone(),
                framebuffer,
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: crate::rhi::Extent2D { width, height },
                },
                clear_values: vec![crate::rhi::ClearValue::color(0.0, 0.0, 0.0, 0.0)],
            },
        ));
        commands.push(Command::SetViewport(Viewport {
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
        commands.push(Command::BindGraphicsPipeline(gpu.pipeline.clone()));
        commands.push(Command::BindDescriptorSets {
            pipeline: gpu.pipeline.clone(),
            first_set: 0,
            sets: vec![descriptor_set],
        });
        commands.push(Command::Draw {
            vertex_count: 3,
            instance_count: 1,
            first_vertex: 0,
            first_instance: 0,
        });
        commands.push(Command::EndRenderPass);

        let mut record_failed = false;
        for command in commands.drain(..) {
            if !encoder.record(command) {
                crate::error!(
                    "fxaa",
                    "a command was rejected: the encoder is not recording"
                );
                record_failed = true;
                break;
            }
        }
        if record_failed {
            commands.clear();
            self.command_scratch = commands;
            return PassOutcome::skipped("the encoder rejected a command");
        }
        self.command_scratch = commands;
        PassOutcome::recorded()
    }

    fn is_enabled(&self) -> bool {
        self.base.is_enabled()
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.base.set_enabled(enabled);
    }
}

/// The facts a sampled **depth** barrier needs, from the layout the backend
/// currently holds.
///
/// A depth view's descriptor declares `DEPTH_STENCIL_READ_ONLY_OPTIMAL`, not
/// the colour `SHADER_READ_ONLY_OPTIMAL`, so reusing the colour helper would
/// leave the image in a layout its own descriptor does not name.
pub(crate) fn depth_transition_barrier(
    layout: Option<TextureLayout>,
) -> Option<(TextureLayout, PipelineStage, AccessFlags)> {
    match layout {
        // Already where the descriptor wants it.
        Some(TextureLayout::DepthStencilReadOnlyOptimal) => None,
        Some(TextureLayout::ShaderReadOnlyOptimal) => Some((
            TextureLayout::ShaderReadOnlyOptimal,
            PipelineStage::FRAGMENT_SHADER,
            AccessFlags::SHADER_READ,
        )),
        Some(TextureLayout::DepthStencilAttachmentOptimal) => Some((
            TextureLayout::DepthStencilAttachmentOptimal,
            PipelineStage::LATE_FRAGMENT_TESTS,
            AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        )),
        Some(TextureLayout::TransferDstOptimal) | None => Some((
            TextureLayout::TransferDstOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_WRITE,
        )),
        Some(TextureLayout::Undefined) => Some((
            TextureLayout::Undefined,
            PipelineStage::TOP_OF_PIPE,
            AccessFlags::NONE,
        )),
        // A layout this helper does not reason about: transition it as a
        // fragment read from the top of the pipe rather than guess a producer.
        Some(other) => Some((other, PipelineStage::TOP_OF_PIPE, AccessFlags::NONE)),
    }
}

/// The facts a sampled-image barrier needs, from the layout the backend
/// currently holds.
///
/// The same policy as the UI renderer's helper (bug №650): `None` for an
/// image already readable, the tracked layout and its producing stage for one
/// that is not, and no barrier at all for layouts this pass cannot reason
/// about (presenting, general) — a barrier would be a guess wearing the
/// tracker's authority.
pub(crate) fn sample_transition_barrier(
    layout: Option<TextureLayout>,
) -> Option<(TextureLayout, PipelineStage, AccessFlags)> {
    match layout {
        Some(TextureLayout::ShaderReadOnlyOptimal) => None,
        None => Some((
            TextureLayout::TransferDstOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_WRITE,
        )),
        // From `Undefined` the contents are undefined: no producer to
        // synchronise with, and a barrier from `Undefined` takes no source
        // access.
        Some(TextureLayout::Undefined) => Some((
            TextureLayout::Undefined,
            PipelineStage::TOP_OF_PIPE,
            AccessFlags::NONE,
        )),
        Some(TextureLayout::TransferDstOptimal) => Some((
            TextureLayout::TransferDstOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_WRITE,
        )),
        Some(TextureLayout::TransferSrcOptimal) => Some((
            TextureLayout::TransferSrcOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_READ,
        )),
        Some(TextureLayout::ColorAttachmentOptimal) => Some((
            TextureLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
        )),
        Some(
            layout @ (TextureLayout::DepthStencilAttachmentOptimal
            | TextureLayout::DepthAttachmentOptimal
            | TextureLayout::StencilAttachmentOptimal),
        ) => Some((
            layout,
            PipelineStage::LATE_FRAGMENT_TESTS,
            AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        )),
        Some(
            layout @ (TextureLayout::DepthStencilReadOnlyOptimal
            | TextureLayout::DepthReadOnlyOptimal
            | TextureLayout::StencilReadOnlyOptimal),
        ) => Some((
            layout,
            PipelineStage::EARLY_FRAGMENT_TESTS,
            AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
        )),
        // PresentSrc / General / Preinitialized: not a designed source here.
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rhi::{Format, TextureDesc, TextureUsage};

    /// A graph resource with a texture and view, so the only thing deciding
    /// selection is the per-frame written mark.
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

    /// Bug №852: the bloom toggle disables its pass but leaves the resource
    /// and its view in the graph. FXAA must follow the producer, not the view.
    #[test]
    fn a_switched_off_bloom_is_not_sampled_even_though_its_view_exists() {
        let resources = map(&[("postprocess_bloom", false), ("scene_color", true)]);
        let (name, _, _) =
            FxaaPass::resolve_source(&resources).expect("scene_color was written this frame");
        assert_eq!(name, "scene_color");
    }

    #[test]
    fn a_running_bloom_is_preferred_and_switching_it_off_moves_to_scene_color() {
        let mut resources = map(&[("postprocess_bloom", true), ("scene_color", true)]);
        let (name, _, _) = FxaaPass::resolve_source(&resources).expect("a source was written");
        assert_eq!(name, "postprocess_bloom");

        // The view stays; only the producer's answer changes. The old
        // view-based choice would still sample bloom here.
        resources
            .get_mut("postprocess_bloom")
            .expect("bloom resource")
            .written_this_frame = false;
        assert_eq!(
            FxaaPass::resolve_source(&resources).map(|(name, _, _)| name),
            Some("scene_color")
        );
    }

    #[test]
    fn an_unwritten_view_is_never_a_source() {
        let resources = map(&[("postprocess_bloom", false), ("scene_color", false)]);
        assert!(
            FxaaPass::resolve_source(&resources).is_none(),
            "a view nobody wrote this frame must not be sampled"
        );
    }

    #[test]
    fn switching_bloom_back_on_restores_it_as_the_source() {
        let mut resources = map(&[("postprocess_bloom", false), ("scene_color", true)]);
        assert_eq!(
            FxaaPass::resolve_source(&resources).map(|(name, _, _)| name),
            Some("scene_color")
        );
        resources
            .get_mut("postprocess_bloom")
            .expect("bloom resource")
            .written_this_frame = true;
        assert_eq!(
            FxaaPass::resolve_source(&resources).map(|(name, _, _)| name),
            Some("postprocess_bloom")
        );
    }
}
