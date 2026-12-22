//! Pipeline creation for the D3D12 backend device.

use super::*;

impl D3D12Device {
    pub(super) fn create_graphics_pipeline(
        &self,
        desc: &crate::pipeline::graphics::GraphicsPipelineDesc,
        render_pass: &crate::command::pass::render::RenderPass,
        set_layouts: &[&crate::descriptor::DescriptorSetLayout],
    ) -> RhiResult<crate::pipeline::GraphicsPipeline> {
        if !desc.is_valid() {
            return Err(RhiError::PipelineCreationError(
                "graphics pipeline description is invalid".into(),
            ));
        }
        // The pass names the formats the PSO's fixed-function stage agreed
        // to: its rendered targets and its depth target. The layouts name
        // the root tables. Wiring anything to whatever else is how a driver
        // emits an unreadable validation text; here each mismatch is a
        // sentence.
        let Some(pass_gpu) = render_pass.backend() else {
            return Err(RhiError::BackendError(
                "the graphics pipeline's render pass has no GPU backing".into(),
            ));
        };
        let pass: RenderPassDesc = match self.lookup(pass_gpu.handle, "render pass")? {
            D3DObject::Pass(entry) => entry,
            _ => Err(RhiError::InternalError(
                "a render pass handle lost its kind".into(),
            ))?,
        };
        for layout in set_layouts {
            if layout.backend().is_none() {
                return Err(RhiError::BackendError(
                    "one of the graphics pipeline's set layouts has no GPU \
                     backing"
                        .into(),
                ));
            }
        }
        let signature = self.build_root_signature(set_layouts)?;
        // Stages: one vertex shader, an optional pixel shader. Depth-only
        // pipelines (no pixel stage) are the D3D12 shape for shadow passes.
        let mut vs: Option<&crate::pipeline::graphics::PipelineShaderStage> = None;
        let mut ps: Option<&crate::pipeline::graphics::PipelineShaderStage> = None;
        for stage in &desc.shader_stages {
            if stage.stage.contains(crate::types::ShaderStage::VERTEX) {
                if vs.is_some() {
                    return Err(RhiError::PipelineCreationError(
                        "the pipeline declares two vertex stages; D3D12 draws \
                         through one"
                            .into(),
                    ));
                }
                vs = Some(stage);
            } else if stage.stage.contains(crate::types::ShaderStage::FRAGMENT) {
                if ps.is_some() {
                    return Err(RhiError::PipelineCreationError(
                        "the pipeline declares two fragment stages; D3D12 \
                         pixels through one"
                            .into(),
                    ));
                }
                ps = Some(stage);
            } else {
                return Err(RhiError::NotSupported(format!(
                    "D3D12 graphics pipelines assemble vertex and fragment \
                     stages here; the announced {:?} stage belongs to another \
                     family (tessellation/geometry stages and compute land in \
                     their own pipeline shapes, and ray tracing refuses for \
                     now)",
                    stage.stage
                )));
            }
        }
        let Some(vs) = vs else {
            return Err(RhiError::PipelineCreationError(
                "a D3D12 graphics pipeline needs a vertex shader".into(),
            ));
        };
        let vs_entry = self.shader_entry(
            vs.module
                .backend()
                .ok_or_else(|| {
                    RhiError::BackendError("the vertex shader module has no GPU backing".into())
                })?
                .handle,
        )?;
        let ps_entry = match ps {
            Some(ps) => Some(
                self.shader_entry(
                    ps.module
                        .backend()
                        .ok_or_else(|| {
                            RhiError::BackendError(
                                "the fragment shader module has no GPU backing".into(),
                            )
                        })?
                        .handle,
                )?,
            ),
            None => None,
        };
        let vs_bytecode = D3D12_SHADER_BYTECODE {
            pShaderBytecode: vs_entry.code().as_ptr() as *const core::ffi::c_void,
            BytecodeLength: vs_entry.code().len(),
        };
        let ps_bytecode = match &ps_entry {
            Some(entry) => D3D12_SHADER_BYTECODE {
                pShaderBytecode: entry.code().as_ptr() as *const core::ffi::c_void,
                BytecodeLength: entry.code().len(),
            },
            None => D3D12_SHADER_BYTECODE {
                pShaderBytecode: core::ptr::null(),
                BytecodeLength: 0,
            },
        };
        // Vertex input: elements reflected straight out of the VS input
        // signature — an SV_VertexID-only shader carries none. The returned
        // reflector is bound right here: the elements' semantic names are
        // pointers into its string table, and the PSO creation below reads
        // them; the binding holds the reflector to this function's end.
        let (elements, vs_reflector) = match &desc.vertex_input_state {
            Some(input) => Self::vertex_input_elements(vs_entry.code(), input)?,
            None => (Vec::new(), None),
        };
        let _vs_reflector_alive_to_pso = vs_reflector;
        let input_layout = if elements.is_empty() {
            D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: core::ptr::null(),
                NumElements: 0,
            }
        } else {
            D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: elements.as_ptr(),
                NumElements: elements.len() as u32,
            }
        };
        let topology =
            convert::d3d_topology(desc.input_assembly_state.topology).ok_or_else(|| {
                RhiError::NotSupported(format!(
                    "D3D12 has no primitive topology for {:?}",
                    desc.input_assembly_state.topology
                ))
            })?;
        let rasterizer = match &desc.rasterizer_state {
            Some(state) => {
                if state.rasterizer_discard_enable {
                    return Err(RhiError::NotSupported(
                        "a rasterizer-discard pipeline has no D3D12 form; D3D12 \
                         throws whole pipelines away instead"
                            .into(),
                    ));
                }
                D3D12_RASTERIZER_DESC {
                    FillMode: convert::d3d_fill_mode(state.polygon_mode).ok_or_else(|| {
                        RhiError::PipelineCreationError(format!(
                            "D3D12 has no fill mode for {:?}",
                            state.polygon_mode
                        ))
                    })?,
                    CullMode: convert::d3d_cull_mode(state.cull_mode).ok_or_else(|| {
                        RhiError::PipelineCreationError(format!(
                            "D3D12 has no cull mode for {:?}",
                            state.cull_mode
                        ))
                    })?,
                    FrontCounterClockwise: matches!(
                        state.front_face,
                        crate::pipeline::graphics::FrontFace::CounterClockwise
                    )
                    .into(),
                    DepthBias: state.depth_bias_constant as i32,
                    DepthBiasClamp: state.depth_bias_clamp,
                    SlopeScaledDepthBias: state.depth_bias_slope,
                    // The RHI's clamp names the one D3D12 does not clip; the
                    // field is the enable of the clip itself.
                    DepthClipEnable: (!state.depth_clamp_enable).into(),
                    MultisampleEnable: (desc.multisample_state.sample_count.as_count() > 1).into(),
                    AntialiasedLineEnable: false.into(),
                    ForcedSampleCount: 0,
                    ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
                }
            }
            None => D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                FrontCounterClockwise: true.into(),
                DepthBias: 0,
                DepthBiasClamp: 0.0,
                SlopeScaledDepthBias: 0.0,
                DepthClipEnable: true.into(),
                MultisampleEnable: (desc.multisample_state.sample_count.as_count() > 1).into(),
                AntialiasedLineEnable: false.into(),
                ForcedSampleCount: 0,
                ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
            },
        };
        let depth_stencil = match &desc.depth_stencil_state {
            Some(state) => {
                if state.stencil_test_enable
                    && (state.front.compare_mask != state.back.compare_mask
                        || state.front.write_mask != state.back.write_mask)
                {
                    return Err(RhiError::NotSupported(
                        "D3D12 carries one stencil read/write mask for both \
                         faces; per-face masks refuse here"
                            .into(),
                    ));
                }
                D3D12_DEPTH_STENCIL_DESC {
                    DepthEnable: state.depth_test_enable.into(),
                    DepthWriteMask: if state.depth_write_enable {
                        D3D12_DEPTH_WRITE_MASK_ALL
                    } else {
                        D3D12_DEPTH_WRITE_MASK_ZERO
                    },
                    DepthFunc: convert::d3d_compare_func(state.depth_compare_op),
                    StencilEnable: state.stencil_test_enable.into(),
                    StencilReadMask: if state.stencil_test_enable {
                        state.front.compare_mask as u8
                    } else {
                        0
                    },
                    StencilWriteMask: if state.stencil_test_enable {
                        state.front.write_mask as u8
                    } else {
                        0
                    },
                    FrontFace: D3D12_DEPTH_STENCILOP_DESC {
                        StencilFailOp: convert::d3d_stencil_op(state.front.fail_op),
                        StencilDepthFailOp: convert::d3d_stencil_op(state.front.depth_fail_op),
                        StencilPassOp: convert::d3d_stencil_op(state.front.pass_op),
                        StencilFunc: convert::d3d_compare_func(state.front.compare_op),
                    },
                    BackFace: D3D12_DEPTH_STENCILOP_DESC {
                        StencilFailOp: convert::d3d_stencil_op(state.back.fail_op),
                        StencilDepthFailOp: convert::d3d_stencil_op(state.back.depth_fail_op),
                        StencilPassOp: convert::d3d_stencil_op(state.back.pass_op),
                        StencilFunc: convert::d3d_compare_func(state.back.compare_op),
                    },
                }
            }
            None => D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: false.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
                DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                StencilEnable: false.into(),
                StencilReadMask: 0,
                StencilWriteMask: 0,
                FrontFace: D3D12_DEPTH_STENCILOP_DESC {
                    StencilFailOp: convert::d3d_stencil_op(
                        crate::pipeline::graphics::StencilOp::Keep,
                    ),
                    StencilDepthFailOp: convert::d3d_stencil_op(
                        crate::pipeline::graphics::StencilOp::Keep,
                    ),
                    StencilPassOp: convert::d3d_stencil_op(
                        crate::pipeline::graphics::StencilOp::Keep,
                    ),
                    StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                },
                BackFace: D3D12_DEPTH_STENCILOP_DESC {
                    StencilFailOp: convert::d3d_stencil_op(
                        crate::pipeline::graphics::StencilOp::Keep,
                    ),
                    StencilDepthFailOp: convert::d3d_stencil_op(
                        crate::pipeline::graphics::StencilOp::Keep,
                    ),
                    StencilPassOp: convert::d3d_stencil_op(
                        crate::pipeline::graphics::StencilOp::Keep,
                    ),
                    StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
                },
            },
        };
        // Blend: every target gets the one attachment's description. The
        // RHI's independent per-target blend is a spoken refusal — one shape
        // per descriptor keeps the matches to the declared weights honest.
        if desc
            .color_blend_state
            .as_ref()
            .is_some_and(|state| state.attachments.len() > 1)
        {
            return Err(RhiError::NotSupported(
                "independent per-target blend states have no reflection in \
                 this binding's shape; each pipeline blends by one attachment \
                 description"
                    .into(),
            ));
        }
        let (blend_target, blend_constants) = match &desc.color_blend_state {
            Some(state) => match state.attachments.first() {
                Some(attachment) => (
                    D3D12_RENDER_TARGET_BLEND_DESC {
                        BlendEnable: attachment.blend_enable.into(),
                        LogicOpEnable: state.logic_op_enable.into(),
                        SrcBlend: convert::d3d_blend_factor(attachment.src_color_blend_factor),
                        DestBlend: convert::d3d_blend_factor(attachment.dst_color_blend_factor),
                        BlendOp: convert::d3d_blend_op(attachment.color_blend_op),
                        SrcBlendAlpha: convert::d3d_blend_factor(attachment.src_alpha_blend_factor),
                        DestBlendAlpha: convert::d3d_blend_factor(
                            attachment.dst_alpha_blend_factor,
                        ),
                        BlendOpAlpha: convert::d3d_blend_op(attachment.alpha_blend_op),
                        LogicOp: if state.logic_op_enable {
                            convert::d3d_logic_op(state.logic_op)
                        } else {
                            D3D12_LOGIC_OP_NOOP
                        },
                        RenderTargetWriteMask: convert::d3d_color_write(attachment.color_write_mask)
                            .0 as u8,
                    },
                    state.blend_constants,
                ),
                None => (
                    D3D12_RENDER_TARGET_BLEND_DESC {
                        BlendEnable: false.into(),
                        LogicOpEnable: false.into(),
                        SrcBlend: D3D12_BLEND_ONE,
                        DestBlend: D3D12_BLEND_ZERO,
                        BlendOp: D3D12_BLEND_OP_ADD,
                        SrcBlendAlpha: D3D12_BLEND_ONE,
                        DestBlendAlpha: D3D12_BLEND_ZERO,
                        BlendOpAlpha: D3D12_BLEND_OP_ADD,
                        LogicOp: D3D12_LOGIC_OP_NOOP,
                        RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                    },
                    state.blend_constants,
                ),
            },
            None => (
                D3D12_RENDER_TARGET_BLEND_DESC {
                    BlendEnable: false.into(),
                    LogicOpEnable: false.into(),
                    SrcBlend: D3D12_BLEND_ONE,
                    DestBlend: D3D12_BLEND_ZERO,
                    BlendOp: D3D12_BLEND_OP_ADD,
                    SrcBlendAlpha: D3D12_BLEND_ONE,
                    DestBlendAlpha: D3D12_BLEND_ZERO,
                    BlendOpAlpha: D3D12_BLEND_OP_ADD,
                    LogicOp: D3D12_LOGIC_OP_NOOP,
                    RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                },
                [0.0, 0.0, 0.0, 0.0],
            ),
        };
        let blend = D3D12_BLEND_DESC {
            AlphaToCoverageEnable: desc.multisample_state.alpha_to_coverage_enable.into(),
            IndependentBlendEnable: false.into(),
            RenderTarget: [blend_target; 8],
        };
        // The PSO agrees with the pass's formats: color targets in declared
        // order, the one depth target, and everything else an untranslated
        // mismatch.
        let mut rtv_formats = [DXGI_FORMAT_UNKNOWN; 8];
        let mut num_rtv = 0u32;
        let mut dsv_format = DXGI_FORMAT_UNKNOWN;
        for attachment in &pass.attachments {
            if convert::typeless_base(attachment.format).is_some() {
                if dsv_format != DXGI_FORMAT_UNKNOWN {
                    return Err(RhiError::BackendError(
                        "the render pass names more than one depth \
                         attachment; a D3D12 PSO depth-writes one"
                            .into(),
                    ));
                }
                dsv_format = convert::dxgi_format(attachment.format).ok_or_else(|| {
                    RhiError::BackendError(format!(
                        "render pass depth format {:?} has no D3D12 form",
                        attachment.format
                    ))
                })?;
            } else {
                let format = convert::dxgi_format(attachment.format).ok_or_else(|| {
                    RhiError::BackendError(format!(
                        "render pass format {:?} has no D3D12 form",
                        attachment.format
                    ))
                })?;
                if num_rtv as usize >= rtv_formats.len() {
                    return Err(RhiError::BackendError(
                        "the render pass names more color attachments than \
                         D3D12's eight slots"
                            .into(),
                    ));
                }
                rtv_formats[num_rtv as usize] = format;
                num_rtv += 1;
            }
        }
        let mut pso_desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(signature.0.clone())),
            VS: vs_bytecode,
            PS: ps_bytecode,
            DS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: core::ptr::null(),
                BytecodeLength: 0,
            },
            HS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: core::ptr::null(),
                BytecodeLength: 0,
            },
            GS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: core::ptr::null(),
                BytecodeLength: 0,
            },
            StreamOutput: D3D12_STREAM_OUTPUT_DESC {
                pSODeclaration: core::ptr::null(),
                NumEntries: 0,
                pBufferStrides: core::ptr::null(),
                NumStrides: 0,
                RasterizedStream: 0,
            },
            BlendState: blend,
            SampleMask: u32::MAX,
            RasterizerState: rasterizer,
            DepthStencilState: depth_stencil,
            InputLayout: input_layout,
            IBStripCutValue: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            PrimitiveTopologyType: convert::d3d_topology_type(desc.input_assembly_state.topology)
                .ok_or_else(|| {
                RhiError::PipelineCreationError(format!(
                    "D3D12 has no topology family for {:?}",
                    desc.input_assembly_state.topology
                ))
            })?,
            NumRenderTargets: num_rtv,
            RTVFormats: rtv_formats,
            DSVFormat: dsv_format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: desc.multisample_state.sample_count.as_count(),
                Quality: 0,
            },
            NodeMask: 0,
            CachedPSO: D3D12_CACHED_PIPELINE_STATE {
                pCachedBlob: core::ptr::null(),
                CachedBlobSizeInBytes: 0,
            },
            Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
        };
        let pso: ID3D12PipelineState = unsafe {
            self.device
                .0
                .CreateGraphicsPipelineState::<ID3D12PipelineState>(&pso_desc)
        }
        .map_err(|e| {
            RhiError::PipelineCreationError(format!("CreateGraphicsPipelineState: {e}"))
        })?;
        // The PSO holds its own reference to the root signature; the desc's
        // clone is ours and ManuallyDrop never releases it.
        // SAFETY: the description is not used again.
        drop(unsafe { std::mem::ManuallyDrop::take(&mut pso_desc.pRootSignature) });
        // Strides per input slot fill the recorded BindVertexBuffers's
        // buffer views.
        let mut vertex_strides = Vec::new();
        if let Some(input) = &desc.vertex_input_state {
            for binding in &input.bindings {
                vertex_strides.push((binding.binding, binding.stride));
            }
        }
        let entry = GraphicsPipelineEntry {
            root_signature: signature,
            pso: DxCom(pso),
            topology,
            vertex_strides,
            num_sets: set_layouts.len(),
            viewports: desc.viewport_state.viewports.clone(),
            scissors: desc.viewport_state.scissors.clone(),
            blend_factor: blend_constants,
        };
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .insert(handle, D3DObject::GraphicsPipeline(entry));
        let mut out = crate::pipeline::GraphicsPipeline::new(desc.clone());
        out.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(out)
    }

    /// The compute half of M4 (Баг№708): one root-signature table per set,
    /// exactly the shape the graphics path uses, and a compute PSO.
    pub(super) fn create_compute_pipeline(
        &self,
        desc: &crate::pipeline::compute::ComputePipelineDesc,
        layout: &crate::descriptor::DescriptorSetLayout,
    ) -> RhiResult<crate::pipeline::compute::ComputePipeline> {
        if !desc.is_valid() {
            return Err(RhiError::PipelineCreationError(
                "compute pipeline description is invalid".into(),
            ));
        }
        let Some(module_gpu) = desc.shader_module().backend() else {
            return Err(RhiError::BackendError(
                "a compute pipeline shader module has no GPU backing".into(),
            ));
        };
        let Some(layout_gpu) = layout.backend() else {
            return Err(RhiError::BackendError(
                "a compute pipeline set layout has no GPU backing".into(),
            ));
        };
        let code = match self.lookup(module_gpu.handle, "shader module")? {
            D3DObject::Shader(entry) => entry.code().to_vec(),
            _ => {
                return Err(RhiError::InternalError(
                    "a shader handle lost its kind".into(),
                ))
            }
        };
        let signature = self.build_root_signature(&[layout])?;
        let mut pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::ManuallyDrop::new(Some(signature.0.clone())),
            CS: D3D12_SHADER_BYTECODE {
                pShaderBytecode: code.as_ptr() as *const core::ffi::c_void,
                BytecodeLength: code.len(),
            },
            NodeMask: 0,
            CachedPSO: D3D12_CACHED_PIPELINE_STATE {
                pCachedBlob: core::ptr::null(),
                CachedBlobSizeInBytes: 0,
            },
            Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
        };
        // SAFETY: the device is valid; the root signature and the bytecode
        // backing the description live for the duration of the call.
        let pso: ID3D12PipelineState = unsafe {
            self.device.0.CreateComputePipelineState(&pso_desc)
        }
        .map_err(|e| RhiError::PipelineCreationError(format!("CreateComputePipelineState: {e}")))?;
        // The PSO holds its own reference; the desc's clone is ours.
        // SAFETY: the description is not used again.
        drop(unsafe { std::mem::ManuallyDrop::take(&mut pso_desc.pRootSignature) });
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::ComputePipeline(ComputePipelineEntry {
                root_signature: signature,
                pso: DxCom(pso),
            }),
        );
        let mut out = crate::pipeline::compute::ComputePipeline::new(desc.clone());
        out.set_backend(GpuResource {
            handle,
            memory: layout_gpu.handle,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(out)
    }
}
