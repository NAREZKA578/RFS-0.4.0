//! Texture views, their SRV/RTV/UAV/DSV roles, and samplers.
//!
//! A view names a subresource window (`base_mip..+mip_levels`,
//! `base_layer..+layer_count`) and a shape to read it through. The descriptor
//! builders below are pure functions of that shape: they decide between the
//! plain, array, cube and multisample D3D11 forms, so the decisions are
//! testable without a device (see `view_forms_contract`).

use crate::backend::d3d11::convert;
use crate::error::{RhiError, RhiResult};
use crate::resource::{
    GpuResource, Sampler, SamplerDesc, Texture, TextureDesc, TextureView, TextureViewDesc,
    TextureViewType,
};
use crate::types::{TextureDimensions, TextureUsage};

use windows::Win32::Graphics::Direct3D::{
    D3D_SRV_DIMENSION_TEXTURE1D, D3D_SRV_DIMENSION_TEXTURE1DARRAY, D3D_SRV_DIMENSION_TEXTURE2D,
    D3D_SRV_DIMENSION_TEXTURE2DARRAY, D3D_SRV_DIMENSION_TEXTURE2DMS,
    D3D_SRV_DIMENSION_TEXTURE2DMSARRAY, D3D_SRV_DIMENSION_TEXTURE3D, D3D_SRV_DIMENSION_TEXTURECUBE,
    D3D_SRV_DIMENSION_TEXTURECUBEARRAY,
};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11DepthStencilView, ID3D11RenderTargetView, ID3D11Resource, ID3D11SamplerState,
    ID3D11ShaderResourceView, ID3D11UnorderedAccessView, D3D11_DEPTH_STENCIL_VIEW_DESC,
    D3D11_DSV_DIMENSION_TEXTURE1D, D3D11_DSV_DIMENSION_TEXTURE1DARRAY,
    D3D11_DSV_DIMENSION_TEXTURE2D, D3D11_DSV_DIMENSION_TEXTURE2DARRAY,
    D3D11_DSV_DIMENSION_TEXTURE2DMS, D3D11_DSV_DIMENSION_TEXTURE2DMSARRAY,
    D3D11_RENDER_TARGET_VIEW_DESC, D3D11_RTV_DIMENSION_TEXTURE1D,
    D3D11_RTV_DIMENSION_TEXTURE1DARRAY, D3D11_RTV_DIMENSION_TEXTURE2D,
    D3D11_RTV_DIMENSION_TEXTURE2DARRAY, D3D11_RTV_DIMENSION_TEXTURE2DMS,
    D3D11_RTV_DIMENSION_TEXTURE2DMSARRAY, D3D11_RTV_DIMENSION_TEXTURE3D, D3D11_SAMPLER_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEX1D_ARRAY_DSV, D3D11_TEX1D_ARRAY_RTV,
    D3D11_TEX1D_ARRAY_SRV, D3D11_TEX1D_ARRAY_UAV, D3D11_TEX1D_DSV, D3D11_TEX1D_RTV,
    D3D11_TEX1D_SRV, D3D11_TEX1D_UAV, D3D11_TEX2DMS_ARRAY_DSV, D3D11_TEX2DMS_ARRAY_RTV,
    D3D11_TEX2DMS_ARRAY_SRV, D3D11_TEX2DMS_DSV, D3D11_TEX2DMS_RTV, D3D11_TEX2DMS_SRV,
    D3D11_TEX2D_ARRAY_DSV, D3D11_TEX2D_ARRAY_RTV, D3D11_TEX2D_ARRAY_SRV, D3D11_TEX2D_ARRAY_UAV,
    D3D11_TEX2D_DSV, D3D11_TEX2D_RTV, D3D11_TEX2D_SRV, D3D11_TEX2D_UAV, D3D11_TEX3D_RTV,
    D3D11_TEX3D_SRV, D3D11_TEX3D_UAV, D3D11_TEXCUBE_ARRAY_SRV, D3D11_TEXCUBE_SRV,
    D3D11_UAV_DIMENSION_TEXTURE1D, D3D11_UAV_DIMENSION_TEXTURE1DARRAY,
    D3D11_UAV_DIMENSION_TEXTURE2D, D3D11_UAV_DIMENSION_TEXTURE2DARRAY,
    D3D11_UAV_DIMENSION_TEXTURE3D, D3D11_UNORDERED_ACCESS_VIEW_DESC,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;

use super::{D3D11Device, D3DObject, DxCom, ViewEntry, ViewShape, ViewWindow};

/// The view shape of the whole texture, for the roles a texture itself
/// carries.
fn whole_shape(texture: &TextureDesc) -> ViewShape {
    let view_type = match texture.dimensions {
        TextureDimensions::D1 => {
            if texture.array_layers > 1 {
                TextureViewType::D1Array
            } else {
                TextureViewType::D1
            }
        }
        TextureDimensions::D2 => {
            if texture.array_layers > 1 {
                TextureViewType::D2Array
            } else {
                TextureViewType::D2
            }
        }
        TextureDimensions::D3 => TextureViewType::D3,
        TextureDimensions::Cube => {
            if texture.array_layers > 6 {
                TextureViewType::CubeArray
            } else {
                TextureViewType::Cube
            }
        }
    };
    ViewShape {
        dimensions: texture.dimensions,
        view_type,
        depth: texture.depth,
        multisampled: texture.sample_count.as_count() > 1,
        base_mip: 0,
        mip_levels: texture.mip_levels,
        base_layer: 0,
        layer_count: texture.array_layers,
    }
}

impl ViewShape {
    /// The shape of the whole texture, for roles a texture itself carries.
    pub(crate) fn whole(texture: &TextureDesc) -> Self {
        whole_shape(texture)
    }
}

/// Resolve a view description against its texture: zero counts mean "the
/// rest" (the RHI convention `TextureViewDesc::validate` already names), and
/// the asked shape must read the resource tree it cuts into.
pub(crate) fn shape_from_view(
    texture: &TextureDesc,
    view: &TextureViewDesc,
) -> RhiResult<ViewShape> {
    let mip_levels = if view.mip_level_count == 0 {
        texture.mip_levels - view.base_mip_level
    } else {
        view.mip_level_count
    };
    let layer_count = if view.array_layer_count == 0 {
        texture.array_layers - view.base_array_layer
    } else {
        view.array_layer_count
    };
    if view.base_mip_level >= texture.mip_levels
        || mip_levels == 0
        || view.base_mip_level + mip_levels > texture.mip_levels
    {
        return Err(RhiError::BackendError(format!(
            "the view mip window {}..{} does not fit the resource's {} mip levels",
            view.base_mip_level,
            view.base_mip_level + mip_levels,
            texture.mip_levels
        )));
    }
    if view.base_array_layer >= texture.array_layers
        || layer_count == 0
        || view.base_array_layer + layer_count > texture.array_layers
    {
        return Err(RhiError::BackendError(format!(
            "the view layer window {}..{} does not fit the resource's {} array layers",
            view.base_array_layer,
            view.base_array_layer + layer_count,
            texture.array_layers
        )));
    }
    let wants_d1 = matches!(
        view.view_type,
        TextureViewType::D1 | TextureViewType::D1Array
    );
    let has_d1 = matches!(texture.dimensions, TextureDimensions::D1);
    if wants_d1 != has_d1 {
        return Err(RhiError::BackendError(format!(
            "a {:?} view reads a D1 tree; the resource is {:?}",
            view.view_type, texture.dimensions
        )));
    }
    let wants_d2 = matches!(
        view.view_type,
        TextureViewType::D2
            | TextureViewType::D2Array
            | TextureViewType::Cube
            | TextureViewType::CubeArray
    );
    let has_d2 = matches!(
        texture.dimensions,
        TextureDimensions::D2 | TextureDimensions::Cube
    );
    if wants_d2 != has_d2 {
        return Err(RhiError::BackendError(format!(
            "a {:?} view reads a D2 tree; the resource is {:?}",
            view.view_type, texture.dimensions
        )));
    }
    let wants_d3 = matches!(view.view_type, TextureViewType::D3);
    let has_d3 = matches!(texture.dimensions, TextureDimensions::D3);
    if wants_d3 != has_d3 {
        return Err(RhiError::BackendError(format!(
            "a {:?} view reads a D3 tree; the resource is {:?}",
            view.view_type, texture.dimensions
        )));
    }
    // A cube view reads whole six-face groups; a plain cube reads exactly one.
    if view.view_type == TextureViewType::Cube && layer_count != 6 {
        return Err(RhiError::BackendError(format!(
            "a cube view reads six faces; the asked window of {layer_count} layers is not one"
        )));
    }
    if view.view_type == TextureViewType::CubeArray && !layer_count.is_multiple_of(6) {
        return Err(RhiError::BackendError(format!(
            "a cube-array view reads whole six-face groups; the asked window of \
             {layer_count} layers is not one"
        )));
    }
    let multisampled = texture.sample_count.as_count() > 1;
    if multisampled && (view.base_mip_level != 0 || mip_levels != 1) {
        return Err(RhiError::BackendError(
            "a multisampled resource carries one mip level; its views read that one level".into(),
        ));
    }
    Ok(ViewShape {
        dimensions: texture.dimensions,
        view_type: view.view_type,
        depth: texture.depth,
        multisampled,
        base_mip: view.base_mip_level,
        mip_levels,
        base_layer: view.base_array_layer,
        layer_count,
    })
}

/// `true` when a descriptor for this shape must use an `*_ARRAY` form: the
/// window spans more than one slice or starts past the first one. A single
/// slice at index 0 reads identically through the plain form.
fn needs_array(shape: &ViewShape) -> bool {
    shape.layer_count > 1 || shape.base_layer != 0
}

pub(crate) fn srv_desc(
    shape: &ViewShape,
    format: DXGI_FORMAT,
) -> RhiResult<D3D11_SHADER_RESOURCE_VIEW_DESC> {
    let (dimension, anonymous) = if shape.multisampled {
        if needs_array(shape) {
            (
                D3D_SRV_DIMENSION_TEXTURE2DMSARRAY,
                windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DMSArray: D3D11_TEX2DMS_ARRAY_SRV {
                        FirstArraySlice: shape.base_layer,
                        ArraySize: shape.layer_count,
                    },
                },
            )
        } else {
            (
                D3D_SRV_DIMENSION_TEXTURE2DMS,
                windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DMS: D3D11_TEX2DMS_SRV {
                        UnusedField_NothingToDefine: 0,
                    },
                },
            )
        }
    } else {
        match shape.dimensions {
            TextureDimensions::D1 => {
                if needs_array(shape) {
                    (
                        D3D_SRV_DIMENSION_TEXTURE1DARRAY,
                        windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture1DArray: D3D11_TEX1D_ARRAY_SRV {
                                MostDetailedMip: shape.base_mip,
                                MipLevels: shape.mip_levels,
                                FirstArraySlice: shape.base_layer,
                                ArraySize: shape.layer_count,
                            },
                        },
                    )
                } else {
                    (
                        D3D_SRV_DIMENSION_TEXTURE1D,
                        windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                            Texture1D: D3D11_TEX1D_SRV {
                                MostDetailedMip: shape.base_mip,
                                MipLevels: shape.mip_levels,
                            },
                        },
                    )
                }
            }
            TextureDimensions::D3 => (
                D3D_SRV_DIMENSION_TEXTURE3D,
                windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture3D: D3D11_TEX3D_SRV {
                        MostDetailedMip: shape.base_mip,
                        MipLevels: shape.mip_levels,
                    },
                },
            ),
            TextureDimensions::D2 | TextureDimensions::Cube => match shape.view_type {
                TextureViewType::Cube => {
                    if shape.base_layer == 0 && shape.layer_count == 6 {
                        (
                            D3D_SRV_DIMENSION_TEXTURECUBE,
                            windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                                TextureCube: D3D11_TEXCUBE_SRV {
                                    MostDetailedMip: shape.base_mip,
                                    MipLevels: shape.mip_levels,
                                },
                            },
                        )
                    } else {
                        cube_array_srv(shape)?
                    }
                }
                TextureViewType::CubeArray => cube_array_srv(shape)?,
                _ => {
                    if needs_array(shape) {
                        (
                            D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                            windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                                    MostDetailedMip: shape.base_mip,
                                    MipLevels: shape.mip_levels,
                                    FirstArraySlice: shape.base_layer,
                                    ArraySize: shape.layer_count,
                                },
                            },
                        )
                    } else {
                        (
                            D3D_SRV_DIMENSION_TEXTURE2D,
                            windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                                Texture2D: D3D11_TEX2D_SRV {
                                    MostDetailedMip: shape.base_mip,
                                    MipLevels: shape.mip_levels,
                                },
                            },
                        )
                    }
                }
            },
        }
    };
    Ok(D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Anonymous: anonymous,
    })
}

fn cube_array_srv(
    shape: &ViewShape,
) -> RhiResult<(
    windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION,
    windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0,
)> {
    if !shape.layer_count.is_multiple_of(6) {
        return Err(RhiError::BackendError(format!(
            "a cube-array SRV reads whole cubes; {} layers is not a multiple of six",
            shape.layer_count
        )));
    }
    Ok((
        D3D_SRV_DIMENSION_TEXTURECUBEARRAY,
        windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            TextureCubeArray: D3D11_TEXCUBE_ARRAY_SRV {
                MostDetailedMip: shape.base_mip,
                MipLevels: shape.mip_levels,
                First2DArrayFace: shape.base_layer,
                NumCubes: shape.layer_count / 6,
            },
        },
    ))
}

/// The layer/slice a render-target descriptor writes: one mip and one array
/// slice (or one depth slice for 3D), named relative to the view window.
fn attachment_window(
    shape: &ViewShape,
    attachment_mip: u32,
    attachment_layer: u32,
) -> RhiResult<(u32, u32)> {
    if attachment_mip >= shape.mip_levels {
        return Err(RhiError::BackendError(format!(
            "attachment mip {} is outside the view's {} mips",
            attachment_mip, shape.mip_levels
        )));
    }
    // A 3D attachment names a depth slice, not an array layer: the window's
    // layer count is the array size (always one for a volume).
    let is_3d = shape.dimensions == TextureDimensions::D3 && !shape.multisampled;
    if !is_3d && attachment_layer >= shape.layer_count {
        return Err(RhiError::BackendError(format!(
            "attachment layer {} is outside the view's {} layers",
            attachment_layer, shape.layer_count
        )));
    }
    Ok((
        shape.base_mip + attachment_mip,
        shape.base_layer + attachment_layer,
    ))
}

pub(crate) fn rtv_desc(
    shape: &ViewShape,
    format: DXGI_FORMAT,
    attachment_mip: u32,
    attachment_layer: u32,
) -> RhiResult<D3D11_RENDER_TARGET_VIEW_DESC> {
    let (mip, layer) = attachment_window(shape, attachment_mip, attachment_layer)?;
    let (dimension, anonymous) = if shape.multisampled {
        if needs_array(shape) || layer != 0 {
            (
                D3D11_RTV_DIMENSION_TEXTURE2DMSARRAY,
                windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2DMSArray: D3D11_TEX2DMS_ARRAY_RTV {
                        FirstArraySlice: layer,
                        ArraySize: 1,
                    },
                },
            )
        } else {
            (
                D3D11_RTV_DIMENSION_TEXTURE2DMS,
                windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                    Texture2DMS: D3D11_TEX2DMS_RTV {
                        UnusedField_NothingToDefine: 0,
                    },
                },
            )
        }
    } else {
        match shape.dimensions {
            TextureDimensions::D1 => {
                if needs_array(shape) || layer != 0 {
                    (
                        D3D11_RTV_DIMENSION_TEXTURE1DARRAY,
                        windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                            Texture1DArray: D3D11_TEX1D_ARRAY_RTV {
                                MipSlice: mip,
                                FirstArraySlice: layer,
                                ArraySize: 1,
                            },
                        },
                    )
                } else {
                    (
                        D3D11_RTV_DIMENSION_TEXTURE1D,
                        windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                            Texture1D: D3D11_TEX1D_RTV { MipSlice: mip },
                        },
                    )
                }
            }
            TextureDimensions::D3 => (
                D3D11_RTV_DIMENSION_TEXTURE3D,
                windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                    Texture3D: D3D11_TEX3D_RTV {
                        MipSlice: mip,
                        FirstWSlice: layer,
                        WSize: 1,
                    },
                },
            ),
            TextureDimensions::D2 | TextureDimensions::Cube => {
                if needs_array(shape) || layer != 0 {
                    (
                        D3D11_RTV_DIMENSION_TEXTURE2DARRAY,
                        windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                            Texture2DArray: D3D11_TEX2D_ARRAY_RTV {
                                MipSlice: mip,
                                FirstArraySlice: layer,
                                ArraySize: 1,
                            },
                        },
                    )
                } else {
                    (
                        D3D11_RTV_DIMENSION_TEXTURE2D,
                        windows::Win32::Graphics::Direct3D11::D3D11_RENDER_TARGET_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_RTV { MipSlice: mip },
                        },
                    )
                }
            }
        }
    };
    Ok(D3D11_RENDER_TARGET_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Anonymous: anonymous,
    })
}

pub(crate) fn dsv_desc(
    shape: &ViewShape,
    format: DXGI_FORMAT,
    attachment_mip: u32,
    attachment_layer: u32,
) -> RhiResult<D3D11_DEPTH_STENCIL_VIEW_DESC> {
    let (mip, layer) = attachment_window(shape, attachment_mip, attachment_layer)?;
    if shape.dimensions == TextureDimensions::D3 {
        return Err(RhiError::NotSupported(
            "D3D11 has no depth-stencil view for a 3D texture".into(),
        ));
    }
    let (dimension, anonymous) = if shape.multisampled {
        if needs_array(shape) || layer != 0 {
            (
                D3D11_DSV_DIMENSION_TEXTURE2DMSARRAY,
                windows::Win32::Graphics::Direct3D11::D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DMSArray: D3D11_TEX2DMS_ARRAY_DSV {
                        FirstArraySlice: layer,
                        ArraySize: 1,
                    },
                },
            )
        } else {
            (
                D3D11_DSV_DIMENSION_TEXTURE2DMS,
                windows::Win32::Graphics::Direct3D11::D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture2DMS: D3D11_TEX2DMS_DSV {
                        UnusedField_NothingToDefine: 0,
                    },
                },
            )
        }
    } else if shape.dimensions == TextureDimensions::D1 {
        if needs_array(shape) || layer != 0 {
            (
                D3D11_DSV_DIMENSION_TEXTURE1DARRAY,
                windows::Win32::Graphics::Direct3D11::D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture1DArray: D3D11_TEX1D_ARRAY_DSV {
                        MipSlice: mip,
                        FirstArraySlice: layer,
                        ArraySize: 1,
                    },
                },
            )
        } else {
            (
                D3D11_DSV_DIMENSION_TEXTURE1D,
                windows::Win32::Graphics::Direct3D11::D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                    Texture1D: D3D11_TEX1D_DSV { MipSlice: mip },
                },
            )
        }
    } else if needs_array(shape) || layer != 0 {
        (
            D3D11_DSV_DIMENSION_TEXTURE2DARRAY,
            windows::Win32::Graphics::Direct3D11::D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2DArray: D3D11_TEX2D_ARRAY_DSV {
                    MipSlice: mip,
                    FirstArraySlice: layer,
                    ArraySize: 1,
                },
            },
        )
    } else {
        (
            D3D11_DSV_DIMENSION_TEXTURE2D,
            windows::Win32::Graphics::Direct3D11::D3D11_DEPTH_STENCIL_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_DSV { MipSlice: mip },
            },
        )
    };
    Ok(D3D11_DEPTH_STENCIL_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Flags: 0,
        Anonymous: anonymous,
    })
}

pub(crate) fn uav_desc(
    shape: &ViewShape,
    format: DXGI_FORMAT,
) -> RhiResult<D3D11_UNORDERED_ACCESS_VIEW_DESC> {
    if shape.multisampled {
        return Err(RhiError::NotSupported(
            "D3D11 has no unordered-access view for a multisampled texture".into(),
        ));
    }
    let (dimension, anonymous) = match shape.dimensions {
        TextureDimensions::D1 => {
            if needs_array(shape) {
                (
                    D3D11_UAV_DIMENSION_TEXTURE1DARRAY,
                    windows::Win32::Graphics::Direct3D11::D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture1DArray: D3D11_TEX1D_ARRAY_UAV {
                            MipSlice: shape.base_mip,
                            FirstArraySlice: shape.base_layer,
                            ArraySize: shape.layer_count,
                        },
                    },
                )
            } else {
                (
                    D3D11_UAV_DIMENSION_TEXTURE1D,
                    windows::Win32::Graphics::Direct3D11::D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture1D: D3D11_TEX1D_UAV {
                            MipSlice: shape.base_mip,
                        },
                    },
                )
            }
        }
        TextureDimensions::D3 => (
            D3D11_UAV_DIMENSION_TEXTURE3D,
            windows::Win32::Graphics::Direct3D11::D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture3D: D3D11_TEX3D_UAV {
                    MipSlice: shape.base_mip,
                    FirstWSlice: 0,
                    WSize: (shape.depth >> shape.base_mip.min(31)).max(1),
                },
            },
        ),
        // A cube has no UAV dimension of its own; its faces are a 2D array.
        TextureDimensions::D2 | TextureDimensions::Cube => {
            if needs_array(shape) {
                (
                    D3D11_UAV_DIMENSION_TEXTURE2DARRAY,
                    windows::Win32::Graphics::Direct3D11::D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2DArray: D3D11_TEX2D_ARRAY_UAV {
                            MipSlice: shape.base_mip,
                            FirstArraySlice: shape.base_layer,
                            ArraySize: shape.layer_count,
                        },
                    },
                )
            } else {
                (
                    D3D11_UAV_DIMENSION_TEXTURE2D,
                    windows::Win32::Graphics::Direct3D11::D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_UAV {
                            MipSlice: shape.base_mip,
                        },
                    },
                )
            }
        }
    };
    Ok(D3D11_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: dimension,
        Anonymous: anonymous,
    })
}

impl D3D11Device {
    /// The view roles one shape can serve, from the texture's usage bits.
    fn create_roles_for_shape(
        &self,
        window: ViewWindow,
        typed: DXGI_FORMAT,
        base: DXGI_FORMAT,
    ) -> RhiResult<ViewEntry> {
        let texture = &window.texture;
        let shape = &window.shape;
        let mut srv: Option<DxCom<ID3D11ShaderResourceView>> = None;
        let mut rtv: Option<DxCom<ID3D11RenderTargetView>> = None;
        let mut uav: Option<DxCom<ID3D11UnorderedAccessView>> = None;
        let mut dsv: Option<DxCom<ID3D11DepthStencilView>> = None;

        if texture
            .usage
            .intersects(TextureUsage::SAMPLED | TextureUsage::STORAGE)
        {
            let view_format = if texture.format.is_depth() {
                convert::depth_srv_format(texture.format).ok_or_else(|| {
                    RhiError::TextureCreationError(format!(
                        "D3D11 has no shader-read format for {:?}",
                        texture.format
                    ))
                })?
            } else {
                base
            };
            let desc = srv_desc(shape, view_format)?;
            let mut out: Option<ID3D11ShaderResourceView> = None;
            unsafe {
                self.device.0.CreateShaderResourceView(
                    &window.resource.0,
                    Some(&desc),
                    Some(&mut out),
                )
            }
            .map_err(|e| RhiError::TextureCreationError(format!("CreateSRV: {e}")))?;
            srv = Some(DxCom(out.ok_or_else(|| {
                RhiError::TextureCreationError("CreateSRV returned no view".into())
            })?));
        }

        if texture.usage.contains(TextureUsage::COLOR_ATTACHMENT) {
            let desc = rtv_desc(shape, base, 0, 0)?;
            let mut out: Option<ID3D11RenderTargetView> = None;
            unsafe {
                self.device.0.CreateRenderTargetView(
                    &window.resource.0,
                    Some(&desc),
                    Some(&mut out),
                )
            }
            .map_err(|e| RhiError::TextureCreationError(format!("CreateRTV: {e}")))?;
            rtv = Some(DxCom(out.ok_or_else(|| {
                RhiError::TextureCreationError("CreateRTV returned no view".into())
            })?));
        }

        if texture
            .usage
            .contains(TextureUsage::DEPTH_STENCIL_ATTACHMENT)
        {
            let desc = dsv_desc(shape, typed, 0, 0)?;
            let mut out: Option<ID3D11DepthStencilView> = None;
            unsafe {
                self.device.0.CreateDepthStencilView(
                    &window.resource.0,
                    Some(&desc),
                    Some(&mut out),
                )
            }
            .map_err(|e| RhiError::TextureCreationError(format!("CreateDSV: {e}")))?;
            dsv = Some(DxCom(out.ok_or_else(|| {
                RhiError::TextureCreationError("CreateDSV returned no view".into())
            })?));
        }

        if texture.usage.contains(TextureUsage::STORAGE) {
            let desc = uav_desc(shape, base)?;
            let mut out: Option<ID3D11UnorderedAccessView> = None;
            unsafe {
                self.device.0.CreateUnorderedAccessView(
                    &window.resource.0,
                    Some(&desc),
                    Some(&mut out),
                )
            }
            .map_err(|e| RhiError::TextureCreationError(format!("CreateUAV: {e}")))?;
            uav = Some(DxCom(out.ok_or_else(|| {
                RhiError::TextureCreationError("CreateUAV returned no view".into())
            })?));
        }

        Ok(ViewEntry {
            srv,
            rtv,
            uav,
            dsv,
            window,
        })
    }

    pub(super) fn create_view_roles(
        &self,
        resource: &ID3D11Resource,
        texture: &TextureDesc,
        typed: DXGI_FORMAT,
        base: DXGI_FORMAT,
    ) -> RhiResult<ViewEntry> {
        let shape = whole_shape(texture);
        self.create_roles_for_shape(
            ViewWindow {
                resource: DxCom(resource.clone()),
                texture: texture.clone(),
                shape,
            },
            typed,
            base,
        )
    }
}

impl D3D11Device {
    pub(super) fn create_texture_view(
        &self,
        texture: &Texture,
        desc: &TextureViewDesc,
    ) -> RhiResult<TextureView> {
        let gpu = texture
            .backend()
            .ok_or_else(|| RhiError::BackendError("the texture has no GPU backing".into()))?;
        desc.validate(texture)?;
        let (resource, texture_desc) = self.with_object(gpu.handle, "texture", |object| {
            let D3DObject::Texture(entry) = object else {
                return Err(RhiError::InternalError(
                    "a texture handle lost its kind".into(),
                ));
            };
            Ok((entry.resource.clone(), entry.desc.clone()))
        })?;
        if let Some(format) = desc.format {
            if format != texture_desc.format {
                return Err(RhiError::NotSupported(format!(
                    "a D3D11 view cannot recast {:?} into {:?}; D3D11 views keep the \
                     type their resource was created with",
                    texture_desc.format, format
                )));
            }
        }
        let shape = shape_from_view(&texture_desc, desc)?;
        let typed = convert::dxgi_format(texture_desc.format).ok_or_else(|| {
            RhiError::TextureCreationError(format!(
                "D3D11 has no mapping for format {:?}",
                texture_desc.format
            ))
        })?;
        let base = convert::resource_format(texture_desc.format).ok_or_else(|| {
            RhiError::TextureCreationError(format!(
                "D3D11 has no creatable format for {:?}",
                texture_desc.format
            ))
        })?;
        let roles = self.create_roles_for_shape(
            ViewWindow {
                resource,
                texture: texture_desc,
                shape,
            },
            typed,
            base,
        )?;
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .map
            .insert(handle, D3DObject::View(roles));
        let mut out = TextureView::from_parts(texture.clone(), desc.clone());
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

    pub(super) fn create_sampler(&self, desc: &SamplerDesc) -> RhiResult<Sampler> {
        if desc.unnormalized_coordinates {
            return Err(RhiError::NotSupported(
                "D3D11 sampler coordinates are always normalized".into(),
            ));
        }
        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: if desc.compare_enable {
                convert::d3d_comparison_filter(desc.min_filter, desc.mag_filter, desc.mipmap_mode)
            } else {
                convert::d3d_filter(desc.min_filter, desc.mag_filter, desc.mipmap_mode)
            },
            AddressU: convert::d3d_address_mode(desc.address_mode_u),
            AddressV: convert::d3d_address_mode(desc.address_mode_v),
            AddressW: convert::d3d_address_mode(desc.address_mode_w),
            MipLODBias: desc.mip_lod_bias,
            MaxAnisotropy: desc.max_anisotropy as u32,
            ComparisonFunc: convert::d3d_compare_func(desc.compare_op),
            BorderColor: convert::d3d_border_color(desc.border_color),
            MinLOD: desc.min_lod,
            MaxLOD: desc.max_lod,
        };
        let mut out: Option<ID3D11SamplerState> = None;
        unsafe {
            self.device
                .0
                .CreateSamplerState(&sampler_desc, Some(&mut out))
        }
        .map_err(|e| RhiError::TextureCreationError(format!("CreateSamplerState: {e}")))?;
        let sampler = out.ok_or_else(|| {
            RhiError::TextureCreationError("CreateSamplerState returned no state".into())
        })?;
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .map
            .insert(handle, D3DObject::Sampler(DxCom(sampler)));
        let mut out_sampler = Sampler::from_desc(desc.clone());
        out_sampler.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(out_sampler)
    }
}
