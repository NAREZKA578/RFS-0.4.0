//! Texture Resources
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::types::*;

use super::GpuResource;

/// Texture description
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mip_levels: u32,
    pub array_layers: u32,
    pub format: Format,
    pub usage: TextureUsage,
    pub sample_count: SampleCount,
    pub dimensions: TextureDimensions,
    pub sharing_mode: SharingMode,
    pub queue_family_indices: Vec<u32>,
}

impl TextureDesc {
    /// Returns the number of mip levels available for a texture with the
    /// given dimensions.
    pub fn max_mip_levels(width: u32, height: u32) -> u32 {
        if width == 0 || height == 0 {
            return 1;
        }
        let max_dim = width.max(height);
        32 - max_dim.leading_zeros()
    }

    /// Returns `true` when the descriptor satisfies the core structural
    /// constraints required to create a texture.
    pub fn is_valid(&self) -> bool {
        self.validate().is_ok()
    }

    /// Cheap structural validation for texture creation paths.
    ///
    /// Bug №229: creation paths should reject obviously invalid descriptors
    /// before they reach backend allocation or command recording.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if self.width == 0 || self.height == 0 || self.depth == 0 {
            return Err(RhiError::ValidationError(format!(
                "texture dimensions must be > 0 (got {}x{}x{})",
                self.width, self.height, self.depth
            )));
        }
        if self.array_layers == 0 {
            return Err(RhiError::ValidationError(
                "texture array_layers must be > 0".into(),
            ));
        }
        if self.mip_levels == 0 {
            return Err(RhiError::ValidationError(
                "texture mip_levels must be > 0".into(),
            ));
        }
        let max_dim = match self.dimensions {
            TextureDimensions::D3 => self.width.max(self.height).max(self.depth),
            _ => self.width.max(self.height),
        };
        let max_mips = 32 - max_dim.leading_zeros();
        if self.mip_levels > max_mips {
            return Err(RhiError::ValidationError(format!(
                "texture mip_levels {} exceeds maximum {} for dimensions {}x{}x{}",
                self.mip_levels, max_mips, self.width, self.height, self.depth
            )));
        }
        if self.usage == TextureUsage::empty() {
            return Err(RhiError::ValidationError(
                "texture usage must not be empty".into(),
            ));
        }
        match self.dimensions {
            TextureDimensions::Cube => {
                if self.width != self.height {
                    return Err(RhiError::ValidationError(format!(
                        "cube texture width/height must match (got {}x{})",
                        self.width, self.height
                    )));
                }
                if self.depth != 1 {
                    return Err(RhiError::ValidationError(format!(
                        "cube texture depth must be 1 (got {})",
                        self.depth
                    )));
                }
                if self.array_layers < 6 || !self.array_layers.is_multiple_of(6) {
                    return Err(RhiError::ValidationError(format!(
                        "cube texture array_layers must be a positive multiple of 6 (got {})",
                        self.array_layers
                    )));
                }
            }
            TextureDimensions::D1 => {
                if self.height != 1 || self.depth != 1 {
                    return Err(RhiError::ValidationError(format!(
                        "1D texture height/depth must be 1 (got height={}, depth={})",
                        self.height, self.depth
                    )));
                }
            }
            TextureDimensions::D2 => {
                if self.depth != 1 {
                    return Err(RhiError::ValidationError(format!(
                        "2D texture depth must be 1 (got {})",
                        self.depth
                    )));
                }
            }
            TextureDimensions::D3 => {
                if self.array_layers != 1 {
                    return Err(RhiError::ValidationError(format!(
                        "3D texture array_layers must be 1 (got {})",
                        self.array_layers
                    )));
                }
            }
        }
        if matches!(self.sharing_mode, SharingMode::Concurrent) {
            if self.queue_family_indices.is_empty() {
                return Err(RhiError::ValidationError(
                    "concurrent texture requires at least one queue family index".into(),
                ));
            }
            let mut seen = std::collections::BTreeSet::new();
            if !self.queue_family_indices.iter().all(|q| seen.insert(*q)) {
                return Err(RhiError::ValidationError(
                    "concurrent texture queue family indices must be unique".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Texture resource
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Texture {
    desc: TextureDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl Texture {
    pub fn new(desc: TextureDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Validated constructor for texture creation paths.
    ///
    /// Bug №229: prefer this in creation paths that can surface errors.
    pub fn try_new(desc: TextureDesc) -> crate::error::RhiResult<Self> {
        desc.validate()?;
        Ok(Self::new(desc))
    }

    /// Adopt an image the backend already owns.
    ///
    /// A swapchain image is created by `vkCreateSwapchainKHR`, not by the RHI,
    /// so it arrives here as a raw handle. There is no descriptor to validate
    /// and no memory to own — the swapchain owns both — so this exists purely to
    /// let a presentation image be used wherever a `Texture` is expected, which
    /// is what building a render pass on a swapchain image needs.
    ///
    /// Public because the render layer owns the presentation loop: it holds
    /// the swapchain's raw handles and needs a typed view to clear or draw
    /// into them before the render graph exists.
    pub fn adopt_backend_image(
        width: u32,
        height: u32,
        format: Format,
        dimensions: crate::types::TextureDimensions,
        image: u64,
        image_view: u64,
    ) -> (Self, TextureView) {
        let texture = Texture {
            desc: TextureDesc {
                width,
                height,
                depth: 1,
                mip_levels: 1,
                array_layers: 1,
                format,
                usage: TextureUsage::COLOR_ATTACHMENT,
                sample_count: crate::types::SampleCount::X1,
                // Carried explicitly: defaulting it described an adopted 1D
                // image as 2D, and the view built from the texture then
                // disagreed with the image.
                dimensions,
                ..Default::default()
            },
            backend: Some(GpuResource {
                handle: image,
                memory: image_view,
                memory_offset: 0,
                alloc_size: 0,
                memory_type_index: 0,
                mapped: 0,
                slot: 0,
                generation: 0,
            }),
        };
        let view = TextureView {
            texture: texture.clone(),
            desc: TextureViewDesc {
                texture: texture.clone(),
                format: Some(format),
                view_type: TextureViewType::D2,
                aspects: TextureAspectFlags::COLOR,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: 1,
            },
            backend: Some(GpuResource {
                handle: image_view,
                memory: 0,
                memory_offset: 0,
                alloc_size: 0,
                memory_type_index: 0,
                mapped: 0,
                slot: 0,
                generation: 0,
            }),
        };
        (texture, view)
    }

    pub fn from_desc(desc: TextureDesc) -> Self {
        Self::new(desc)
    }

    /// Wrap an image handle owned by someone else.
    ///
    /// Bug №298. Exists because swapchain images are real `VkImage`s that this
    /// crate did not create and must not destroy, yet every pass that wants to draw
    /// into one needs a typed `Texture` — `Texture` and `TextureView` have no
    /// `as_raw`, and a `TextureView` cannot be rebuilt from a `u64` because it needs
    /// the `Texture` it came from. So a pass holding raw handles could build a
    /// framebuffer for the window but not for an ordinary offscreen texture, and a
    /// window-only path cannot be verified by reading pixels back.
    ///
    /// **Non-owning.** The handle is not registered anywhere, so nothing will
    /// destroy it. Whoever passed it in keeps that responsibility — for swapchain
    /// images that is `Swapchain`, which destroys its views and the chain itself.
    /// Adopting a handle that *is* tracked elsewhere would give two owners and a
    /// double free, so this must only ever be used for handles this crate created
    /// outside its own tracking, i.e. the swapchain.
    pub(crate) fn adopt(desc: TextureDesc, image_handle: u64) -> crate::error::RhiResult<Self> {
        desc.validate()?;
        Ok(Self {
            desc,
            backend: Some(GpuResource {
                handle: image_handle,
                memory: 0,
                memory_offset: 0,
                alloc_size: 0,
                memory_type_index: 0,
                mapped: 0,
                slot: 0,
                generation: 0,
            }),
        })
    }

    pub fn desc(&self) -> &TextureDesc {
        &self.desc
    }
    pub fn width(&self) -> u32 {
        self.desc.width
    }
    pub fn height(&self) -> u32 {
        self.desc.height
    }
    pub fn depth(&self) -> u32 {
        self.desc.depth
    }
    pub fn mip_levels(&self) -> u32 {
        self.desc.mip_levels
    }
    pub fn array_layers(&self) -> u32 {
        self.desc.array_layers
    }
    pub fn format(&self) -> Format {
        self.desc.format
    }
    pub fn sample_count(&self) -> SampleCount {
        self.desc.sample_count
    }

    /// Returns the number of texels covered by the texture at a mip level.
    ///
    /// Returns `(0, 0, 0)` when `mip` is out of range (`mip >= mip_levels`), so
    /// callers can distinguish an invalid index from the last valid mip level
    /// (bug №229: clamping silently hid the error).
    pub fn mip_size(&self, mip: u32) -> (u32, u32, u32) {
        // A shift of 32 or more is undefined for a u32 and panics in a debug
        // build. A texture declaring that many mips has no texels left there
        // anyway, so report "nothing" rather than crashing.
        if mip >= self.desc.mip_levels || mip >= u32::BITS {
            return (0, 0, 0);
        }
        (
            (self.desc.width >> mip).max(1),
            (self.desc.height >> mip).max(1),
            (self.desc.depth >> mip).max(1),
        )
    }

    /// Returns `true` when the texture can be sampled in shaders.
    pub fn is_sampled(&self) -> bool {
        self.desc.usage.contains(TextureUsage::SAMPLED)
    }

    /// Returns `true` when the texture can be written as a storage image.
    pub fn is_storage(&self) -> bool {
        self.desc.usage.contains(TextureUsage::STORAGE)
    }

    /// Returns `true` when the texture is a depth/stencil attachment.
    pub fn is_depth_stencil(&self) -> bool {
        self.desc
            .usage
            .contains(TextureUsage::DEPTH_STENCIL_ATTACHMENT)
    }

    /// Returns `true` when the texture is a color attachment.
    pub fn is_color_attachment(&self) -> bool {
        self.desc.usage.contains(TextureUsage::COLOR_ATTACHMENT)
    }

    /// Returns `true` when the texture is multisampled.
    pub fn is_multisampled(&self) -> bool {
        self.desc.sample_count.as_count() > 1
    }

    /// Returns the native backend handle attached by the active backend, if any.
    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    /// Attaches a native backend handle to this texture.
    pub(crate) fn set_backend(&mut self, resource: GpuResource) {
        self.backend = Some(resource);
    }

    /// Returns `true` when this texture is backed by native GPU memory.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    /// Create a texture view from this texture.
    pub fn create_view(&self, mut desc: TextureViewDesc) -> TextureView {
        // Bug №123: keep the duplicated `TextureViewDesc.texture` field aligned
        // with the texture this view is actually created from.
        desc.texture = self.clone();
        TextureView {
            texture: self.clone(),
            desc,
            backend: None,
        }
    }

    /// Bug №123/#229: validated view creation path.
    pub fn try_create_view(&self, desc: TextureViewDesc) -> crate::error::RhiResult<TextureView> {
        TextureView::try_from_parts(self.clone(), desc)
    }

    /// Create a default (full) view over the whole texture.
    pub fn create_default_view(&self) -> TextureView {
        let view_type = match self.desc.dimensions {
            TextureDimensions::D1 => TextureViewType::D1,
            TextureDimensions::D2 => {
                if self.desc.array_layers > 1 {
                    TextureViewType::D2Array
                } else {
                    TextureViewType::D2
                }
            }
            TextureDimensions::D3 => TextureViewType::D3,
            TextureDimensions::Cube => {
                if self.desc.array_layers > 6 {
                    TextureViewType::CubeArray
                } else {
                    TextureViewType::Cube
                }
            }
        };

        self.create_view(TextureViewDesc {
            texture: self.clone(),
            format: None,
            view_type,
            // What the image actually has: a stencil-only format (S8_UINT)
            // has no depth aspect, and a colour aspect is invalid for it.
            aspects: if self.desc.format.is_depth() {
                TextureAspectFlags::DEPTH
            } else if self.desc.format.is_stencil() {
                TextureAspectFlags::STENCIL
            } else {
                TextureAspectFlags::COLOR
            },
            base_mip_level: 0,
            mip_level_count: self.desc.mip_levels,
            base_array_layer: 0,
            array_layer_count: self.desc.array_layers,
        })
    }
}

/// Texture view description.
///
/// Bug №123: `texture` duplicates the texture the view is created from. This is
/// kept for compatibility, but `TextureView::from_parts` / `Texture::create_view`
/// treat the view's `texture` argument as authoritative and overwrite this field.
/// Callers should prefer constructing views through those APIs.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextureViewDesc {
    /// Compatibility copy of the viewed texture. Authoritative value lives in
    /// `TextureView::texture()`; constructors keep this field synchronized.
    pub texture: Texture,
    pub format: Option<Format>,
    pub view_type: TextureViewType,
    pub aspects: TextureAspectFlags,
    pub base_mip_level: u32,
    pub mip_level_count: u32,
    pub base_array_layer: u32,
    pub array_layer_count: u32,
}

impl TextureViewDesc {
    /// Cheap structural validation against a texture.
    ///
    /// Bug №123/#229: catches out-of-range subresource selections and obvious
    /// format/aspect mismatches. This does not perform full Vulkan view-compatibility
    /// validation.
    pub fn validate(&self, texture: &Texture) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        let desc = texture.desc();
        if !desc.is_valid() {
            return Err(RhiError::ValidationError(
                "texture view references an invalid texture description".into(),
            ));
        }
        if self.aspects.is_empty() {
            return Err(RhiError::ValidationError(
                "texture view aspects must not be empty".into(),
            ));
        }
        // Bug №229: 0 means "remaining" for mip/layer counts (Vulkan/D3D12
        // convention). Treat it as remaining so validation matches creation paths.
        let mip_level_count = if self.mip_level_count == 0 {
            desc.mip_levels
                .checked_sub(self.base_mip_level)
                .ok_or_else(|| {
                    RhiError::ValidationError(format!(
                        "texture view base_mip_level {} exceeds texture mip_levels {}",
                        self.base_mip_level, desc.mip_levels
                    ))
                })?
        } else {
            self.mip_level_count
        };
        let array_layer_count = if self.array_layer_count == 0 {
            desc.array_layers
                .checked_sub(self.base_array_layer)
                .ok_or_else(|| {
                    RhiError::ValidationError(format!(
                        "texture view base_array_layer {} exceeds texture array_layers {}",
                        self.base_array_layer, desc.array_layers
                    ))
                })?
        } else {
            self.array_layer_count
        };
        if mip_level_count == 0 {
            return Err(RhiError::ValidationError(
                "texture view mip_level_count resolves to 0".into(),
            ));
        }
        if array_layer_count == 0 {
            return Err(RhiError::ValidationError(
                "texture view array_layer_count resolves to 0".into(),
            ));
        }
        let mip_end = self
            .base_mip_level
            .checked_add(mip_level_count)
            .ok_or_else(|| {
                RhiError::ValidationError("texture view mip range overflows u32".into())
            })?;
        let layer_end = self
            .base_array_layer
            .checked_add(array_layer_count)
            .ok_or_else(|| {
                RhiError::ValidationError("texture view array layer range overflows u32".into())
            })?;
        if mip_end > desc.mip_levels {
            return Err(RhiError::ValidationError(format!(
                "texture view mip range {}..{} exceeds texture mip_levels {}",
                self.base_mip_level, mip_end, desc.mip_levels
            )));
        }
        if layer_end > desc.array_layers {
            return Err(RhiError::ValidationError(format!(
                "texture view array layer range {}..{} exceeds texture array_layers {}",
                self.base_array_layer, layer_end, desc.array_layers
            )));
        }

        let view_format = self.format.unwrap_or(desc.format);
        if view_format.is_depth() || view_format.is_stencil() {
            if self.aspects.contains(TextureAspectFlags::COLOR) {
                return Err(RhiError::ValidationError(
                    "depth/stencil texture view cannot include COLOR aspect".into(),
                ));
            }
        } else if self
            .aspects
            .intersects(TextureAspectFlags::DEPTH | TextureAspectFlags::STENCIL)
        {
            return Err(RhiError::ValidationError(
                "color texture view cannot include DEPTH/STENCIL aspects".into(),
            ));
        }

        Ok(())
    }

    /// Returns true when the duplicated `texture` field matches the authoritative texture.
    pub fn is_consistent_with(&self, texture: &Texture) -> bool {
        &self.texture == texture
    }

    /// Bug №123: synchronize the duplicated `texture` field with the authoritative texture.
    pub fn normalize(&mut self, texture: &Texture) {
        self.texture = texture.clone();
    }

    /// Bug №123: returns a copy with the duplicated `texture` field synchronized.
    pub fn normalized(mut self, texture: &Texture) -> Self {
        self.normalize(texture);
        self
    }

    /// Bug №123/#229: normalize then validate against the authoritative texture.
    pub fn normalize_and_validate(&mut self, texture: &Texture) -> crate::error::RhiResult<()> {
        self.normalize(texture);
        self.validate(texture)
    }
}

/// Texture view type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureViewType {
    #[default]
    D1,
    D2,
    D3,
    Cube,
    CubeArray,
    D1Array,
    D2Array,
}

/// Texture view
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextureView {
    texture: Texture,
    desc: TextureViewDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl TextureView {
    pub fn from_parts(texture: Texture, mut desc: TextureViewDesc) -> Self {
        // Bug №123: `TextureViewDesc.texture` duplicates the view's texture. Keep
        // the stored copy consistent with the authoritative `texture` argument so
        // callers cannot observe two different textures for the same view.
        desc.texture = texture.clone();
        Self {
            texture,
            desc,
            backend: None,
        }
    }

    /// Bug №123/#229: validated constructor for view creation paths.
    pub fn try_from_parts(
        texture: Texture,
        mut desc: TextureViewDesc,
    ) -> crate::error::RhiResult<Self> {
        desc.normalize_and_validate(&texture)?;
        Ok(Self {
            texture,
            desc,
            backend: None,
        })
    }

    /// Bug №123/#229: validate the view against its authoritative texture.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        self.desc.validate(&self.texture)
    }

    /// Returns the native backend handle attached by the active backend, if any.
    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    /// Attaches a native backend handle to this view.
    pub(crate) fn set_backend(&mut self, resource: GpuResource) {
        self.backend = Some(resource);
    }

    /// Returns `true` when this view is backed by a native GPU image view.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }
    pub fn texture(&self) -> &Texture {
        &self.texture
    }
    pub fn desc(&self) -> &TextureViewDesc {
        &self.desc
    }
    pub fn view_type(&self) -> TextureViewType {
        self.desc.view_type
    }
    pub fn format(&self) -> Format {
        self.desc.format.unwrap_or(self.texture.format())
    }
    pub fn base_mip_level(&self) -> u32 {
        self.desc.base_mip_level
    }
    pub fn mip_level_count(&self) -> u32 {
        self.desc.mip_level_count
    }
    pub fn array_layers(&self) -> u32 {
        self.desc.array_layer_count
    }
}

/// Texture layout
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextureLayout {
    #[default]
    Undefined,
    General,
    ColorAttachmentOptimal,
    TransferSrcOptimal,
    TransferDstOptimal,
    ShaderReadOnlyOptimal,
    DepthStencilAttachmentOptimal,
    DepthStencilReadOnlyOptimal,
    DepthAttachmentOptimal,
    DepthReadOnlyOptimal,
    StencilAttachmentOptimal,
    StencilReadOnlyOptimal,
    Preinitialized,
    PresentSrc,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stencil-only format has no depth aspect, and a colour aspect is
    /// invalid for it, so the default view must name the stencil one.
    #[test]
    fn the_default_view_names_the_stencil_aspect_of_a_stencil_format() {
        let texture = Texture::new(TextureDesc {
            width: 4,
            height: 4,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::S8_UINT,
            usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT,
            ..Default::default()
        });
        assert_eq!(
            texture.create_default_view().desc().aspects,
            TextureAspectFlags::STENCIL
        );
    }
    use crate::types::{
        Format, SampleCount, SharingMode, TextureAspectFlags, TextureDimensions, TextureUsage,
    };

    fn valid_desc() -> TextureDesc {
        TextureDesc {
            width: 64,
            height: 32,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::SAMPLED,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        }
    }

    #[test]
    fn mip_size_returns_zero_for_out_of_range_mip() {
        // Bug №229: clamping silently hid the error; out-of-range must be explicit.
        let tex = Texture::new(TextureDesc {
            mip_levels: 3,
            ..valid_desc()
        });
        assert_eq!(tex.mip_size(0), (64, 32, 1));
        assert_eq!(tex.mip_size(1), (32, 16, 1));
        assert_eq!(tex.mip_size(2), (16, 8, 1));
        assert_eq!(tex.mip_size(3), (0, 0, 0));
        assert_eq!(tex.mip_size(u32::MAX), (0, 0, 0));
    }

    /// A descriptor that bypassed `validate` can declare 32+ mips; shifting a
    /// u32 by that much panicked in debug builds.
    #[test]
    fn mip_size_beyond_the_bit_width_is_zero_not_a_panic() {
        let tex = Texture::new(TextureDesc {
            mip_levels: 40,
            ..valid_desc()
        });
        assert_eq!(tex.mip_size(31), (1, 1, 1));
        assert_eq!(tex.mip_size(32), (0, 0, 0));
        assert_eq!(tex.mip_size(39), (0, 0, 0));
    }

    #[test]
    fn invalid_texture_desc_is_rejected() {
        let mut desc = valid_desc();
        desc.width = 0;
        assert!(desc.validate().is_err());
        assert!(!desc.is_valid());

        let mut desc = valid_desc();
        desc.mip_levels = 0;
        assert!(desc.validate().is_err());

        let mut desc = valid_desc();
        desc.usage = TextureUsage::empty();
        assert!(desc.validate().is_err());

        let mut desc = valid_desc();
        desc.mip_levels = 100;
        assert!(desc.validate().is_err());
    }

    #[test]
    fn try_new_rejects_invalid_desc() {
        let mut desc = valid_desc();
        desc.height = 0;
        assert!(Texture::try_new(desc).is_err());
    }

    #[test]
    fn texture_view_validate_rejects_out_of_range() {
        let tex = Texture::new(TextureDesc {
            mip_levels: 4,
            array_layers: 2,
            ..valid_desc()
        });
        let desc = TextureViewDesc {
            texture: tex.clone(),
            format: None,
            view_type: TextureViewType::D2Array,
            aspects: TextureAspectFlags::COLOR,
            base_mip_level: 2,
            mip_level_count: 4,
            base_array_layer: 0,
            array_layer_count: 1,
        };
        assert!(desc.validate(&tex).is_err());
    }

    #[test]
    fn texture_view_validate_accepts_zero_as_remaining() {
        // Bug №229: 0 means remaining mips/layers in Vulkan/D3D12 conventions.
        let tex = Texture::new(TextureDesc {
            mip_levels: 4,
            array_layers: 2,
            ..valid_desc()
        });
        let desc = TextureViewDesc {
            texture: tex.clone(),
            format: None,
            view_type: TextureViewType::D2Array,
            aspects: TextureAspectFlags::COLOR,
            base_mip_level: 1,
            mip_level_count: 0,
            base_array_layer: 0,
            array_layer_count: 0,
        };
        assert!(desc.validate(&tex).is_ok());
    }
}
