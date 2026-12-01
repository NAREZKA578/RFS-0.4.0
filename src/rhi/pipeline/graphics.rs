//! Graphics Pipeline
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::hash::{Hash, Hasher};

use crate::resource::sampler::CompareOp;
use crate::shader::ShaderModule;
pub use crate::types::ColorComponentFlags;
use crate::types::*;

/// Vertex attribute
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VertexAttribute {
    pub location: u32,
    pub binding: u32,
    pub format: Format,
    pub offset: u32,
}

/// Vertex binding
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VertexBinding {
    pub binding: u32,
    pub stride: u32,
    pub input_rate: VertexInputRate,
}

/// Vertex input rate
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum VertexInputRate {
    #[default]
    Vertex,
    Instance,
}

/// Vertex input state
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct VertexInputState {
    pub bindings: Vec<VertexBinding>,
    pub attributes: Vec<VertexAttribute>,
}

impl VertexInputState {
    /// Creates a vertex input state with a single binding consisting of the
    /// given formats laid out sequentially from offset 0.
    pub fn from_formats(attributes: &[(u32, Format)]) -> Self {
        let stride: u32 = attributes.iter().map(|(_, f)| format_size(*f)).sum();

        Self {
            bindings: vec![VertexBinding {
                binding: 0,
                stride,
                input_rate: VertexInputRate::Vertex,
            }],
            attributes: attributes
                .iter()
                .scan(0u32, |offset, (location, format)| {
                    let o = *offset;
                    *offset += format_size(*format);
                    Some(VertexAttribute {
                        location: *location,
                        binding: 0,
                        format: *format,
                        offset: o,
                    })
                })
                .collect(),
        }
    }

    /// Returns the total stride for the given binding, or the attribute
    /// offsets recomputed when the binding has no explicit stride.
    pub fn binding_stride(&self, binding: u32) -> u32 {
        self.bindings
            .iter()
            .find(|b| b.binding == binding)
            .map(|b| b.stride)
            .unwrap_or(0)
    }
}

/// Block footprint of a compressed format: how many texels one block covers
/// and how many bytes it occupies.
///
/// Bug №221: a single "size in bytes" cannot describe a compressed format —
/// the byte count depends on the mip extents (rounded up to whole blocks).
/// Anything sizing a compressed image has to use these dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FormatBlock {
    pub width: u32,
    pub height: u32,
    pub bytes: u32,
}

/// Bug №221: block dimensions for a compressed format, `None` for uncompressed.
pub fn format_block(format: Format) -> Option<FormatBlock> {
    use Format::*;
    let (width, height, bytes) = match format {
        BC1_RGB_UNORM | BC1_RGB_SRGB | BC1_RGBA_UNORM | BC1_RGBA_SRGB => (4, 4, 8),
        BC2_UNORM | BC2_SRGB | BC3_UNORM | BC3_SRGB => (4, 4, 16),
        BC4_UNORM | BC4_SNORM | BC5_UNORM | BC5_SNORM => (4, 4, 8),
        BC6H_UFLOAT | BC6H_SFLOAT => (4, 4, 16),
        BC7_UNORM | BC7_SRGB => (4, 4, 16),
        ASTC_4x4_UNORM | ASTC_4x4_SRGB => (4, 4, 16),
        ASTC_5x4_UNORM | ASTC_5x4_SRGB => (5, 4, 16),
        ASTC_5x5_UNORM | ASTC_5x5_SRGB => (5, 5, 16),
        ASTC_6x5_UNORM | ASTC_6x5_SRGB => (6, 5, 16),
        ASTC_6x6_UNORM | ASTC_6x6_SRGB => (6, 6, 16),
        ASTC_8x5_UNORM | ASTC_8x5_SRGB => (8, 5, 16),
        ASTC_8x6_UNORM | ASTC_8x6_SRGB => (8, 6, 16),
        ASTC_8x8_UNORM | ASTC_8x8_SRGB => (8, 8, 16),
        // Every ETC2/EAC variant is a 4x4 block of 8 or 16 bytes.
        ETC2_R8G8B8_UNORM | ETC2_R8G8B8_SRGB | ETC2_R8G8B8A1_UNORM | ETC2_R8G8B8A1_SRGB
        | EAC_R11_UNORM | EAC_R11_SNORM => (4, 4, 8),
        ETC2_R8G8B8A8_UNORM | ETC2_R8G8B8A8_SRGB | EAC_R11G11_UNORM | EAC_R11G11_SNORM => {
            (4, 4, 16)
        }
        // Uncompressed formats have no block footprint.
        _ => return None,
    };
    Some(FormatBlock {
        width,
        height,
        bytes,
    })
}

/// Bug №221: is this a block-compressed format?
pub fn is_compressed_format(format: Format) -> bool {
    format_block(format).is_some()
}

/// Returns the size in bytes of a single texel of the given format, or — for a
/// block-compressed format — the size of one *block* (see [`format_block`] for
/// the extents a block covers).
///
/// Bug №221: the previous table placed the depth formats by "4 bytes per
/// component", which gave D16_UNORM = 8, D24_UNORM_S8_UINT = 8, D32_SFLOAT = 12
/// and D32_SFLOAT_S8_UINT = 12. The correct texel sizes are 2, 4, 4 and 8. It
/// also returned 0 for every BC/ASTC/ETC2 format, which is not a size at all;
/// those now report their block size instead of 0.
pub fn format_size(format: Format) -> u32 {
    use Format::*;
    if let Some(block) = format_block(format) {
        return block.bytes;
    }
    match format {
        R8_UNORM | R8_SNORM | R8_UINT | R8_SINT | S8_UINT | A8_UNORM => 1,
        R16_UNORM | R16_SNORM | R16_UINT | R16_SINT | R16_SFLOAT | RG8_UNORM | RG8_SNORM
        | RG8_UINT | RG8_SINT | D16_UNORM => 2,
        R32_UINT | R32_SINT | R32_SFLOAT | RG16_UNORM | RG16_SNORM | RG16_UINT | RG16_SINT
        | RG16_SFLOAT | RGBA8_UNORM | RGBA8_SNORM | RGBA8_UINT | RGBA8_SINT | RGBA8_SRGB
        | B8G8R8A8_UNORM | B8G8R8A8_SRGB | B10G11R11_UFLOAT | E5B9G9R9_UFLOAT | D24_UNORM
        | D32_SFLOAT | D24_UNORM_S8_UINT => 4,
        R32G32_UINT | R32G32_SINT | R32G32_SFLOAT | RGBA16_UNORM | RGBA16_SFLOAT
        | D32_SFLOAT_S8_UINT => 8,
        R32G32B32_UINT | R32G32B32_SINT | R32G32B32_SFLOAT => 12,
        RGBA32_UINT | RGBA32_SINT | RGBA32_SFLOAT => 16,
        // Only reachable for a value the enum does not contain.
        _ => 0,
    }
}

/// Bytes one mip level of a `width x height` image occupies.
///
/// Bug №221: the old call sites multiplied the raw extents by a texel size,
/// which is wrong for block-compressed formats — a 5x5 BC1 image is one 4x4
/// block (8 bytes), not 25 texels. Round the extents up to whole blocks first.
pub fn mip_level_size(format: Format, width: u32, height: u32, depth: u32) -> u64 {
    match format_block(format) {
        Some(block) => {
            let bw = width.div_ceil(block.width);
            let bh = height.div_ceil(block.height);
            bw as u64 * bh as u64 * depth.max(1) as u64 * block.bytes as u64
        }
        None => {
            let texel = format_size(format) as u64;
            width as u64 * height as u64 * depth.max(1) as u64 * texel
        }
    }
}

/// Canonical primitive topology type (single definition in `types::primitives`, bug №246).
pub use crate::types::PrimitiveTopology;

/// Input assembly state
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct InputAssemblyState {
    pub topology: PrimitiveTopology,
    pub primitive_restart_enable: bool,
}

/// Polygon mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PolygonMode {
    #[default]
    Fill,
    Line,
    Point,
}

/// Cull mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CullMode {
    #[default]
    None,
    Front,
    Back,
    FrontAndBack,
}

/// Front face
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FrontFace {
    #[default]
    CounterClockwise,
    Clockwise,
}

/// Rasterizer state
#[derive(Debug, Clone)]
pub struct RasterizerState {
    pub polygon_mode: PolygonMode,
    pub cull_mode: CullMode,
    pub front_face: FrontFace,
    pub depth_clamp_enable: bool,
    pub rasterizer_discard_enable: bool,
    pub depth_bias_enable: bool,
    pub depth_bias_constant: f32,
    pub depth_bias_clamp: f32,
    pub depth_bias_slope: f32,
    pub line_width: f32,
}

impl PartialEq for RasterizerState {
    fn eq(&self, other: &Self) -> bool {
        self.polygon_mode == other.polygon_mode
            && self.cull_mode == other.cull_mode
            && self.front_face == other.front_face
            && self.depth_clamp_enable == other.depth_clamp_enable
            && self.rasterizer_discard_enable == other.rasterizer_discard_enable
            && self.depth_bias_enable == other.depth_bias_enable
            && self.depth_bias_constant.to_bits() == other.depth_bias_constant.to_bits()
            && self.depth_bias_clamp.to_bits() == other.depth_bias_clamp.to_bits()
            && self.depth_bias_slope.to_bits() == other.depth_bias_slope.to_bits()
            && self.line_width.to_bits() == other.line_width.to_bits()
    }
}

impl Eq for RasterizerState {}

impl Hash for RasterizerState {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.polygon_mode.hash(state);
        self.cull_mode.hash(state);
        self.front_face.hash(state);
        self.depth_clamp_enable.hash(state);
        self.rasterizer_discard_enable.hash(state);
        self.depth_bias_enable.hash(state);
        self.depth_bias_constant.to_bits().hash(state);
        self.depth_bias_clamp.to_bits().hash(state);
        self.depth_bias_slope.to_bits().hash(state);
        self.line_width.to_bits().hash(state);
    }
}

impl Default for RasterizerState {
    fn default() -> Self {
        Self {
            polygon_mode: PolygonMode::Fill,
            cull_mode: CullMode::None,
            front_face: FrontFace::CounterClockwise,
            depth_clamp_enable: false,
            rasterizer_discard_enable: false,
            depth_bias_enable: false,
            depth_bias_constant: 0.0,
            depth_bias_clamp: 0.0,
            depth_bias_slope: 0.0,
            // Bug №128: Vulkan requires lineWidth 1.0 when wide lines are not
            // enabled; 0.0 was an invalid default.
            line_width: 1.0,
        }
    }
}

impl RasterizerState {
    /// Solid fill with back-face culling (the common 3D default).
    pub fn solid() -> Self {
        Self {
            polygon_mode: PolygonMode::Fill,
            cull_mode: CullMode::Back,
            front_face: FrontFace::CounterClockwise,
            line_width: 1.0,
            ..Self::default()
        }
    }

    /// Wireframe fill with no culling.
    pub fn wireframe() -> Self {
        Self {
            polygon_mode: PolygonMode::Line,
            cull_mode: CullMode::None,
            line_width: 1.0,
            ..Self::default()
        }
    }

    /// Point fill with no culling (debug helper).
    pub fn points() -> Self {
        Self {
            polygon_mode: PolygonMode::Point,
            cull_mode: CullMode::None,
            line_width: 1.0,
            ..Self::default()
        }
    }

    /// Solid fill with no culling (used for debug / double-sided rendering).
    pub fn double_sided() -> Self {
        Self {
            polygon_mode: PolygonMode::Fill,
            cull_mode: CullMode::None,
            line_width: 1.0,
            ..Self::default()
        }
    }

    /// Cheap structural validation (Bug №128/#229).
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if !self.line_width.is_finite() || self.line_width <= 0.0 {
            return Err(RhiError::ValidationError(format!(
                "rasterizer line_width must be finite and > 0 (got {})",
                self.line_width
            )));
        }
        if self.depth_bias_enable
            && (!self.depth_bias_constant.is_finite()
                || !self.depth_bias_clamp.is_finite()
                || !self.depth_bias_slope.is_finite())
        {
            return Err(RhiError::ValidationError(
                "rasterizer depth bias values must be finite when depth_bias_enable is true".into(),
            ));
        }
        if !self.depth_bias_constant.is_finite()
            || !self.depth_bias_clamp.is_finite()
            || !self.depth_bias_slope.is_finite()
        {
            return Err(RhiError::ValidationError(
                "rasterizer depth bias values must be finite".into(),
            ));
        }
        Ok(())
    }

    /// Returns `true` when the rasterizer state passes cheap structural validation.
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }
}

/// Stencil operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StencilOp {
    #[default]
    Keep,
    Zero,
    Replace,
    IncrementAndClamp,
    DecrementAndClamp,
    Invert,
    IncrementAndWrap,
    DecrementAndWrap,
}

/// Stencil operation state
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct StencilOpState {
    pub fail_op: StencilOp,
    pub pass_op: StencilOp,
    pub depth_fail_op: StencilOp,
    pub compare_op: CompareOp,
    pub compare_mask: u32,
    pub write_mask: u32,
    pub reference: u32,
}

/// Depth stencil state
#[derive(Debug, Clone, Default)]
pub struct DepthStencilState {
    pub depth_test_enable: bool,
    pub depth_write_enable: bool,
    pub depth_compare_op: CompareOp,
    pub depth_bounds_test_enable: bool,
    pub min_depth_bounds: f32,
    pub max_depth_bounds: f32,
    pub stencil_test_enable: bool,
    pub front: StencilOpState,
    pub back: StencilOpState,
}

impl PartialEq for DepthStencilState {
    fn eq(&self, other: &Self) -> bool {
        self.depth_test_enable == other.depth_test_enable
            && self.depth_write_enable == other.depth_write_enable
            && self.depth_compare_op == other.depth_compare_op
            && self.depth_bounds_test_enable == other.depth_bounds_test_enable
            && self.min_depth_bounds.to_bits() == other.min_depth_bounds.to_bits()
            && self.max_depth_bounds.to_bits() == other.max_depth_bounds.to_bits()
            && self.stencil_test_enable == other.stencil_test_enable
            && self.front == other.front
            && self.back == other.back
    }
}

impl Eq for DepthStencilState {}

impl Hash for DepthStencilState {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.depth_test_enable.hash(state);
        self.depth_write_enable.hash(state);
        self.depth_compare_op.hash(state);
        self.depth_bounds_test_enable.hash(state);
        self.min_depth_bounds.to_bits().hash(state);
        self.max_depth_bounds.to_bits().hash(state);
        self.stencil_test_enable.hash(state);
        self.front.hash(state);
        self.back.hash(state);
    }
}

impl DepthStencilState {
    /// Depth testing + writing with `Less` comparison (the common default).
    pub fn enabled() -> Self {
        Self {
            depth_test_enable: true,
            depth_write_enable: true,
            depth_compare_op: CompareOp::Less,
            ..Self::default()
        }
    }

    /// Depth testing + writing with `LessOrEqual` comparison.
    pub fn less_equal() -> Self {
        Self {
            depth_test_enable: true,
            depth_write_enable: true,
            depth_compare_op: CompareOp::LessOrEqual,
            ..Self::default()
        }
    }

    /// Depth testing only (no writes), useful for depth-prepass consumers.
    pub fn read_only() -> Self {
        Self {
            depth_test_enable: true,
            depth_write_enable: false,
            depth_compare_op: CompareOp::LessOrEqual,
            ..Self::default()
        }
    }

    /// Stencil testing with full 8-bit write/compare masks on both faces.
    pub fn stencil(front: StencilOpState, back: StencilOpState) -> Self {
        Self {
            depth_test_enable: true,
            depth_write_enable: true,
            depth_compare_op: CompareOp::Less,
            stencil_test_enable: true,
            front,
            back,
            ..Self::default()
        }
    }
}

/// Blend factor
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendFactor {
    #[default]
    Zero,
    One,
    SrcColor,
    DstColor,
    SrcAlpha,
    DstAlpha,
    ConstantColor,
    ConstantAlpha,
    SrcAlphaSaturate,
    Src1Color,
    Src1Alpha,
    OneMinusSrcColor,
    OneMinusDstColor,
    OneMinusSrcAlpha,
    OneMinusDstAlpha,
    OneMinusConstantColor,
    OneMinusConstantAlpha,
    OneMinusSrc1Color,
    OneMinusSrc1Alpha,
}

/// Blend operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendOp {
    #[default]
    Add,
    Subtract,
    ReverseSubtract,
    Min,
    Max,
}

/// Color blend attachment
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ColorBlendAttachment {
    pub blend_enable: bool,
    pub src_color_blend_factor: BlendFactor,
    pub dst_color_blend_factor: BlendFactor,
    pub color_blend_op: BlendOp,
    pub src_alpha_blend_factor: BlendFactor,
    pub dst_alpha_blend_factor: BlendFactor,
    pub alpha_blend_op: BlendOp,
    pub color_write_mask: ColorComponentFlags,
}

impl Default for ColorBlendAttachment {
    fn default() -> Self {
        Self {
            blend_enable: false,
            src_color_blend_factor: BlendFactor::default(),
            dst_color_blend_factor: BlendFactor::default(),
            color_blend_op: BlendOp::default(),
            src_alpha_blend_factor: BlendFactor::default(),
            dst_alpha_blend_factor: BlendFactor::default(),
            alpha_blend_op: BlendOp::default(),
            // Bug №124: derived Default gave empty color_write_mask, silently
            // disabling all color writes. Default to RGBA write-through.
            color_write_mask: ColorComponentFlags::R
                | ColorComponentFlags::G
                | ColorComponentFlags::B
                | ColorComponentFlags::A,
        }
    }
}

impl ColorBlendAttachment {
    /// Opaque write-through attachment: no blending, all four channels written.
    pub fn no_blend() -> Self {
        Self::default()
    }
}

/// Logic operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LogicOp {
    #[default]
    Clear,
    And,
    AndReverse,
    Copy,
    AndInverted,
    NoOp,
    Xor,
    Or,
    Nor,
    Equivalent,
    Invert,
    OrReverse,
    CopyInverted,
    OrInverted,
    Nand,
    Set,
}

/// Color blend state
#[derive(Debug, Clone, Default)]
pub struct ColorBlendState {
    pub logic_op_enable: bool,
    pub logic_op: LogicOp,
    pub attachments: Vec<ColorBlendAttachment>,
    pub blend_constants: [f32; 4],
}

impl PartialEq for ColorBlendState {
    fn eq(&self, other: &Self) -> bool {
        self.logic_op_enable == other.logic_op_enable
            && self.logic_op == other.logic_op
            && self.attachments == other.attachments
            && self.blend_constants.map(f32::to_bits) == other.blend_constants.map(f32::to_bits)
    }
}

impl Eq for ColorBlendState {}

impl Hash for ColorBlendState {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.logic_op_enable.hash(state);
        self.logic_op.hash(state);
        self.attachments.hash(state);
        for c in &self.blend_constants {
            c.to_bits().hash(state);
        }
    }
}

impl ColorBlendState {
    /// Constructor for an opaque (disabled) blend state.
    ///
    /// Bug №231: this used to return `Self::default()` — an *empty* attachment
    /// list. Fed to a pipeline drawing into colour attachments, that became
    /// `attachmentCount = 0` in the blend info, which is invalid: the count has
    /// to match the render pass. The count is only known where the pass is
    /// known, so the constructor takes it; `ColorBlendState::disabled()` with
    /// no arguments no longer compiles instead of silently producing an
    /// invalid state.
    pub fn disabled(attachment_count: usize) -> Self {
        Self {
            attachments: vec![ColorBlendAttachment::no_blend(); attachment_count],
            ..Default::default()
        }
    }

    /// Constructor for standard alpha blending.
    pub fn alpha() -> Self {
        Self {
            attachments: vec![ColorBlendAttachment {
                blend_enable: true,
                src_color_blend_factor: BlendFactor::SrcAlpha,
                dst_color_blend_factor: BlendFactor::OneMinusSrcAlpha,
                color_blend_op: BlendOp::Add,
                src_alpha_blend_factor: BlendFactor::One,
                dst_alpha_blend_factor: BlendFactor::OneMinusSrcAlpha,
                alpha_blend_op: BlendOp::Add,
                color_write_mask: Self::all_channels(),
            }],
            ..Default::default()
        }
    }

    /// Constructor for additive blending.
    pub fn additive() -> Self {
        Self {
            attachments: vec![ColorBlendAttachment {
                blend_enable: true,
                src_color_blend_factor: BlendFactor::One,
                dst_color_blend_factor: BlendFactor::One,
                color_blend_op: BlendOp::Add,
                src_alpha_blend_factor: BlendFactor::One,
                dst_alpha_blend_factor: BlendFactor::One,
                alpha_blend_op: BlendOp::Add,
                color_write_mask: Self::all_channels(),
            }],
            ..Default::default()
        }
    }

    /// Constructor for multiplicative blending.
    pub fn multiplicative() -> Self {
        Self {
            attachments: vec![ColorBlendAttachment {
                blend_enable: true,
                src_color_blend_factor: BlendFactor::DstColor,
                dst_color_blend_factor: BlendFactor::Zero,
                color_blend_op: BlendOp::Add,
                src_alpha_blend_factor: BlendFactor::DstAlpha,
                dst_alpha_blend_factor: BlendFactor::Zero,
                alpha_blend_op: BlendOp::Add,
                color_write_mask: Self::all_channels(),
            }],
            ..Default::default()
        }
    }

    /// Constructor for screen (inverse multiply) blending.
    pub fn screen() -> Self {
        Self {
            attachments: vec![ColorBlendAttachment {
                blend_enable: true,
                src_color_blend_factor: BlendFactor::One,
                dst_color_blend_factor: BlendFactor::OneMinusSrcColor,
                color_blend_op: BlendOp::Add,
                src_alpha_blend_factor: BlendFactor::One,
                dst_alpha_blend_factor: BlendFactor::OneMinusSrcAlpha,
                alpha_blend_op: BlendOp::Add,
                color_write_mask: Self::all_channels(),
            }],
            ..Default::default()
        }
    }

    fn all_channels() -> ColorComponentFlags {
        ColorComponentFlags::R
            | ColorComponentFlags::G
            | ColorComponentFlags::B
            | ColorComponentFlags::A
    }
}

/// Viewport state
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ViewportState {
    pub viewports: Vec<Viewport>,
    pub scissors: Vec<Scissor>,
}

/// Multisample state
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct MultisampleState {
    pub sample_count: SampleCount,
    pub sample_mask: Option<Vec<u32>>,
    pub alpha_to_coverage_enable: bool,
    pub alpha_to_one_enable: bool,
}

/// Pipeline shader stage
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct PipelineShaderStage {
    pub stage: ShaderStage,
    pub module: ShaderModule,
    pub entry_point: String,
}

/// Graphics pipeline description
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct GraphicsPipelineDesc {
    pub shader_stages: Vec<PipelineShaderStage>,
    pub vertex_input_state: Option<VertexInputState>,
    pub input_assembly_state: InputAssemblyState,
    pub rasterizer_state: Option<RasterizerState>,
    pub depth_stencil_state: Option<DepthStencilState>,
    pub color_blend_state: Option<ColorBlendState>,
    pub viewport_state: ViewportState,
    pub multisample_state: MultisampleState,
}

impl GraphicsPipelineDesc {
    /// Returns `true` when the pipeline state is self-consistent enough to be
    /// submitted for backend creation.
    ///
    /// Bug №128/#229: cheap structural checks catch obviously invalid rasterizer,
    /// depth/stencil, viewport/scissor, and multisample state before backend creation.
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }

    /// Cheap structural validation for graphics pipeline creation (Bug №128/#229).
    ///
    /// This catches obviously invalid state before backend creation. It does not
    /// perform full device-limit validation because device limits are not available
    /// at this layer; callers/backends must still enforce device-specific limits.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if self.shader_stages.is_empty() {
            return Err(RhiError::ValidationError(
                "graphics pipeline must have at least one shader stage".into(),
            ));
        }
        if self.shader_stages.len() > 5 {
            return Err(RhiError::ValidationError(format!(
                "graphics pipeline has too many shader stages ({})",
                self.shader_stages.len()
            )));
        }

        let has_vertex = self
            .shader_stages
            .iter()
            .any(|s| s.stage == ShaderStage::VERTEX);
        let has_mesh = self
            .shader_stages
            .iter()
            .any(|s| s.stage == ShaderStage::MESH);
        if !has_vertex
            && !has_mesh
            && self.input_assembly_state.topology != PrimitiveTopology::PointList
        {
            return Err(RhiError::ValidationError(
                "graphics pipeline requires a VERTEX or MESH stage unless topology is PointList"
                    .into(),
            ));
        }

        let mut seen_stages = ShaderStage::empty();
        for stage in &self.shader_stages {
            if stage.stage.is_empty() {
                return Err(RhiError::ValidationError(
                    "graphics pipeline shader stage must not be empty".into(),
                ));
            }
            if seen_stages.intersects(stage.stage) {
                return Err(RhiError::ValidationError(format!(
                    "graphics pipeline contains duplicate shader stage bits {:?}",
                    stage.stage
                )));
            }
            seen_stages |= stage.stage;
            // entry_point may be empty for some backend-specific/defaulted paths;
            // do not hard-reject here. Backends validate stage/module compatibility.
        }

        if let Some(rs) = &self.rasterizer_state {
            rs.validate()?;
        }

        if let Some(ds) = &self.depth_stencil_state {
            if !ds.min_depth_bounds.is_finite() || !ds.max_depth_bounds.is_finite() {
                return Err(RhiError::ValidationError(
                    "depth bounds must be finite".into(),
                ));
            }
            if ds.depth_bounds_test_enable
                && (ds.min_depth_bounds < 0.0
                    || ds.max_depth_bounds > 1.0
                    || ds.min_depth_bounds > ds.max_depth_bounds)
            {
                return Err(RhiError::ValidationError(format!(
                    "depth bounds must satisfy 0<=min<=max<=1 when depth_bounds_test_enable is true (got {}..{})",
                    ds.min_depth_bounds, ds.max_depth_bounds
                )));
            }
        }

        if !self.viewport_state.viewports.is_empty() || !self.viewport_state.scissors.is_empty() {
            if self.viewport_state.viewports.len() != self.viewport_state.scissors.len() {
                return Err(RhiError::ValidationError(format!(
                    "viewport/scissor counts must match (got {} viewports, {} scissors)",
                    self.viewport_state.viewports.len(),
                    self.viewport_state.scissors.len()
                )));
            }
            for (i, vp) in self.viewport_state.viewports.iter().enumerate() {
                if !vp.width.is_finite()
                    || !vp.height.is_finite()
                    || vp.width <= 0.0
                    || vp.height <= 0.0
                {
                    return Err(RhiError::ValidationError(format!(
                        "viewport[{i}] width/height must be finite and > 0 (got {}x{})",
                        vp.width, vp.height
                    )));
                }
                if !vp.min_depth.is_finite()
                    || !vp.max_depth.is_finite()
                    || vp.min_depth < 0.0
                    || vp.max_depth > 1.0
                    || vp.min_depth > vp.max_depth
                {
                    return Err(RhiError::ValidationError(format!(
                        "viewport[{i}] depth range must satisfy 0<=min<=max<=1 (got {}..{})",
                        vp.min_depth, vp.max_depth
                    )));
                }
            }
            for (i, sc) in self.viewport_state.scissors.iter().enumerate() {
                if sc.extent.width == 0 || sc.extent.height == 0 {
                    return Err(RhiError::ValidationError(format!(
                        "scissor[{i}] extent must be > 0 (got {}x{})",
                        sc.extent.width, sc.extent.height
                    )));
                }
                let w = i32::try_from(sc.extent.width).map_err(|_| {
                    RhiError::ValidationError(format!("scissor[{i}] width exceeds i32 bounds"))
                })?;
                let h = i32::try_from(sc.extent.height).map_err(|_| {
                    RhiError::ValidationError(format!("scissor[{i}] height exceeds i32 bounds"))
                })?;
                if sc.offset.x.checked_add(w).is_none() || sc.offset.y.checked_add(h).is_none() {
                    return Err(RhiError::ValidationError(format!(
                        "scissor[{i}] offset+extent overflows i32 bounds"
                    )));
                }
            }
        }

        if let Some(mask) = &self.multisample_state.sample_mask {
            let required = (self.multisample_state.sample_count.as_count() as usize).div_ceil(32);
            if mask.len() < required {
                return Err(RhiError::ValidationError(format!(
                    "multisample sample_mask length {} is too small for {:?} (need >= {})",
                    mask.len(),
                    self.multisample_state.sample_count,
                    required
                )));
            }
        }

        Ok(())
    }
}

/// Graphics pipeline
#[derive(Debug, Clone)]
pub struct GraphicsPipeline {
    desc: GraphicsPipelineDesc,
    pub(crate) backend: Option<crate::resource::GpuResource>,
}

impl GraphicsPipeline {
    pub fn new(desc: GraphicsPipelineDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Attaches a native handle produced by the active backend. The `memory`
    /// field of the attachment carries the pipeline layout handle.
    pub(crate) fn set_backend(&mut self, backend: crate::resource::GpuResource) {
        self.backend = Some(backend);
    }

    /// Returns `true` when the pipeline has a native backend handle.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    pub(crate) fn backend(&self) -> Option<crate::resource::GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut crate::resource::GpuResource> {
        self.backend.as_mut()
    }

    pub fn desc(&self) -> &GraphicsPipelineDesc {
        &self.desc
    }

    /// Returns `true` if the pipeline has a shader stage of the given type.
    pub fn has_stage(&self, stage: ShaderStage) -> bool {
        self.desc.shader_stages.iter().any(|s| s.stage == stage)
    }

    /// Returns `true` if the pipeline has at least a vertex stage.
    pub fn has_vertex_stage(&self) -> bool {
        self.has_stage(ShaderStage::VERTEX)
    }

    /// Returns the vertex input bindings, if any.
    pub fn vertex_input(&self) -> Option<&VertexInputState> {
        self.desc.vertex_input_state.as_ref()
    }

    /// Returns `true` when the pipeline state is self-consistent enough to be
    /// submitted for backend creation.
    pub fn is_valid(&self) -> bool {
        self.desc.is_valid()
    }
}

/// Render-layer alias for `VertexInputState`.
pub type VertexInputDesc = VertexInputState;

/// Render-layer alias for `RasterizerState`.
pub type RasterizerDesc = RasterizerState;

/// Render-layer alias for `DepthStencilState`.
pub type DepthStencilDesc = DepthStencilState;

/// Render-layer alias for `ColorBlendState` (provides `BlendDesc::disabled()`, etc.).
pub type BlendDesc = ColorBlendState;

/// Render-layer alias for `ColorBlendAttachment`.
pub type ColorTargetDesc = ColorBlendAttachment;

#[cfg(test)]
mod bug_230_231 {
    use super::*;

    // Bug №230: the #[default] used to sit on PointList, so a pipeline
    // without an explicit topology silently rendered as scattered points.
    #[test]
    fn default_topology_is_triangle_list() {
        assert_eq!(
            PrimitiveTopology::default(),
            PrimitiveTopology::TriangleList
        );
    }

    // Bug №231: disabled() used to return an empty attachment list —
    // attachmentCount = 0 versus the render pass.
    #[test]
    fn disabled_fills_every_attachment_with_no_blend() {
        let state = ColorBlendState::disabled(3);
        assert_eq!(state.attachments.len(), 3);
        let full_mask = ColorComponentFlags::R
            | ColorComponentFlags::G
            | ColorComponentFlags::B
            | ColorComponentFlags::A;
        for attachment in &state.attachments {
            assert!(!attachment.blend_enable);
            assert_eq!(attachment.color_write_mask, full_mask);
        }
    }

    #[test]
    fn disabled_zero_keeps_zero_attachments() {
        assert!(ColorBlendState::disabled(0).attachments.is_empty());
    }
}
