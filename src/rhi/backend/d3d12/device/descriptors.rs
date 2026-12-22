//! Descriptor, root-signature and vertex-input helpers for the D3D12 device.

use super::*;

/// The subresource window and shape a view descriptor is built from.
///
/// Pure data: the descriptor-form choices below are functions of it, so they
/// are tested without a device (`view_desc_contract`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DescriptorWindow {
    pub view_type: crate::resource::TextureViewType,
    pub dimensions: TextureDimensions,
    pub multisampled: bool,
    pub base_mip: u32,
    pub mip_levels: u32,
    pub base_layer: u32,
    pub layer_count: u32,
}

impl ViewEntry {
    pub(crate) fn window(&self) -> DescriptorWindow {
        DescriptorWindow {
            view_type: self.view_type(),
            dimensions: self.dimensions(),
            multisampled: self.multisampled(),
            base_mip: self.base_mip(),
            mip_levels: self.mip_levels(),
            base_layer: self.base_layer(),
            layer_count: self.layer_count(),
        }
    }
}

/// `true` when a descriptor must use an `*_ARRAY` form: more than one slice,
/// or a window that starts past the first one. A non-array form has no
/// `FirstArraySlice`, so it silently reads layer 0 for every base_layer.
fn needs_array(window: &DescriptorWindow) -> bool {
    window.layer_count > 1 || window.base_layer != 0
}

pub(crate) fn srv_desc_for(
    window: DescriptorWindow,
    format: DXGI_FORMAT,
) -> RhiResult<D3D12_SHADER_RESOURCE_VIEW_DESC> {
    let (dimension, anonymous) = if window.multisampled {
        if needs_array(&window) {
            (
                D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DMSArray: D3D12_TEX2DMS_ARRAY_SRV {
                        FirstArraySlice: window.base_layer,
                        ArraySize: window.layer_count,
                    },
                },
            )
        } else {
            (
                D3D12_SRV_DIMENSION_TEXTURE2DMS,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DMS: D3D12_TEX2DMS_SRV {
                        UnusedField_NothingToDefine: 0,
                    },
                },
            )
        }
    } else {
        match window.dimensions {
            TextureDimensions::D1 => {
                if !needs_array(&window) && window.view_type == crate::resource::TextureViewType::D1
                {
                    (
                        D3D12_SRV_DIMENSION_TEXTURE1D,
                        D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture1D: D3D12_TEX1D_SRV {
                                MostDetailedMip: window.base_mip,
                                MipLevels: window.mip_levels,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    )
                } else {
                    (
                        D3D12_SRV_DIMENSION_TEXTURE1DARRAY,
                        D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture1DArray: D3D12_TEX1D_ARRAY_SRV {
                                MostDetailedMip: window.base_mip,
                                MipLevels: window.mip_levels,
                                FirstArraySlice: window.base_layer,
                                ArraySize: window.layer_count,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    )
                }
            }
            TextureDimensions::D3 => (
                D3D12_SRV_DIMENSION_TEXTURE3D,
                D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture3D: D3D12_TEX3D_SRV {
                        MostDetailedMip: window.base_mip,
                        MipLevels: window.mip_levels,
                        ResourceMinLODClamp: 0.0,
                    },
                },
            ),
            TextureDimensions::D2 | TextureDimensions::Cube => match window.view_type {
                crate::resource::TextureViewType::Cube
                    if window.base_layer == 0 && window.layer_count == 6 =>
                {
                    (
                        D3D12_SRV_DIMENSION_TEXTURECUBE,
                        D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            TextureCube: D3D12_TEXCUBE_SRV {
                                MostDetailedMip: window.base_mip,
                                MipLevels: window.mip_levels,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    )
                }
                crate::resource::TextureViewType::Cube
                | crate::resource::TextureViewType::CubeArray => {
                    if !window.layer_count.is_multiple_of(6) {
                        return Err(RhiError::BackendError(format!(
                            "a cube-array SRV reads whole cubes; {} layers is not a \
                             multiple of six",
                            window.layer_count
                        )));
                    }
                    (
                        D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
                        D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                            TextureCubeArray: D3D12_TEXCUBE_ARRAY_SRV {
                                MostDetailedMip: window.base_mip,
                                MipLevels: window.mip_levels,
                                First2DArrayFace: window.base_layer,
                                NumCubes: window.layer_count / 6,
                                ResourceMinLODClamp: 0.0,
                            },
                        },
                    )
                }
                _ => {
                    if needs_array(&window) {
                        (
                            D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
                            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                                    MostDetailedMip: window.base_mip,
                                    MipLevels: window.mip_levels,
                                    FirstArraySlice: window.base_layer,
                                    ArraySize: window.layer_count,
                                    PlaneSlice: 0,
                                    ResourceMinLODClamp: 0.0,
                                },
                            },
                        )
                    } else {
                        (
                            D3D12_SRV_DIMENSION_TEXTURE2D,
                            D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2D: D3D12_TEX2D_SRV {
                                    MostDetailedMip: window.base_mip,
                                    MipLevels: window.mip_levels,
                                    PlaneSlice: 0,
                                    ResourceMinLODClamp: 0.0,
                                },
                            },
                        )
                    }
                }
            },
        }
    };
    Ok(D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: anonymous,
    })
}

/// The one-mip one-slice window of an attachment, checked against the view.
fn attachment_window(
    window: &DescriptorWindow,
    attachment_mip: u32,
    attachment_layer: u32,
) -> RhiResult<(u32, u32)> {
    if attachment_mip >= window.mip_levels {
        return Err(RhiError::BackendError(format!(
            "attachment mip {attachment_mip} is outside the view's {} mips",
            window.mip_levels
        )));
    }
    // A 3D attachment names a depth slice, not an array layer; the window's
    // layer count is the array size (always one for a volume).
    let is_3d = window.dimensions == TextureDimensions::D3 && !window.multisampled;
    if !is_3d && attachment_layer >= window.layer_count {
        return Err(RhiError::BackendError(format!(
            "attachment layer {attachment_layer} is outside the view's {} layers",
            window.layer_count
        )));
    }
    Ok((
        window.base_mip + attachment_mip,
        window.base_layer + attachment_layer,
    ))
}

pub(crate) fn rtv_desc_for(
    window: DescriptorWindow,
    format: DXGI_FORMAT,
    attachment_mip: u32,
    attachment_layer: u32,
) -> RhiResult<D3D12_RENDER_TARGET_VIEW_DESC> {
    let (mip, layer) = attachment_window(&window, attachment_mip, attachment_layer)?;
    if window.multisampled {
        if attachment_layer != 0 || window.base_layer != 0 {
            return Err(RhiError::BackendError(
                "a multisampled render target is one slice; the attachment \
                 names a layer of it"
                    .into(),
            ));
        }
        return Ok(D3D12_RENDER_TARGET_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_RTV_DIMENSION_TEXTURE2DMS,
            Anonymous: D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture2DMS: D3D12_TEX2DMS_RTV {
                    UnusedField_NothingToDefine: 0,
                },
            },
        });
    }
    // The array form is chosen by the absolute window, not by the view type:
    // a plain `D2` view with base_layer != 0 still reads that layer, and the
    // non-array form has no FirstArraySlice to say so.
    let array = window.layer_count > 1 || window.base_layer != 0 || attachment_layer != 0;
    let (dimension, anonymous) = match window.dimensions {
        TextureDimensions::D1 => {
            if array {
                (
                    D3D12_RTV_DIMENSION_TEXTURE1DARRAY,
                    D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture1DArray: D3D12_TEX1D_ARRAY_RTV {
                            MipSlice: mip,
                            FirstArraySlice: layer,
                            ArraySize: 1,
                        },
                    },
                )
            } else {
                (
                    D3D12_RTV_DIMENSION_TEXTURE1D,
                    D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture1D: D3D12_TEX1D_RTV { MipSlice: mip },
                    },
                )
            }
        }
        TextureDimensions::D3 => (
            D3D12_RTV_DIMENSION_TEXTURE3D,
            D3D12_RENDER_TARGET_VIEW_DESC_0 {
                Texture3D: D3D12_TEX3D_RTV {
                    MipSlice: mip,
                    FirstWSlice: layer,
                    WSize: 1,
                },
            },
        ),
        TextureDimensions::D2 | TextureDimensions::Cube => {
            if array {
                (
                    D3D12_RTV_DIMENSION_TEXTURE2DARRAY,
                    D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2DArray: D3D12_TEX2D_ARRAY_RTV {
                            MipSlice: mip,
                            FirstArraySlice: layer,
                            ArraySize: 1,
                            PlaneSlice: 0,
                        },
                    },
                )
            } else {
                (
                    D3D12_RTV_DIMENSION_TEXTURE2D,
                    D3D12_RENDER_TARGET_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_RTV {
                            MipSlice: mip,
                            PlaneSlice: 0,
                        },
                    },
                )
            }
        }
    };
    Ok(D3D12_RENDER_TARGET_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Anonymous: anonymous,
    })
}

pub(crate) fn dsv_desc_for(
    window: DescriptorWindow,
    format: DXGI_FORMAT,
    attachment_mip: u32,
    attachment_layer: u32,
) -> RhiResult<D3D12_DEPTH_STENCIL_VIEW_DESC> {
    let (mip, layer) = attachment_window(&window, attachment_mip, attachment_layer)?;
    if window.multisampled {
        if attachment_layer != 0 || window.base_layer != 0 {
            return Err(RhiError::BackendError(
                "a multisampled depth target is one slice; the attachment \
                 names a layer of it"
                    .into(),
            ));
        }
        return Ok(D3D12_DEPTH_STENCIL_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_DSV_DIMENSION_TEXTURE2DMS,
            Flags: D3D12_DSV_FLAG_NONE,
            Anonymous: D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2DMS: D3D12_TEX2DMS_DSV {
                    UnusedField_NothingToDefine: 0,
                },
            },
        });
    }
    if window.dimensions == TextureDimensions::D3 {
        return Err(RhiError::NotSupported(
            "D3D12 has no depth-stencil descriptor for a 3D texture".into(),
        ));
    }
    let array = window.layer_count > 1 || window.base_layer != 0 || attachment_layer != 0;
    let (dimension, anonymous) = match window.dimensions {
        TextureDimensions::D1 => {
            if array {
                (
                    D3D12_DSV_DIMENSION_TEXTURE1DARRAY,
                    D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                        Texture1DArray: D3D12_TEX1D_ARRAY_DSV {
                            MipSlice: mip,
                            FirstArraySlice: layer,
                            ArraySize: 1,
                        },
                    },
                )
            } else {
                (
                    D3D12_DSV_DIMENSION_TEXTURE1D,
                    D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                        Texture1D: D3D12_TEX1D_DSV { MipSlice: mip },
                    },
                )
            }
        }
        _ => {
            if array {
                (
                    D3D12_DSV_DIMENSION_TEXTURE2DARRAY,
                    D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                        Texture2DArray: D3D12_TEX2D_ARRAY_DSV {
                            MipSlice: mip,
                            FirstArraySlice: layer,
                            ArraySize: 1,
                        },
                    },
                )
            } else {
                (
                    D3D12_DSV_DIMENSION_TEXTURE2D,
                    D3D12_DEPTH_STENCIL_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_DSV { MipSlice: mip },
                    },
                )
            }
        }
    };
    Ok(D3D12_DEPTH_STENCIL_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Flags: D3D12_DSV_FLAG_NONE,
        Anonymous: anonymous,
    })
}

impl D3D12Device {
    /// BUGS №761's rule: D3D12 requires a constant buffer view's
    /// `SizeInBytes` to be a multiple of 256 — a non-multiple faults the
    /// device. The declared byte range rounds up to the hardware's
    /// alignment; the shader reads the same first bytes and the trailing
    /// range is padding.
    pub(super) fn cbv_view_size(bytes: u64) -> u32 {
        let alignment = D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT as u64;
        (bytes.div_ceil(alignment) * alignment) as u32
    }

    /// One descriptor-set binding, classified into the pools D3D12 splits
    /// over: sampler bindings live in the sampler heap, everything else in
    /// the CBV/SRV/UAV heap. Types this backend cannot reflect, and mixed
    /// kinds in one set, come back as spoken refusals — one root descriptor
    /// table draws from exactly one heap kind, and this binding model keeps
    /// one table per set.
    pub(crate) fn classify_descriptors(
        bindings: &[crate::descriptor::DescriptorBinding],
    ) -> RhiResult<(u32, u32, bool, bool)> {
        let mut cbv_srv_uav_count: u32 = 0;
        let mut sampler_count: u32 = 0;
        for binding in bindings {
            if binding.count == 0 {
                return Err(RhiError::PipelineCreationError(format!(
                    "descriptor binding {} declares a zero descriptor count; \
                     a binding that holds nothing cannot be planned",
                    binding.binding
                )));
            }
            match convert::descriptor_range_type(binding.ty) {
                Some(D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER) => {
                    sampler_count += binding.count;
                }
                Some(_) => cbv_srv_uav_count += binding.count,
                None => {
                    return Err(RhiError::NotSupported(format!(
                        "descriptor binding {} uses {:?}, which has no D3D12 \
                         reflection in this backend's scope: combined \
                         image-sampler pairs are written as two plain \
                         bindings, and inline blocks plus acceleration \
                         structures need shapes this backend does not build",
                        binding.binding, binding.ty
                    )));
                }
            }
        }
        let cbv_srv_uav = cbv_srv_uav_count > 0;
        let sampler = sampler_count > 0;
        if cbv_srv_uav && sampler {
            return Err(RhiError::PipelineCreationError(
                "a descriptor set mixing sampler bindings with CBV/SRV/UAV \
                 bindings spans two D3D12 heap kinds; write them as separate \
                 sets"
                    .into(),
            ));
        }
        Ok((cbv_srv_uav_count, sampler_count, cbv_srv_uav, sampler))
    }

    /// Build and create the root signature: one descriptor-table parameter
    /// per set, space = set index, register = the binding number the layout
    /// declared. The ranges are kept alive until serialization finishes —
    /// the parameter structs point into them by address.
    pub(crate) fn build_root_signature(
        &self,
        layouts: &[&crate::descriptor::DescriptorSetLayout],
    ) -> RhiResult<DxCom<ID3D12RootSignature>> {
        let mut parameters: Vec<D3D12_ROOT_PARAMETER> = Vec::with_capacity(layouts.len());
        let mut range_tables: Vec<Vec<D3D12_DESCRIPTOR_RANGE>> = Vec::with_capacity(layouts.len());
        for (index, layout) in layouts.iter().enumerate() {
            let Some(gpu) = layout.backend() else {
                return Err(RhiError::BackendError(
                    "a descriptor set layout has no GPU backing".into(),
                ));
            };
            let entry = self.layout_entry(gpu.handle)?;
            let table_ranges: Vec<D3D12_DESCRIPTOR_RANGE> = entry
                .bindings
                .iter()
                .filter_map(|binding| {
                    convert::descriptor_range_type(binding.ty)
                        .map(|ty| (ty, binding.binding, binding.count))
                })
                .map(|(ty, register, count)| D3D12_DESCRIPTOR_RANGE {
                    RangeType: ty,
                    NumDescriptors: count,
                    BaseShaderRegister: register,
                    RegisterSpace: index as u32,
                    OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
                })
                .collect();
            parameters.push(D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: table_ranges.len() as u32,
                        pDescriptorRanges: table_ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            });
            range_tables.push(table_ranges);
        }
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: parameters.len() as u32,
            pParameters: parameters.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT,
        };
        unsafe {
            let mut blob: Option<ID3DBlob> = None;
            let mut errors: Option<ID3DBlob> = None;
            D3D12SerializeRootSignature(
                &desc,
                D3D_ROOT_SIGNATURE_VERSION_1_0,
                &mut blob,
                Some(&mut errors),
            )
            .map_err(|e| {
                let detail = if let Some(text) = &errors {
                    let raw = std::slice::from_raw_parts(
                        text.GetBufferPointer() as *const u8,
                        text.GetBufferSize(),
                    );
                    let message = String::from_utf8_lossy(raw).trim().to_string();
                    if message.is_empty() {
                        None
                    } else {
                        Some(format!(" ({message})"))
                    }
                } else {
                    None
                };
                RhiError::PipelineCreationError(format!(
                    "root signature serialization: {e}{}",
                    detail.unwrap_or_default()
                ))
            })?;
            let blob = blob.ok_or_else(|| {
                RhiError::PipelineCreationError(
                    "root signature serialization returned no blob".into(),
                )
            })?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer() as *const u8,
                blob.GetBufferSize(),
            );
            let signature: ID3D12RootSignature = self
                .device
                .0
                .CreateRootSignature::<ID3D12RootSignature>(0, bytes)
                .map_err(|e| {
                    RhiError::PipelineCreationError(format!("CreateRootSignature: {e}"))
                })?;
            Ok(DxCom(signature))
        }
    }

    /// The D3D12 sampler descriptor of one tracked sampler description.
    pub(crate) fn sampler_desc(&self, desc: &crate::resource::SamplerDesc) -> D3D12_SAMPLER_DESC {
        D3D12_SAMPLER_DESC {
            Filter: convert::d3d_sampler_filter(
                desc.min_filter,
                desc.mag_filter,
                desc.mipmap_mode,
                desc.compare_enable,
                desc.max_anisotropy as u32,
            ),
            AddressU: convert::d3d_address_mode(desc.address_mode_u),
            AddressV: convert::d3d_address_mode(desc.address_mode_v),
            AddressW: convert::d3d_address_mode(desc.address_mode_w),
            MipLODBias: desc.mip_lod_bias,
            MaxAnisotropy: desc.max_anisotropy as u32,
            ComparisonFunc: convert::d3d_compare_func(desc.compare_op),
            BorderColor: convert::d3d_border_color(desc.border_color),
            MinLOD: desc.min_lod,
            MaxLOD: desc.max_lod,
        }
    }

    /// The SRV descriptor of one tracked view: the format comes from the
    /// depth pairing when the resource is typeless, the dimension from the
    /// resource tree with the view's window on top.
    pub(crate) fn srv_desc(&self, view: &ViewEntry) -> RhiResult<D3D12_SHADER_RESOURCE_VIEW_DESC> {
        let format = view.srv_format().ok_or_else(|| {
            RhiError::BackendError(format!(
                "the view format {:?} has no D3D12 SRV form",
                view.rhi_format()
            ))
        })?;
        srv_desc_for(view.window(), format)
    }

    /// The render-target descriptor one framebuffer attachment binds: one
    /// mip and one slice of the view — a render target writes one image;
    /// layered writes (geometry-shader fodder) have no caller in this scope
    /// and come back as a spoken refusal. Cube views make no render
    /// targets anywhere in D3D12.
    pub(crate) fn framebuffer_rtv_desc(
        view: &ViewEntry,
        attachment_mip: u32,
        attachment_layer: u32,
    ) -> RhiResult<D3D12_RENDER_TARGET_VIEW_DESC> {
        let format = view.target_format().ok_or_else(|| {
            RhiError::BackendError(format!(
                "the attachment format {:?} has no D3D12 render-target form",
                view.rhi_format()
            ))
        })?;
        rtv_desc_for(view.window(), format, attachment_mip, attachment_layer)
    }

    /// The depth-stencil descriptor one framebuffer attachment binds: the
    /// same one-mip-one-slice rule as the RTV sibling.
    pub(crate) fn framebuffer_dsv_desc(
        view: &ViewEntry,
        attachment_mip: u32,
        attachment_layer: u32,
    ) -> RhiResult<D3D12_DEPTH_STENCIL_VIEW_DESC> {
        let format = view.target_format().ok_or_else(|| {
            RhiError::BackendError(format!(
                "the depth attachment format {:?} has no D3D12 form",
                view.rhi_format()
            ))
        })?;
        dsv_desc_for(view.window(), format, attachment_mip, attachment_layer)
    }

    /// The vertex-input elements from the VS input signature reflection: one
    /// element per location the shader reads, fed from the pipeline's input
    /// declaration. A shader that reads nothing (SV_VertexID only) carries
    /// an empty signature, and then no layout is set at all.
    ///
    /// The reflection goes through `D3DReflect` and the returned
    /// `ID3D11ShaderReflection`, not through `D3DGetInputSignatureBlob`:
    /// that blob is a finished DXBC container (36-byte header + the ISGN
    /// chunk with its string table), and casting its bytes to an
    /// array of descriptors fed raw container bytes to `Register` — the
    /// shader-map read ASCII (`"TECO"…`) where a location had to be. The
    /// reflection interface hands the parameters out one at a time, which
    /// is the only honest contract here.
    ///
    /// The reflector comes back with the elements on purpose: the semantic
    /// names of the elements are `PCSTR`s into its string table, and the
    /// pipeline creation reads them when it builds the PSO. A local
    /// reflector dropped at this function's end would free the strings
    /// before the PSO creation read them — the caller binds the returned
    /// reflector so it outlives `CreateGraphicsPipelineState`.
    pub(crate) fn vertex_input_elements(
        vs_code: &[u8],
        input: &crate::pipeline::graphics::VertexInputState,
    ) -> RhiResult<(
        Vec<D3D12_INPUT_ELEMENT_DESC>,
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
            // occupies register 0), and a system semantic is not a
            // vertex-buffer element.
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
                    "no D3D12 format for the vertex attribute at location {}",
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
            let instance = matches!(
                slot.input_rate,
                crate::pipeline::graphics::VertexInputRate::Instance
            );
            elements.push(D3D12_INPUT_ELEMENT_DESC {
                SemanticName: param.SemanticName,
                SemanticIndex: param.SemanticIndex,
                Format: format,
                InputSlot: attribute.binding,
                AlignedByteOffset: attribute.offset,
                InputSlotClass: if instance {
                    D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA
                } else {
                    D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA
                },
                InstanceDataStepRate: if instance { 1 } else { 0 },
            });
        }
        Ok((elements, Some(reflector)))
    }
}
