//! Pipeline and buffer construction: initialisation, descriptor layouts,
//! vertex input, and the teardown of GPU-owned resources.

use crate::descriptor::{
    DescriptorBinding, DescriptorInfo, DescriptorSet, DescriptorSetLayout, DescriptorSetLayoutDesc,
    DescriptorType, DescriptorWrite,
};
use crate::pipeline::graphics::{
    BlendFactor, BlendOp, ColorBlendAttachment, ColorBlendState, CullMode, GraphicsPipelineDesc,
    InputAssemblyState, MultisampleState, PipelineShaderStage, PrimitiveTopology, RasterizerState,
    VertexAttribute, VertexBinding, VertexInputRate, VertexInputState,
};
use crate::pipeline::GraphicsPipeline;
use crate::resource::Buffer;
use crate::types::{BufferUsage, ColorComponentFlags, Format, ShaderStage};
use crate::ui::pass::UiRenderPass;
use crate::ui::shaders::UiShaderType;
use crate::ui::{UiError, UiResult};

use super::gpu::UiGpu;
use super::types::{UiVertex, MIN_INDEX_CAPACITY, MIN_VERTEX_CAPACITY, UI_UNIFORM_SIZE};
use super::UiRenderer;

impl UiRenderer {
    /// Build every resource the UI needs.
    ///
    /// `geometry_spirv` is passed in rather than read from disk: `rhi` is a
    /// separate crate and must not know where assets live. The caller embeds
    /// the `.spv` with `include_bytes!`.
    pub fn initialize(
        &mut self,
        format: Format,
        width: u32,
        height: u32,
        geometry_spirv: impl Into<crate::shader::ShaderStages>,
        text_spirv: Option<impl Into<crate::shader::ShaderStages>>,
    ) -> UiResult<()> {
        let pass = UiRenderPass::new(&self.device, format, width, height)?;
        self.initialize_with_pass(pass, format, width, height, geometry_spirv, text_spirv)
    }

    /// Like [`Self::initialize`], but the pass ends in a layout the pixels can
    /// be read back from instead of `PresentSrc`.
    ///
    /// This exists so "did the UI actually draw" can be answered by reading the
    /// image, rather than inferred from a recorded draw call and a quiet
    /// validation layer. A draw that records perfectly and rasterises nothing
    /// looks identical from the outside to one that worked.
    pub fn initialize_offscreen(
        &mut self,
        format: Format,
        width: u32,
        height: u32,
        geometry_spirv: impl Into<crate::shader::ShaderStages>,
        text_spirv: Option<impl Into<crate::shader::ShaderStages>>,
    ) -> UiResult<()> {
        let pass = UiRenderPass::new_offscreen(&self.device, format, width, height)?;
        self.initialize_with_pass(pass, format, width, height, geometry_spirv, text_spirv)
    }

    /// Build the full-colour image pipeline from `spirv`.
    ///
    /// Kept separate from [`Self::initialize_offscreen`] so callers that only
    /// draw panels, glyphs and the atlas are unaffected: until this is called,
    /// images are drawn with the text (coverage) pipeline. The glyph pipeline
    /// samples only the red channel as coverage, so an image whose red is zero
    /// is invisible through it — that is the whole reason images need their own
    /// fragment stage.
    ///
    /// The pipeline reuses the textured descriptor layout the glyph pipeline was
    /// built with, so the per-image descriptor sets (allocated from that same
    /// layout) are compatible with it and need no rebuilding.
    pub fn load_image_shader(
        &mut self,
        spirv: impl Into<crate::shader::ShaderStages>,
    ) -> UiResult<()> {
        self.shaders
            .load_stages(UiShaderType::Image, spirv.into())?;
        let layout = self
            .gpu
            .as_ref()
            .and_then(|g| g.text_descriptor_layout.clone())
            .ok_or_else(|| {
                UiError::BackendError(
                    "the image pipeline needs the textured descriptor layout; supply a text \
                     shader to `initialize_offscreen` first"
                        .into(),
                )
            })?;
        let pass = self.pass.as_ref().ok_or(UiError::RendererNotInitialized)?;
        let pipeline = self.build_textured_pipeline(UiShaderType::Image, &layout, pass)?;
        if let Some(gpu) = self.gpu.as_mut() {
            // A second load replaces the pipeline; the old one is tracked and
            // would otherwise live until device teardown.
            if let Some(old) = gpu.image_pipeline.replace(pipeline) {
                self.device.release_graphics_pipeline(&old);
            }
        }
        Ok(())
    }

    pub(super) fn initialize_with_pass(
        &mut self,
        pass: UiRenderPass,
        _format: Format,
        width: u32,
        height: u32,
        geometry_spirv: impl Into<crate::shader::ShaderStages>,
        text_spirv: Option<impl Into<crate::shader::ShaderStages>>,
    ) -> UiResult<()> {
        // Reinit/resize rebuild replaces GPU-owned resources. Release old ones
        // before creating new ones to avoid tracked-object growth.
        self.release_gpu_resources();
        self.shaders
            .load_stages(UiShaderType::Geometry, geometry_spirv.into())?;

        let (uniform_buffer, descriptor_layout, descriptor_set) = self.build_uniforms()?;
        let pipeline = self.build_pipeline(&descriptor_layout, &pass)?;

        // Text is optional. A missing or broken text shader must not stop panels
        // and buttons from drawing, so a failure here leaves the pipeline unset
        // and text shows up in `skipped`.
        let mut text_pipeline = None;
        let mut text_descriptor_layout = None;
        let mut text_descriptor_set = None;
        if let Some(spirv) = text_spirv {
            match self.shaders.load_stages(UiShaderType::Text, spirv.into()) {
                Ok(()) => {}
                Err(e) => eprintln!("[ui] text shader unavailable: {e}"),
            }
            if self.shaders.is_loaded(UiShaderType::Text) {
                let layout = self.build_text_layout()?;
                let set = self
                    .device
                    .create_descriptor_set(&layout)
                    .map_err(|e| UiError::BackendError(format!("UI text descriptor set: {e}")))?;
                let pipeline = self.build_textured_pipeline(UiShaderType::Text, &layout, &pass)?;
                text_descriptor_layout = Some(layout);
                text_descriptor_set = Some(set);
                text_pipeline = Some(pipeline);
            }
        }

        let vertex_capacity = self.config.initial_vertex_capacity.max(MIN_VERTEX_CAPACITY);
        let index_capacity = self.config.initial_index_capacity.max(MIN_INDEX_CAPACITY);
        let (vertex_buffer, index_buffer) = self.build_buffers(vertex_capacity, index_capacity)?;

        if self.ui_sampler.is_none() {
            let sampler = self
                .device
                .create_sampler(
                    crate::resource::sampler::AddressMode::ClampToEdge,
                    crate::resource::sampler::FilterMode::Linear,
                    0.0,
                )
                .map_err(|e| UiError::BackendError(format!("UI sampler: {e}")))?;
            self.ui_sampler = Some(sampler);
        }
        self.pass = Some(pass);
        // A framebuffer is built against one render pass. Keeping them across a
        // rebuild would leave framebuffers pointing at the previous pass, which
        // the driver rejects when the pass is begun with a mismatched one.
        for (_, fb) in self.presentation_framebuffers.drain() {
            self.device.release_framebuffer(&fb);
        }
        // Reinit replaces descriptor layouts/pipelines; cached image descriptor sets
        // and their write-tracking are no longer valid for the new layout.
        self.image_descriptor_sets.clear();
        self.image_descriptor_sets_written.clear();
        self.text_descriptors_written = false;
        self.last_geometry_hash = None;
        self.last_projection = None;
        self.gpu = Some(UiGpu {
            pipeline,
            descriptor_layout,
            descriptor_set,
            text_pipeline,
            text_descriptor_layout,
            text_descriptor_set,
            image_pipeline: None,
            uniform_buffer,
            vertex_buffer,
            index_buffer,
            vertex_capacity,
            index_capacity,
        });
        self.ui_config.screen_width = width;
        self.ui_config.screen_height = height;
        self.initialized = true;
        Ok(())
    }

    fn build_uniforms(&self) -> UiResult<(Buffer, DescriptorSetLayout, DescriptorSet)> {
        let uniform = self
            .device
            .create_buffer(UI_UNIFORM_SIZE, BufferUsage::UNIFORM, true)
            .map_err(|e| UiError::BackendError(format!("UI uniform buffer: {e}")))?;

        let layout = self
            .device
            .create_descriptor_set_layout(&DescriptorSetLayoutDesc {
                bindings: vec![DescriptorBinding {
                    binding: 0,
                    ty: DescriptorType::UniformBuffer,
                    count: 1,
                    stages: ShaderStage::VERTEX,
                    immutable_samplers: None,
                }],
            })
            .map_err(|e| UiError::BackendError(format!("UI uniform descriptor set layout: {e}")))?;

        let set = self
            .device
            .create_descriptor_set(&layout)
            .map_err(|e| UiError::BackendError(format!("UI descriptor set: {e}")))?;

        self.device
            .write_descriptors(
                &set,
                &[DescriptorWrite {
                    dst_set: set.clone(),
                    dst_binding: 0,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(uniform.clone(), 0, UI_UNIFORM_SIZE)],
                }],
            )
            .map_err(|e| UiError::BackendError(format!("UI descriptor write: {e}")))?;

        Ok((uniform, layout, set))
    }

    fn build_pipeline(
        &self,
        layout: &DescriptorSetLayout,
        pass: &UiRenderPass,
    ) -> UiResult<GraphicsPipeline> {
        let module = self.shaders.module(UiShaderType::Geometry)?;
        let fragment = self.shaders.fragment(UiShaderType::Geometry)?;
        let desc = self.pipeline_desc(
            module.clone(),
            fragment.clone(),
            UiShaderType::VERTEX_ENTRY,
            UiShaderType::FRAGMENT_ENTRY,
            true,
        );

        let pipeline = self
            .device
            .create_gpu_graphics_pipeline(&desc, pass.render_pass(), &[layout])
            .map_err(|e| UiError::BackendError(format!("UI pipeline: {e}")))?;

        if !pipeline.has_gpu_backing() {
            return Err(UiError::BackendError(
                "the UI graphics pipeline was not created on the device".into(),
            ));
        }
        Ok(pipeline)
    }

    /// The pipeline state shared by the untextured and textured UI pipelines.
    ///
    /// Only the fragment stage differs between them, so everything else is
    /// built once here rather than restated per shader.
    fn pipeline_desc(
        &self,
        module: crate::shader::module::ShaderModule,
        fragment: crate::shader::module::ShaderModule,
        vertex_entry: &str,
        fragment_entry: &str,
        with_params: bool,
    ) -> GraphicsPipelineDesc {
        GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: vertex_entry.to_string(),
                },
                PipelineShaderStage {
                    stage: ShaderStage::FRAGMENT,
                    module: fragment,
                    entry_point: fragment_entry.to_string(),
                },
            ],
            // Stride and offsets come from the real struct, so the layout cannot
            // drift away from what is actually uploaded.
            vertex_input_state: Some(Self::vertex_input_state(with_params)),
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            rasterizer_state: Some(RasterizerState {
                // UI quads are two-sided by construction and their winding
                // depends on which corner order the caller produced, so culling
                // would drop geometry that is meant to be visible.
                cull_mode: CullMode::None,
                ..RasterizerState::solid()
            }),
            // No depth: the UI draws over a finished frame and must never be
            // rejected by the scene's depth buffer.
            depth_stencil_state: None,
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    blend_enable: true,
                    src_color_blend_factor: BlendFactor::SrcAlpha,
                    dst_color_blend_factor: BlendFactor::OneMinusSrcAlpha,
                    color_blend_op: BlendOp::Add,
                    src_alpha_blend_factor: BlendFactor::One,
                    dst_alpha_blend_factor: BlendFactor::OneMinusSrcAlpha,
                    alpha_blend_op: BlendOp::Add,
                    // Must be explicit. `ColorComponentFlags` is a `bitflags`
                    // type that derives `Default`, and for bitflags `Default` is
                    // the *empty* set - so `..Default::default()` here silently
                    // gave this attachment a write mask of zero. The draw then
                    // blended correctly into nothing: the framebuffer kept the
                    // clear colour, no validation layer complains (a zero write
                    // mask is legal), and any shader produced the same empty
                    // frame.
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                }],
                ..Default::default()
            }),
            multisample_state: MultisampleState {
                sample_count: crate::types::SampleCount::X1,
                ..Default::default()
            },
            ..Default::default()
        }
    }

    /// Descriptor layout for the textured pipeline: uniform, atlas, sampler.
    fn build_text_layout(&self) -> UiResult<DescriptorSetLayout> {
        self.device
            .create_descriptor_set_layout(&DescriptorSetLayoutDesc {
                bindings: vec![
                    DescriptorBinding {
                        binding: 0,
                        ty: DescriptorType::UniformBuffer,
                        count: 1,
                        stages: ShaderStage::VERTEX,
                        immutable_samplers: None,
                    },
                    DescriptorBinding {
                        binding: 1,
                        ty: DescriptorType::SampledTexture,
                        count: 1,
                        stages: ShaderStage::FRAGMENT,
                        immutable_samplers: None,
                    },
                    DescriptorBinding {
                        binding: 2,
                        ty: DescriptorType::Sampler,
                        count: 1,
                        stages: ShaderStage::FRAGMENT,
                        immutable_samplers: None,
                    },
                ],
            })
            .map_err(|e| UiError::BackendError(format!("UI text descriptor set layout: {e}")))
    }

    /// Build a pipeline that samples binding 1 with binding 2's sampler.
    ///
    /// Glyphs and images share the vertex layout and the descriptor layout; only
    /// the fragment stage differs, so the two pipelines are built from the same
    /// code with a different `shader_type`.
    fn build_textured_pipeline(
        &self,
        shader_type: UiShaderType,
        layout: &DescriptorSetLayout,
        pass: &UiRenderPass,
    ) -> UiResult<GraphicsPipeline> {
        let module = self.shaders.module(shader_type)?;
        let fragment = self.shaders.fragment(shader_type)?;
        let mut desc = self.pipeline_desc(
            module.clone(),
            fragment.clone(),
            UiShaderType::VERTEX_ENTRY,
            UiShaderType::FRAGMENT_ENTRY,
            false,
        );
        // The atlas is sampled with a repeating sampler; glyph UVs are inside
        // [0,1] so repeat never actually wraps, but clamp would be the wrong
        // default if an atlas ever had padding computed modulo one.
        desc.multisample_state = MultisampleState {
            sample_count: crate::types::SampleCount::X1,
            ..Default::default()
        };
        let name = shader_type.source_filename();
        let pipeline = self
            .device
            .create_gpu_graphics_pipeline(&desc, pass.render_pass(), &[layout])
            .map_err(|e| UiError::BackendError(format!("UI {name} pipeline: {e}")))?;
        if !pipeline.has_gpu_backing() {
            return Err(UiError::BackendError(format!(
                "the UI {name} graphics pipeline was not created on the device"
            )));
        }
        Ok(pipeline)
    }

    pub(super) fn vertex_input_state(with_params: bool) -> VertexInputState {
        use std::mem::{offset_of, size_of};
        let mut attributes = vec![
            VertexAttribute {
                binding: 0,
                location: 0,
                format: Format::R32G32_SFLOAT,
                offset: offset_of!(UiVertex, position) as u32,
            },
            VertexAttribute {
                binding: 0,
                location: 1,
                format: Format::R32G32_SFLOAT,
                offset: offset_of!(UiVertex, tex_coords) as u32,
            },
            VertexAttribute {
                binding: 0,
                location: 2,
                format: Format::RGBA32_SFLOAT,
                offset: offset_of!(UiVertex, color) as u32,
            },
        ];
        if with_params {
            // Only the geometry shader consumes the SDF parameters; the
            // textured pipelines leave the attribute undeclared and ignore
            // the tail of the vertex.
            attributes.push(VertexAttribute {
                binding: 0,
                location: 3,
                format: Format::RGBA32_SFLOAT,
                offset: offset_of!(UiVertex, params) as u32,
            });
        }
        VertexInputState {
            bindings: vec![VertexBinding {
                binding: 0,
                stride: size_of::<UiVertex>() as u32,
                input_rate: VertexInputRate::Vertex,
            }],
            attributes,
        }
    }

    pub(super) fn build_buffers(
        &self,
        vertex_capacity: usize,
        index_capacity: usize,
    ) -> UiResult<(Buffer, Buffer)> {
        let vertex = self
            .device
            .create_buffer(
                (vertex_capacity * std::mem::size_of::<UiVertex>()) as u64,
                BufferUsage::VERTEX,
                true,
            )
            .map_err(|e| UiError::BackendError(format!("UI vertex buffer: {e}")))?;
        let index = self
            .device
            .create_buffer(
                (index_capacity * std::mem::size_of::<u32>()) as u64,
                BufferUsage::INDEX,
                true,
            )
            .map_err(|e| UiError::BackendError(format!("UI index buffer: {e}")))?;
        Ok((vertex, index))
    }

    /// Release GPU-owned resources held by this renderer.
    ///
    /// This is used on reinit/drop to avoid tracked-object growth across resize or
    /// renderer rebuilds. Descriptor sets are pool-allocated and have no individual
    /// release API; their pools/layouts are released where possible.
    pub(super) fn release_gpu_resources(&mut self) {
        if let Some(gpu) = self.gpu.take() {
            // Descriptor sets are pool-allocated; release their pools before layouts.
            if let Some(set) = gpu.text_descriptor_set.as_ref() {
                self.device.release_descriptor_set(set);
            }
            self.device.release_descriptor_set(&gpu.descriptor_set);

            if let Some(pipeline) = gpu.image_pipeline {
                self.device.release_graphics_pipeline(&pipeline);
            }
            if let Some(pipeline) = gpu.text_pipeline {
                self.device.release_graphics_pipeline(&pipeline);
            }
            // Descriptor sets before the layouts they were allocated from.
            for (_, set) in self.image_descriptor_sets.drain() {
                self.device.release_descriptor_set(&set);
            }
            self.image_descriptor_sets_written.clear();
            if let Some(layout) = gpu.text_descriptor_layout {
                self.device.release_descriptor_set_layout(&layout);
            }
            self.device.release_graphics_pipeline(&gpu.pipeline);
            self.device
                .release_descriptor_set_layout(&gpu.descriptor_layout);
            self.device.release_buffer(&gpu.uniform_buffer);
            self.device.release_buffer(&gpu.vertex_buffer);
            self.device.release_buffer(&gpu.index_buffer);
        }

        // Framebuffers reference the render pass: release them first.
        for (_, fb) in self.presentation_framebuffers.drain() {
            self.device.release_framebuffer(&fb);
        }
        if let Some(pass) = self.pass.take() {
            self.device.release_render_pass(pass.render_pass());
        }
        for (_, view) in self.image_views.drain() {
            self.device.release_texture_view(&view);
        }
        if let Some(view) = self.atlas_view.take() {
            self.device.release_texture_view(&view);
        }
        if let Some((atlas, _, _)) = self.atlas.take() {
            self.device.release_texture(&atlas);
        }
        if let Some(sampler) = self.ui_sampler.take() {
            self.device.release_sampler(&sampler);
        }

        self.text_descriptors_written = false;
        self.transitioned_images.clear();
        self.last_geometry_hash = None;
        self.last_projection = None;
        self.initialized = false;
    }
}
