//! Barriers
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! ## Dirty-transition / barrier invariant (Баг№858)
//!
//! RHI does not currently have a separate formal soundness model that proves
//! "every write is covered by a barrier". The effective contract is:
//! - command recording emits explicit barriers/transitions where required;
//! - backends compute/emit per-texture, whole-range barriers for recorded
//!   transitions;
//! - callers must not rely on implicit cross-pass visibility beyond recorded
//!   barriers and queue submissions.
//!
//! This is documentation of the current invariant, not an automated proof.
//! Changes to resource state tracking should preserve this contract or replace
//! it with an explicit validated model/tests.

use crate::resource::texture::TextureLayout;
use crate::resource::{Buffer, Texture};
use crate::types::*;

/// Memory barrier
#[derive(Debug, Clone, Default)]
pub struct MemoryBarrier {
    pub src_access: AccessFlags,
    pub dst_access: AccessFlags,
}

/// Queue family ignored sentinel for ownership-transfer barrier fields.
///
/// Vulkan `VK_QUEUE_FAMILY_IGNORED` has the same numeric value as
/// `VK_SUBPASS_EXTERNAL` (`u32::MAX`), but the semantic domain differs.
pub const QUEUE_FAMILY_IGNORED: u32 = u32::MAX;

/// Buffer barrier
///
/// Bug №125: `src_queue_family_index` / `dst_queue_family_index` added with
/// `QUEUE_FAMILY_IGNORED` default. Ownership-transfer validation is still minimal.
#[derive(Debug, Clone)]
pub struct BufferBarrier {
    pub buffer: Buffer,
    pub src_access: AccessFlags,
    pub dst_access: AccessFlags,
    pub offset: u64,
    pub size: u64,
    pub src_queue_family_index: u32,
    pub dst_queue_family_index: u32,
}

impl Default for BufferBarrier {
    fn default() -> Self {
        Self {
            buffer: Buffer::default(),
            src_access: AccessFlags::empty(),
            dst_access: AccessFlags::empty(),
            offset: 0,
            size: 0,
            src_queue_family_index: QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: QUEUE_FAMILY_IGNORED,
        }
    }
}

impl BufferBarrier {
    /// Creates a buffer barrier with explicit queue-family indices and range.
    pub fn new(
        buffer: Buffer,
        src_access: AccessFlags,
        dst_access: AccessFlags,
        offset: u64,
        size: u64,
    ) -> Self {
        Self {
            buffer,
            src_access,
            dst_access,
            offset,
            size,
            src_queue_family_index: QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: QUEUE_FAMILY_IGNORED,
        }
    }

    /// Whole-buffer barrier with ignored queue families.
    pub fn whole(buffer: Buffer, src_access: AccessFlags, dst_access: AccessFlags) -> Self {
        Self::new(buffer, src_access, dst_access, 0, 0)
    }

    /// Sets explicit queue-family indices for ownership transfer.
    pub fn with_queue_families(mut self, src: u32, dst: u32) -> Self {
        self.src_queue_family_index = src;
        self.dst_queue_family_index = dst;
        self
    }

    /// Returns true when the barrier carries explicit queue-family ownership transfer indices.
    pub fn is_ownership_transfer(&self) -> bool {
        self.src_queue_family_index != QUEUE_FAMILY_IGNORED
            || self.dst_queue_family_index != QUEUE_FAMILY_IGNORED
    }

    /// Cheap structural validation (Bug №125/#229).
    ///
    /// Validates buffer description, offset/size bounds, and queue-family field
    /// pairing. Does not perform full Vulkan synchronization or ownership-transfer
    /// stage/access validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        self.buffer.desc().validate()?;
        if self.size != 0 {
            let end = self.offset.checked_add(self.size).ok_or_else(|| {
                RhiError::ValidationError("buffer barrier offset+size overflows u64".into())
            })?;
            if end > self.buffer.desc().size {
                return Err(RhiError::ValidationError(format!(
                    "buffer barrier range {}..{} exceeds buffer size {}",
                    self.offset,
                    end,
                    self.buffer.desc().size
                )));
            }
        } else if self.offset > self.buffer.desc().size {
            return Err(RhiError::ValidationError(format!(
                "buffer barrier offset {} exceeds buffer size {}",
                self.offset,
                self.buffer.desc().size
            )));
        }

        let src_ignored = self.src_queue_family_index == QUEUE_FAMILY_IGNORED;
        let dst_ignored = self.dst_queue_family_index == QUEUE_FAMILY_IGNORED;
        if src_ignored != dst_ignored {
            return Err(RhiError::ValidationError(format!(
                "buffer barrier queue family indices must both be QUEUE_FAMILY_IGNORED or both be explicit (got src={}, dst={})",
                self.src_queue_family_index, self.dst_queue_family_index
            )));
        }
        Ok(())
    }
}

/// Subresource range for texture barriers.
///
/// Bug №125: `TextureBarrier` previously had no subresource range, so backends
/// had to assume whole-image transitions. `mip_level_count` / `layer_count` use
/// `u32::MAX` as a "remaining" sentinel, matching Vulkan's
/// `VK_REMAINING_MIP_LEVELS` / `VK_REMAINING_ARRAY_LAYERS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureSubresourceRange {
    pub aspects: TextureAspectFlags,
    pub base_mip_level: u32,
    pub mip_level_count: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

/// Sentinel meaning "all remaining mip levels/layers" in a subresource range.
pub const SUBRESOURCE_REMAINING: u32 = u32::MAX;

impl Default for TextureSubresourceRange {
    fn default() -> Self {
        Self {
            aspects: TextureAspectFlags::COLOR,
            base_mip_level: 0,
            mip_level_count: SUBRESOURCE_REMAINING,
            base_array_layer: 0,
            layer_count: SUBRESOURCE_REMAINING,
        }
    }
}

impl TextureSubresourceRange {
    /// Creates an explicit subresource range.
    pub const fn new(
        aspects: TextureAspectFlags,
        base_mip_level: u32,
        mip_level_count: u32,
        base_array_layer: u32,
        layer_count: u32,
    ) -> Self {
        Self {
            aspects,
            base_mip_level,
            mip_level_count,
            base_array_layer,
            layer_count,
        }
    }

    /// Whole-image range with the given aspect mask.
    pub fn all(aspects: TextureAspectFlags) -> Self {
        Self {
            aspects,
            ..Self::default()
        }
    }

    /// Whole color subresource range.
    pub fn color() -> Self {
        Self::all(TextureAspectFlags::COLOR)
    }

    /// Whole depth subresource range.
    pub fn depth() -> Self {
        Self::all(TextureAspectFlags::DEPTH)
    }

    /// Whole depth-stencil subresource range.
    pub fn depth_stencil() -> Self {
        Self::all(TextureAspectFlags::DEPTH | TextureAspectFlags::STENCIL)
    }

    /// Single mip/layer range.
    pub const fn single_mip_layer(
        aspects: TextureAspectFlags,
        mip_level: u32,
        array_layer: u32,
    ) -> Self {
        Self {
            aspects,
            base_mip_level: mip_level,
            mip_level_count: 1,
            base_array_layer: array_layer,
            layer_count: 1,
        }
    }

    /// Returns true when mip/layer counts use the remaining sentinel.
    pub const fn has_remaining_sentinels(&self) -> bool {
        self.mip_level_count == SUBRESOURCE_REMAINING || self.layer_count == SUBRESOURCE_REMAINING
    }

    /// Resolves `u32::MAX` sentinels against the actual texture counts.
    pub fn resolved(&self, texture_mip_levels: u32, texture_array_layers: u32) -> Self {
        let mip_level_count = if self.mip_level_count == SUBRESOURCE_REMAINING {
            texture_mip_levels.saturating_sub(self.base_mip_level)
        } else {
            self.mip_level_count
        };
        let layer_count = if self.layer_count == SUBRESOURCE_REMAINING {
            texture_array_layers.saturating_sub(self.base_array_layer)
        } else {
            self.layer_count
        };
        Self {
            aspects: self.aspects,
            base_mip_level: self.base_mip_level,
            mip_level_count,
            base_array_layer: self.base_array_layer,
            layer_count,
        }
    }

    /// Cheap structural validation against a texture description.
    pub fn validate(&self, texture: &Texture) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        let desc = texture.desc();
        if self.aspects.is_empty() {
            return Err(RhiError::ValidationError(
                "texture barrier subresource_range.aspects must not be empty".into(),
            ));
        }

        let fmt = desc.format;
        let fmt_is_depth = fmt.is_depth();
        let fmt_is_stencil = fmt.is_stencil();
        // Allow the common default `COLOR` aspect on depth/stencil formats - many
        // call sites use `..Default::default()` and backends can infer the correct
        // aspect from the format. Keep validation permissive here to avoid dropping
        // valid barriers; backends resolve/defend as needed.
        let default_color_on_depth =
            self.aspects == TextureAspectFlags::COLOR && (fmt_is_depth || fmt_is_stencil);
        let all_aspects = self.aspects.contains(TextureAspectFlags::COLOR)
            && self.aspects.contains(TextureAspectFlags::DEPTH)
            && self.aspects.contains(TextureAspectFlags::STENCIL);
        if !default_color_on_depth && !all_aspects {
            if self.aspects.contains(TextureAspectFlags::COLOR) && (fmt_is_depth || fmt_is_stencil)
            {
                return Err(RhiError::ValidationError(format!(
                    "texture barrier subresource_range.aspects {:?} include COLOR for depth/stencil format {:?}",
                    self.aspects, fmt
                )));
            }
            if self
                .aspects
                .intersects(TextureAspectFlags::DEPTH | TextureAspectFlags::STENCIL)
                && !(fmt_is_depth || fmt_is_stencil)
            {
                return Err(RhiError::ValidationError(format!(
                    "texture barrier subresource_range.aspects {:?} include depth/stencil for color format {:?}",
                    self.aspects, fmt
                )));
            }
            if self.aspects.contains(TextureAspectFlags::DEPTH) && !fmt_is_depth {
                return Err(RhiError::ValidationError(format!(
                    "texture barrier subresource_range.aspects {:?} include DEPTH but format {:?} has no depth aspect",
                    self.aspects, fmt
                )));
            }
            if self.aspects.contains(TextureAspectFlags::STENCIL) && !fmt_is_stencil {
                return Err(RhiError::ValidationError(format!(
                    "texture barrier subresource_range.aspects {:?} include STENCIL but format {:?} has no stencil aspect",
                    self.aspects, fmt
                )));
            }
        }
        if self.base_mip_level >= desc.mip_levels {
            return Err(RhiError::ValidationError(format!(
                "texture barrier base_mip_level {} is out of range for {} mip levels",
                self.base_mip_level, desc.mip_levels
            )));
        }
        if self.base_array_layer >= desc.array_layers {
            return Err(RhiError::ValidationError(format!(
                "texture barrier base_array_layer {} is out of range for {} array layers",
                self.base_array_layer, desc.array_layers
            )));
        }
        let mip_count = if self.mip_level_count == SUBRESOURCE_REMAINING {
            desc.mip_levels.saturating_sub(self.base_mip_level)
        } else {
            self.mip_level_count
        };
        let layer_count = if self.layer_count == SUBRESOURCE_REMAINING {
            desc.array_layers.saturating_sub(self.base_array_layer)
        } else {
            self.layer_count
        };
        if mip_count == 0 {
            return Err(RhiError::ValidationError(
                "texture barrier subresource_range.mip_level_count resolves to 0".into(),
            ));
        }
        if layer_count == 0 {
            return Err(RhiError::ValidationError(
                "texture barrier subresource_range.layer_count resolves to 0".into(),
            ));
        }
        let mip_end = self.base_mip_level.checked_add(mip_count).ok_or_else(|| {
            RhiError::ValidationError("texture barrier mip range overflows u32".into())
        })?;
        let layer_end = self
            .base_array_layer
            .checked_add(layer_count)
            .ok_or_else(|| {
                RhiError::ValidationError("texture barrier array layer range overflows u32".into())
            })?;
        if mip_end > desc.mip_levels {
            return Err(RhiError::ValidationError(format!(
                "texture barrier mip range {}..{} exceeds texture mip_levels {}",
                self.base_mip_level, mip_end, desc.mip_levels
            )));
        }
        if layer_end > desc.array_layers {
            return Err(RhiError::ValidationError(format!(
                "texture barrier array layer range {}..{} exceeds texture array_layers {}",
                self.base_array_layer, layer_end, desc.array_layers
            )));
        }
        Ok(())
    }
}

/// Texture barrier
///
/// Bug №125: `src_queue_family_index` / `dst_queue_family_index` added with
/// `QUEUE_FAMILY_IGNORED` default. `subresource_range` is now present with a
/// whole-image default; backends outside this scope still need to consume it.
#[derive(Debug, Clone)]
pub struct TextureBarrier {
    pub texture: Texture,
    pub src_access: AccessFlags,
    pub dst_access: AccessFlags,
    pub old_layout: TextureLayout,
    pub new_layout: TextureLayout,
    pub src_queue_family_index: u32,
    pub dst_queue_family_index: u32,
    pub subresource_range: TextureSubresourceRange,
}

impl Default for TextureBarrier {
    fn default() -> Self {
        Self {
            texture: Texture::default(),
            src_access: AccessFlags::empty(),
            dst_access: AccessFlags::empty(),
            old_layout: TextureLayout::Undefined,
            new_layout: TextureLayout::Undefined,
            src_queue_family_index: QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: QUEUE_FAMILY_IGNORED,
            subresource_range: TextureSubresourceRange::default(),
        }
    }
}

impl TextureBarrier {
    /// Creates a whole-texture layout transition barrier with ignored queue families.
    pub fn transition(
        texture: Texture,
        src_access: AccessFlags,
        dst_access: AccessFlags,
        old_layout: TextureLayout,
        new_layout: TextureLayout,
    ) -> Self {
        Self {
            texture,
            src_access,
            dst_access,
            old_layout,
            new_layout,
            src_queue_family_index: QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: QUEUE_FAMILY_IGNORED,
            subresource_range: TextureSubresourceRange::default(),
        }
    }

    /// Whole-texture barrier using a color subresource range by default.
    pub fn whole(
        texture: Texture,
        src_access: AccessFlags,
        dst_access: AccessFlags,
        old_layout: TextureLayout,
        new_layout: TextureLayout,
    ) -> Self {
        Self::transition(texture, src_access, dst_access, old_layout, new_layout)
    }

    /// Sets an explicit subresource range.
    pub fn with_subresource_range(mut self, subresource_range: TextureSubresourceRange) -> Self {
        self.subresource_range = subresource_range;
        self
    }

    /// Sets explicit queue-family indices for ownership transfer.
    pub fn with_queue_families(mut self, src: u32, dst: u32) -> Self {
        self.src_queue_family_index = src;
        self.dst_queue_family_index = dst;
        self
    }

    /// Returns true when the barrier carries explicit queue-family ownership transfer indices.
    pub fn is_ownership_transfer(&self) -> bool {
        self.src_queue_family_index != QUEUE_FAMILY_IGNORED
            || self.dst_queue_family_index != QUEUE_FAMILY_IGNORED
    }

    /// Cheap validation for texture barrier layout/usage/queue/subresource consistency.
    ///
    /// Bug №125/#229: validates layout/usage compatibility, queue-family field
    /// pairing, and subresource range bounds. It does not attempt full Vulkan
    /// synchronization or ownership-transfer stage/access validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;
        use crate::types::TextureUsage;

        if !self.texture.desc().is_valid() {
            return Err(RhiError::ValidationError(
                "texture barrier references an invalid texture description".into(),
            ));
        }

        let usage = self.texture.desc().usage;
        let fmt = self.texture.desc().format;
        let is_depth = fmt.is_depth() || fmt.is_stencil();

        let layout_ok = |layout: TextureLayout| -> bool {
            match layout {
                TextureLayout::Undefined
                | TextureLayout::General
                | TextureLayout::Preinitialized
                | TextureLayout::PresentSrc => true,
                TextureLayout::ColorAttachmentOptimal => {
                    usage.contains(TextureUsage::COLOR_ATTACHMENT) && !is_depth
                }
                TextureLayout::ShaderReadOnlyOptimal => usage.contains(TextureUsage::SAMPLED),
                TextureLayout::TransferSrcOptimal => usage.contains(TextureUsage::TRANSFER_SRC),
                TextureLayout::TransferDstOptimal => usage.contains(TextureUsage::TRANSFER_DST),
                TextureLayout::DepthStencilAttachmentOptimal
                | TextureLayout::DepthStencilReadOnlyOptimal
                | TextureLayout::DepthAttachmentOptimal
                | TextureLayout::DepthReadOnlyOptimal
                | TextureLayout::StencilAttachmentOptimal
                | TextureLayout::StencilReadOnlyOptimal => is_depth,
            }
        };

        if !layout_ok(self.old_layout) {
            return Err(RhiError::ValidationError(format!(
                "texture barrier old_layout {:?} is incompatible with texture usage {:?}/format {:?}",
                self.old_layout, usage, fmt
            )));
        }
        if !layout_ok(self.new_layout) {
            return Err(RhiError::ValidationError(format!(
                "texture barrier new_layout {:?} is incompatible with texture usage {:?}/format {:?}",
                self.new_layout, usage, fmt
            )));
        }

        let src_ignored = self.src_queue_family_index == QUEUE_FAMILY_IGNORED;
        let dst_ignored = self.dst_queue_family_index == QUEUE_FAMILY_IGNORED;
        if src_ignored != dst_ignored {
            return Err(RhiError::ValidationError(format!(
                "texture barrier queue family indices must both be QUEUE_FAMILY_IGNORED or both be explicit (got src={}, dst={})",
                self.src_queue_family_index, self.dst_queue_family_index
            )));
        }

        self.subresource_range.validate(&self.texture)?;
        Ok(())
    }
}

/// Pipeline barrier
#[derive(Debug, Clone, Default)]
pub struct PipelineBarrier {
    pub src_stage: PipelineStage,
    pub dst_stage: PipelineStage,
    pub memory_barriers: Vec<MemoryBarrier>,
    pub buffer_barriers: Vec<BufferBarrier>,
    pub texture_barriers: Vec<TextureBarrier>,
}

/// Buffer copy region
#[derive(Debug, Clone, Default)]
pub struct BufferCopy {
    pub src_offset: u64,
    pub dst_offset: u64,
    pub size: u64,
}

/// Image subresource layers for buffer-texture copies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureSubresourceLayers {
    pub aspects: TextureAspectFlags,
    pub mip_level: u32,
    pub base_array_layer: u32,
    pub layer_count: u32,
}

impl Default for TextureSubresourceLayers {
    fn default() -> Self {
        Self {
            aspects: TextureAspectFlags::COLOR,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
        }
    }
}

/// Buffer to texture copy region.
///
/// Fields default to "whole texture, mip 0/layer 0, tightly packed buffer"
/// when zero/defaulted where that is unambiguous. `image_extent` uses an
/// all-zero sentinel meaning "use destination mip extent"; partial-zero
/// extents are ambiguous and rejected by [`BufferTextureCopy::validate`].
#[derive(Debug, Clone, Default)]
pub struct BufferTextureCopy {
    pub buffer_offset: u64,
    /// Bytes per row in buffer; 0 means tightly packed (inferred by backend).
    pub buffer_row_length: u32,
    /// Rows per image slice in buffer; 0 means tightly packed/inferred.
    pub buffer_image_height: u32,
    pub image_subresource: TextureSubresourceLayers,
    pub image_offset: Offset3D,
    /// Copy extent in texels; all components zero means "use destination mip extent".
    /// Partial-zero extents are rejected by validation as ambiguous.
    pub image_extent: Extent3D,
    /// Byte size hint. 0 means inferred from extent/format/layout.
    pub size: u64,
}

impl TextureSubresourceLayers {
    /// Cheap structural validation against a texture description (Bug №125).
    ///
    /// Checks aspect/format compatibility and mip/layer bounds. Does not validate
    /// buffer layout/pitch semantics; those are copy-specific.
    pub fn validate(&self, texture: &Texture) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        let desc = texture.desc();
        if !desc.is_valid() {
            return Err(RhiError::ValidationError(
                "buffer_to_texture destination texture description is invalid".into(),
            ));
        }
        if self.aspects.is_empty() {
            return Err(RhiError::ValidationError(
                "buffer_to_texture image_subresource.aspects must not be empty".into(),
            ));
        }

        let fmt = desc.format;
        let fmt_is_depth = fmt.is_depth();
        let fmt_is_stencil = fmt.is_stencil();
        // Allow the common default `COLOR` aspect on depth/stencil formats, as
        // TextureSubresourceRange does, so callers using Default are not rejected.
        let default_color_on_depth =
            self.aspects == TextureAspectFlags::COLOR && (fmt_is_depth || fmt_is_stencil);
        let all_aspects = self.aspects.contains(TextureAspectFlags::COLOR)
            && self.aspects.contains(TextureAspectFlags::DEPTH)
            && self.aspects.contains(TextureAspectFlags::STENCIL);
        if !default_color_on_depth && !all_aspects {
            if self.aspects.contains(TextureAspectFlags::COLOR) && (fmt_is_depth || fmt_is_stencil)
            {
                return Err(RhiError::ValidationError(format!(
                    "buffer_to_texture image_subresource.aspects {:?} include COLOR for depth/stencil format {:?}",
                    self.aspects, fmt
                )));
            }
            if self
                .aspects
                .intersects(TextureAspectFlags::DEPTH | TextureAspectFlags::STENCIL)
                && !(fmt_is_depth || fmt_is_stencil)
            {
                return Err(RhiError::ValidationError(format!(
                    "buffer_to_texture image_subresource.aspects {:?} include depth/stencil for color format {:?}",
                    self.aspects, fmt
                )));
            }
            if self.aspects.contains(TextureAspectFlags::DEPTH) && !fmt_is_depth {
                return Err(RhiError::ValidationError(format!(
                    "buffer_to_texture image_subresource.aspects {:?} include DEPTH but format {:?} has no depth aspect",
                    self.aspects, fmt
                )));
            }
            if self.aspects.contains(TextureAspectFlags::STENCIL) && !fmt_is_stencil {
                return Err(RhiError::ValidationError(format!(
                    "buffer_to_texture image_subresource.aspects {:?} include STENCIL but format {:?} has no stencil aspect",
                    self.aspects, fmt
                )));
            }
        }

        if self.layer_count == 0 {
            return Err(RhiError::ValidationError(
                "buffer_to_texture image_subresource.layer_count must be > 0".into(),
            ));
        }
        if self.mip_level >= desc.mip_levels {
            return Err(RhiError::ValidationError(format!(
                "buffer_to_texture mip_level {} is out of range for texture with {} mip levels",
                self.mip_level, desc.mip_levels
            )));
        }
        let layer_end = self
            .base_array_layer
            .checked_add(self.layer_count)
            .ok_or_else(|| {
                RhiError::ValidationError(
                    "buffer_to_texture subresource layer range overflows u32".into(),
                )
            })?;
        if layer_end > desc.array_layers {
            return Err(RhiError::ValidationError(format!(
                "buffer_to_texture subresource layer range {}..{} exceeds texture array_layers {}",
                self.base_array_layer, layer_end, desc.array_layers
            )));
        }
        Ok(())
    }
}

impl BufferTextureCopy {
    /// Cheap structural validation for a buffer-to-texture copy region (Bug №125).
    ///
    /// Validates buffer/texture descriptions, subresource bounds, image offset/extent
    /// bounds, and buffer range when `size` is explicit. Preserves command
    /// semantics: `size == 0` means inferred; all-zero `image_extent` means "use
    /// destination mip extent". Partial-zero extents are rejected as ambiguous.
    pub fn validate(&self, src: &Buffer, dst: &Texture) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        src.desc().validate()?;
        self.image_subresource.validate(dst)?;

        if self.size != 0 {
            let end = self.buffer_offset.checked_add(self.size).ok_or_else(|| {
                RhiError::ValidationError(
                    "buffer_to_texture buffer_offset+size overflows u64".into(),
                )
            })?;
            if end > src.desc().size {
                return Err(RhiError::ValidationError(format!(
                    "buffer_to_texture buffer range {}..{} exceeds src size {}",
                    self.buffer_offset,
                    end,
                    src.desc().size
                )));
            }
        } else if self.buffer_offset > src.desc().size {
            return Err(RhiError::ValidationError(format!(
                "buffer_to_texture buffer_offset {} exceeds src size {}",
                self.buffer_offset,
                src.desc().size
            )));
        }

        let mip_size = dst.mip_size(self.image_subresource.mip_level);
        if mip_size == (0, 0, 0) {
            return Err(RhiError::ValidationError(format!(
                "buffer_to_texture mip_level {} is out of range for texture with {} mip levels",
                self.image_subresource.mip_level,
                dst.mip_levels()
            )));
        }

        let extent = match (
            self.image_extent.width == 0,
            self.image_extent.height == 0,
            self.image_extent.depth == 0,
        ) {
            (true, true, true) => Extent3D {
                width: mip_size.0,
                height: mip_size.1,
                depth: mip_size.2,
            },
            (false, false, false) => self.image_extent,
            _ => {
                return Err(RhiError::ValidationError(format!(
                    "buffer_to_texture image_extent components must be all-zero (use destination mip extent) or all-nonzero; got [{}, {}, {}]",
                    self.image_extent.width,
                    self.image_extent.height,
                    self.image_extent.depth
                )));
            }
        };

        if self.image_offset.x < 0 || self.image_offset.y < 0 || self.image_offset.z < 0 {
            return Err(RhiError::ValidationError(
                "buffer_to_texture image_offset must be >= 0".into(),
            ));
        }
        let ox = self.image_offset.x as u32;
        let oy = self.image_offset.y as u32;
        let oz = self.image_offset.z as u32;
        let ex = ox.checked_add(extent.width).ok_or_else(|| {
            RhiError::ValidationError("buffer_to_texture image offset+extent overflows u32".into())
        })?;
        let ey = oy.checked_add(extent.height).ok_or_else(|| {
            RhiError::ValidationError("buffer_to_texture image offset+extent overflows u32".into())
        })?;
        let ez = oz.checked_add(extent.depth).ok_or_else(|| {
            RhiError::ValidationError("buffer_to_texture image offset+extent overflows u32".into())
        })?;
        if ex > mip_size.0 || ey > mip_size.1 || ez > mip_size.2 {
            return Err(RhiError::ValidationError(format!(
                "buffer_to_texture image range [{},{},{}]..[{},{},{}] exceeds mip {} extent [{},{},{}]",
                ox,
                oy,
                oz,
                ex,
                ey,
                ez,
                self.image_subresource.mip_level,
                mip_size.0,
                mip_size.1,
                mip_size.2
            )));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::buffer::BufferDesc;
    use crate::resource::texture::TextureDesc;

    fn make_buffer(size: u64) -> Buffer {
        Buffer::new(BufferDesc {
            size,
            usage: BufferUsage::TRANSFER_SRC,
            memory_flags: MemoryPropertyFlags::HOST_VISIBLE,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
    }

    fn make_texture(width: u32, height: u32, format: Format) -> Texture {
        let usage = if format.is_depth() || format.is_stencil() {
            TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::TRANSFER_DST
        } else {
            TextureUsage::TRANSFER_DST | TextureUsage::SAMPLED
        };
        Texture::new(TextureDesc {
            width,
            height,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format,
            usage,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
    }

    fn valid_copy() -> BufferTextureCopy {
        BufferTextureCopy {
            buffer_offset: 0,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: TextureSubresourceLayers::default(),
            image_offset: Offset3D { x: 0, y: 0, z: 0 },
            image_extent: Extent3D {
                width: 4,
                height: 4,
                depth: 1,
            },
            size: 0,
        }
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_accepts_valid_region() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        valid_copy()
            .validate(&src, &dst)
            .expect("valid buffer->texture copy should pass");
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_zero_layer_count() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_subresource.layer_count = 0;
        let err = copy
            .validate(&src, &dst)
            .expect_err("layer_count == 0 must be rejected");
        assert!(
            format!("{err}").contains("layer_count must be > 0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_mip_out_of_range() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_subresource.mip_level = 1;
        let err = copy
            .validate(&src, &dst)
            .expect_err("out-of-range mip must be rejected");
        assert!(
            format!("{err}").contains("mip_level"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_offset_extent_oob() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_offset.x = 2;
        copy.image_extent.width = 4; // 2+4 > 4
        let err = copy
            .validate(&src, &dst)
            .expect_err("offset+extent outside mip must be rejected");
        assert!(
            format!("{err}").contains("exceeds mip"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_negative_offset() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_offset.x = -1;
        let err = copy
            .validate(&src, &dst)
            .expect_err("negative image_offset must be rejected");
        assert!(
            format!("{err}").contains("image_offset must be >= 0"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_buffer_overflow() {
        let src = make_buffer(16);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.size = 32;
        let err = copy
            .validate(&src, &dst)
            .expect_err("buffer range exceeding src size must be rejected");
        assert!(
            format!("{err}").contains("exceeds src size"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_buffer_texture_copy_zero_extent_means_full_mip() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_extent = Extent3D {
            width: 0,
            height: 0,
            depth: 0,
        };
        copy.validate(&src, &dst)
            .expect("zero image_extent should be treated as destination mip extent");
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_partial_zero_extent() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_extent = Extent3D {
            width: 0,
            height: 4,
            depth: 1,
        };
        let err = copy
            .validate(&src, &dst)
            .expect_err("partial-zero image_extent must be rejected");
        let msg = format!("{err}");
        assert!(
            msg.contains("all-zero") && msg.contains("all-nonzero"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn bug_125_buffer_texture_copy_validate_rejects_aspect_format_mismatch() {
        let src = make_buffer(1024);
        let dst = make_texture(4, 4, Format::RGBA8_UNORM);
        let mut copy = valid_copy();
        copy.image_subresource.aspects = TextureAspectFlags::DEPTH;
        let err = copy
            .validate(&src, &dst)
            .expect_err("depth aspect on color format must be rejected");
        assert!(
            format!("{err}").contains("depth/stencil for color format"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_buffer_barrier_validate_rejects_queue_family_pairing_mismatch() {
        let buffer = make_buffer(256);
        let barrier =
            BufferBarrier::whole(buffer, AccessFlags::SHADER_WRITE, AccessFlags::SHADER_READ)
                .with_queue_families(0, QUEUE_FAMILY_IGNORED);
        let err = barrier
            .validate()
            .expect_err("mismatched queue-family indices must be rejected");
        let msg = format!("{err}");
        assert!(
            msg.contains("both be QUEUE_FAMILY_IGNORED or both be explicit"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn bug_125_buffer_barrier_validate_rejects_offset_beyond_size() {
        let buffer = make_buffer(64);
        let barrier = BufferBarrier::new(
            buffer,
            AccessFlags::SHADER_WRITE,
            AccessFlags::SHADER_READ,
            65,
            0,
        );
        let err = barrier
            .validate()
            .expect_err("offset beyond buffer size must be rejected");
        assert!(
            format!("{err}").contains("exceeds buffer size"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_texture_barrier_validate_rejects_queue_family_pairing_mismatch() {
        let texture = make_texture(4, 4, Format::RGBA8_UNORM);
        let barrier = TextureBarrier::whole(
            texture,
            AccessFlags::SHADER_WRITE,
            AccessFlags::SHADER_READ,
            TextureLayout::General,
            TextureLayout::ShaderReadOnlyOptimal,
        )
        .with_queue_families(QUEUE_FAMILY_IGNORED, 1);
        let err = barrier
            .validate()
            .expect_err("mismatched queue-family indices must be rejected");
        let msg = format!("{err}");
        assert!(
            msg.contains("both be QUEUE_FAMILY_IGNORED or both be explicit"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn bug_125_texture_barrier_validate_rejects_layout_usage_incompatible() {
        let texture = make_texture(4, 4, Format::RGBA8_UNORM);
        let barrier = TextureBarrier::whole(
            texture,
            AccessFlags::SHADER_WRITE,
            AccessFlags::SHADER_READ,
            TextureLayout::ColorAttachmentOptimal,
            TextureLayout::ShaderReadOnlyOptimal,
        );
        let err = barrier
            .validate()
            .expect_err("color attachment layout on non-color-attachment texture must be rejected");
        assert!(
            format!("{err}").contains("incompatible with texture usage"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn bug_125_texture_barrier_validate_rejects_subresource_out_of_range() {
        let texture = make_texture(4, 4, Format::RGBA8_UNORM);
        let barrier = TextureBarrier::whole(
            texture,
            AccessFlags::SHADER_WRITE,
            AccessFlags::SHADER_READ,
            TextureLayout::General,
            TextureLayout::ShaderReadOnlyOptimal,
        )
        .with_subresource_range(TextureSubresourceRange::single_mip_layer(
            TextureAspectFlags::COLOR,
            1, // texture has 1 mip level, so mip 1 is out of range
            0,
        ));
        let err = barrier
            .validate()
            .expect_err("out-of-range subresource range must be rejected");
        assert!(
            format!("{err}").contains("base_mip_level"),
            "unexpected error: {err}"
        );
    }
}
