//! Per-subresource image layout tracking and the statements that feed it.

use super::tracking::TrackedKind;
use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::convert;
use crate::backend::vulkan::record::copy_aspect_for;
use ash::vk;

/// A tracked object plus the device memory backing it, if any.
///
/// Tracked Vulkan object for deterministic release.
///
/// For suballocated buffer/image memory, `alloc_size > 0` and the memory is
/// freed through `MemoryAllocator` (page-based suballocator, #720). Page memory
/// may be persistently mapped; do not `vkUnmapMemory` on it during release.
/// One image's layout state.
///
/// Vulkan tracks layouts per subresource (aspect, mip, array layer), so one
/// value is only a summary. `uniform` is that summary while every subresource
/// agrees; `exceptions` holds the ones that do not (a partial barrier wrote
/// them). A query answers only when every subresource of the asked window
/// agrees, so a caller never gets a confident answer for a mixed image.
#[derive(Debug, Clone, Default)]
pub(crate) struct LayoutState {
    uniform: Option<vk::ImageLayout>,
    exceptions: std::collections::HashMap<(u32, u32, u32), vk::ImageLayout>,
}

/// Above this many expanded entries a window is not tracked: the state
/// becomes "unknown", which is honest and bounded (a huge image must not turn
/// one barrier into millions of map entries).
const MAX_LAYOUT_ENTRIES: usize = 4096;

impl LayoutState {
    /// The layout of the whole image, when there is one.
    pub(crate) fn whole(&self) -> Option<vk::ImageLayout> {
        if self.exceptions.is_empty() {
            self.uniform
        } else {
            None
        }
    }

    /// Record a statement about the whole image (a complete barrier, or the
    /// final state an upload leaves behind).
    pub(crate) fn note_whole(&mut self, layout: vk::ImageLayout) {
        self.uniform = Some(layout);
        self.exceptions.clear();
    }

    /// Record that a window is now in `layout`.
    ///
    /// `aspects` is a bit mask of the aspects the statement covers and
    /// `required_aspects` every aspect the image's format has: a window that
    /// spans all mips and layers but only some aspects is still partial. Only
    /// a statement that covers everything collapses back to the summary.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note(
        &mut self,
        layout: vk::ImageLayout,
        aspects: u32,
        required_aspects: u32,
        base_mip: u32,
        mips: u32,
        base_layer: u32,
        layers: u32,
        mip_levels: u32,
        array_layers: u32,
    ) {
        if aspects == 0 || mips == 0 || layers == 0 {
            return;
        }
        let entries = aspects.count_ones() as u64 * u64::from(mips) * u64::from(layers);
        if entries > MAX_LAYOUT_ENTRIES as u64 {
            self.uniform = None;
            self.exceptions.clear();
            return;
        }
        if base_mip == 0
            && base_layer == 0
            && mips >= mip_levels
            && layers >= array_layers
            && aspects & required_aspects == required_aspects
        {
            self.uniform = Some(layout);
            self.exceptions.clear();
            return;
        }
        for aspect in aspect_bits(aspects) {
            for mip in base_mip..base_mip.saturating_add(mips) {
                for layer in base_layer..base_layer.saturating_add(layers) {
                    self.exceptions.insert((aspect, mip, layer), layout);
                }
            }
        }
        // Deeper levels of the same value carry no information.
        if let Some(uniform) = self.uniform {
            self.exceptions.retain(|_, held| *held != uniform);
        }
    }

    /// What a window is in, when every subresource of it agrees.
    ///
    /// `None` means "mixed or unknown": callers must treat it as no fact, not
    /// as `UNDEFINED` (naming `UNDEFINED` in a barrier discards contents).
    ///
    /// The entry point for the next step of the plan (a barrier generated from
    /// this state instead of a caller-named `oldLayout`).
    #[allow(dead_code)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn query(
        &self,
        aspects: u32,
        base_mip: u32,
        mips: u32,
        base_layer: u32,
        layers: u32,
    ) -> Option<vk::ImageLayout> {
        if self.exceptions.is_empty() {
            return self.uniform;
        }
        let mut answer: Option<vk::ImageLayout> = None;
        for aspect in aspect_bits(aspects) {
            for mip in base_mip..base_mip.saturating_add(mips) {
                for layer in base_layer..base_layer.saturating_add(layers) {
                    let layout = self
                        .exceptions
                        .get(&(aspect, mip, layer))
                        .copied()
                        .or(self.uniform)?;
                    match answer {
                        None => answer = Some(layout),
                        Some(held) if held != layout => return None,
                        _ => {}
                    }
                }
            }
        }
        answer
    }
}

/// The set bits of an aspect mask, as numbers.
fn aspect_bits(mask: u32) -> impl Iterator<Item = u32> {
    (0..32).filter(move |bit| mask & (1 << bit) != 0)
}

/// A Vulkan aspect mask in the bit encoding the layout map uses
/// (the render-side `TextureAspectFlags`).
pub(crate) fn aspect_key_from_vk(mask: vk::ImageAspectFlags) -> u32 {
    let mut key = 0u32;
    if mask.contains(vk::ImageAspectFlags::COLOR) {
        key |= crate::types::TextureAspectFlags::COLOR.bits();
    }
    if mask.contains(vk::ImageAspectFlags::DEPTH) {
        key |= crate::types::TextureAspectFlags::DEPTH.bits();
    }
    if mask.contains(vk::ImageAspectFlags::STENCIL) {
        key |= crate::types::TextureAspectFlags::STENCIL.bits();
    }
    key
}

/// Where a command list's layout statements are written.
///
/// Two readers: the device's tracker after a successful submit (the durable
/// fact), and a per-list overlay while recording, so a later barrier in the
/// same list sees what an earlier one did. One description of the effects,
/// [`note_command_layouts`], serves both and they cannot drift apart.
pub(crate) trait LayoutSink {
    fn note_whole(&self, image: u64, layout: vk::ImageLayout);
    #[allow(clippy::too_many_arguments)]
    fn note_window(
        &self,
        image: u64,
        layout: vk::ImageLayout,
        aspects: u32,
        required_aspects: u32,
        base_mip: u32,
        mips: u32,
        base_layer: u32,
        layers: u32,
        mip_levels: u32,
        array_layers: u32,
    );
}

impl LayoutSink for VulkanLogicalDeviceResource {
    fn note_whole(&self, image: u64, layout: vk::ImageLayout) {
        self.note_image_layout(image, layout);
    }

    #[allow(clippy::too_many_arguments)]
    fn note_window(
        &self,
        image: u64,
        layout: vk::ImageLayout,
        aspects: u32,
        required_aspects: u32,
        base_mip: u32,
        mips: u32,
        base_layer: u32,
        layers: u32,
        mip_levels: u32,
        array_layers: u32,
    ) {
        self.note_image_window(
            image,
            layout,
            aspects,
            required_aspects,
            base_mip,
            mips,
            base_layer,
            layers,
            mip_levels,
            array_layers,
        );
    }
}

/// Apply the layout statements one command makes to `sink`.
pub(crate) fn note_command_layouts(
    sink: &impl LayoutSink,
    command: &crate::command::commands::Command,
) {
    use crate::command::commands::Command;
    match command {
        Command::BeginRenderPass(info) => {
            let render_pass = info.render_pass.desc();
            for (attachment, framebuffer_attachment) in render_pass
                .attachments
                .iter()
                .zip(info.framebuffer.desc().attachments.iter())
            {
                if attachment.final_layout == crate::resource::TextureLayout::Undefined {
                    continue;
                }
                let Some(gpu) = framebuffer_attachment.texture_view.texture().backend() else {
                    continue;
                };
                sink.note_whole(gpu.handle, convert::texture_layout(attachment.final_layout));
            }
        }
        Command::PipelineBarrier(barrier) => {
            use crate::sync::barrier::SUBRESOURCE_REMAINING;

            for tb in &barrier.texture_barriers {
                let Some(gpu) = tb.texture.backend() else {
                    continue;
                };
                // The statement is about the window the barrier names, not
                // the whole image: a partial barrier leaves the other
                // subresources where they were.
                let desc = tb.texture.desc();
                let range = &tb.subresource_range;
                let mips = if range.mip_level_count == SUBRESOURCE_REMAINING {
                    desc.mip_levels.saturating_sub(range.base_mip_level)
                } else {
                    range.mip_level_count
                };
                let layers = if range.layer_count == SUBRESOURCE_REMAINING {
                    desc.array_layers.saturating_sub(range.base_array_layer)
                } else {
                    range.layer_count
                };
                sink.note_window(
                    gpu.handle,
                    convert::texture_layout(tb.new_layout),
                    VulkanLogicalDeviceResource::aspect_key_bits(range.aspects, desc.format),
                    VulkanLogicalDeviceResource::aspect_key_bits(
                        crate::types::TextureAspectFlags::empty(),
                        desc.format,
                    ),
                    range.base_mip_level,
                    mips,
                    range.base_array_layer,
                    layers,
                    desc.mip_levels,
                    desc.array_layers,
                );
            }
        }
        // The clear commands carry a view; the image is reached through it,
        // the same way the translator reaches it.
        Command::ClearColor { texture, .. } | Command::ClearDepthStencil { texture, .. } => {
            if let Some(gpu) = texture.texture().backend() {
                sink.note_whole(gpu.handle, vk::ImageLayout::TRANSFER_DST_OPTIMAL);
            }
        }
        Command::CopyBufferToTexture { dst, regions, .. } => {
            let Some(gpu) = dst.backend() else {
                return;
            };
            let desc = dst.desc();
            let required_aspects = VulkanLogicalDeviceResource::aspect_key_bits(
                crate::types::TextureAspectFlags::empty(),
                desc.format,
            );
            // The translator transitions each copied region (aspect, mip,
            // layer window) on its own, so the statement is about those same
            // windows. A whole-image note here claimed the untouched mips and
            // layers had moved too, and a later barrier then named a layout
            // they never left.
            for region in regions {
                let subresource = region.image_subresource;
                let layers = if subresource.layer_count == 0 {
                    1
                } else {
                    subresource.layer_count
                };
                sink.note_window(
                    gpu.handle,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    aspect_key_from_vk(copy_aspect_for(desc.format, subresource.aspects)),
                    required_aspects,
                    subresource.mip_level,
                    1,
                    subresource.base_array_layer,
                    layers,
                    desc.mip_levels,
                    desc.array_layers,
                );
            }
        }
        _ => {}
    }
}

impl VulkanLogicalDeviceResource {
    /// The layout of one subresource window, when the tracker has it.
    ///
    /// `aspects` is in the bit encoding the layout map uses (the render-side
    /// `TextureAspectFlags`), so a caller with Vulkan aspect flags converts
    /// first. Answers only when every subresource of the window agrees.
    pub(crate) fn image_window_layout(
        &self,
        image: u64,
        aspects: u32,
        mip_level: u32,
        array_layer: u32,
    ) -> Option<vk::ImageLayout> {
        let objects = self.tracked.lock().ok()?;
        objects
            .iter()
            .find(|o| o.kind == TrackedKind::Image && o.object == image)
            .and_then(|o| o.layouts.query(aspects, mip_level, 1, array_layer, 1))
    }

    /// The layout an image is currently in. Bug №299.
    ///
    /// `None` when the image is not tracked, which means it was never created through
    /// this device — a swapchain image, for instance, whose layout belongs to whoever
    /// owns it. Callers must treat that as "unknown", not as `UNDEFINED`: claiming
    /// `UNDEFINED` in a barrier discards the contents, and claiming anything else
    /// invents a fact.
    pub(crate) fn image_layout(&self, image: u64) -> Option<vk::ImageLayout> {
        let objects = self.tracked.lock().ok()?;
        objects
            .iter()
            .find(|o| o.kind == TrackedKind::Image && o.object == image)
            // A mixed image has no one layout: answer "unknown" rather than
            // the layout of whichever subresource moved last.
            .and_then(|o| o.layouts.whole())
    }

    /// Record that an image moved to `layout`. Bug №299.
    ///
    /// Called from the submit path after the recorded commands are known, which is
    /// the earliest point where the new layout is a fact rather than an intention.
    /// Best-effort like [`track`](Self::track): a stale layout degrades the next
    /// barrier, it does not corrupt anything on its own.
    pub(crate) fn note_image_layout(&self, image: u64, layout: vk::ImageLayout) {
        let Ok(mut objects) = self.tracked.lock() else {
            return;
        };
        for object in objects.iter_mut() {
            if object.kind == TrackedKind::Image && object.object == image {
                // A whole-image statement resolves any partial state.
                object.layouts.note_whole(layout);
                return;
            }
        }
    }

    /// Record a statement about one subresource window of an image.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note_image_window(
        &self,
        image: u64,
        layout: vk::ImageLayout,
        aspects: u32,
        required_aspects: u32,
        base_mip: u32,
        mips: u32,
        base_layer: u32,
        layers: u32,
        mip_levels: u32,
        array_layers: u32,
    ) {
        let Ok(mut objects) = self.tracked.lock() else {
            return;
        };
        for object in objects.iter_mut() {
            if object.kind == TrackedKind::Image && object.object == image {
                object.layouts.note(
                    layout,
                    aspects,
                    required_aspects,
                    base_mip,
                    mips,
                    base_layer,
                    layers,
                    mip_levels,
                    array_layers,
                );
                return;
            }
        }
    }

    /// The aspects a barrier statement is read as, in the bit encoding the
    /// layout map uses: the declared ones, or the format's own when the
    /// declared mask names nothing it has (the translator's rule).
    pub(super) fn aspect_key_bits(
        aspects: crate::types::TextureAspectFlags,
        format: crate::types::Format,
    ) -> u32 {
        use crate::types::TextureAspectFlags;

        let mut needed = TextureAspectFlags::empty();
        if format.is_depth() {
            needed |= TextureAspectFlags::DEPTH;
        }
        if format.is_stencil() {
            needed |= TextureAspectFlags::STENCIL;
        }
        if !format.is_depth() && !format.is_stencil() {
            needed |= TextureAspectFlags::COLOR;
        }
        let effective = if aspects.is_empty() || !aspects.intersects(needed) {
            needed
        } else {
            aspects
        };
        effective.bits()
    }

    /// Update the per-image layout tracker from the barriers in this submit. Bug №299.
    ///
    /// Done at submit time rather than inside the translator, because that is
    /// the earliest moment a new layout is a fact rather than a request. Updating it
    /// during translation would let the tracker change even if the submit later
    /// failed, leaving it confidently wrong.
    ///
    /// Only texture barriers move a layout; memory and buffer barriers do not.
    ///
    /// Render pass boundaries are tracked too: each framebuffer attachment ends
    /// the pass in the attachment description's `final_layout`. Without this,
    /// `draw_framebuffer` left the tracker at `UNDEFINED` and the readback that
    /// followed named a layout the image had already left.
    ///
    /// Bug #644: the commands that *overwrite* an image do their own transition
    /// (`transition_whole_image_to_transfer_dst`, Bug #638) and never appear as
    /// a `PipelineBarrier`, so the tracker used to keep saying `UNDEFINED` for
    /// an image that had just been cleared or copied into. The next barrier
    /// that read the tracker then named a stale `oldLayout`, and
    /// `download_texture` read the image with `oldLayout = UNDEFINED` — which
    /// discards the contents, so the readback returned nothing at all.
    ///
    /// The contract is the one Bug #638 established: after a clear or a copy
    /// into an image, the image is in `TRANSFER_DST_OPTIMAL`.
    pub(crate) fn note_layout_transitions(&self, commands: &[crate::command::commands::Command]) {
        for command in commands {
            note_command_layouts(self, command);
        }
    }

    /// A copy of one image's per-subresource layout state.
    ///
    /// The recording overlay seeds itself from this, so a barrier deep in a
    /// command list still knows what the image was in before the list began.
    pub(crate) fn layout_state(&self, image: u64) -> Option<LayoutState> {
        let objects = self.tracked.lock().ok()?;
        objects
            .iter()
            .find(|o| o.kind == TrackedKind::Image && o.object == image)
            .map(|o| o.layouts.clone())
    }
}
