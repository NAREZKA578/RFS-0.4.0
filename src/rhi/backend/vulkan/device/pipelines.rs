//! Pipeline, render pass and framebuffer creation.

use super::tracking::TrackedKind;
use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::convert;
use crate::backend::vulkan::instance::vk_fail;
use crate::command::pass::render::{Framebuffer, FramebufferDesc, RenderPass, RenderPassDesc};
use crate::descriptor::DescriptorSetLayout;
use crate::error::{RhiError, RhiResult};
use crate::pipeline::compute::{ComputePipeline, ComputePipelineDesc};
use crate::pipeline::graphics::{GraphicsPipeline, GraphicsPipelineDesc};
use crate::resource::GpuResource;
use ash::vk;
use ash::vk::Handle;
use std::ffi::CString;

impl VulkanLogicalDeviceResource {
    /// The pipeline cache handle every pipeline creation call shares.
    ///
    /// Bug №787: both creation sites passed `vk::PipelineCache::null()`, which
    /// is the same as running with no cache — the driver kept no compiled
    /// pipeline state, so every start-up recompiled every shader from SPIR-V
    /// to ISA. `None` is only the post-`Drop` state and cannot be observed by
    /// creation code; the `null` fallback keeps the accessor total anyway.
    fn pipeline_cache_handle(&self) -> vk::PipelineCache {
        self.pipeline_cache
            .as_ref()
            .map(|cache| cache.handle())
            .unwrap_or(vk::PipelineCache::null())
    }

    pub(super) fn create_compute_pipeline(
        &self,
        desc: &ComputePipelineDesc,
        layout: &DescriptorSetLayout,
    ) -> RhiResult<ComputePipeline> {
        if !desc.is_valid() {
            return Err(RhiError::PipelineCreationError(
                "compute pipeline description is invalid".into(),
            ));
        }
        let Some(shader_backend) = desc.shader_module().backend() else {
            return Err(RhiError::BackendError(
                "compute shader module has no GPU backing".into(),
            ));
        };
        let Some(layout_backend) = layout.backend() else {
            return Err(RhiError::BackendError(
                "descriptor set layout has no GPU backing".into(),
            ));
        };
        let entry_name = CString::new(desc.entry_point().as_bytes())
            .map_err(|_| RhiError::ShaderCompilationError("invalid entry point name".into()))?;
        let stage = vk::PipelineShaderStageCreateInfo {
            stage: vk::ShaderStageFlags::COMPUTE,
            module: vk::ShaderModule::from_raw(shader_backend.handle),
            p_name: entry_name.as_ptr(),
            ..Default::default()
        };
        let layout_handle = vk::DescriptorSetLayout::from_raw(layout_backend.handle);
        let layout_info = vk::PipelineLayoutCreateInfo {
            set_layout_count: 1,
            p_set_layouts: &layout_handle,
            ..Default::default()
        };
        // SAFETY: device valid; layout_info valid (set_layouts points to valid layout handle from this device).
        let pipeline_layout = unsafe { self.device.create_pipeline_layout(&layout_info, None) }
            .map_err(|e| {
                RhiError::PipelineCreationError(format!("create pipeline layout: {e:?}"))
            })?;
        let create_info = vk::ComputePipelineCreateInfo {
            stage,
            layout: pipeline_layout,
            ..Default::default()
        };
        // SAFETY: device valid; create_info valid (shader module and layout are live handles on this device).
        // Bug №787: the device's pipeline cache, not `null()` — see `pipeline_cache_handle`.
        let pipeline = match unsafe {
            self.device
                .create_compute_pipelines(self.pipeline_cache_handle(), &[create_info], None)
        } {
            Ok(mut pipelines) => match pipelines.pop() {
                Some(pipeline) => pipeline,
                None => {
                    // No pipeline was produced, so the layout has no owner.
                    // SAFETY: layout was created above and is unused.
                    unsafe { self.device.destroy_pipeline_layout(pipeline_layout, None) };
                    return Err(RhiError::PipelineCreationError(
                        "create compute pipeline returned no pipeline".into(),
                    ));
                }
            },
            Err((created, e)) => {
                // vkCreateComputePipelines may create some pipelines and fail
                // the call anyway: the error carries the created handles, and
                // dropping the tuple without destroying them leaks them. The
                // layout is ours on every path too.
                // SAFETY: the handles in `created` were created by this device
                // and are not in use; the layout was created above.
                unsafe {
                    for pipeline in created {
                        self.device.destroy_pipeline(pipeline, None);
                    }
                    self.device.destroy_pipeline_layout(pipeline_layout, None);
                }
                return Err(RhiError::PipelineCreationError(format!(
                    "create compute pipeline: {e:?}"
                )));
            }
        };

        let mut out = ComputePipeline::new(desc.clone());
        out.set_backend(GpuResource {
            handle: pipeline.as_raw(),
            memory: pipeline_layout.as_raw(),
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        // Layout before pipeline, so reverse-order teardown destroys the pipeline first.
        let (_, layout_generation) =
            self.track(TrackedKind::PipelineLayout, pipeline_layout.as_raw(), None);
        let (slot, generation) = self.track(TrackedKind::ComputePipeline, pipeline.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
            // `memory` holds the pipeline-layout handle; the layout's generation
            // rides in `memory_type_index` (unused for pipelines) so the batched
            // release path can validate both objects independently.
            b.memory_type_index = layout_generation;
        }
        Ok(out)
    }

    pub(super) fn create_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
        let attachments: Vec<vk::AttachmentDescription> = desc
            .attachments
            .iter()
            .map(|a| -> RhiResult<vk::AttachmentDescription> {
                Ok(vk::AttachmentDescription {
                    format: convert::format(a.format).ok_or_else(|| {
                        RhiError::NotSupported(format!(
                            "attachment format {:?} is not supported",
                            a.format
                        ))
                    })?,
                    samples: convert::sample_count(a.samples),
                    load_op: convert::attachment_load_op(a.load_op),
                    store_op: convert::attachment_store_op(a.store_op),
                    stencil_load_op: convert::attachment_load_op(a.stencil_load_op),
                    stencil_store_op: convert::attachment_store_op(a.stencil_store_op),
                    initial_layout: convert::texture_layout(a.initial_layout),
                    final_layout: convert::texture_layout(a.final_layout),
                    ..Default::default()
                })
            })
            .collect::<RhiResult<Vec<_>>>()?;

        struct SubpassRefs {
            input: Vec<vk::AttachmentReference>,
            color: Vec<vk::AttachmentReference>,
            resolve: Vec<vk::AttachmentReference>,
            depth: Option<vk::AttachmentReference>,
            preserve: Vec<u32>,
        }

        let refs: Vec<SubpassRefs> = desc
            .subpasses
            .iter()
            .map(|s| SubpassRefs {
                input: s
                    .input_attachments
                    .iter()
                    .map(|r| vk::AttachmentReference {
                        attachment: r.attachment,
                        layout: convert::texture_layout(r.layout),
                    })
                    .collect(),
                color: s
                    .color_attachments
                    .iter()
                    .map(|r| vk::AttachmentReference {
                        attachment: r.attachment,
                        layout: convert::texture_layout(r.layout),
                    })
                    .collect(),
                resolve: s
                    .resolve_attachments
                    .iter()
                    .map(|r| vk::AttachmentReference {
                        attachment: r.attachment,
                        layout: convert::texture_layout(r.layout),
                    })
                    .collect(),
                depth: s
                    .depth_stencil_attachment
                    .as_ref()
                    .map(|r| vk::AttachmentReference {
                        attachment: r.attachment,
                        layout: convert::texture_layout(r.layout),
                    }),
                preserve: s.preserve_attachments.clone(),
            })
            .collect();

        let subpasses: Vec<vk::SubpassDescription> = desc
            .subpasses
            .iter()
            .zip(refs.iter())
            .map(|(s, r)| vk::SubpassDescription {
                flags: vk::SubpassDescriptionFlags::empty(),
                pipeline_bind_point: match s.pipeline_bind_point {
                    crate::command::pass::render::PipelineBindPoint::Graphics => {
                        vk::PipelineBindPoint::GRAPHICS
                    }
                    crate::command::pass::render::PipelineBindPoint::Compute => {
                        vk::PipelineBindPoint::COMPUTE
                    }
                },
                input_attachment_count: r.input.len() as u32,
                p_input_attachments: if r.input.is_empty() {
                    std::ptr::null()
                } else {
                    r.input.as_ptr()
                },
                color_attachment_count: r.color.len() as u32,
                p_color_attachments: if r.color.is_empty() {
                    std::ptr::null()
                } else {
                    r.color.as_ptr()
                },
                // The resolve attachment count is derived from the color
                // attachment count, so a null pointer must be used when there
                // are no resolve attachments.
                p_resolve_attachments: if r.resolve.is_empty() {
                    std::ptr::null()
                } else {
                    r.resolve.as_ptr()
                },
                p_depth_stencil_attachment: r
                    .depth
                    .as_ref()
                    .map(|d| d as *const vk::AttachmentReference)
                    .unwrap_or(std::ptr::null()),
                preserve_attachment_count: r.preserve.len() as u32,
                p_preserve_attachments: if r.preserve.is_empty() {
                    std::ptr::null()
                } else {
                    r.preserve.as_ptr()
                },
                ..Default::default()
            })
            .collect();

        let dependencies: Vec<vk::SubpassDependency> = desc
            .dependencies
            .iter()
            .map(|d| vk::SubpassDependency {
                src_subpass: d.src_subpass,
                dst_subpass: d.dst_subpass,
                src_stage_mask: convert::pipeline_stage(d.src_stage_mask),
                dst_stage_mask: convert::pipeline_stage(d.dst_stage_mask),
                src_access_mask: convert::access_flags(d.src_access_mask),
                dst_access_mask: convert::access_flags(d.dst_access_mask),
                dependency_flags: convert::dependency_flags(d.dependency_flags),
            })
            .collect();

        let create_info = vk::RenderPassCreateInfo {
            attachment_count: attachments.len() as u32,
            p_attachments: attachments.as_ptr(),
            subpass_count: subpasses.len() as u32,
            p_subpasses: subpasses.as_ptr(),
            dependency_count: dependencies.len() as u32,
            p_dependencies: dependencies.as_ptr(),
            ..Default::default()
        };
        // SAFETY: device valid; create_info valid (attachments/subpasses/dependencies vectors live
        // for duration of the call, attachment/subpass references consistent).
        let render_pass = unsafe { self.device.create_render_pass(&create_info, None) }
            .map_err(|e| vk_fail(e, "create render pass"))?;

        let mut out = RenderPass::new(desc.clone());
        out.set_backend(GpuResource {
            handle: render_pass.as_raw(),
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::RenderPass, render_pass.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn create_framebuffer(&self, desc: &FramebufferDesc) -> RhiResult<Framebuffer> {
        let Some(render_pass) = desc.render_pass.backend() else {
            return Err(RhiError::BackendError(
                "framebuffer render pass has no GPU backing".into(),
            ));
        };
        let views: Vec<vk::ImageView> = desc
            .attachments
            .iter()
            .map(|a| {
                a.texture_view
                    .backend()
                    .map(|g| vk::ImageView::from_raw(g.handle))
                    .ok_or_else(|| {
                        RhiError::BackendError("framebuffer attachment has no GPU backing".into())
                    })
            })
            .collect::<RhiResult<Vec<_>>>()?;

        let create_info = vk::FramebufferCreateInfo {
            render_pass: vk::RenderPass::from_raw(render_pass.handle),
            attachment_count: views.len() as u32,
            p_attachments: views.as_ptr(),
            width: desc.width.max(1),
            height: desc.height.max(1),
            layers: desc.layers.max(1),
            ..Default::default()
        };
        // SAFETY: device valid; render_pass and all image views in views are live handles created
        // on this device; views vector lives for duration of the call.
        let framebuffer = unsafe { self.device.create_framebuffer(&create_info, None) }
            .map_err(|e| vk_fail(e, "create framebuffer"))?;

        let mut out = Framebuffer::new(desc.clone());
        out.set_backend(GpuResource {
            handle: framebuffer.as_raw(),
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::Framebuffer, framebuffer.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn create_graphics_pipeline(
        &self,
        desc: &GraphicsPipelineDesc,
        render_pass: &RenderPass,
        set_layouts: &[&DescriptorSetLayout],
    ) -> RhiResult<GraphicsPipeline> {
        if !desc.is_valid() {
            return Err(RhiError::PipelineCreationError(
                "graphics pipeline description is invalid".into(),
            ));
        }
        let Some(render_pass_backend) = render_pass.backend() else {
            return Err(RhiError::BackendError(
                "graphics pipeline render pass has no GPU backing".into(),
            ));
        };

        // Bug №692: the colour blend state's attachment count has to match the
        // render pass's colour attachment count, and Vulkan does not check it
        // for us: `vkCreateGraphicsPipelines` returns the invalid pipeline as a
        // success. The pipeline then exists, is invalid, and draws nothing —
        // a dark frame with no message, while the light, the camera and the
        // uniforms are all correct.
        //
        // The caller knows how many colour attachments it has; the RHI knows
        // how many the render pass has; and the two have to agree. Checking it
        // here turns a silent wrong picture into an error that names the
        // mismatch.
        let render_pass_colour_attachments = render_pass
            .desc()
            .subpasses
            .first()
            .map(|subpass| subpass.color_attachments.len())
            .unwrap_or(0);
        let blend_attachments = desc
            .color_blend_state
            .as_ref()
            .map(|state| state.attachments.len())
            .unwrap_or(0);
        if blend_attachments != render_pass_colour_attachments {
            return Err(RhiError::PipelineCreationError(format!(
                "the pipeline declares {} colour attachment(s) and the render pass \
                 has {}",
                blend_attachments, render_pass_colour_attachments
            )));
        }

        let mut module_handles = Vec::with_capacity(desc.shader_stages.len());
        let mut entry_names = Vec::with_capacity(desc.shader_stages.len());
        for stage in &desc.shader_stages {
            let Some(module) = stage.module.backend() else {
                return Err(RhiError::BackendError(
                    "pipeline shader module has no GPU backing".into(),
                ));
            };
            module_handles.push(vk::ShaderModule::from_raw(module.handle));
            entry_names.push(CString::new(stage.entry_point.as_bytes()).map_err(|_| {
                RhiError::ShaderCompilationError("invalid entry point name".into())
            })?);
        }
        let stages: Vec<vk::PipelineShaderStageCreateInfo> = desc
            .shader_stages
            .iter()
            .enumerate()
            .map(|(i, stage)| vk::PipelineShaderStageCreateInfo {
                stage: convert::shader_stage_flags(stage.stage),
                module: module_handles[i],
                p_name: entry_names[i].as_ptr(),
                ..Default::default()
            })
            .collect();

        let (bindings, attributes) = match &desc.vertex_input_state {
            Some(state) => {
                let bindings: Vec<vk::VertexInputBindingDescription> = state
                    .bindings
                    .iter()
                    .map(|b| vk::VertexInputBindingDescription {
                        binding: b.binding,
                        stride: b.stride,
                        input_rate: convert::vertex_input_rate(b.input_rate),
                    })
                    .collect();
                let attributes: Vec<vk::VertexInputAttributeDescription> = state
                    .attributes
                    .iter()
                    .map(|a| -> RhiResult<vk::VertexInputAttributeDescription> {
                        Ok(vk::VertexInputAttributeDescription {
                            location: a.location,
                            binding: a.binding,
                            format: convert::format(a.format).ok_or_else(|| {
                                RhiError::NotSupported(format!(
                                    "vertex attribute format {:?} is not supported",
                                    a.format
                                ))
                            })?,
                            offset: a.offset,
                        })
                    })
                    .collect::<RhiResult<Vec<_>>>()?;
                (bindings, attributes)
            }
            None => (Vec::new(), Vec::new()),
        };
        let vertex_input = vk::PipelineVertexInputStateCreateInfo {
            vertex_binding_description_count: bindings.len() as u32,
            p_vertex_binding_descriptions: bindings.as_ptr(),
            vertex_attribute_description_count: attributes.len() as u32,
            p_vertex_attribute_descriptions: attributes.as_ptr(),
            ..Default::default()
        };

        let input_assembly = vk::PipelineInputAssemblyStateCreateInfo {
            topology: convert::topology(desc.input_assembly_state.topology),
            primitive_restart_enable: desc.input_assembly_state.primitive_restart_enable as u32,
            ..Default::default()
        };

        let viewport_state = vk::PipelineViewportStateCreateInfo {
            viewport_count: 1,
            scissor_count: 1,
            ..Default::default()
        };

        let raster = desc.rasterizer_state.clone().unwrap_or_default();
        let rasterizer = vk::PipelineRasterizationStateCreateInfo {
            depth_clamp_enable: raster.depth_clamp_enable as u32,
            rasterizer_discard_enable: raster.rasterizer_discard_enable as u32,
            polygon_mode: convert::polygon_mode(raster.polygon_mode),
            cull_mode: convert::cull_mode(raster.cull_mode),
            front_face: convert::front_face(raster.front_face),
            depth_bias_enable: raster.depth_bias_enable as u32,
            depth_bias_constant_factor: raster.depth_bias_constant,
            depth_bias_clamp: raster.depth_bias_clamp,
            depth_bias_slope_factor: raster.depth_bias_slope,
            line_width: if raster.line_width > 0.0 {
                raster.line_width
            } else {
                1.0
            },
            ..Default::default()
        };

        let multisample = vk::PipelineMultisampleStateCreateInfo {
            rasterization_samples: convert::sample_count(desc.multisample_state.sample_count),
            alpha_to_coverage_enable: desc.multisample_state.alpha_to_coverage_enable as u32,
            alpha_to_one_enable: desc.multisample_state.alpha_to_one_enable as u32,
            ..Default::default()
        };

        let depth_stencil =
            desc.depth_stencil_state
                .as_ref()
                .map(|d| vk::PipelineDepthStencilStateCreateInfo {
                    depth_test_enable: d.depth_test_enable as u32,
                    depth_write_enable: d.depth_write_enable as u32,
                    depth_compare_op: convert::compare_op(d.depth_compare_op),
                    depth_bounds_test_enable: d.depth_bounds_test_enable as u32,
                    min_depth_bounds: d.min_depth_bounds,
                    max_depth_bounds: d.max_depth_bounds,
                    stencil_test_enable: d.stencil_test_enable as u32,
                    front: convert::stencil_op_state(&d.front),
                    back: convert::stencil_op_state(&d.back),
                    ..Default::default()
                });

        let blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> = desc
            .color_blend_state
            .as_ref()
            .map(|c| {
                c.attachments
                    .iter()
                    .map(|a| vk::PipelineColorBlendAttachmentState {
                        blend_enable: a.blend_enable as u32,
                        src_color_blend_factor: convert::blend_factor(a.src_color_blend_factor),
                        dst_color_blend_factor: convert::blend_factor(a.dst_color_blend_factor),
                        color_blend_op: convert::blend_op(a.color_blend_op),
                        src_alpha_blend_factor: convert::blend_factor(a.src_alpha_blend_factor),
                        dst_alpha_blend_factor: convert::blend_factor(a.dst_alpha_blend_factor),
                        alpha_blend_op: convert::blend_op(a.alpha_blend_op),
                        color_write_mask: convert::color_components(a.color_write_mask),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let blend = desc.color_blend_state.clone().unwrap_or_default();
        let color_blend = vk::PipelineColorBlendStateCreateInfo {
            logic_op_enable: blend.logic_op_enable as u32,
            logic_op: convert::logic_op(blend.logic_op),
            attachment_count: blend_attachments.len() as u32,
            p_attachments: blend_attachments.as_ptr(),
            blend_constants: blend.blend_constants,
            ..Default::default()
        };

        let dynamic_states = [vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        let dynamic_state = vk::PipelineDynamicStateCreateInfo {
            dynamic_state_count: dynamic_states.len() as u32,
            p_dynamic_states: dynamic_states.as_ptr(),
            ..Default::default()
        };

        let vk_layouts: Vec<vk::DescriptorSetLayout> = set_layouts
            .iter()
            .map(|l| {
                l.backend()
                    .map(|g| vk::DescriptorSetLayout::from_raw(g.handle))
                    .ok_or_else(|| {
                        RhiError::BackendError("pipeline set layout has no GPU backing".into())
                    })
            })
            .collect::<RhiResult<Vec<_>>>()?;
        let layout_info = vk::PipelineLayoutCreateInfo {
            set_layout_count: vk_layouts.len() as u32,
            p_set_layouts: vk_layouts.as_ptr(),
            ..Default::default()
        };
        // SAFETY: device valid; layout_info valid (vk_layouts vector is live for the call).
        let pipeline_layout = unsafe { self.device.create_pipeline_layout(&layout_info, None) }
            .map_err(|e| {
                RhiError::PipelineCreationError(format!("create pipeline layout: {e:?}"))
            })?;

        let create_info = vk::GraphicsPipelineCreateInfo {
            stage_count: stages.len() as u32,
            p_stages: stages.as_ptr(),
            p_vertex_input_state: &vertex_input,
            p_input_assembly_state: &input_assembly,
            p_viewport_state: &viewport_state,
            p_rasterization_state: &rasterizer,
            p_multisample_state: &multisample,
            p_depth_stencil_state: depth_stencil
                .as_ref()
                .map(|d| d as *const vk::PipelineDepthStencilStateCreateInfo)
                .unwrap_or(std::ptr::null()),
            p_color_blend_state: &color_blend,
            p_dynamic_state: &dynamic_state,
            layout: pipeline_layout,
            render_pass: vk::RenderPass::from_raw(render_pass_backend.handle),
            subpass: 0,
            ..Default::default()
        };

        // SAFETY: device valid; create_info references live shader stages, pipeline layout and
        // render pass (all handles from this device); every sub-struct pointer is a reference
        // that outlives the call.
        // Bug №787: the device's pipeline cache, not `null()` — see `pipeline_cache_handle`.
        let pipeline = match unsafe {
            self.device.create_graphics_pipelines(
                self.pipeline_cache_handle(),
                &[create_info],
                None,
            )
        } {
            Ok(mut pipelines) => match pipelines.pop() {
                Some(pipeline) => pipeline,
                None => {
                    // SAFETY: layout was created above and is unused.
                    unsafe { self.device.destroy_pipeline_layout(pipeline_layout, None) };
                    return Err(RhiError::PipelineCreationError(
                        "create graphics pipeline returned no pipeline".into(),
                    ));
                }
            },
            Err((created, e)) => {
                // vkCreateGraphicsPipelines may create some pipelines and fail
                // the call anyway; the error carries the created handles, and
                // they (plus the layout) leak unless destroyed here.
                // SAFETY: the handles in `created` were created by this device
                // and are not in use; the layout was created above.
                unsafe {
                    for pipeline in created {
                        self.device.destroy_pipeline(pipeline, None);
                    }
                    self.device.destroy_pipeline_layout(pipeline_layout, None);
                }
                return Err(RhiError::PipelineCreationError(format!(
                    "create graphics pipeline: {e:?}"
                )));
            }
        };

        let mut out = GraphicsPipeline::new(desc.clone());
        out.set_backend(GpuResource {
            handle: pipeline.as_raw(),
            memory: pipeline_layout.as_raw(),
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        // The layout is registered before the pipeline that uses it, so unwinding the
        // reverse order destroys the pipeline first. Registering it after would
        // leave the pipeline referring to a destroyed layout.
        let (_, layout_generation) =
            self.track(TrackedKind::PipelineLayout, pipeline_layout.as_raw(), None);
        let (slot, generation) = self.track(TrackedKind::GraphicsPipeline, pipeline.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
            // `memory` holds the pipeline-layout handle; see the compute path.
            b.memory_type_index = layout_generation;
        }
        Ok(out)
    }
}
