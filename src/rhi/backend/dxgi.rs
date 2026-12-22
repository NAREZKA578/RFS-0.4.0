//! Shared DXGI conversions for the D3D11 and D3D12 backends.
//!
//! Both backends speak `DXGI_FORMAT` and the same `D3D_PRIMITIVE_TOPOLOGY`
//! from `d3dcommon`; their conversion modules had grown independent copies of
//! the same tables, which is exactly how one backend silently drifts from the
//! other. The format map, the depth/typeless pairing, the row-pitch rule and
//! the small D3D-common mappings live here once and are re-exported from each
//! backend's `convert` module, so existing call paths keep their names.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::pipeline::graphics::PrimitiveTopology;
use crate::resource::BorderColor;
use crate::types::{Format, IndexType};
use windows::Win32::Graphics::Direct3D::{
    D3D_PRIMITIVE_TOPOLOGY, D3D_PRIMITIVE_TOPOLOGY_LINELIST, D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
    D3D_PRIMITIVE_TOPOLOGY_POINTLIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
    DXGI_FORMAT_BC1_UNORM, DXGI_FORMAT_BC1_UNORM_SRGB, DXGI_FORMAT_BC2_UNORM,
    DXGI_FORMAT_BC2_UNORM_SRGB, DXGI_FORMAT_BC3_UNORM, DXGI_FORMAT_BC3_UNORM_SRGB,
    DXGI_FORMAT_BC4_SNORM, DXGI_FORMAT_BC4_UNORM, DXGI_FORMAT_BC5_SNORM, DXGI_FORMAT_BC5_UNORM,
    DXGI_FORMAT_BC6H_SF16, DXGI_FORMAT_BC6H_UF16, DXGI_FORMAT_BC7_UNORM,
    DXGI_FORMAT_BC7_UNORM_SRGB, DXGI_FORMAT_D16_UNORM, DXGI_FORMAT_D24_UNORM_S8_UINT,
    DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R11G11B10_FLOAT,
    DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_UNORM, DXGI_FORMAT_R16G16_FLOAT,
    DXGI_FORMAT_R16G16_SINT, DXGI_FORMAT_R16G16_SNORM, DXGI_FORMAT_R16G16_UINT,
    DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_FLOAT, DXGI_FORMAT_R16_SINT, DXGI_FORMAT_R16_SNORM,
    DXGI_FORMAT_R16_TYPELESS, DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16_UNORM,
    DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R24_UNORM_X8_TYPELESS, DXGI_FORMAT_R32G32B32A32_FLOAT,
    DXGI_FORMAT_R32G32B32A32_SINT, DXGI_FORMAT_R32G32B32A32_UINT, DXGI_FORMAT_R32G32B32_FLOAT,
    DXGI_FORMAT_R32G32B32_SINT, DXGI_FORMAT_R32G32B32_UINT, DXGI_FORMAT_R32G32_FLOAT,
    DXGI_FORMAT_R32G32_SINT, DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G8X24_TYPELESS,
    DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, DXGI_FORMAT_R32_SINT,
    DXGI_FORMAT_R32_TYPELESS, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8B8A8_SINT,
    DXGI_FORMAT_R8G8B8A8_SNORM, DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R8G8_SINT, DXGI_FORMAT_R8G8_SNORM,
    DXGI_FORMAT_R8G8_UINT, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_SINT, DXGI_FORMAT_R8_SNORM,
    DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R8_UNORM, DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
};

/// RHI format to DXGI format.
///
/// `None` means neither D3D backend has a mapping for the format: pure
/// stencil (`S8_UINT`), the mobile-oriented ASTC/ETC2/EAC family, and
/// `B8G8R8A8_SNORM`/`B8G8R8A8_UINT`, which DXGI never defined.
pub fn dxgi_format(format: Format) -> Option<DXGI_FORMAT> {
    use Format::*;
    Some(match format {
        R8_UNORM => DXGI_FORMAT_R8_UNORM,
        R8_SNORM => DXGI_FORMAT_R8_SNORM,
        R8_UINT => DXGI_FORMAT_R8_UINT,
        R8_SINT => DXGI_FORMAT_R8_SINT,
        R16_UNORM => DXGI_FORMAT_R16_UNORM,
        R16_SNORM => DXGI_FORMAT_R16_SNORM,
        R16_UINT => DXGI_FORMAT_R16_UINT,
        R16_SINT => DXGI_FORMAT_R16_SINT,
        R16_SFLOAT => DXGI_FORMAT_R16_FLOAT,
        RG8_UNORM => DXGI_FORMAT_R8G8_UNORM,
        RG8_SNORM => DXGI_FORMAT_R8G8_SNORM,
        RG8_UINT => DXGI_FORMAT_R8G8_UINT,
        RG8_SINT => DXGI_FORMAT_R8G8_SINT,
        R32_UINT => DXGI_FORMAT_R32_UINT,
        R32_SINT => DXGI_FORMAT_R32_SINT,
        R32_SFLOAT => DXGI_FORMAT_R32_FLOAT,
        RG16_UNORM => DXGI_FORMAT_R16G16_UNORM,
        RG16_SNORM => DXGI_FORMAT_R16G16_SNORM,
        RG16_UINT => DXGI_FORMAT_R16G16_UINT,
        RG16_SINT => DXGI_FORMAT_R16G16_SINT,
        RG16_SFLOAT => DXGI_FORMAT_R16G16_FLOAT,
        RGBA16_UNORM => DXGI_FORMAT_R16G16B16A16_UNORM,
        RGBA16_SFLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        RGBA8_UNORM => DXGI_FORMAT_R8G8B8A8_UNORM,
        RGBA8_SNORM => DXGI_FORMAT_R8G8B8A8_SNORM,
        RGBA8_UINT => DXGI_FORMAT_R8G8B8A8_UINT,
        RGBA8_SINT => DXGI_FORMAT_R8G8B8A8_SINT,
        RGBA8_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
        B8G8R8A8_UNORM => DXGI_FORMAT_B8G8R8A8_UNORM,
        B8G8R8A8_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        R32G32_UINT => DXGI_FORMAT_R32G32_UINT,
        R32G32_SINT => DXGI_FORMAT_R32G32_SINT,
        R32G32_SFLOAT => DXGI_FORMAT_R32G32_FLOAT,
        R32G32B32_UINT => DXGI_FORMAT_R32G32B32_UINT,
        R32G32B32_SINT => DXGI_FORMAT_R32G32B32_SINT,
        R32G32B32_SFLOAT => DXGI_FORMAT_R32G32B32_FLOAT,
        RGBA32_UINT => DXGI_FORMAT_R32G32B32A32_UINT,
        RGBA32_SINT => DXGI_FORMAT_R32G32B32A32_SINT,
        RGBA32_SFLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
        // Neither backend has a stencil-only format; D24 without stencil maps
        // to the nearest legal equivalent, D24S8.
        D16_UNORM => DXGI_FORMAT_D16_UNORM,
        D24_UNORM => DXGI_FORMAT_D24_UNORM_S8_UINT,
        D32_SFLOAT => DXGI_FORMAT_D32_FLOAT,
        D24_UNORM_S8_UINT => DXGI_FORMAT_D24_UNORM_S8_UINT,
        D32_SFLOAT_S8_UINT => DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
        BC1_RGB_UNORM | BC1_RGBA_UNORM => DXGI_FORMAT_BC1_UNORM,
        BC1_RGB_SRGB | BC1_RGBA_SRGB => DXGI_FORMAT_BC1_UNORM_SRGB,
        BC2_UNORM => DXGI_FORMAT_BC2_UNORM,
        BC2_SRGB => DXGI_FORMAT_BC2_UNORM_SRGB,
        BC3_UNORM => DXGI_FORMAT_BC3_UNORM,
        BC3_SRGB => DXGI_FORMAT_BC3_UNORM_SRGB,
        BC4_UNORM => DXGI_FORMAT_BC4_UNORM,
        BC4_SNORM => DXGI_FORMAT_BC4_SNORM,
        BC5_UNORM => DXGI_FORMAT_BC5_UNORM,
        BC5_SNORM => DXGI_FORMAT_BC5_SNORM,
        BC6H_UFLOAT => DXGI_FORMAT_BC6H_UF16,
        BC6H_SFLOAT => DXGI_FORMAT_BC6H_SF16,
        BC7_UNORM => DXGI_FORMAT_BC7_UNORM,
        BC7_SRGB => DXGI_FORMAT_BC7_UNORM_SRGB,
        B10G11R11_UFLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
        E5B9G9R9_UFLOAT => DXGI_FORMAT_R9G9B9E5_SHAREDEXP,
        A8_UNORM => DXGI_FORMAT_A8_UNORM,
        _ => return None,
    })
}

/// The typeless base format every depth/stencil texture is created with.
///
/// A DSV and shader-read views attach to the same resource only when the
/// resource itself is typeless; the DSV and the SRV each carry the typed
/// format. `None` for formats with no typeless base: `S8_UINT`, the
/// applications-only format with no created resource.
pub const fn typeless_base(format: Format) -> Option<DXGI_FORMAT> {
    match format {
        Format::D16_UNORM => Some(DXGI_FORMAT_R16_TYPELESS),
        Format::D24_UNORM | Format::D24_UNORM_S8_UINT => Some(DXGI_FORMAT_R24G8_TYPELESS),
        Format::D32_SFLOAT => Some(DXGI_FORMAT_R32_TYPELESS),
        Format::D32_SFLOAT_S8_UINT => Some(DXGI_FORMAT_R32G8X24_TYPELESS),
        _ => None,
    }
}

/// How a shader reads a depth/stencil texture. Complementary to
/// [`typeless_base`]; the DSV carries the typed format instead.
pub const fn depth_srv_format(format: Format) -> Option<DXGI_FORMAT> {
    match format {
        Format::D16_UNORM => Some(DXGI_FORMAT_R16_UNORM),
        Format::D24_UNORM | Format::D24_UNORM_S8_UINT => Some(DXGI_FORMAT_R24_UNORM_X8_TYPELESS),
        Format::D32_SFLOAT => Some(DXGI_FORMAT_R32_FLOAT),
        Format::D32_SFLOAT_S8_UINT => Some(DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS),
        _ => None,
    }
}

/// Bytes one row of a `width`-wide image occupies, honouring block
/// compression the same way `pipeline::format_size` does.
pub fn row_pitch(format: Format, width: u32) -> u32 {
    match crate::pipeline::format_block(format) {
        Some(block) => width.div_ceil(block.width) * block.bytes,
        None => width * crate::pipeline::format_size(format),
    }
}

/// The primitive topology, as d3dcommon names it.
///
/// `None` for the triangle fan, which neither the D3D11 nor the D3D12 input
/// assembler generates; mapping it to the adjacent-line value by rank would be
/// silently wrong geometry.
pub fn d3d_topology(topology: PrimitiveTopology) -> Option<D3D_PRIMITIVE_TOPOLOGY> {
    use PrimitiveTopology::*;
    Some(match topology {
        PointList => D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
        LineList => D3D_PRIMITIVE_TOPOLOGY_LINELIST,
        LineStrip => D3D_PRIMITIVE_TOPOLOGY_LINESTRIP,
        TriangleList => D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST,
        TriangleStrip => D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
        TriangleFan => return None,
    })
}

/// The index type, as the `DXGI_FORMAT` both backends' `IASetIndexBuffer`
/// takes: D3D has no index-format enum of its own.
pub fn d3d_index_format(index_type: IndexType) -> DXGI_FORMAT {
    match index_type {
        IndexType::U16 => DXGI_FORMAT_R16_UINT,
        IndexType::U32 => DXGI_FORMAT_R32_UINT,
    }
}

/// The border colour, as the four floats a D3D sampler takes.
pub fn d3d_border_color(color: BorderColor) -> [f32; 4] {
    match color {
        BorderColor::FloatTransparentBlack => [0.0, 0.0, 0.0, 0.0],
        BorderColor::IntTransparentBlack => [0.0, 0.0, 0.0, 0.0],
        BorderColor::FloatOpaqueBlack => [0.0, 0.0, 0.0, 1.0],
        BorderColor::IntOpaqueBlack => [0.0, 0.0, 0.0, 1.0],
        BorderColor::FloatOpaqueWhite => [1.0, 1.0, 1.0, 1.0],
        BorderColor::IntOpaqueWhite => [1.0, 1.0, 1.0, 1.0],
    }
}
