//! Texture
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::rhi::{
    Format, Texture as RhiTexture, TextureUsage as RhiTextureUsage, TextureView as RhiTextureView,
};
use std::sync::Arc;

/// Texture type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureType {
    #[default]
    Texture2D,
    Texture3D,
    TextureCube,
    TextureArray,
    DepthTexture,
    RenderTarget,
}

/// Texture format (maps to RHI format)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureFormat {
    #[default]
    RGBA8,
    RGBA16,
    RGBA32,
    RGB8,
    RGB16,
    RGB32,
    RG8,
    RG16,
    R8,
    R16,
    R32,
    Depth16,
    Depth24,
    Depth32,
    Depth24Stencil8,
    Depth32Stencil8,
}

impl From<TextureFormat> for Format {
    fn from(format: TextureFormat) -> Self {
        match format {
            TextureFormat::RGBA8 => Format::RGBA8_UNORM,
            TextureFormat::RGBA16 => Format::RGBA16_UNORM,
            TextureFormat::RGBA32 => Format::RGBA32_SFLOAT,
            TextureFormat::RGB8 => Format::RGBA8_UNORM,
            TextureFormat::RGB16 => Format::RGBA16_UNORM,
            TextureFormat::RGB32 => Format::R32G32B32_SFLOAT,
            TextureFormat::RG8 => Format::RG8_UNORM,
            TextureFormat::RG16 => Format::RG16_UNORM,
            TextureFormat::R8 => Format::R8_UNORM,
            TextureFormat::R16 => Format::R16_UNORM,
            TextureFormat::R32 => Format::R32_SFLOAT,
            TextureFormat::Depth16 => Format::D16_UNORM,
            TextureFormat::Depth24 => Format::D24_UNORM,
            TextureFormat::Depth32 => Format::D32_SFLOAT,
            TextureFormat::Depth24Stencil8 => Format::D24_UNORM_S8_UINT,
            TextureFormat::Depth32Stencil8 => Format::D32_SFLOAT_S8_UINT,
        }
    }
}

/// Texture usage
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureUsage {
    Diffuse,
    Normal,
    Specular,
    Roughness,
    Metallic,
    AmbientOcclusion,
    Emissive,
    Height,
    Depth,
    Stencil,
    RenderTarget,
    Sampled,
    Storage,
}

impl From<TextureUsage> for RhiTextureUsage {
    fn from(usage: TextureUsage) -> Self {
        match usage {
            TextureUsage::Diffuse
            | TextureUsage::Normal
            | TextureUsage::Specular
            | TextureUsage::Roughness
            | TextureUsage::Metallic
            | TextureUsage::AmbientOcclusion
            | TextureUsage::Emissive
            | TextureUsage::Height
            | TextureUsage::Sampled => RhiTextureUsage::SAMPLED | RhiTextureUsage::TRANSFER_DST,
            // Bug №116: Storage mapped to SAMPLED only, so the STORAGE bit was
            // silently gone — a compute pass that binds the texture to write
            // (SSAO, SSR) received an image without the usage it was promised,
            // and the binding fails validation at best.
            TextureUsage::Storage => {
                RhiTextureUsage::SAMPLED | RhiTextureUsage::STORAGE | RhiTextureUsage::TRANSFER_DST
            }
            TextureUsage::Depth | TextureUsage::Stencil => {
                RhiTextureUsage::DEPTH_STENCIL_ATTACHMENT
                    | RhiTextureUsage::SAMPLED
                    | RhiTextureUsage::TRANSFER_DST
            }
            TextureUsage::RenderTarget => {
                RhiTextureUsage::COLOR_ATTACHMENT
                    | RhiTextureUsage::SAMPLED
                    | RhiTextureUsage::TRANSFER_DST
            }
        }
    }
}

/// Texture wrap mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureWrapMode {
    #[default]
    Repeat,
    MirroredRepeat,
    ClampToEdge,
    ClampToBorder,
}

/// Texture filter mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureFilterMode {
    Nearest,
    #[default]
    Linear,
    NearestMipmapNearest,
    NearestMipmapLinear,
    LinearMipmapNearest,
    LinearMipmapLinear,
    Anisotropic,
}

/// Sampler description
///
/// Bug №124: this is a higher-level texture-manager contract. It is intentionally
/// different from `rhi::resource::sampler::SamplerDesc`; convert at the render/RHI
/// boundary via [`SamplerDesc::to_rhi`].
#[derive(Debug, Clone)]
pub struct SamplerDesc {
    pub wrap_mode: TextureWrapMode,
    pub filter_mode: TextureFilterMode,
    pub anisotropy: f32,
    pub lod_bias: f32,
    pub min_lod: f32,
    pub max_lod: f32,
    pub border_color: [f32; 4],
}

impl Default for SamplerDesc {
    fn default() -> Self {
        Self {
            wrap_mode: TextureWrapMode::Repeat,
            filter_mode: TextureFilterMode::Linear,
            anisotropy: 1.0,
            lod_bias: 0.0,
            min_lod: 0.0,
            max_lod: f32::MAX,
            border_color: [0.0, 0.0, 0.0, 1.0],
        }
    }
}

impl SamplerDesc {
    /// Convert this render-level sampler description to the canonical RHI sampler
    /// description.
    ///
    /// Bug №124: the two types are separate contracts. This bridge preserves the
    /// render-side fields that have direct RHI equivalents; border color is mapped
    /// to the closest RHI enum value.
    pub fn to_rhi(&self) -> crate::rhi::resource::sampler::SamplerDesc {
        use crate::rhi::resource::sampler as rhi_sampler;

        let wrap_mode = match self.wrap_mode {
            TextureWrapMode::Repeat => rhi_sampler::AddressMode::Repeat,
            TextureWrapMode::MirroredRepeat => rhi_sampler::AddressMode::MirroredRepeat,
            TextureWrapMode::ClampToEdge => rhi_sampler::AddressMode::ClampToEdge,
            TextureWrapMode::ClampToBorder => rhi_sampler::AddressMode::ClampToBorder,
        };

        let (mag_filter, min_filter, mipmap_mode) = match self.filter_mode {
            TextureFilterMode::Nearest => (
                rhi_sampler::FilterMode::Nearest,
                rhi_sampler::FilterMode::Nearest,
                rhi_sampler::FilterMode::Nearest,
            ),
            TextureFilterMode::Linear => (
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
            ),
            TextureFilterMode::NearestMipmapNearest => (
                rhi_sampler::FilterMode::Nearest,
                rhi_sampler::FilterMode::Nearest,
                rhi_sampler::FilterMode::Nearest,
            ),
            TextureFilterMode::NearestMipmapLinear => (
                rhi_sampler::FilterMode::Nearest,
                rhi_sampler::FilterMode::Nearest,
                rhi_sampler::FilterMode::Linear,
            ),
            TextureFilterMode::LinearMipmapNearest => (
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Nearest,
            ),
            TextureFilterMode::LinearMipmapLinear => (
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
            ),
            TextureFilterMode::Anisotropic => (
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
                rhi_sampler::FilterMode::Linear,
            ),
        };

        let border_color = match self.border_color {
            [r, g, b, a] if r <= 0.0 && g <= 0.0 && b <= 0.0 && a <= 0.0 => {
                rhi_sampler::BorderColor::FloatTransparentBlack
            }
            [r, g, b, _] if r <= 0.0 && g <= 0.0 && b <= 0.0 => {
                rhi_sampler::BorderColor::FloatOpaqueBlack
            }
            [r, g, b, _] if r >= 1.0 && g >= 1.0 && b >= 1.0 => {
                rhi_sampler::BorderColor::FloatOpaqueWhite
            }
            _ => rhi_sampler::BorderColor::FloatTransparentBlack,
        };

        rhi_sampler::SamplerDesc {
            mag_filter,
            min_filter,
            mipmap_mode,
            address_mode_u: wrap_mode,
            address_mode_v: wrap_mode,
            address_mode_w: wrap_mode,
            mip_lod_bias: self.lod_bias,
            max_anisotropy: self.anisotropy,
            compare_enable: false,
            compare_op: rhi_sampler::CompareOp::Never,
            min_lod: self.min_lod,
            max_lod: self.max_lod,
            border_color,
            unnormalized_coordinates: false,
        }
    }
}

impl From<SamplerDesc> for crate::rhi::resource::sampler::SamplerDesc {
    fn from(desc: SamplerDesc) -> Self {
        desc.to_rhi()
    }
}

impl From<&SamplerDesc> for crate::rhi::resource::sampler::SamplerDesc {
    fn from(desc: &SamplerDesc) -> Self {
        desc.to_rhi()
    }
}

/// Refuse the formats the RHI cannot express honestly.
///
/// `RGB8`/`RGB16` used to be mapped to `RGBA8_UNORM`/`RGBA16_UNORM`: a texture
/// that says three channels while the GPU image has four, so the caller's
/// tightly packed RGB data failed the upload's size contract and the texture
/// sampled as whatever was never written. There is no 3-channel 8/16-bit
/// format in the RHI's vocabulary, so the honest answer is a refusal that
/// names the alternatives. `RGB32` is real (`R32G32B32_SFLOAT`) and passes.
fn validate_format(name: &str, format: TextureFormat) -> crate::rhi::RhiResult<()> {
    match format {
        TextureFormat::RGB8 | TextureFormat::RGB16 => {
            Err(crate::rhi::RhiError::NotSupported(format!(
                "texture '{name}': {format:?} has no RHI equivalent (no 3-channel \
                 8/16-bit unorm format); use RGBA8/RGBA16 or RGB32"
            )))
        }
        _ => Ok(()),
    }
}

/// Texture struct (wraps RHI texture)
#[derive(Debug, Clone)]
pub struct Texture {
    pub name: String,
    pub texture_type: TextureType,
    pub format: TextureFormat,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub layers: u32,
    pub mip_levels: u32,
    pub usage: TextureUsage,
    /// RHI texture
    pub rhi_texture: Arc<RhiTexture>,
    /// Default view
    pub default_view: Arc<RhiTextureView>,
    /// Sampler
    pub sampler: Option<Arc<crate::rhi::Sampler>>,
}

impl Texture {
    /// Create a new texture.
    ///
    /// Returns the backend's refusal (bug №642) instead of a handle-less
    /// stand-in: the old signature had nowhere to carry a failed
    /// `create_texture`, so a texture that could not be created looked
    /// exactly like one that was.
    pub fn new(
        name: &str,
        texture_type: TextureType,
        format: TextureFormat,
        width: u32,
        height: u32,
        depth: u32,
        layers: u32,
        mip_levels: u32,
        usage: TextureUsage,
        device: &Arc<crate::rhi::Device>,
    ) -> crate::rhi::RhiResult<Self> {
        validate_format(name, format)?;
        let rhi_format = Format::from(format);
        let rhi_usage = RhiTextureUsage::from(usage);
        let dimensions = match texture_type {
            TextureType::Texture3D => crate::rhi::TextureDimensions::D3,
            TextureType::TextureCube => crate::rhi::TextureDimensions::Cube,
            _ => crate::rhi::TextureDimensions::D2,
        };
        let desc = crate::rhi::TextureDesc {
            width,
            height,
            depth,
            mip_levels,
            array_layers: layers.max(1),
            format: rhi_format,
            usage: rhi_usage,
            sample_count: crate::rhi::SampleCount::X1,
            dimensions,
            sharing_mode: crate::rhi::SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        };

        let rhi_texture = device.create_texture_from_desc(&desc).map_err(|e| {
            crate::rhi::RhiError::BackendError(format!("the texture '{name}': {e}"))
        })?;

        let rhi_texture = Arc::new(rhi_texture);
        let view_desc = crate::rhi::TextureViewDesc {
            texture: (*rhi_texture).clone(),
            format: None,
            view_type: match rhi_texture.desc().dimensions {
                crate::rhi::TextureDimensions::D1 => crate::rhi::TextureViewType::D1,
                crate::rhi::TextureDimensions::D2 => {
                    if rhi_texture.desc().array_layers > 1 {
                        crate::rhi::TextureViewType::D2Array
                    } else {
                        crate::rhi::TextureViewType::D2
                    }
                }
                crate::rhi::TextureDimensions::D3 => crate::rhi::TextureViewType::D3,
                crate::rhi::TextureDimensions::Cube => {
                    if rhi_texture.desc().array_layers > 6 {
                        crate::rhi::TextureViewType::CubeArray
                    } else {
                        crate::rhi::TextureViewType::Cube
                    }
                }
            },
            aspects: if rhi_texture.desc().format.is_depth() {
                crate::rhi::TextureAspectFlags::DEPTH
            } else {
                crate::rhi::TextureAspectFlags::COLOR
            },
            base_mip_level: 0,
            mip_level_count: rhi_texture.desc().mip_levels,
            base_array_layer: 0,
            array_layer_count: rhi_texture.desc().array_layers,
        };
        let default_view = Arc::new(
            device
                .create_texture_view(&rhi_texture, &view_desc)
                .map_err(|e| {
                    crate::rhi::RhiError::BackendError(format!(
                        "the texture '{name}' default view: {e}"
                    ))
                })?,
        );

        Ok(Self {
            name: name.to_string(),
            texture_type,
            format,
            width,
            height,
            depth,
            layers,
            mip_levels,
            usage,
            rhi_texture,
            default_view,
            sampler: None,
        })
    }

    /// Create a 2D texture
    pub fn new_2d(
        name: &str,
        format: TextureFormat,
        width: u32,
        height: u32,
        usage: TextureUsage,
        device: &Arc<crate::rhi::Device>,
    ) -> crate::rhi::RhiResult<Self> {
        Self::new(
            name,
            TextureType::Texture2D,
            format,
            width,
            height,
            1,
            1,
            1,
            usage,
            device,
        )
    }

    /// Create a cube texture
    pub fn new_cube(
        name: &str,
        format: TextureFormat,
        size: u32,
        mip_levels: u32,
        usage: TextureUsage,
        device: &Arc<crate::rhi::Device>,
    ) -> crate::rhi::RhiResult<Self> {
        Self::new(
            name,
            TextureType::TextureCube,
            format,
            size,
            size,
            1,
            6,
            mip_levels,
            usage,
            device,
        )
    }

    /// Create a depth texture
    pub fn new_depth(
        name: &str,
        width: u32,
        height: u32,
        device: &Arc<crate::rhi::Device>,
    ) -> crate::rhi::RhiResult<Self> {
        Self::new_2d(
            name,
            TextureFormat::Depth32,
            width,
            height,
            TextureUsage::Depth,
            device,
        )
    }

    /// Create a render target texture
    pub fn new_render_target(
        name: &str,
        width: u32,
        height: u32,
        format: TextureFormat,
        device: &Arc<crate::rhi::Device>,
    ) -> crate::rhi::RhiResult<Self> {
        Self::new_2d(
            name,
            format,
            width,
            height,
            TextureUsage::RenderTarget,
            device,
        )
    }

    /// Get the RHI texture
    pub fn rhi_texture(&self) -> &Arc<RhiTexture> {
        &self.rhi_texture
    }

    /// Get the default view
    pub fn default_view(&self) -> &Arc<RhiTextureView> {
        &self.default_view
    }

    /// Create a sampler.
    ///
    /// Returns the backend's refusal (bug №642) instead of dropping it: a
    /// sampler that could not be created used to look installed while it
    /// sampled nothing.
    pub fn create_sampler(
        &mut self,
        device: &Arc<crate::rhi::Device>,
        desc: &SamplerDesc,
    ) -> crate::rhi::RhiResult<()> {
        // Bug №124: convert at render/RHI boundary instead of dropping LOD/border/mipmap fields.
        let rhi_desc = desc.to_rhi();
        let sampler = device.create_sampler_from_desc(&rhi_desc).map_err(|e| {
            crate::rhi::RhiError::BackendError(format!("the sampler for '{}': {e}", self.name))
        })?;
        self.sampler = Some(Arc::new(sampler));
        Ok(())
    }

    /// Get the sampler
    pub fn sampler(&self) -> Option<&Arc<crate::rhi::Sampler>> {
        self.sampler.as_ref()
    }

    /// Get width
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Get height
    pub fn height(&self) -> u32 {
        self.height
    }

    /// Get depth
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// Get format
    pub fn format(&self) -> TextureFormat {
        self.format
    }

    /// Get texture type
    pub fn texture_type(&self) -> TextureType {
        self.texture_type
    }

    /// Upload data to the texture
    ///
    /// Returns whether the texture now holds `data`. The failure used to be
    /// dropped, leaving a texture that sampled as whatever it held before.
    #[must_use]
    pub fn upload_data(&self, data: &[u8], device: &Arc<crate::rhi::Device>) -> bool {
        device.upload_texture(&self.rhi_texture, data).is_ok()
    }
}

/// Texture builder
pub struct TextureBuilder {
    name: String,
    texture_type: TextureType,
    format: TextureFormat,
    width: u32,
    height: u32,
    depth: u32,
    layers: u32,
    mip_levels: u32,
    usage: TextureUsage,
}

impl TextureBuilder {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            texture_type: TextureType::Texture2D,
            format: TextureFormat::RGBA8,
            width: 1,
            height: 1,
            depth: 1,
            layers: 1,
            mip_levels: 1,
            usage: TextureUsage::Diffuse,
        }
    }

    pub fn texture_type(mut self, texture_type: TextureType) -> Self {
        self.texture_type = texture_type;
        self
    }

    pub fn format(mut self, format: TextureFormat) -> Self {
        self.format = format;
        self
    }

    pub fn size(mut self, width: u32, height: u32) -> Self {
        self.width = width;
        self.height = height;
        self
    }

    pub fn depth(mut self, depth: u32) -> Self {
        self.depth = depth;
        self
    }

    pub fn layers(mut self, layers: u32) -> Self {
        self.layers = layers;
        self
    }

    pub fn mip_levels(mut self, mip_levels: u32) -> Self {
        self.mip_levels = mip_levels;
        self
    }

    pub fn usage(mut self, usage: TextureUsage) -> Self {
        self.usage = usage;
        self
    }

    pub fn build(self, device: &Arc<crate::rhi::Device>) -> crate::rhi::RhiResult<Texture> {
        Texture::new(
            &self.name,
            self.texture_type,
            self.format,
            self.width,
            self.height,
            self.depth,
            self.layers,
            self.mip_levels,
            self.usage,
            device,
        )
    }
}

#[cfg(test)]
mod bug_116 {
    use super::*;

    // Bug №116: Storage mapped to SAMPLED and dropped the STORAGE bit.
    #[test]
    fn storage_usage_keeps_the_storage_bit() {
        let usage = RhiTextureUsage::from(TextureUsage::Storage);
        assert!(usage.contains(RhiTextureUsage::STORAGE));
        assert!(usage.contains(RhiTextureUsage::SAMPLED));
    }

    // The 3-channel 8/16-bit formats have no RHI format; creation refuses
    // them instead of silently widening to four channels.
    #[test]
    fn three_channel_formats_without_an_rhi_equivalent_are_refused() {
        assert!(validate_format("rgb", TextureFormat::RGB8).is_err());
        assert!(validate_format("rgb", TextureFormat::RGB16).is_err());
        // The 32-bit one is a real RHI format and must pass.
        assert!(validate_format("rgb", TextureFormat::RGB32).is_ok());
        assert!(validate_format("rgba", TextureFormat::RGBA8).is_ok());
    }

    #[test]
    fn other_usages_keep_their_role_and_allow_uploads() {
        assert_eq!(
            RhiTextureUsage::from(TextureUsage::Diffuse),
            RhiTextureUsage::SAMPLED | RhiTextureUsage::TRANSFER_DST
        );
        assert!(RhiTextureUsage::from(TextureUsage::Depth)
            .contains(RhiTextureUsage::DEPTH_STENCIL_ATTACHMENT | RhiTextureUsage::TRANSFER_DST));
        assert!(RhiTextureUsage::from(TextureUsage::RenderTarget)
            .contains(RhiTextureUsage::COLOR_ATTACHMENT | RhiTextureUsage::TRANSFER_DST));
        // Negative control: a texture that CPU data can be uploaded into must
        // always carry the copy-destination bit.
        assert!(
            RhiTextureUsage::from(TextureUsage::Sampled).contains(RhiTextureUsage::TRANSFER_DST)
        );
    }
}
