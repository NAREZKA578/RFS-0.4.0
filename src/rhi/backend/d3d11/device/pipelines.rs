//! Pipeline objects: compute and graphics PSOs, fixed-function state, and
//! the vertex-input layout reflected from the vertex shader.

use std::collections::HashMap;

use crate::backend::d3d11::convert;
use crate::command::pass::render::RenderPass;
use crate::descriptor::layout::DescriptorSetLayout;
use crate::error::{RhiError, RhiResult};
use crate::pipeline::compute::{ComputePipeline, ComputePipelineDesc};
use crate::pipeline::graphics::{
    ColorBlendState, DepthStencilState, FrontFace, GraphicsPipeline, GraphicsPipelineDesc,
    RasterizerState, StencilOpState, VertexInputRate, VertexInputState,
};
use crate::resource::GpuResource;
use crate::shader::module::ShaderFormat;
use crate::types::ShaderStage;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::Fxc::D3DReflect;
use windows::Win32::Graphics::Direct3D::D3D10_NAME_UNDEFINED;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11ComputeShader, ID3D11DepthStencilState, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11ShaderReflection, ID3D11VertexShader,
    D3D11_BLEND_DESC, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_ZERO,
    D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_DEPTH_STENCILOP_DESC, D3D11_DEPTH_STENCIL_DESC,
    D3D11_DEPTH_WRITE_MASK_ALL, D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_INSTANCE_DATA, D3D11_INPUT_PER_VERTEX_DATA, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SHADER_DESC, D3D11_SIGNATURE_PARAMETER_DESC,
};

use super::{ComputePipelineEntry, D3D11Device, D3DObject, DxCom, GraphicsPipelineEntry};

impl D3D11Device {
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
        let (code, format) = self.with_object(module_gpu.handle, "shader module", |object| {
            let D3DObject::Shader(entry) = object else {
                return Err(RhiError::InternalError(
                    "a shader handle lost its kind".into(),
                ));
            };
            Ok((entry.code.clone(), entry.format))
        })?;
        if !matches!(format, ShaderFormat::Dxil) {
            return Err(RhiError::PipelineCreationError(
                "compute pipelines accept DXBC/DXIL shader modules only".into(),
            ));
        }
        let mut out: Option<ID3D11ComputeShader> = None;
        unsafe {
            self.device
                .0
                .CreateComputeShader(&code, None, Some(&mut out))
        }
        .map_err(|e| RhiError::PipelineCreationError(format!("CreateComputeShader: {e}")))?;
        let cs = DxCom(out.ok_or_else(|| {
            RhiError::PipelineCreationError("CreateComputeShader returned no shader".into())
        })?);
        let handle = self.next_handle();
        self.handles.lock().unwrap().map.insert(
            handle,
            D3DObject::ComputePipeline(ComputePipelineEntry { cs }),
        );
        let mut pipeline = ComputePipeline::new(desc.clone());
        pipeline.set_backend(GpuResource {
            handle,
            memory: layout_gpu.handle,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(pipeline)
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
        if !render_pass.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the graphics pipeline's render pass has no GPU backing".into(),
            ));
        }
        for layout in set_layouts {
            if !layout.has_gpu_backing() {
                return Err(RhiError::BackendError(
                    "one of the graphics pipeline's set layouts has no GPU backing".into(),
                ));
            }
        }
        let (vs, ps, vs_code) = self.create_pipeline_shaders_graphics(desc)?;
        let Some(vs) = vs else {
            return Err(RhiError::PipelineCreationError(
                "a D3D11 graphics pipeline needs a vertex shader".into(),
            ));
        };
        let Some(ps) = ps else {
            return Err(RhiError::PipelineCreationError(
                "a D3D11 graphics pipeline needs a fragment shader".into(),
            ));
        };
        let input_layout = match (&desc.vertex_input_state, &vs_code) {
            (Some(input), Some(vs_code)) => self.vertex_input_layout(vs_code, input)?,
            (Some(_), None) => {
                return Err(RhiError::PipelineCreationError(
                    "the pipeline declares a vertex input, but no vertex shader \
                     gave bytecode to build the input layout from"
                        .into(),
                ));
            }
            (None, _) => None,
        };
        let topology =
            convert::d3d_topology(desc.input_assembly_state.topology).ok_or_else(|| {
                RhiError::PipelineCreationError(format!(
                    "D3D11 has no primitive topology for {:?}",
                    desc.input_assembly_state.topology
                ))
            })?;
        let rasterizer = desc
            .rasterizer_state
            .as_ref()
            .map(|state| {
                // The scissor follows the pipeline's viewport state: declaring
                // scissors turns the test on, not declaring it leaves the
                // rasterizer un-scissored (an empty D3D11 default rect would
                // reject everything — BUGS №730).
                self.create_rasterizer_state(state, !desc.viewport_state.scissors.is_empty())
            })
            .transpose()?;
        let blend_state = desc
            .color_blend_state
            .as_ref()
            .map(|state| {
                let object = self
                    .create_blend_state(state, desc.multisample_state.alpha_to_coverage_enable)?;
                Ok((object, state.blend_constants))
            })
            .transpose()?;
        let depth_stencil = desc
            .depth_stencil_state
            .as_ref()
            .map(|state| self.create_depth_stencil_state(state))
            .transpose()?;
        let mut vertex_strides = HashMap::new();
        if let Some(input) = &desc.vertex_input_state {
            for binding in &input.bindings {
                vertex_strides.insert(binding.binding, binding.stride);
            }
        }
        let set_handles: Vec<u64> = set_layouts
            .iter()
            .map(|layout| {
                layout
                    .backend()
                    .expect("the set layout backing was verified above")
                    .handle
            })
            .collect();
        let entry = GraphicsPipelineEntry {
            vs: Some(vs),
            ps: Some(ps),
            input_layout,
            topology: Some(topology),
            rasterizer,
            blend: blend_state.as_ref().map(|(object, _)| object.clone()),
            blend_constants: blend_state
                .map(|(_, constants)| constants)
                .unwrap_or_default(),
            depth_stencil,
            vertex_strides,
            set_layouts: set_handles,
        };
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .map
            .insert(handle, D3DObject::GraphicsPipeline(entry));
        let mut pipeline = GraphicsPipeline::new(desc.clone());
        pipeline.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(pipeline)
    }
}

impl D3D11Device {
    #[allow(clippy::type_complexity)] // shader stages + bytecode, the converter's result
    fn create_pipeline_shaders_graphics(
        &self,
        desc: &GraphicsPipelineDesc,
    ) -> RhiResult<(
        Option<DxCom<ID3D11VertexShader>>,
        Option<DxCom<ID3D11PixelShader>>,
        Option<Vec<u8>>,
    )> {
        let mut vs = None;
        let mut ps = None;
        let mut vs_code = None;
        for stage in &desc.shader_stages {
            let module_gpu = stage.module.backend().ok_or_else(|| {
                RhiError::PipelineCreationError(
                    "a pipeline shader module has no GPU backing".into(),
                )
            })?;
            let (code, format) =
                self.with_object(module_gpu.handle, "shader module", |object| {
                    let D3DObject::Shader(entry) = object else {
                        return Err(RhiError::InternalError(
                            "a shader handle lost its kind".into(),
                        ));
                    };
                    Ok((entry.code.clone(), entry.format))
                })?;
            if !matches!(format, ShaderFormat::Dxil) {
                return Err(RhiError::PipelineCreationError(
                    "D3D11 pipelines accept DXBC/DXIL shader modules only".into(),
                ));
            }
            match stage.stage {
                ShaderStage::VERTEX => {
                    let mut out: Option<ID3D11VertexShader> = None;
                    unsafe {
                        self.device
                            .0
                            .CreateVertexShader(&code, None, Some(&mut out))
                    }
                    .map_err(|e| {
                        RhiError::PipelineCreationError(format!("CreateVertexShader: {e}"))
                    })?;
                    vs = Some(DxCom(out.ok_or_else(|| {
                        RhiError::PipelineCreationError(
                            "CreateVertexShader returned no shader".into(),
                        )
                    })?));
                    vs_code = Some(code);
                }
                ShaderStage::FRAGMENT => {
                    let mut out: Option<ID3D11PixelShader> = None;
                    unsafe { self.device.0.CreatePixelShader(&code, None, Some(&mut out)) }
                        .map_err(|e| {
                            RhiError::PipelineCreationError(format!("CreatePixelShader: {e}"))
                        })?;
                    ps = Some(DxCom(out.ok_or_else(|| {
                        RhiError::PipelineCreationError(
                            "CreatePixelShader returned no shader".into(),
                        )
                    })?));
                }
                _ => {
                    return Err(RhiError::PipelineCreationError(format!(
                        "stage {:?} has no place in a D3D11 graphics pipeline",
                        stage.stage
                    )));
                }
            }
        }
        Ok((vs, ps, vs_code))
    }

    /// The D3D11 rasterizer state for an RHI rasterizer description.
    ///
    /// `enable_scissor` mirrors "scissors are declared in the pipeline's
    /// viewport state". It must follow the declared scissors exactly:
    /// D3D11's *default* scissor rect is empty, so `ScissorEnable: true`
    /// without a bound rect silently rejects every pixel — the draw ran,
    /// the clear showed, nothing painted (BUGS №730).
    fn create_rasterizer_state(
        &self,
        desc: &RasterizerState,
        enable_scissor: bool,
    ) -> RhiResult<DxCom<ID3D11RasterizerState>> {
        let fill = convert::d3d_fill_mode(desc.polygon_mode).ok_or_else(|| {
            RhiError::PipelineCreationError(
                "D3D11 has no point fill mode; a point mask needs a shader (not a \
                 rasterizer)"
                    .into(),
            )
        })?;
        let cull = convert::d3d_cull_mode(desc.cull_mode).ok_or_else(|| {
            RhiError::PipelineCreationError(
                "D3D11 cannot cull front and back faces at once; use \
                 rasterizer_discard_enable to skip drawing instead"
                    .into(),
            )
        })?;
        let d = D3D11_RASTERIZER_DESC {
            FillMode: fill,
            CullMode: cull,
            FrontCounterClockwise: matches!(desc.front_face, FrontFace::CounterClockwise).into(),
            DepthBias: if desc.depth_bias_enable {
                desc.depth_bias_constant as i32
            } else {
                0
            },
            DepthBiasClamp: desc.depth_bias_clamp,
            SlopeScaledDepthBias: if desc.depth_bias_enable {
                desc.depth_bias_slope
            } else {
                0.0
            },
            DepthClipEnable: (!desc.depth_clamp_enable).into(),
            ScissorEnable: enable_scissor.into(),
            MultisampleEnable: false.into(),
            AntialiasedLineEnable: false.into(),
        };
        let mut out: Option<ID3D11RasterizerState> = None;
        unsafe { self.device.0.CreateRasterizerState(&d, Some(&mut out)) }
            .map_err(|e| RhiError::PipelineCreationError(format!("CreateRasterizerState: {e}")))?;
        Ok(DxCom(out.ok_or_else(|| {
            RhiError::PipelineCreationError("CreateRasterizerState returned no state".into())
        })?))
    }

    pub(crate) fn create_blend_state(
        &self,
        state: &ColorBlendState,
        alpha_to_coverage: bool,
    ) -> RhiResult<DxCom<ID3D11BlendState>> {
        check_blend_attachments(state.attachments.len())?;
        if state.logic_op_enable {
            return Err(RhiError::NotSupported(
                "the D3D11 1.0 blend state object has no logic operation; a \
                 pipeline with logic_op_enable needs the 1.1 object instead"
                    .into(),
            ));
        }
        let default_rt = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: false.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_ZERO,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_ZERO,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let mut render_targets = [default_rt; 8];
        for (i, att) in state.attachments.iter().enumerate() {
            // D3D11's one constant blend factor is RGBA. ConstantAlpha is
            // exact in the alpha slots (they read A) but a colour slot would
            // read RGB: refuse that rather than blend with the wrong values.
            if att.blend_enable {
                for (slot, factor) in [
                    ("source", att.src_color_blend_factor),
                    ("destination", att.dst_color_blend_factor),
                ] {
                    if !convert::d3d_blend_factor_color_exact(factor) {
                        return Err(RhiError::NotSupported(format!(
                            "D3D11 has one four-component blend factor; {factor:?} in the \
                             {slot} colour slot would read the constant's RGB, not its \
                             alpha. Use it in an alpha slot or a different factor"
                        )));
                    }
                }
            }
            render_targets[i] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: att.blend_enable.into(),
                SrcBlend: convert::d3d_blend_factor(att.src_color_blend_factor),
                DestBlend: convert::d3d_blend_factor(att.dst_color_blend_factor),
                BlendOp: convert::d3d_blend_op(att.color_blend_op),
                SrcBlendAlpha: convert::d3d_blend_factor(att.src_alpha_blend_factor),
                DestBlendAlpha: convert::d3d_blend_factor(att.dst_alpha_blend_factor),
                BlendOpAlpha: convert::d3d_blend_op(att.alpha_blend_op),
                RenderTargetWriteMask: convert::d3d_color_write(att.color_write_mask).0 as u8,
            };
        }
        let independent = state.attachments.len() > 1;
        let d = D3D11_BLEND_DESC {
            AlphaToCoverageEnable: alpha_to_coverage.into(),
            IndependentBlendEnable: independent.into(),
            RenderTarget: render_targets,
        };
        let mut out: Option<ID3D11BlendState> = None;
        unsafe { self.device.0.CreateBlendState(&d, Some(&mut out)) }
            .map_err(|e| RhiError::PipelineCreationError(format!("CreateBlendState: {e}")))?;
        Ok(DxCom(out.ok_or_else(|| {
            RhiError::PipelineCreationError("CreateBlendState returned no state".into())
        })?))
    }

    pub(crate) fn create_depth_stencil_state(
        &self,
        state: &DepthStencilState,
    ) -> RhiResult<DxCom<ID3D11DepthStencilState>> {
        let face = |s: &StencilOpState| D3D11_DEPTH_STENCILOP_DESC {
            StencilFailOp: convert::d3d_stencil_op(s.fail_op),
            StencilDepthFailOp: convert::d3d_stencil_op(s.depth_fail_op),
            StencilPassOp: convert::d3d_stencil_op(s.pass_op),
            StencilFunc: convert::d3d_compare_func(s.compare_op),
        };
        if state.stencil_test_enable
            && (state.front.compare_mask != state.back.compare_mask
                || state.front.write_mask != state.back.write_mask)
        {
            return Err(RhiError::NotSupported(
                "D3D11 depth-stencil has single read/write mask; front/back masks differ (Bug #1008)"
                    .into(),
            ));
        }
        let d = D3D11_DEPTH_STENCIL_DESC {
            DepthEnable: state.depth_test_enable.into(),
            DepthWriteMask: if state.depth_write_enable {
                D3D11_DEPTH_WRITE_MASK_ALL
            } else {
                D3D11_DEPTH_WRITE_MASK_ZERO
            },
            DepthFunc: convert::d3d_compare_func(state.depth_compare_op),
            StencilEnable: state.stencil_test_enable.into(),
            StencilReadMask: state.front.compare_mask as u8,
            StencilWriteMask: state.front.write_mask as u8,
            FrontFace: face(&state.front),
            BackFace: face(&state.back),
        };
        let mut out: Option<ID3D11DepthStencilState> = None;
        unsafe { self.device.0.CreateDepthStencilState(&d, Some(&mut out)) }.map_err(|e| {
            RhiError::PipelineCreationError(format!("CreateDepthStencilState: {e}"))
        })?;
        Ok(DxCom(out.ok_or_else(|| {
            RhiError::PipelineCreationError("CreateDepthStencilState returned no state".into())
        })?))
    }

    pub(crate) fn vertex_input_layout(
        &self,
        vs_code: &[u8],
        input: &VertexInputState,
    ) -> RhiResult<Option<DxCom<ID3D11InputLayout>>> {
        let (elements, reflector) = Self::vertex_input_elements(vs_code, input)?;
        // The element semantic names are PCSTRs into the reflection object's
        // string table; `CreateInputLayout` reads and copies them, so the
        // reflector must be alive until the call below returns.
        let _reflector_alive_to_layout = reflector;
        if elements.is_empty() {
            // A vertex shader that reads nothing but SV_VertexID carries no
            // input signature. D3D11 has no layout to make for that: the
            // feed state stays NULL and the draw pulls from the vertex id
            // alone, which `record.rs` already handles by not binding one.
            return Ok(None);
        }
        let mut out: Option<ID3D11InputLayout> = None;
        unsafe {
            self.device
                .0
                .CreateInputLayout(&elements, vs_code, Some(&mut out))
        }
        .map_err(|e| RhiError::PipelineCreationError(format!("CreateInputLayout: {e}")))?;
        Ok(Some(DxCom(out.ok_or_else(|| {
            RhiError::PipelineCreationError("CreateInputLayout returned no layout".into())
        })?)))
    }

    /// The vertex-input elements from the VS input signature reflection: one
    /// element per location the shader reads, fed from the pipeline's input
    /// declaration (BUGS №759; the D3D12 sibling is №758, same contract —
    /// the two backends stay shaped identically on purpose).
    ///
    /// The reflection goes through `D3DReflect` and the returned
    /// `ID3D11ShaderReflection`, not through `D3DGetInputSignatureBlob`:
    /// that blob is a finished DXBC container (a 36-byte header and the ISGN
    /// chunk with its string table), and casting its bytes to a descriptor
    /// array fed raw container bytes to `Register` — the shader-map read
    /// ASCII (`2104404263`, `1332475536`, …) where a location had to be.
    /// The reflection object hands the parameters out one at a time, which
    /// is the only honest contract here.
    ///
    /// The reflector comes back with the elements: the semantic names of the
    /// elements are `PCSTR`s into its string table, and the layout creation
    /// reads them. `vertex_input_layout` holds the reflector until its
    /// `CreateInputLayout` has copied the names — after that the layout
    /// object owns its own copies and the reflector may drop.
    pub(crate) fn vertex_input_elements(
        vs_code: &[u8],
        input: &VertexInputState,
    ) -> RhiResult<(
        Vec<D3D11_INPUT_ELEMENT_DESC>,
        Option<ID3D11ShaderReflection>,
    )> {
        let mut reflector: Option<ID3D11ShaderReflection> = None;
        unsafe {
            D3DReflect(
                vs_code.as_ptr() as *const core::ffi::c_void,
                vs_code.len(),
                &ID3D11ShaderReflection::IID,
                &mut reflector as *mut _ as *mut *mut core::ffi::c_void,
            )
        }
        .map_err(|e| {
            RhiError::PipelineCreationError(format!("vertex signature reflection: {e}"))
        })?;
        let reflector = reflector.ok_or_else(|| {
            RhiError::PipelineCreationError(
                "the vertex signature reflection returned no reflector".into(),
            )
        })?;
        let mut shader_desc = D3D11_SHADER_DESC::default();
        unsafe { reflector.GetDesc(&mut shader_desc) }.map_err(|e| {
            RhiError::PipelineCreationError(format!("vertex shader description: {e}"))
        })?;
        let mut elements = Vec::new();
        for parameter in 0..shader_desc.InputParameters {
            let mut param = D3D11_SIGNATURE_PARAMETER_DESC::default();
            unsafe { reflector.GetInputParameterDesc(parameter, &mut param) }.map_err(|e| {
                RhiError::PipelineCreationError(format!(
                    "vertex shader input parameter {parameter}: {e}"
                ))
            })?;
            // System-value inputs (SV_VertexID and friends) sit in the
            // signature without consuming a vertex-buffer attribute: they
            // must not swallow a real attribute's location (SV_VertexID
            // occupies register 0), and an SV_ semantic is refused by
            // `CreateInputLayout` outright.
            if param.SystemValueType != D3D10_NAME_UNDEFINED {
                continue;
            }
            let attribute = input
                .attributes
                .iter()
                .find(|a| a.location == param.Register)
                .ok_or_else(|| {
                    RhiError::PipelineCreationError(format!(
                        "the vertex shader reads vertex location {} and the \
                         pipeline's vertex input provides no attribute for it",
                        param.Register
                    ))
                })?;
            let format = convert::dxgi_format(attribute.format).ok_or_else(|| {
                RhiError::PipelineCreationError(format!(
                    "no D3D11 format for the vertex attribute at location {}",
                    attribute.location
                ))
            })?;
            let slot = input
                .bindings
                .iter()
                .find(|b| b.binding == attribute.binding)
                .ok_or_else(|| {
                    RhiError::PipelineCreationError(format!(
                        "the attribute at location {} uses binding {} and the \
                         pipeline's vertex input provides no such binding",
                        attribute.location, attribute.binding
                    ))
                })?;
            // Bug №815: validate that the attribute fits within the declared slot stride.
            let attr_size = crate::pipeline::graphics::format_size(attribute.format);
            if slot.stride > 0 {
                let end = (attribute.offset as u64)
                    .checked_add(attr_size as u64)
                    .ok_or_else(|| {
                        RhiError::PipelineCreationError(format!(
                            "vertex attribute at location {} has overflowing extent",
                            attribute.location
                        ))
                    })?;
                if end > slot.stride as u64 {
                    return Err(RhiError::PipelineCreationError(format!(
                        "vertex attribute at location {} (offset {} + size {}) exceeds \
                         binding {} stride {}",
                        attribute.location,
                        attribute.offset,
                        attr_size,
                        attribute.binding,
                        slot.stride
                    )));
                }
            }
            let instance = matches!(slot.input_rate, VertexInputRate::Instance);
            elements.push(D3D11_INPUT_ELEMENT_DESC {
                SemanticName: param.SemanticName,
                SemanticIndex: param.SemanticIndex,
                Format: format,
                InputSlot: attribute.binding,
                AlignedByteOffset: attribute.offset,
                InputSlotClass: if instance {
                    D3D11_INPUT_PER_INSTANCE_DATA
                } else {
                    D3D11_INPUT_PER_VERTEX_DATA
                },
                InstanceDataStepRate: if instance { 1 } else { 0 },
            });
        }
        Ok((elements, Some(reflector)))
    }
}

/// D3D11's blend state has exactly eight render-target slots.
///
/// A ninth attachment used to be dropped by `take(8)`: the pipeline was
/// created, the extra target was never blended or written, and nothing said
/// so. The description is refused instead.
pub(crate) fn check_blend_attachments(count: usize) -> RhiResult<()> {
    if count > 8 {
        return Err(RhiError::PipelineCreationError(format!(
            "a D3D11 blend state has 8 render-target slots; {count} colour \
             attachments were declared, and silently dropping the rest would \
             render them unwritten"
        )));
    }
    Ok(())
}
