//! Graphics pipelines, render passes and the constructors that assemble them.

use crate::render::materials::WaterMaterial;
use crate::rhi::{DescriptorSetLayout, Format, GraphicsPipeline, ShaderStage};

use super::state::{GeometryPassState, WaterTextures};
use super::uniforms::{build_uniforms, geometry_shader_vertex_input_state, vertex_input_state};
use super::GeometryItem;
use super::GeometryPass;
use super::SharedState;

impl GeometryPass {
    /// Build a pass with every resource it needs, and return the shared handle.
    ///
    /// The alternative is the sequence `build_uniforms` plus a hand-written
    /// `GraphicsPipelineDesc` plus a render pass, which only the test was doing —
    /// so outside the tests there was no way to obtain a working geometry pass
    /// at all, however much of the RHI was in place.
    ///
    /// `color_format` must match the surface the pass will draw into: a
    /// pipeline declares its colour target format, and using a different one
    /// than the framebuffer's is undefined behaviour rather than a warning. The
    /// caller learns it from the swapchain after attaching presentation, which
    /// is why registration has to come afterwards.
    ///
    /// `spirv` is taken as bytes instead of being read from a path so the
    /// render layer carries no knowledge of where assets live; the embedder
    /// uses `include_bytes!`.
    ///
    /// The framebuffer is left unset, so the pass draws into whatever image the
    /// renderer acquires. `width`/`height` are filled in on first use.
    pub fn create(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        color_format: Format,
        spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        // The presentation render pass, so its final layout is presentable
        // without a separate transition at the end of the frame.
        let render_pass =
            device.presentation_render_pass_with_depth(color_format, Self::DEPTH_FORMAT)?;
        Self::create_with_render_pass(device, items, render_pass, spirv)
    }

    /// As `create`, but with a caller-supplied render pass.
    ///
    /// A render pass fixes both the colour format *and* the final layout, and
    /// the final layout of a presentation pass is presentable rather than
    /// readable. An offscreen target has to end in something copyable, so a
    /// pass that can only present cannot be used to verify that it drew.
    pub fn create_with_render_pass(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        render_pass: crate::rhi::RenderPass,
        spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let (uniform_buffers, descriptor_layout, descriptor_sets) =
            build_uniforms(device, items.len(), None)?;
        let pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            &crate::rhi::ShaderStages::from(spirv),
            "geometry",
            geometry_shader_vertex_input_state(),
        )?;

        Ok(Self::with_state(GeometryPassState::with_resources(
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            render_pass,
            items,
        )))
    }

    /// As `create`, but also builds the water pipeline from `water_spirv`.
    ///
    /// The two pipelines share the vertex input, the render pass and the
    /// uniform layout. Only the shader differs: the ordinary geometry shader
    /// half-Lambert-shades everything, which turns a broad ocean into a sheet
    /// of uniform cyan, while the water shader adds Fresnel reflection,
    /// procedural ripple normals, sun glitter, crest foam and distance fog.
    pub fn create_with_water_pipeline(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        color_format: Format,
        spirv: &[u8],
        water_spirv: &[u8],
        sky_spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let render_pass =
            device.presentation_render_pass_with_depth(color_format, Self::DEPTH_FORMAT)?;
        Self::create_with_render_pass_water_and_sky(
            device,
            items,
            render_pass,
            spirv,
            water_spirv,
            sky_spirv,
            None,
        )
    }

    /// As [`Self::create_with_water_pipeline`], with a caller-supplied render
    /// pass. Also installs the fullscreen sky gradient, which is drawn before
    /// the items with depth testing off.
    ///
    /// `water` is the material the water shader reads: its foam map is bound
    /// once with the descriptor sets (a 1x1 white stand-in when it carries
    /// none), and its presence sets the map's strength in the frame uniform.
    pub fn create_with_render_pass_water_and_sky(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        render_pass: crate::rhi::RenderPass,
        spirv: impl Into<crate::rhi::ShaderStages>,
        water_spirv: impl Into<crate::rhi::ShaderStages>,
        sky_spirv: impl Into<crate::rhi::ShaderStages>,
        water: Option<&WaterMaterial>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let stages = spirv.into();
        let water_stages = water_spirv.into();
        let sky_stages = sky_spirv.into();
        let bound = Self::bind_water_textures(device, water)?;
        // At least one slot even with no items: forward+ leaves geometry only
        // the sky, and the sky borrows slot zero's descriptor set for the
        // camera basis. An empty scene must still produce that set, or the
        // sky draw is silently skipped and the frame keeps the clear colour.
        let (uniform_buffers, descriptor_layout, descriptor_sets) = build_uniforms(
            device,
            items.len().max(1),
            Some((bound.foam_view.clone(), bound.sampler.clone())),
        )?;
        let pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            &stages,
            "geometry",
            geometry_shader_vertex_input_state(),
        )?;
        let water_pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            &water_stages,
            "water_surface",
            vertex_input_state(),
        )?;
        let sky_pipeline =
            Self::build_sky_pipeline(device, &render_pass, &descriptor_layout, &sky_stages)?;

        let (mut pass, state) = Self::with_state(GeometryPassState::with_resources(
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            render_pass,
            items,
        ));
        pass.water_pipeline = Some(water_pipeline);
        pass.sky_pipeline = Some(sky_pipeline);
        pass.water_textures = Some(bound);
        Ok((pass, state))
    }

    /// The foam map and sampler the water shader samples: the material's own
    /// when it has one, a 1x1 white stand-in otherwise. The stand-in is not a
    /// convenience: the water shader declares the bindings, so a layout
    /// without them cannot create its pipeline, and a descriptor left
    /// unwritten is invalid to draw with.
    fn bind_water_textures(
        device: &crate::rhi::Device,
        water: Option<&WaterMaterial>,
    ) -> crate::rhi::error::RhiResult<WaterTextures> {
        use crate::rhi::error::RhiError;

        let sampler = device.create_sampler_from_desc(&crate::rhi::SamplerDesc {
            mag_filter: crate::rhi::FilterMode::Linear,
            min_filter: crate::rhi::FilterMode::Linear,
            mipmap_mode: crate::rhi::FilterMode::Linear,
            address_mode_u: crate::rhi::AddressMode::Repeat,
            address_mode_v: crate::rhi::AddressMode::Repeat,
            max_anisotropy: 1.0,
            ..Default::default()
        })?;

        if let Some(texture) = water.and_then(|water| water.foam_texture.as_ref()) {
            crate::info!(
                "geometry",
                "water foam map bound: {}x{}",
                texture.width(),
                texture.height()
            );
            return Ok(WaterTextures {
                foam: texture.rhi_texture().as_ref().clone(),
                foam_view: texture.default_view().as_ref().clone(),
                sampler,
                fallback: false,
            });
        }

        let foam = device
            .create_texture(
                1,
                1,
                1,
                crate::rhi::Format::RGBA8_UNORM,
                crate::rhi::TextureUsage::SAMPLED | crate::rhi::TextureUsage::TRANSFER_DST,
                1,
            )
            .map_err(|e| RhiError::BackendError(format!("the water foam stand-in: {e}")))?;
        device
            .upload_texture(&foam, &[255, 255, 255, 255])
            .map_err(|e| RhiError::BackendError(format!("the water foam stand-in upload: {e}")))?;
        let foam_view = device
            .create_texture_view(
                &foam,
                &crate::rhi::TextureViewDesc {
                    texture: foam.clone(),
                    format: None,
                    view_type: crate::rhi::TextureViewType::D2,
                    aspects: crate::rhi::TextureAspectFlags::COLOR,
                    base_mip_level: 0,
                    mip_level_count: 1,
                    base_array_layer: 0,
                    array_layer_count: 1,
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the water foam stand-in view: {e}")))?;
        crate::info!(
            "geometry",
            "water foam map: the material has none; a 1x1 white stand-in is bound at strength 0"
        );
        Ok(WaterTextures {
            foam,
            foam_view,
            sampler,
            fallback: true,
        })
    }

    /// The sky has no vertex buffer and no depth state: a fullscreen triangle
    /// whose fragment shader rebuilds a view ray from the camera basis packed
    /// into the shared uniform block. Because that basis lives in the same
    /// buffer as the items, the sky pipeline reuses the geometry descriptor
    /// layout rather than owning a second set of buffers.
    fn build_sky_pipeline(
        device: &crate::rhi::Device,
        render_pass: &crate::rhi::RenderPass,
        descriptor_layout: &DescriptorSetLayout,
        stages: &crate::rhi::ShaderStages,
    ) -> crate::rhi::error::RhiResult<GraphicsPipeline> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, ColorTargetDesc,
            GraphicsPipelineDesc, InputAssemblyState, MultisampleState, PipelineShaderStage,
            RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.vertex.clone(),
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some("sky".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the sky shader module: {e}")))?;
        let fragment_module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.fragment.clone(),
                format: ShaderFormat::SpirV,
                entry_point: Some("fs_main".into()),
                name: Some("sky fragment".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the sky fragment module: {e}")))?;

        let desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: ShaderStage::FRAGMENT,
                    module: fragment_module,
                    entry_point: "fs_main".into(),
                },
            ],
            vertex_input_state: None,
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            rasterizer_state: Some(RasterizerState::double_sided()),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                    ..ColorTargetDesc::default()
                }],
                ..Default::default()
            }),
            // No depth test and no depth write: the sky must cover the cleared
            // colour, and every item drawn afterwards must cover the sky. When the
            // render pass has a depth attachment, Vulkan still requires a valid
            // pDepthStencilState (VUID-VkGraphicsPipelineCreateInfo-renderPass-09028).
            depth_stencil_state: if Self::render_pass_has_depth(render_pass) {
                Some(crate::rhi::DepthStencilState {
                    depth_test_enable: false,
                    depth_write_enable: false,
                    ..Default::default()
                })
            } else {
                None
            },
            ..Default::default()
        };

        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, render_pass, &[descriptor_layout])?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the sky graphics pipeline was not created on the device".into(),
            ));
        }
        Ok(pipeline)
    }

    /// As [`Self::create_with_water_pipeline`], with a caller-supplied render
    /// pass (needed by offscreen tests).
    pub fn create_with_render_pass_and_water(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        render_pass: crate::rhi::RenderPass,
        spirv: &[u8],
        water_spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        // No material here: the stand-in keeps the water shader's bindings
        // complete (see `bind_water_textures`).
        let bound = Self::bind_water_textures(device, None)?;
        let (uniform_buffers, descriptor_layout, descriptor_sets) = build_uniforms(
            device,
            items.len(),
            Some((bound.foam_view.clone(), bound.sampler.clone())),
        )?;
        let pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            &crate::rhi::ShaderStages::from(spirv),
            "geometry",
            geometry_shader_vertex_input_state(),
        )?;
        let water_pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            &crate::rhi::ShaderStages::from(water_spirv),
            "water_surface",
            vertex_input_state(),
        )?;

        let (mut pass, state) = Self::with_state(GeometryPassState::with_resources(
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            render_pass,
            items,
        ));
        pass.water_pipeline = Some(water_pipeline);
        pass.water_textures = Some(bound);
        Ok((pass, state))
    }

    /// Build one graphics pipeline against a render pass and uniform layout.
    ///
    /// The two pipelines share blend state, depth state, uniforms and render
    /// pass; only the shader and its vertex input differ. `geometry.spv` does
    /// not declare the tangent input, while `water_surface.spv` does, and
    /// validation rejects a strict subset in either direction.
    fn build_pipeline(
        device: &crate::rhi::Device,
        render_pass: &crate::rhi::RenderPass,
        descriptor_layout: &DescriptorSetLayout,
        stages: &crate::rhi::ShaderStages,
        name: &str,
        vertex_input_state: crate::rhi::VertexInputState,
    ) -> crate::rhi::error::RhiResult<GraphicsPipeline> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, ColorTargetDesc,
            GraphicsPipelineDesc, InputAssemblyState, MultisampleState, PipelineShaderStage,
            RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        // One module per stage: SPIR-V carries both entry points in one blob,
        // DXIL does not, so the caller names each stage.
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.vertex.clone(),
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some(name.into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the {name} shader module: {e}")))?;
        let fragment_module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.fragment.clone(),
                format: ShaderFormat::SpirV,
                entry_point: Some("fs_main".into()),
                name: Some(format!("{name} fragment")),
            })
            .map_err(|e| RhiError::BackendError(format!("the {name} fragment module: {e}")))?;

        let mut desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: ShaderStage::FRAGMENT,
                    module: fragment_module,
                    entry_point: "fs_main".into(),
                },
            ],
            vertex_input_state: Some(vertex_input_state),
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            // Double sided so a mesh with a winding mistake is visible rather
            // than invisible, which looks exactly like "nothing is drawn".
            rasterizer_state: Some(RasterizerState::double_sided()),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                    ..ColorTargetDesc::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        // Depth test and write only when the render pass actually has a depth
        // attachment; the two must agree or the pipeline is invalid.
        desc.depth_stencil_state =
            Self::render_pass_has_depth(render_pass).then(crate::rhi::DepthStencilState::enabled);

        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, render_pass, &[descriptor_layout])?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(format!(
                "the {name} graphics pipeline was not created on the device"
            )));
        }
        Ok(pipeline)
    }

    /// Whether a render pass declares a depth attachment.
    ///
    /// Read from the render pass rather than assumed, because the pipeline's
    /// depth state has to agree with it: a pipeline that declares a depth test
    /// against a render pass with no depth attachment is invalid, and one that
    /// omits the test against a pass that has depth leaves the depth buffer
    /// unwritten and useless.
    pub(super) fn render_pass_has_depth(render_pass: &crate::rhi::RenderPass) -> bool {
        render_pass
            .desc()
            .subpasses
            .first()
            .is_some_and(|s| s.depth_stencil_attachment.is_some())
    }
}
