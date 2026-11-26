//! Sampler Resources
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use super::GpuResource;

/// Filter mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum FilterMode {
    #[default]
    Nearest,
    Linear,
}

/// Address mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AddressMode {
    #[default]
    Repeat,
    MirroredRepeat,
    ClampToEdge,
    ClampToBorder,
    MirrorClampToEdge,
}

/// Compare operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CompareOp {
    #[default]
    Never,
    Less,
    Equal,
    LessOrEqual,
    Greater,
    NotEqual,
    GreaterOrEqual,
    Always,
}

/// Border color
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BorderColor {
    #[default]
    FloatTransparentBlack,
    IntTransparentBlack,
    FloatOpaqueBlack,
    IntOpaqueBlack,
    FloatOpaqueWhite,
    IntOpaqueWhite,
}

/// Sampler description (canonical RHI sampler contract).
///
/// Bug №124: `render::textures::texture::SamplerDesc` is a separate higher-level
/// texture-manager description with different fields/semantics. Convert at the
/// render/RHI boundary; do not treat them as interchangeable types.
#[derive(Debug, Clone)]
pub struct SamplerDesc {
    pub mag_filter: FilterMode,
    pub min_filter: FilterMode,
    pub mipmap_mode: FilterMode,
    pub address_mode_u: AddressMode,
    pub address_mode_v: AddressMode,
    pub address_mode_w: AddressMode,
    pub mip_lod_bias: f32,
    pub max_anisotropy: f32,
    pub compare_enable: bool,
    pub compare_op: CompareOp,
    pub min_lod: f32,
    pub max_lod: f32,
    pub border_color: BorderColor,
    pub unnormalized_coordinates: bool,
}

impl Default for SamplerDesc {
    fn default() -> Self {
        Self {
            mag_filter: FilterMode::default(),
            min_filter: FilterMode::default(),
            mipmap_mode: FilterMode::default(),
            address_mode_u: AddressMode::default(),
            address_mode_v: AddressMode::default(),
            address_mode_w: AddressMode::default(),
            mip_lod_bias: 0.0,
            max_anisotropy: 0.0,
            compare_enable: false,
            compare_op: CompareOp::default(),
            min_lod: 0.0,
            // Bug №124: derived Default gave max_lod=0.0, disabling mips and
            // conflicting with named constructors and render-side defaults.
            max_lod: f32::MAX,
            border_color: BorderColor::default(),
            unnormalized_coordinates: false,
        }
    }
}

impl PartialEq for SamplerDesc {
    fn eq(&self, other: &Self) -> bool {
        self.mag_filter == other.mag_filter
            && self.min_filter == other.min_filter
            && self.mipmap_mode == other.mipmap_mode
            && self.address_mode_u == other.address_mode_u
            && self.address_mode_v == other.address_mode_v
            && self.address_mode_w == other.address_mode_w
            && self.mip_lod_bias.to_bits() == other.mip_lod_bias.to_bits()
            && self.max_anisotropy.to_bits() == other.max_anisotropy.to_bits()
            && self.compare_enable == other.compare_enable
            && self.compare_op == other.compare_op
            && self.min_lod.to_bits() == other.min_lod.to_bits()
            && self.max_lod.to_bits() == other.max_lod.to_bits()
            && self.border_color == other.border_color
            && self.unnormalized_coordinates == other.unnormalized_coordinates
    }
}

impl Eq for SamplerDesc {}

impl Hash for SamplerDesc {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mag_filter.hash(state);
        self.min_filter.hash(state);
        self.mipmap_mode.hash(state);
        self.address_mode_u.hash(state);
        self.address_mode_v.hash(state);
        self.address_mode_w.hash(state);
        self.mip_lod_bias.to_bits().hash(state);
        self.max_anisotropy.to_bits().hash(state);
        self.compare_enable.hash(state);
        self.compare_op.hash(state);
        self.min_lod.to_bits().hash(state);
        self.max_lod.to_bits().hash(state);
        self.border_color.hash(state);
        self.unnormalized_coordinates.hash(state);
    }
}

impl SamplerDesc {
    /// Linear filtered sampler with clamping.
    pub fn linear_clamp() -> Self {
        Self {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_mode: FilterMode::Linear,
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            max_lod: f32::MAX,
            ..Self::default()
        }
    }

    /// Linear filtered sampler with repeat wrapping.
    pub fn linear_repeat() -> Self {
        Self {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_mode: FilterMode::Linear,
            max_lod: f32::MAX,
            ..Self::default()
        }
    }

    /// Anisotropic sampler with repeat wrapping.
    pub fn anisotropic(max_anisotropy: f32) -> Self {
        Self {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_mode: FilterMode::Linear,
            max_anisotropy,
            max_lod: f32::MAX,
            ..Self::default()
        }
    }

    /// Nearest filtered sampler with clamping (good for UI / pixel art).
    pub fn nearest_clamp() -> Self {
        Self {
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            ..Self::default()
        }
    }

    /// Depth comparison sampler for shadow mapping.
    pub fn shadow_compare(compare_op: CompareOp) -> Self {
        Self {
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_mode: FilterMode::Nearest,
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            address_mode_w: AddressMode::ClampToEdge,
            compare_enable: true,
            compare_op,
            max_lod: f32::MAX,
            ..Self::default()
        }
    }

    /// Returns `true` when the sampler description is structurally valid.
    ///
    /// Bug №229: command/record paths can validate cheap sampler invariants.
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }

    /// Cheap structural validation for sampler creation/record paths.
    ///
    /// Bug №229: callers should reject obviously invalid sampler descriptions
    /// before they reach backend creation or command recording.
    ///
    /// Bug №124 note: this is the canonical RHI sampler description
    /// (`rhi::resource::sampler::SamplerDesc`). `render::textures::texture::SamplerDesc`
    /// is a separate, higher-level contract with different fields/semantics.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if !self.mip_lod_bias.is_finite() {
            return Err(RhiError::ValidationError(
                "sampler mip_lod_bias must be finite".into(),
            ));
        }
        if !self.min_lod.is_finite() || !self.max_lod.is_finite() {
            return Err(RhiError::ValidationError(
                "sampler min_lod/max_lod must be finite".into(),
            ));
        }
        if self.min_lod < 0.0 || self.max_lod < self.min_lod {
            return Err(RhiError::ValidationError(format!(
                "sampler LOD range must satisfy 0<=min_lod<=max_lod (got {}..{})",
                self.min_lod, self.max_lod
            )));
        }
        if !self.max_anisotropy.is_finite() || self.max_anisotropy < 0.0 {
            return Err(RhiError::ValidationError(format!(
                "sampler max_anisotropy must be finite and >= 0 (got {})",
                self.max_anisotropy
            )));
        }
        if self.unnormalized_coordinates {
            if self.min_filter != self.mag_filter || self.mipmap_mode != FilterMode::Nearest {
                return Err(RhiError::ValidationError(
                    "unnormalized sampler coordinates require min_filter==mag_filter and mipmap_mode==Nearest"
                        .into(),
                ));
            }
            if self.min_lod != 0.0 || self.max_lod != 0.0 {
                return Err(RhiError::ValidationError(
                    "unnormalized sampler coordinates require min_lod==max_lod==0".into(),
                ));
            }
            if matches!(
                self.address_mode_u,
                AddressMode::Repeat | AddressMode::MirroredRepeat | AddressMode::MirrorClampToEdge
            ) || matches!(
                self.address_mode_v,
                AddressMode::Repeat | AddressMode::MirroredRepeat | AddressMode::MirrorClampToEdge
            ) || matches!(
                self.address_mode_w,
                AddressMode::Repeat | AddressMode::MirroredRepeat | AddressMode::MirrorClampToEdge
            ) {
                return Err(RhiError::ValidationError(
                    "unnormalized sampler coordinates do not support repeat/mirror address modes"
                        .into(),
                ));
            }
            if self.compare_enable {
                return Err(RhiError::ValidationError(
                    "unnormalized sampler coordinates cannot enable compare".into(),
                ));
            }
            if self.max_anisotropy > 1.0 {
                return Err(RhiError::ValidationError(
                    "unnormalized sampler coordinates cannot enable anisotropy".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Sampler resource
#[derive(Debug, Clone)]
pub struct Sampler {
    desc: SamplerDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl PartialEq for Sampler {
    fn eq(&self, other: &Self) -> bool {
        self.desc == other.desc
    }
}

impl Eq for Sampler {}

impl Hash for Sampler {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.desc.hash(state);
    }
}

impl Sampler {
    pub fn new(desc: SamplerDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Bug №229: validated constructor for sampler creation paths.
    pub fn try_new(desc: SamplerDesc) -> crate::error::RhiResult<Self> {
        desc.validate()?;
        Ok(Self::new(desc))
    }

    pub fn from_desc(desc: SamplerDesc) -> Self {
        Self::new(desc)
    }

    /// Bug №229: validated `from_desc` for creation paths that can surface errors.
    pub fn try_from_desc(desc: SamplerDesc) -> crate::error::RhiResult<Self> {
        Self::try_new(desc)
    }

    pub fn desc(&self) -> &SamplerDesc {
        &self.desc
    }

    /// Returns `true` when the sampler performs depth comparison.
    pub fn is_comparison(&self) -> bool {
        self.desc.compare_enable
    }

    /// Returns `true` when the sampler uses any linear filter.
    pub fn is_linear(&self) -> bool {
        self.desc.mag_filter == FilterMode::Linear
            || self.desc.min_filter == FilterMode::Linear
            || self.desc.mipmap_mode == FilterMode::Linear
    }

    /// Returns `true` when the sampler is anisotropic.
    pub fn is_anisotropic(&self) -> bool {
        self.desc.max_anisotropy > 0.0
    }

    /// Returns the native backend handle attached by the active backend, if any.
    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    /// Attaches a native backend handle to this sampler.
    pub(crate) fn set_backend(&mut self, resource: GpuResource) {
        self.backend = Some(resource);
    }

    /// Returns `true` when this sampler is backed by a native GPU sampler.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }
}
