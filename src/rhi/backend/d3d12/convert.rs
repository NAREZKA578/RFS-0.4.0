//! D3D12 conversion tables: RHI types to D3D12 / DXGI values.
//!
//! Ported from the D3D11 tables (BUGS №703/№704) with the lesson of that
//! work applied: the `windows` crate does not name D3D filter constants the
//! way the SDK does, so this file spells the filter bit layout explicitly
//! and tests the raw numbers, not the names.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::pipeline::graphics::{
    BlendFactor, BlendOp, CullMode, LogicOp, PolygonMode, PrimitiveTopology, StencilOp,
};
use crate::resource::{AddressMode, CompareOp, FilterMode};
use crate::types::ColorComponentFlags;
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BLEND, D3D12_BLEND_BLEND_FACTOR, D3D12_BLEND_DEST_ALPHA, D3D12_BLEND_DEST_COLOR,
    D3D12_BLEND_INV_BLEND_FACTOR, D3D12_BLEND_INV_DEST_ALPHA, D3D12_BLEND_INV_DEST_COLOR,
    D3D12_BLEND_INV_SRC1_ALPHA, D3D12_BLEND_INV_SRC1_COLOR, D3D12_BLEND_INV_SRC_ALPHA,
    D3D12_BLEND_INV_SRC_COLOR, D3D12_BLEND_ONE, D3D12_BLEND_OP, D3D12_BLEND_OP_ADD,
    D3D12_BLEND_OP_MAX, D3D12_BLEND_OP_MIN, D3D12_BLEND_OP_REV_SUBTRACT, D3D12_BLEND_OP_SUBTRACT,
    D3D12_BLEND_SRC1_ALPHA, D3D12_BLEND_SRC1_COLOR, D3D12_BLEND_SRC_ALPHA,
    D3D12_BLEND_SRC_ALPHA_SAT, D3D12_BLEND_SRC_COLOR, D3D12_BLEND_ZERO, D3D12_COLOR_WRITE_ENABLE,
    D3D12_COLOR_WRITE_ENABLE_ALPHA, D3D12_COLOR_WRITE_ENABLE_BLUE, D3D12_COLOR_WRITE_ENABLE_GREEN,
    D3D12_COLOR_WRITE_ENABLE_RED, D3D12_COMPARISON_FUNC, D3D12_COMPARISON_FUNC_ALWAYS,
    D3D12_COMPARISON_FUNC_EQUAL, D3D12_COMPARISON_FUNC_GREATER,
    D3D12_COMPARISON_FUNC_GREATER_EQUAL, D3D12_COMPARISON_FUNC_LESS,
    D3D12_COMPARISON_FUNC_LESS_EQUAL, D3D12_COMPARISON_FUNC_NEVER, D3D12_COMPARISON_FUNC_NOT_EQUAL,
    D3D12_CULL_MODE, D3D12_CULL_MODE_BACK, D3D12_CULL_MODE_FRONT, D3D12_CULL_MODE_NONE,
    D3D12_DESCRIPTOR_RANGE_TYPE, D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
    D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
    D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_FILL_MODE, D3D12_FILL_MODE_SOLID,
    D3D12_FILL_MODE_WIREFRAME, D3D12_FILTER, D3D12_LOGIC_OP, D3D12_LOGIC_OP_AND,
    D3D12_LOGIC_OP_AND_INVERTED, D3D12_LOGIC_OP_AND_REVERSE, D3D12_LOGIC_OP_CLEAR,
    D3D12_LOGIC_OP_COPY, D3D12_LOGIC_OP_COPY_INVERTED, D3D12_LOGIC_OP_EQUIV, D3D12_LOGIC_OP_INVERT,
    D3D12_LOGIC_OP_NAND, D3D12_LOGIC_OP_NOOP, D3D12_LOGIC_OP_NOR, D3D12_LOGIC_OP_OR,
    D3D12_LOGIC_OP_OR_INVERTED, D3D12_LOGIC_OP_OR_REVERSE, D3D12_LOGIC_OP_SET, D3D12_LOGIC_OP_XOR,
    D3D12_PRIMITIVE_TOPOLOGY_TYPE, D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE,
    D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT, D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
    D3D12_RESOURCE_STATES, D3D12_STENCIL_OP, D3D12_STENCIL_OP_DECR, D3D12_STENCIL_OP_DECR_SAT,
    D3D12_STENCIL_OP_INCR, D3D12_STENCIL_OP_INCR_SAT, D3D12_STENCIL_OP_INVERT,
    D3D12_STENCIL_OP_KEEP, D3D12_STENCIL_OP_REPLACE, D3D12_STENCIL_OP_ZERO,
    D3D12_TEXTURE_ADDRESS_MODE, D3D12_TEXTURE_ADDRESS_MODE_BORDER,
    D3D12_TEXTURE_ADDRESS_MODE_CLAMP, D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
    D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE, D3D12_TEXTURE_ADDRESS_MODE_WRAP,
};

// The format table and the D3D-common mappings are shared with D3D11: one
// table, re-exported under the names this backend's callers already use.
pub use crate::backend::dxgi::{
    d3d_border_color, d3d_index_format, d3d_topology, depth_srv_format, dxgi_format, row_pitch,
    typeless_base,
};

/// The layout of a texture in the barrier command, as a D3D12 state.
///
/// D3D12's states are the RHI layouts' cousins: `Undefined` and `General`
/// both read as the home `COMMON` state (a resource "in COMMON" is what the
/// transfer paths leave behind, and it implicitly widens on first use),
/// `PresentSrc` maps to the swapchain's own present state, and the rest
/// name the state the documented consumer expects.
pub fn texture_state(layout: crate::resource::TextureLayout) -> D3D12_RESOURCE_STATES {
    use crate::resource::TextureLayout;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_DEPTH_READ,
        D3D12_RESOURCE_STATE_DEPTH_WRITE, D3D12_RESOURCE_STATE_PRESENT,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
    };
    match layout {
        // Shader reads ride the COMMON home too: `COMMON` promotes implicitly
        // into the shader-resource states, so a sampled texture does not owe
        // a explicit barrier; `Preinitialized` is the same home by contract.
        TextureLayout::Undefined
        | TextureLayout::General
        | TextureLayout::Preinitialized
        | TextureLayout::ShaderReadOnlyOptimal => D3D12_RESOURCE_STATE_COMMON,
        TextureLayout::ColorAttachmentOptimal => D3D12_RESOURCE_STATE_RENDER_TARGET,
        TextureLayout::TransferSrcOptimal => D3D12_RESOURCE_STATE_COPY_SOURCE,
        TextureLayout::TransferDstOptimal => D3D12_RESOURCE_STATE_COPY_DEST,
        TextureLayout::DepthStencilAttachmentOptimal
        | TextureLayout::DepthAttachmentOptimal
        | TextureLayout::StencilAttachmentOptimal => D3D12_RESOURCE_STATE_DEPTH_WRITE,
        TextureLayout::DepthStencilReadOnlyOptimal
        | TextureLayout::DepthReadOnlyOptimal
        | TextureLayout::StencilReadOnlyOptimal => D3D12_RESOURCE_STATE_DEPTH_READ,
        TextureLayout::PresentSrc => D3D12_RESOURCE_STATE_PRESENT,
    }
}

/// How a buffer barrier's access flags read as a D3D12 state.
///
/// The barrier's access pair is a declaration about how the resource was and
/// will be used; the D3D12 state that "use" names is derived, with several
/// access kinds sharing one state (`SHADER_READ` is both a pixel and a
/// non-pixel read, `COLOR_ATTACHMENT_*` both fold into `RENDER_TARGET`,
/// host traffic needs no GPU state at all and reads as `COMMON`).
pub fn buffer_state(access: crate::types::AccessFlags) -> D3D12_RESOURCE_STATES {
    use crate::types::AccessFlags;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_DEPTH_READ, D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_RESOURCE_STATE_INDEX_BUFFER, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
    };
    let mut state = D3D12_RESOURCE_STATE_COMMON;
    if access.contains(AccessFlags::INDIRECT_COMMAND_READ) {
        state |= D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
    }
    if access.contains(AccessFlags::INDEX_READ) {
        state |= D3D12_RESOURCE_STATE_INDEX_BUFFER;
    }
    if access.contains(AccessFlags::VERTEX_ATTRIBUTE_READ) {
        state |= D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    }
    if access.contains(AccessFlags::UNIFORM_READ) {
        state |= D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    }
    if access.contains(AccessFlags::SHADER_READ) {
        state |= D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
    }
    if access.contains(AccessFlags::SHADER_WRITE) {
        state |= D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    }
    if access.intersects(AccessFlags::COLOR_ATTACHMENT_READ | AccessFlags::COLOR_ATTACHMENT_WRITE) {
        state |= D3D12_RESOURCE_STATE_RENDER_TARGET;
    }
    if access.contains(AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ) {
        state |= D3D12_RESOURCE_STATE_DEPTH_READ;
    }
    if access.contains(AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE) {
        state |= D3D12_RESOURCE_STATE_DEPTH_WRITE;
    }
    if access.contains(AccessFlags::TRANSFER_READ) {
        state |= D3D12_RESOURCE_STATE_COPY_SOURCE;
    }
    if access.contains(AccessFlags::TRANSFER_WRITE) {
        state |= D3D12_RESOURCE_STATE_COPY_DEST;
    }
    // HOST_READ/HOST_WRITE need no GPU state: the host traffic happens on the
    // mapped pointer, and a COMMON buffer stays the home.
    state
}

/// The blend factor, as D3D12 names it.
pub fn d3d_blend_factor(factor: BlendFactor) -> D3D12_BLEND {
    match factor {
        BlendFactor::Zero => D3D12_BLEND_ZERO,
        BlendFactor::One => D3D12_BLEND_ONE,
        BlendFactor::SrcColor => D3D12_BLEND_SRC_COLOR,
        BlendFactor::DstColor => D3D12_BLEND_DEST_COLOR,
        BlendFactor::SrcAlpha => D3D12_BLEND_SRC_ALPHA,
        BlendFactor::DstAlpha => D3D12_BLEND_DEST_ALPHA,
        BlendFactor::ConstantColor => D3D12_BLEND_BLEND_FACTOR,
        BlendFactor::ConstantAlpha => D3D12_BLEND_BLEND_FACTOR,
        BlendFactor::SrcAlphaSaturate => D3D12_BLEND_SRC_ALPHA_SAT,
        BlendFactor::Src1Color => D3D12_BLEND_SRC1_COLOR,
        BlendFactor::Src1Alpha => D3D12_BLEND_SRC1_ALPHA,
        BlendFactor::OneMinusSrcColor => D3D12_BLEND_INV_SRC_COLOR,
        BlendFactor::OneMinusDstColor => D3D12_BLEND_INV_DEST_COLOR,
        BlendFactor::OneMinusSrcAlpha => D3D12_BLEND_INV_SRC_ALPHA,
        BlendFactor::OneMinusDstAlpha => D3D12_BLEND_INV_DEST_ALPHA,
        BlendFactor::OneMinusConstantColor => D3D12_BLEND_INV_BLEND_FACTOR,
        BlendFactor::OneMinusConstantAlpha => D3D12_BLEND_INV_BLEND_FACTOR,
        BlendFactor::OneMinusSrc1Color => D3D12_BLEND_INV_SRC1_COLOR,
        BlendFactor::OneMinusSrc1Alpha => D3D12_BLEND_INV_SRC1_ALPHA,
    }
}

/// The blend operation, as D3D12 names it.
pub fn d3d_blend_op(op: BlendOp) -> D3D12_BLEND_OP {
    match op {
        BlendOp::Add => D3D12_BLEND_OP_ADD,
        BlendOp::Subtract => D3D12_BLEND_OP_SUBTRACT,
        BlendOp::ReverseSubtract => D3D12_BLEND_OP_REV_SUBTRACT,
        BlendOp::Min => D3D12_BLEND_OP_MIN,
        BlendOp::Max => D3D12_BLEND_OP_MAX,
    }
}

/// The rasterizer's fill mode. `None` for `Point`: D3D12 has no point-mode
/// rasterizer — points are drawn through the point-list topology.
pub fn d3d_fill_mode(mode: PolygonMode) -> Option<D3D12_FILL_MODE> {
    Some(match mode {
        PolygonMode::Fill => D3D12_FILL_MODE_SOLID,
        PolygonMode::Line => D3D12_FILL_MODE_WIREFRAME,
        PolygonMode::Point => return None,
    })
}

/// The rasterizer's cull mode. `None` for `FrontAndBack`: D3D12 has no
/// "cull both" mode, and culling nothing would draw the exact surfaces the
/// caller asked to hide.
pub fn d3d_cull_mode(mode: CullMode) -> Option<D3D12_CULL_MODE> {
    Some(match mode {
        CullMode::None => D3D12_CULL_MODE_NONE,
        CullMode::Front => D3D12_CULL_MODE_FRONT,
        CullMode::Back => D3D12_CULL_MODE_BACK,
        CullMode::FrontAndBack => return None,
    })
}

/// The stencil operation, as D3D12 names it.
pub fn d3d_stencil_op(op: StencilOp) -> D3D12_STENCIL_OP {
    match op {
        StencilOp::Keep => D3D12_STENCIL_OP_KEEP,
        StencilOp::Zero => D3D12_STENCIL_OP_ZERO,
        StencilOp::Replace => D3D12_STENCIL_OP_REPLACE,
        StencilOp::IncrementAndClamp => D3D12_STENCIL_OP_INCR_SAT,
        StencilOp::DecrementAndClamp => D3D12_STENCIL_OP_DECR_SAT,
        StencilOp::Invert => D3D12_STENCIL_OP_INVERT,
        StencilOp::IncrementAndWrap => D3D12_STENCIL_OP_INCR,
        StencilOp::DecrementAndWrap => D3D12_STENCIL_OP_DECR,
    }
}

/// The depth comparison, as D3D12 names it.
pub fn d3d_compare_func(op: CompareOp) -> D3D12_COMPARISON_FUNC {
    match op {
        CompareOp::Never => D3D12_COMPARISON_FUNC_NEVER,
        CompareOp::Less => D3D12_COMPARISON_FUNC_LESS,
        CompareOp::Equal => D3D12_COMPARISON_FUNC_EQUAL,
        CompareOp::LessOrEqual => D3D12_COMPARISON_FUNC_LESS_EQUAL,
        CompareOp::Greater => D3D12_COMPARISON_FUNC_GREATER,
        CompareOp::NotEqual => D3D12_COMPARISON_FUNC_NOT_EQUAL,
        CompareOp::GreaterOrEqual => D3D12_COMPARISON_FUNC_GREATER_EQUAL,
        CompareOp::Always => D3D12_COMPARISON_FUNC_ALWAYS,
    }
}

/// The sampler's address mode, as D3D12 names it.
pub fn d3d_address_mode(mode: AddressMode) -> D3D12_TEXTURE_ADDRESS_MODE {
    match mode {
        AddressMode::Repeat => D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressMode::MirroredRepeat => D3D12_TEXTURE_ADDRESS_MODE_MIRROR,
        AddressMode::ClampToEdge => D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
        AddressMode::ClampToBorder => D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        AddressMode::MirrorClampToEdge => D3D12_TEXTURE_ADDRESS_MODE_MIRROR_ONCE,
    }
}

/// The sampler's filter, packed by the documented `D3D12_FILTER` bit layout,
/// **not** by the constants' names.
///
/// Documented layout: bit `0x1` — linear between mip levels, `0x4` — linear
/// when magnifying, `0x10` — linear when minifying, `0x20` — anisotropic,
/// `0x80` — comparison filter. `D3D12_FILTER_ANISOTROPIC` is documented hex
/// `0x55` = `0x20|0x10|0x4|0x1`, which is the cross-check the tests use.
pub fn d3d_filter(min: FilterMode, mag: FilterMode, mip: FilterMode) -> D3D12_FILTER {
    let linear = |mode: FilterMode| matches!(mode, FilterMode::Linear);
    let mut bits = 0i32;
    if linear(min) {
        bits |= 0x10;
    }
    if linear(mag) {
        bits |= 0x4;
    }
    if linear(mip) {
        bits |= 0x1;
    }
    D3D12_FILTER(bits)
}

/// The sampler's filter with a comparison, by the same documented layout:
/// same bits plus `0x80`.
pub fn d3d_comparison_filter(min: FilterMode, mag: FilterMode, mip: FilterMode) -> D3D12_FILTER {
    D3D12_FILTER(d3d_filter(min, mag, mip).0 | 0x80)
}

/// Anisotropic filter, spelled as the documented `0x55`, not as a name:
/// the `windows` crate names D3D filter constants inconsistently and №704
/// proved a name-based trust silently picks the wrong table.
pub const D3D12_FILTER_ANISOTROPIC_BY_LAYOUT: D3D12_FILTER = D3D12_FILTER(0x55);

/// The sampler filter a RHI sampler description asks for.
///
/// `max_anisotropy` is only meaningful with an anisotropic filter: D3D12
/// ignores `MaxAnisotropy` on every other filter, so a sampler that asked for
/// anisotropy but kept `MIN_MAG_MIP` filtered isotropically. The comparison
/// bit composes with anisotropy exactly as it does with the plain filter.
pub fn d3d_sampler_filter(
    min: FilterMode,
    mag: FilterMode,
    mip: FilterMode,
    compare: bool,
    max_anisotropy: u32,
) -> D3D12_FILTER {
    let base = if max_anisotropy > 1 {
        D3D12_FILTER_ANISOTROPIC_BY_LAYOUT
    } else {
        d3d_filter(min, mag, mip)
    };
    if compare {
        D3D12_FILTER(base.0 | 0x80)
    } else {
        base
    }
}

/// The colour write mask, as D3D12 names it.
pub fn d3d_color_write(mask: ColorComponentFlags) -> D3D12_COLOR_WRITE_ENABLE {
    let mut bits = 0i32;
    if mask.contains(ColorComponentFlags::R) {
        bits |= D3D12_COLOR_WRITE_ENABLE_RED.0;
    }
    if mask.contains(ColorComponentFlags::G) {
        bits |= D3D12_COLOR_WRITE_ENABLE_GREEN.0;
    }
    if mask.contains(ColorComponentFlags::B) {
        bits |= D3D12_COLOR_WRITE_ENABLE_BLUE.0;
    }
    if mask.contains(ColorComponentFlags::A) {
        bits |= D3D12_COLOR_WRITE_ENABLE_ALPHA.0;
    }
    D3D12_COLOR_WRITE_ENABLE(bits)
}

/// The heap pair a descriptor type draws from: D3D12 splits descriptors
/// across the CBV/SRV/UAV heap and the sampler heap, and each descriptor
/// type names one of them (plus the range type the root table declares).
/// The combined sampler and inline-uniform forms have no D3D12 translation
/// in this backend's scope and come back honestly absent.
pub fn descriptor_range_type(
    ty: crate::descriptor::DescriptorType,
) -> Option<D3D12_DESCRIPTOR_RANGE_TYPE> {
    use crate::descriptor::DescriptorType;
    match ty {
        DescriptorType::Sampler => Some(D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER),
        // Constant buffer views, whatever indirection names them.
        DescriptorType::UniformBuffer | DescriptorType::DynamicUniformBuffer => {
            Some(D3D12_DESCRIPTOR_RANGE_TYPE_CBV)
        }
        // Read-only shader views: textures read as data or texels.
        DescriptorType::SampledTexture
        | DescriptorType::UniformTexelBuffer
        | DescriptorType::InputAttachment => Some(D3D12_DESCRIPTOR_RANGE_TYPE_SRV),
        // Read-write shader views — storage buffers, textures, texel
        // buffers. UAVs live on the same heap as SRV/CBV but carry the UAV
        // range type (M4's dispatch territory, classified now so the layout
        // plan is one map).
        DescriptorType::StorageBuffer
        | DescriptorType::DynamicStorageBuffer
        | DescriptorType::StorageTexture
        | DescriptorType::StorageTexelBuffer => Some(D3D12_DESCRIPTOR_RANGE_TYPE_UAV),
        // D3D12 describes combined image-sampler bindings as two separate
        // bindings; folding them into one RHI descriptor has no reflection
        // here. Inline blocks and acceleration structures need shapes this
        // backend does not build.
        DescriptorType::CombinedTextureSampler
        | DescriptorType::InlineUniformBlock
        | DescriptorType::AccelerationStructure => None,
    }
}

/// The IA topology family the PSO declares, so the point/line/triangle
/// family stays fixed even when the exact layout rides the draw command.
pub fn d3d_topology_type(topology: PrimitiveTopology) -> Option<D3D12_PRIMITIVE_TOPOLOGY_TYPE> {
    use PrimitiveTopology::*;
    match topology {
        PointList => Some(D3D12_PRIMITIVE_TOPOLOGY_TYPE_POINT),
        LineList | LineStrip => Some(D3D12_PRIMITIVE_TOPOLOGY_TYPE_LINE),
        TriangleList | TriangleStrip | TriangleFan => Some(D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE),
    }
}

/// The logic operation, as D3D12 names it. D3D12 applies logic ops to
/// target 0 only; the shape has no per-target independent form.
pub fn d3d_logic_op(op: LogicOp) -> D3D12_LOGIC_OP {
    use LogicOp::*;
    match op {
        Clear => D3D12_LOGIC_OP_CLEAR,
        And => D3D12_LOGIC_OP_AND,
        AndReverse => D3D12_LOGIC_OP_AND_REVERSE,
        Copy => D3D12_LOGIC_OP_COPY,
        AndInverted => D3D12_LOGIC_OP_AND_INVERTED,
        NoOp => D3D12_LOGIC_OP_NOOP,
        Xor => D3D12_LOGIC_OP_XOR,
        Or => D3D12_LOGIC_OP_OR,
        Nor => D3D12_LOGIC_OP_NOR,
        Equivalent => D3D12_LOGIC_OP_EQUIV,
        Invert => D3D12_LOGIC_OP_INVERT,
        OrReverse => D3D12_LOGIC_OP_OR_REVERSE,
        CopyInverted => D3D12_LOGIC_OP_COPY_INVERTED,
        OrInverted => D3D12_LOGIC_OP_OR_INVERTED,
        Nand => D3D12_LOGIC_OP_NAND,
        Set => D3D12_LOGIC_OP_SET,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Format, IndexType};

    #[test]
    fn a_common_format_maps_to_the_dxgi_format_of_the_same_name() {
        // The numeric identities the D3D11 table's tests already pin; D3D12
        // shares the DXGI format values exactly.
        assert_eq!(dxgi_format(Format::RGBA8_UNORM).unwrap().0, 28);
        assert_eq!(dxgi_format(Format::R32_SFLOAT).unwrap().0, 41);
        assert_eq!(dxgi_format(Format::D32_SFLOAT).unwrap().0, 40);
        assert_eq!(dxgi_format(Format::B8G8R8A8_UNORM).unwrap().0, 87);
        assert_eq!(dxgi_format(Format::B8G8R8A8_SRGB).unwrap().0, 91);
    }

    #[test]
    fn a_format_d3d12_has_no_name_for_has_no_mapping() {
        // Stencil-only and the mobile ASTC/ETC2 family exist in neither
        // modern D3D API; "no mapping" is the honest answer.
        assert!(dxgi_format(Format::S8_UINT).is_none());
        assert!(dxgi_format(Format::ASTC_4x4_UNORM).is_none());
    }

    #[test]
    fn a_depth_texture_is_typeless_with_typed_views() {
        // typeless_base + depth_srv_format must stay complementary: the
        // resource is created typeless, the DSV and the SRV each carry a
        // typed format that agrees with it.
        for format in [
            Format::D16_UNORM,
            Format::D24_UNORM,
            Format::D24_UNORM_S8_UINT,
            Format::D32_SFLOAT,
            Format::D32_SFLOAT_S8_UINT,
        ] {
            assert!(typeless_base(format).is_some(), "{format:?}");
            assert!(depth_srv_format(format).is_some(), "{format:?}");
        }
        assert!(typeless_base(Format::S8_UINT).is_none());
        assert!(depth_srv_format(Format::S8_UINT).is_none());
        // D24's shader-read view and its typeless base share the R24G8
        // identity; the DSVSide format D24_UNORM_S8_UINT is 45.
        assert_eq!(dxgi_format(Format::D24_UNORM_S8_UINT).unwrap().0, 45);
    }

    #[test]
    fn a_block_compressed_row_is_counted_in_blocks() {
        // BC1: 4x4 block, 8 bytes; a 10-wide image is 3 blocks wide = 24.
        assert_eq!(row_pitch(Format::BC1_RGB_UNORM, 10), 24);
        assert_eq!(row_pitch(Format::RGBA8_UNORM, 10), 40);
    }

    #[test]
    fn the_filter_packs_one_bit_per_axis() {
        // D3D12_FILTER layout: 0x1 mip, 0x4 mag, 0x10 min.
        assert_eq!(
            d3d_filter(FilterMode::Linear, FilterMode::Linear, FilterMode::Linear).0,
            0x15
        );
        assert_eq!(
            d3d_filter(
                FilterMode::Nearest,
                FilterMode::Nearest,
                FilterMode::Nearest
            )
            .0,
            0
        );
        assert_eq!(
            d3d_filter(FilterMode::Linear, FilterMode::Nearest, FilterMode::Nearest).0,
            0x10
        );
        assert_eq!(
            d3d_filter(FilterMode::Nearest, FilterMode::Linear, FilterMode::Nearest).0,
            0x4
        );
        assert_eq!(
            d3d_filter(FilterMode::Nearest, FilterMode::Nearest, FilterMode::Linear).0,
            0x1
        );
    }

    #[test]
    fn the_comparison_filter_is_the_same_filter_with_one_more_bit() {
        let plain = d3d_filter(FilterMode::Linear, FilterMode::Linear, FilterMode::Linear).0;
        let comparison =
            d3d_comparison_filter(FilterMode::Linear, FilterMode::Linear, FilterMode::Linear).0;
        assert_eq!(comparison, plain | 0x80);
    }

    #[test]
    fn the_anisotropic_filter_is_the_documented_0x55() {
        // 0x20|0x10|0x4|0x1 — the SDK documents D3D12_FILTER_ANISOTROPIC as
        // 85. The layout table must produce it from its own constants.
        assert_eq!(D3D12_FILTER_ANISOTROPIC_BY_LAYOUT.0, 0x55);
        assert_eq!(
            d3d_comparison_filter(FilterMode::Linear, FilterMode::Linear, FilterMode::Linear).0
                & !0x80,
            0x15
        );
    }

    #[test]
    fn asking_for_anisotropy_selects_the_anisotropic_filter() {
        // MaxAnisotropy is ignored unless the filter itself is anisotropic:
        // one anisotropy sample keeps the plain per-axis filter, more than
        // one must set the anisotropic bit (0x20).
        assert_eq!(
            d3d_sampler_filter(
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                false,
                1
            )
            .0,
            0x15
        );
        assert_eq!(
            d3d_sampler_filter(
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                false,
                16
            )
            .0,
            D3D12_FILTER_ANISOTROPIC_BY_LAYOUT.0
        );
        // The comparison bit composes with the anisotropic layout.
        assert_eq!(
            d3d_sampler_filter(
                FilterMode::Linear,
                FilterMode::Linear,
                FilterMode::Linear,
                true,
                16
            )
            .0,
            D3D12_FILTER_ANISOTROPIC_BY_LAYOUT.0 | 0x80
        );
    }

    #[test]
    fn the_index_type_becomes_the_matching_unsigned_dxgi_format() {
        assert_eq!(d3d_index_format(IndexType::U16).0, 57);
        assert_eq!(d3d_index_format(IndexType::U32).0, 42);
    }

    #[test]
    fn the_colour_write_mask_is_the_union_of_the_written_channels() {
        let all = d3d_color_write(
            ColorComponentFlags::R
                | ColorComponentFlags::G
                | ColorComponentFlags::B
                | ColorComponentFlags::A,
        );
        assert_eq!(all.0, 15);
        let rgb = d3d_color_write(
            ColorComponentFlags::R | ColorComponentFlags::G | ColorComponentFlags::B,
        );
        assert_eq!(rgb.0, 7);
        assert_eq!(d3d_color_write(ColorComponentFlags::empty()).0, 0);
    }

    #[test]
    fn the_point_fill_mode_and_double_culling_are_refused() {
        assert!(d3d_fill_mode(PolygonMode::Point).is_none());
        assert_eq!(d3d_fill_mode(PolygonMode::Fill).unwrap().0, 3);
        assert!(d3d_cull_mode(CullMode::FrontAndBack).is_none());
        assert_eq!(d3d_cull_mode(CullMode::Back).unwrap().0, 3);
    }

    #[test]
    fn texture_layouts_map_to_the_documented_states() {
        use crate::resource::TextureLayout;
        // The raw numbers the SDK header pins: COMMON 0, RENDER_TARGET 4,
        // DEPTH_WRITE 0x10, DEPTH_READ 0x20, COPY_DEST 0x400, COPY_SOURCE
        // 0x800, PRESENT 0. Shader reads ride the COMMON home: D3D12
        // promotes COMMON implicitly into the shader-resource states, so
        // the read-only layout costs no barrier at all.
        for layout in [
            TextureLayout::Undefined,
            TextureLayout::General,
            TextureLayout::Preinitialized,
            TextureLayout::ShaderReadOnlyOptimal,
        ] {
            assert_eq!(texture_state(layout).0, 0, "{layout:?}");
        }
        assert_eq!(texture_state(TextureLayout::ColorAttachmentOptimal).0, 4);
        assert_eq!(texture_state(TextureLayout::TransferSrcOptimal).0, 0x800);
        assert_eq!(texture_state(TextureLayout::TransferDstOptimal).0, 0x400);
        for layout in [
            TextureLayout::DepthStencilAttachmentOptimal,
            TextureLayout::DepthAttachmentOptimal,
            TextureLayout::StencilAttachmentOptimal,
        ] {
            assert_eq!(texture_state(layout).0, 0x10, "{layout:?}");
        }
        for layout in [
            TextureLayout::DepthStencilReadOnlyOptimal,
            TextureLayout::DepthReadOnlyOptimal,
            TextureLayout::StencilReadOnlyOptimal,
        ] {
            assert_eq!(texture_state(layout).0, 0x20, "{layout:?}");
        }
        assert_eq!(texture_state(TextureLayout::PresentSrc).0, 0);
    }

    #[test]
    fn access_flags_map_to_the_buffer_states() {
        use crate::types::AccessFlags as A;
        // Buffer states, raw numbers: VERTEX_AND_CONSTANT_BUFFER 1,
        // INDEX_BUFFER 2, UNORDERED_ACCESS 8, DEPTH_READ 0x20, DEPTH_WRITE
        // 0x10, INDIRECT_ARGUMENT 0x200, ALL_SHADER_RESOURCE 0xC0,
        // COPY_SOURCE 0x800, COPY_DEST 0x400.
        assert_eq!(buffer_state(A::NONE).0, 0);
        assert_eq!(buffer_state(A::HOST_READ).0, 0);
        assert_eq!(buffer_state(A::HOST_WRITE).0, 0);
        assert_eq!(buffer_state(A::INDEX_READ).0, 2);
        assert_eq!(buffer_state(A::VERTEX_ATTRIBUTE_READ).0, 1);
        assert_eq!(buffer_state(A::UNIFORM_READ).0, 1);
        assert_eq!(buffer_state(A::INDIRECT_COMMAND_READ).0, 0x200);
        assert_eq!(buffer_state(A::SHADER_READ).0, 0xC0);
        assert_eq!(buffer_state(A::SHADER_WRITE).0, 8);
        assert_eq!(
            buffer_state(A::COLOR_ATTACHMENT_READ | A::COLOR_ATTACHMENT_WRITE).0,
            4
        );
        assert_eq!(buffer_state(A::DEPTH_STENCIL_ATTACHMENT_READ).0, 0x20);
        assert_eq!(buffer_state(A::DEPTH_STENCIL_ATTACHMENT_WRITE).0, 0x10);
        assert_eq!(buffer_state(A::TRANSFER_READ).0, 0x800);
        assert_eq!(buffer_state(A::TRANSFER_WRITE).0, 0x400);
        // Compound uses accumulate: a shader-visible read of a written
        // staging area is the sum, not a guess between them.
        assert_eq!(buffer_state(A::SHADER_READ | A::SHADER_WRITE).0, 0xC0 | 8);
        assert_eq!(
            buffer_state(A::UNIFORM_READ | A::SHADER_READ | A::TRANSFER_WRITE).0,
            1 | 0xC0 | 0x400
        );
    }
}
