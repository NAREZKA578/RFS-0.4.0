//! Resources the renderer samples: registered textures, fonts and the glyph
//! atlas, plus the descriptor sets that point the textured pipeline at them.

use std::sync::Arc;

use crate::descriptor::{DescriptorInfo, DescriptorSet, DescriptorWrite};
use crate::pipeline::GraphicsPipeline;
use crate::resource::Texture;
use crate::ui::text::{UiFont, UiTextLayout, UiTextStyle};
use crate::ui::{UiError, UiResult};

use super::types::UI_UNIFORM_SIZE;
use super::UiRenderer;

impl UiRenderer {
    pub fn add_texture(&mut self, id: u64, texture: Arc<Texture>) {
        if let Some(existing) = self.texture_cache.get(&id) {
            if Arc::ptr_eq(existing, &texture) {
                // Bug №835: same texture identity+id - keep cached view/set/write state.
                return;
            }
        }
        self.needs_rebuild = true;
        // A newly registered image has not been moved to the sampled layout yet,
        // even if an earlier texture carried the same id.
        self.transitioned_images.remove(&id);
        // Bug №835: invalidate cached view/descriptor for replaced texture id.
        if let Some(view) = self.image_views.remove(&id) {
            self.device.release_texture_view(&view);
        }
        if let Some(set) = self.image_descriptor_sets.remove(&id) {
            self.device.release_descriptor_set(&set);
        }
        self.image_descriptor_sets_written.remove(&id);
        self.texture_cache.insert(id, texture);
    }

    /// Register a font under `name`, replacing any font already registered
    /// under it.
    ///
    /// The name is what [`crate::ui::UiCommand::Text`] refers to; `None` means the
    /// default font, which is whichever was registered first if several are.
    pub fn register_font(&mut self, name: &str, font: Box<dyn UiFont>) {
        self.fonts.insert(name.to_string(), font);
        if self.default_font.is_none() {
            self.default_font = Some(name.to_string());
        }
        self.needs_rebuild = true;
    }

    /// Choose the face [`crate::ui::UiCommand::Text`] uses when it names none.
    ///
    /// `register_font` makes the first registered face the default, which is
    /// the placeholder bitmap font when that is installed first. A client
    /// that ships a real typeface wants it as the default instead, while the
    /// placeholder stays registered for the menus that name it explicitly.
    /// Returns `false` (and changes nothing) for an unregistered name.
    pub fn set_default_font(&mut self, name: &str) -> bool {
        if !self.fonts.contains_key(name) {
            return false;
        }
        if self.default_font.as_deref() != Some(name) {
            self.default_font = Some(name.to_string());
            self.needs_rebuild = true;
        }
        true
    }

    /// Attach the glyph atlas the fonts were rasterised into.
    ///
    /// Dimensions are in texels and are required: glyph rectangles from the
    /// layout are texel rectangles and cannot be turned into UVs without them.
    pub fn set_atlas(&mut self, texture: Arc<Texture>, width: u32, height: u32) {
        if let Some((old, ow, oh)) = self.atlas.as_ref() {
            if Arc::ptr_eq(old, &texture) && *ow == width && *oh == height {
                return;
            }
        }
        if let Some(view) = self.atlas_view.take() {
            self.device.release_texture_view(&view);
        }
        if let Some((old, _, _)) = self.atlas.take() {
            if !Arc::ptr_eq(&old, &texture) {
                self.device.release_texture(&old);
            }
        }
        self.atlas = Some((texture, width, height));
        self.text_descriptors_written = false; // Bug #801/#835
        self.needs_rebuild = true;
    }

    /// Remove the atlas. Subsequent text is reported as skipped rather than
    /// sampling a texture that is no longer bound.
    pub fn clear_atlas(&mut self) {
        let had_atlas = self.atlas.is_some() || self.atlas_view.is_some();
        if let Some(view) = self.atlas_view.take() {
            self.device.release_texture_view(&view);
        }
        if let Some((atlas, _, _)) = self.atlas.take() {
            self.device.release_texture(&atlas);
        }
        self.text_descriptors_written = false; // Bug #801/#835
        if had_atlas {
            self.needs_rebuild = true;
        }
    }

    pub fn has_atlas(&self) -> bool {
        self.atlas.is_some()
    }

    /// Creates the R8 coverage texture an atlas lives in. Shared by every
    /// font installer: glyph coverage is single-channel, the fragment shader
    /// samples it as alpha, and `R8` keeps three quarters of the bytes from
    /// being replicated colour.
    fn create_atlas_texture(
        &self,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> UiResult<Arc<Texture>> {
        let texture = self
            .device
            .create_texture(
                width,
                height,
                1,
                crate::types::Format::R8_UNORM,
                crate::types::TextureUsage::SAMPLED | crate::types::TextureUsage::TRANSFER_DST,
                1,
            )
            .map_err(|e| UiError::BackendError(format!("UI atlas texture: {e}")))?;
        self.device
            .upload_texture(&texture, pixels)
            .map_err(|e| UiError::BackendError(format!("UI atlas upload: {e}")))?;
        Ok(Arc::new(texture))
    }

    /// Rasterises `font`'s atlas to a texture and registers it, as `name`.
    ///
    /// Why this is one call: `register_font` and `set_atlas` are two halves of
    /// one fact, and in practice only the first was ever reachable. A renderer
    /// with a font and no atlas reports every string as skipped, and a renderer
    /// with an atlas and no font never looks at it — both states are silent, and
    /// nothing in the tree put them together. The bitmap font owns its own atlas
    /// data, so the pairing is not optional here; it is the point.
    ///
    /// Text drawn before this call is still counted as skipped, and `push_text`
    /// starts working after it. Replacing this with a TTF font means passing
    /// that font's atlas instead, and nothing above changes.
    ///
    /// `R8` rather than a colour format: glyph coverage is single-channel, and
    /// the fragment shader samples it as alpha, so three quarters of the atlas
    /// would be replicated bytes.
    pub fn install_bitmap_font(&mut self, name: &str) -> UiResult<()> {
        let font = crate::ui::bitmap_font::UiBitmapFont::new();
        let (w, h) = (font.atlas_width(), font.atlas_height());
        let texture = self.create_atlas_texture(font.atlas_pixels(), w, h)?;
        self.register_font(name, Box::new(font));
        self.set_atlas(texture, w, h);
        Ok(())
    }

    /// The rasterised-font form of [`Self::install_bitmap_font`]: registers
    /// `font` under `name` and uploads the atlas its glyph rectangles live
    /// in — any `R8` coverage image the caller rasterised outside `rhi`.
    ///
    /// The uploaded image becomes THE one atlas the text path samples, so
    /// every font registered against it must point its rectangles inside
    /// this image. That is the composite-atlas arrangement: several faces,
    /// one texture, and the draw path re-writes the descriptor set from
    /// `self.atlas` every frame text is drawn, so a later swap is picked up
    /// immediately.
    pub fn install_font_atlas(
        &mut self,
        name: &str,
        font: Box<dyn UiFont>,
        pixels: &[u8],
        width: u32,
        height: u32,
    ) -> UiResult<()> {
        let texture = self.create_atlas_texture(pixels, width, height)?;
        self.register_font(name, font);
        self.set_atlas(texture, width, height);
        Ok(())
    }

    /// Lay `text` out with the named font and queue the resulting glyphs.
    ///
    /// Returns the layout so a caller can measure it, or `None` when the text
    /// cannot be drawn — no font by that name, or no atlas.
    pub fn push_text(
        &mut self,
        text: &str,
        font: Option<&str>,
        style: &UiTextStyle,
        origin: [f32; 2],
    ) -> Option<UiTextLayout> {
        let name = font.or(self.default_font.as_deref())?;
        let found = self.fonts.get(name)?;
        let layout = UiTextLayout::layout(text, found.as_ref(), style, origin);
        // Queued by value for drawing, and a copy handed back so the caller can
        // measure it. Cloning a layout is a Vec of small Copy structs, cheaper
        // than laying the same string out twice.
        self.pending_text.push((layout.clone(), style.color));
        self.needs_rebuild = true;
        Some(layout)
    }

    pub fn remove_texture(&mut self, id: u64) -> Option<Arc<Texture>> {
        self.transitioned_images.remove(&id);
        if let Some(view) = self.image_views.remove(&id) {
            self.device.release_texture_view(&view);
        }
        if let Some(set) = self.image_descriptor_sets.remove(&id) {
            self.device.release_descriptor_set(&set);
        }
        self.image_descriptor_sets_written.remove(&id);
        let removed = self.texture_cache.remove(&id);
        if removed.is_some() {
            self.needs_rebuild = true;
        }
        removed
    }

    /// Point the text descriptor set at the current atlas and sampler.
    pub(super) fn write_text_descriptors(
        &mut self,
        _pipeline: &GraphicsPipeline,
        set: &DescriptorSet,
        atlas: &Arc<Texture>,
    ) -> UiResult<()> {
        use crate::resource::sampler::{AddressMode, FilterMode};

        // Zero, not 1.0.
        //
        // The Vulkan backend enables anisotropy only when
        // `max_anisotropy > 1.0` *and* the device exposes the
        // `samplerAnisotropy` feature. 1.0 is one sample, i.e. no anisotropy,
        // and a non-zero anisotropyEnable without the feature is
        // `VUID-VkSamplerCreateInfo-anisotropyEnable-01070`. Zero leaves
        // anisotropy off, which is what the glyph atlas wants anyway.
        let sampler = if let Some(sampler) = &self.ui_sampler {
            sampler.clone()
        } else {
            let sampler = self
                .device
                .create_sampler(AddressMode::ClampToEdge, FilterMode::Linear, 0.0)
                .map_err(|e| UiError::BackendError(format!("UI text sampler: {e}")))?;
            self.ui_sampler = Some(sampler.clone());
            sampler
        };
        let view = if let Some(view) = &self.atlas_view {
            view.clone()
        } else {
            let view = self
                .device
                .create_texture_view(atlas.as_ref(), atlas.create_default_view().desc())
                .map_err(|e| UiError::BackendError(format!("UI texture view: {e}")))?;
            self.atlas_view = Some(view.clone());
            view
        };

        self.device
            .write_descriptors(
                set,
                &[
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(
                            self.gpu
                                .as_ref()
                                .ok_or(UiError::RendererNotInitialized)?
                                .uniform_buffer
                                .clone(),
                            0,
                            UI_UNIFORM_SIZE,
                        )],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(view, None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 2,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Sampler(sampler)],
                    },
                ],
            )
            .map_err(|e| UiError::BackendError(format!("UI text descriptor write: {e}")))?;
        Ok(())
    }

    /// The descriptor set that samples the texture registered under `texture_id`.
    ///
    /// One set per texture, cached, because the layout is the text layout
    /// (uniform, texture, sampler) and only the texture differs between images.
    /// Rebuilding it every frame would allocate a new set per frame and grow
    /// without bound.
    pub(super) fn image_descriptor_set(&mut self, texture_id: u64) -> UiResult<DescriptorSet> {
        if let Some(set) = self.image_descriptor_sets.get(&texture_id) {
            return Ok(set.clone());
        }
        let layout = self
            .gpu
            .as_ref()
            .and_then(|g| g.text_descriptor_layout.clone())
            .ok_or(UiError::RendererNotInitialized)?;
        let set = self
            .device
            .create_descriptor_set(&layout)
            .map_err(|e| UiError::BackendError(format!("UI image descriptor set: {e}")))?;
        self.image_descriptor_sets.insert(texture_id, set.clone());
        Ok(set)
    }

    /// Points `set` at the texture registered under `texture_id`.
    ///
    /// The same three bindings the atlas uses - uniform at 0, sampled texture at
    /// 1, sampler at 2 - so the textured pipeline serves both glyphs and images
    /// without a second layout.
    pub(super) fn write_image_descriptors(
        &mut self,
        set: &DescriptorSet,
        texture_id: u64,
    ) -> UiResult<()> {
        use crate::resource::sampler::{AddressMode, FilterMode};

        let texture = self
            .texture_cache
            .get(&texture_id)
            .cloned()
            .ok_or_else(|| UiError::BackendError(format!("unknown UI texture {texture_id}")))?;
        // See `write_text_descriptors` for why the anisotropy argument is 0.
        let sampler = if let Some(sampler) = &self.ui_sampler {
            sampler.clone()
        } else {
            let sampler = self
                .device
                .create_sampler(AddressMode::ClampToEdge, FilterMode::Linear, 0.0)
                .map_err(|e| UiError::BackendError(format!("UI image sampler: {e}")))?;
            self.ui_sampler = Some(sampler.clone());
            sampler
        };
        let view = if let Some(view) = self.image_views.get(&texture_id) {
            view.clone()
        } else {
            let view = self
                .device
                .create_texture_view(texture.as_ref(), texture.create_default_view().desc())
                .map_err(|e| UiError::BackendError(format!("UI texture view: {e}")))?;
            self.image_views.insert(texture_id, view.clone());
            view
        };
        let uniform = self
            .gpu
            .as_ref()
            .ok_or(UiError::RendererNotInitialized)?
            .uniform_buffer
            .clone();

        self.device
            .write_descriptors(
                set,
                &[
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 0,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Buffer(uniform, 0, UI_UNIFORM_SIZE)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 1,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Texture(view, None)],
                    },
                    DescriptorWrite {
                        dst_set: set.clone(),
                        dst_binding: 2,
                        dst_array_element: 0,
                        descriptors: vec![DescriptorInfo::Sampler(sampler)],
                    },
                ],
            )
            .map_err(|e| UiError::BackendError(format!("UI image descriptor write: {e}")))
    }
}
