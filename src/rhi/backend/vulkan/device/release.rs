//! Early release of tracked objects and the diagnostics that describe what is
//! still tracked.

use super::tracking::{TrackedKind, TEARDOWN_ORDER};
use super::VulkanLogicalDeviceResource;
use crate::backend::common::ReleaseKind;

impl VulkanLogicalDeviceResource {
    /// Bug №289: destroy now rather than at `vkDestroyDevice`.
    ///
    /// The texture is more than the image: its device memory must go with it, and
    /// host-visible memory must be unmapped first. Forgetting any of those three
    /// is exactly the class of mistake bug №284 was.
    ///
    /// `device_wait_idle` is the price of correctness. Vulkan does not permit
    /// destroying an object the GPU may still be reading, and tracking in-flight
    /// usage per object is a real allocator. Callers release on resize rather than
    /// per frame, so the wait is affordable.
    pub(super) fn release_texture(&self, texture: &crate::resource::Texture) {
        let Some(gpu) = texture.backend() else {
            return;
        };
        // An adopted swapchain image is not ours to destroy.
        //
        // The guard this used to have was `gpu.memory == 0 && gpu.handle == 0`,
        // which only catches a completely empty handle — not what "adopted"
        // means. An adopted image is `GpuResource { handle: image, memory:
        // image_view }`, so the guard never fired for it, and the comment
        // described an intent the code did not implement.
        //
        // The real protection is the tracking list: `release_many` destroys
        // only handles this device created and recorded, and an adopted image
        // was never recorded — `Swapchain` owns it. So the guard is gone and
        // the reason is stated here, where the next reader will look.
        self.release_many_checked(&[(ReleaseKind::Image, gpu.handle, gpu.generation)]);
    }

    /// Bug №289: framebuffers are replaced when the acquired image or the extent
    /// changes, so the same reasoning as [`release_texture`] applies.
    pub(super) fn release_framebuffer(
        &self,
        framebuffer: &crate::command::pass::render::Framebuffer,
    ) {
        let Some(gpu) = framebuffer.backend() else {
            return;
        };
        self.release_many_checked(&[(ReleaseKind::Framebuffer, gpu.handle, gpu.generation)]);
    }

    /// Bug №289: see [`release_texture`] for why the view is released before the
    /// image it was created from.
    pub(super) fn release_texture_view(&self, view: &crate::resource::TextureView) {
        let Some(gpu) = view.backend() else {
            return;
        };
        self.release_many_checked(&[(ReleaseKind::ImageView, gpu.handle, gpu.generation)]);
    }

    /// Release a buffer early instead of at device teardown.
    ///
    /// Same resize/rebuild class as images: replaced screen-sized/pass-internal
    /// buffers must be removed from the tracked list or they leak for the session.
    pub(super) fn release_buffer(&self, buffer: &crate::resource::Buffer) {
        let Some(gpu) = buffer.backend() else {
            return;
        };
        self.release_many_checked(&[(ReleaseKind::Buffer, gpu.handle, gpu.generation)]);
    }

    pub(super) fn release_sampler(&self, sampler: &crate::resource::Sampler) {
        let Some(gpu) = sampler.backend() else {
            return;
        };
        self.release_many_checked(&[(ReleaseKind::Sampler, gpu.handle, gpu.generation)]);
    }

    pub(super) fn release_shader_module(&self, module: &crate::shader::module::ShaderModule) {
        let Some(gpu) = module.backend() else {
            return;
        };
        self.release_many_checked(&[(ReleaseKind::ShaderModule, gpu.handle, gpu.generation)]);
    }

    pub(super) fn release_descriptor_set_layout(
        &self,
        layout: &crate::descriptor::layout::DescriptorSetLayout,
    ) {
        let Some(gpu) = layout.backend() else {
            return;
        };
        self.release_many_checked(&[(
            ReleaseKind::DescriptorSetLayout,
            gpu.handle,
            gpu.generation,
        )]);
    }

    pub(super) fn release_descriptor_set(&self, set: &crate::descriptor::set::DescriptorSet) {
        let Some(gpu) = set.backend() else {
            return;
        };
        // Vulkan descriptor sets are allocated from a per-set pool; pool handle is
        // stored in GpuResource.memory. Destroying the pool frees its sets.
        // The pool's generation was stored on the set when it was allocated, so
        // a stale set cannot destroy a pool that reused the same handle.
        if gpu.memory != 0 {
            self.release_many_checked(&[(ReleaseKind::DescriptorPool, gpu.memory, gpu.generation)]);
        }
    }

    pub(super) fn release_render_pass(&self, pass: &crate::command::pass::render::RenderPass) {
        let Some(gpu) = pass.backend() else {
            return;
        };
        self.release_many_checked(&[(ReleaseKind::RenderPass, gpu.handle, gpu.generation)]);
    }

    pub(super) fn release_graphics_pipeline(&self, pipeline: &crate::pipeline::GraphicsPipeline) {
        let Some(gpu) = pipeline.backend() else {
            return;
        };
        // Vulkan tracks the pipeline layout as a separate object; the pipeline's
        // GpuResource.memory carries the layout handle and `memory_type_index`
        // its generation. Release both in one batch to avoid per-resize
        // tracked-object growth.
        self.release_many_checked(&[
            (ReleaseKind::GraphicsPipeline, gpu.handle, gpu.generation),
            (
                ReleaseKind::PipelineLayout,
                gpu.memory,
                gpu.memory_type_index,
            ),
        ]);
    }

    pub(super) fn release_compute_pipeline(
        &self,
        pipeline: &crate::pipeline::compute::ComputePipeline,
    ) {
        let Some(gpu) = pipeline.backend() else {
            return;
        };
        // Vulkan tracks the pipeline layout as a separate object; the pipeline's
        // GpuResource.memory carries the layout handle and `memory_type_index`
        // its generation. Release both in one batch to avoid per-resize
        // tracked-object growth.
        self.release_many_checked(&[
            (ReleaseKind::ComputePipeline, gpu.handle, gpu.generation),
            (
                ReleaseKind::PipelineLayout,
                gpu.memory,
                gpu.memory_type_index,
            ),
        ]);
    }

    /// Drop one object from the teardown list and destroy it immediately.
    ///
    /// Bug №289. Kept separate from `destroy_tracked` so an object that is no longer
    /// needed — a texture replaced by a resize, say — dies when its owner drops it
    /// instead of living until the device does.
    ///
    /// Removed from the list *first*, so a later `destroy_tracked` cannot destroy it
    /// a second time — the same double-free hazard that bug №283 was about.
    ///
    /// Only the handle is needed: memory and mapping come from the tracked entry, so
    /// they are not parameters. Passing them in would be a second source of truth for
    /// a value that must match the entry exactly, and a mismatch would free the wrong
    /// memory.
    pub(super) fn release(&self, kind: ReleaseKind, object: u64) {
        self.release_many(&[(kind, object)]);
    }

    /// Bug №294: see [`BackendResource::release_many`] for why the wait is per
    /// batch rather than per object.
    pub(super) fn release_many(&self, objects: &[(ReleaseKind, u64)]) {
        let checked: Vec<(ReleaseKind, u64, u32)> =
            objects.iter().map(|(k, h)| (*k, *h, 0)).collect();
        self.release_many_checked(&checked);
    }

    pub(super) fn release_many_checked(&self, objects: &[(ReleaseKind, u64, u32)]) {
        if objects.is_empty() {
            return;
        }
        let wanted: Vec<(TrackedKind, u64, u32)> = objects
            .iter()
            .map(|(kind, handle, generation)| {
                (TrackedKind::from_release(*kind), *handle, *generation)
            })
            .collect();

        let mut tracked = match self.tracked.lock() {
            Ok(t) => t,
            Err(e) => {
                eprintln!(
                    "[rhi/vulkan] cannot release tracked objects: tracked list poisoned ({e})"
                );
                return;
            }
        };
        let mut entries = Vec::with_capacity(wanted.len());
        let mut released_slots: Vec<(u32, u32)> = Vec::new();
        for (kind, object, expected_generation) in wanted {
            let Some(position) = tracked
                .iter()
                .position(|o| o.kind == kind && o.object == object)
            else {
                continue;
            };
            let entry = tracked[position].clone();
            if release_is_stale(entry.generation, expected_generation) {
                eprintln!(
                    "[rhi/vulkan] stale release ignored for {} handle {:#x}: expected generation {}, found {}",
                    kind.name(),
                    object,
                    expected_generation,
                    entry.generation
                );
                continue;
            }
            if entry.generation != 0 {
                released_slots.push((entry.slot, entry.generation));
            }
            entries.push(tracked.remove(position));
        }
        drop(tracked);

        if !released_slots.is_empty() {
            if let Ok(mut reg) = self.slot_registry.lock() {
                for (slot, generation) in released_slots {
                    let _ = reg.release(slot, generation);
                }
            }
        }

        if entries.is_empty() {
            return;
        }
        entries.sort_by_key(|e| {
            TEARDOWN_ORDER
                .iter()
                .position(|k| *k == e.kind)
                .unwrap_or(TEARDOWN_ORDER.len())
        });
        // SAFETY: every handle in `entries` was tracked as created by this device; unmapping before
        // free_memory, GPU idled first (device_wait_idle) so no object is still in use during destruction.
        unsafe {
            self.device.device_wait_idle().ok();
            for entry in &entries {
                self.destroy_tracked_entry(entry);
            }
        }
    }

    /// Bug №289: see [`BackendResource::tracked_object_count`] for why this exists.
    ///
    /// A poisoned lock would mean a panic while the list was held, which is already
    /// a broken state, but reporting zero would read as "nothing leaked" — the
    /// opposite of the truth and the most misleading answer available. Reporting the
    /// poison as a maximum keeps the observable direction right: the count goes up
    /// and cannot be mistaken for healthy.
    pub(super) fn tracked_object_count(&self) -> usize {
        match self.tracked.lock() {
            Ok(objects) => objects.len(),
            Err(_) => usize::MAX,
        }
    }

    /// Bug №289: which objects are outstanding, not merely how many.
    ///
    /// A count alone cannot localise a leak — "+2" does not say whether it is two
    /// depth images, two image views, or a pair that grows on every frame. The kind
    /// breakdown does, and that is what identifies which of the three release sites
    /// in `GeometryPass::resolve_target` is missing.
    pub(super) fn tracked_object_summary(&self) -> String {
        let Ok(objects) = self.tracked.lock() else {
            return "<poisoned>".to_string();
        };
        let mut counts: Vec<(&'static str, usize)> = Vec::new();
        for entry in objects.iter() {
            let name = entry.kind.name();
            match counts.iter_mut().find(|(n, _)| *n == name) {
                Some(slot) => slot.1 += 1,
                None => counts.push((name, 1)),
            }
        }
        counts.sort_unstable();
        if counts.is_empty() {
            return "<empty>".to_string();
        }
        counts
            .into_iter()
            .map(|(name, n)| format!("{name}={n}"))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(super) fn staging_pool_summary(&self) -> String {
        let stats = self.staging_pool_stats();
        format!(
            "creates={} reuses={} returns={} drops={} evictions={} pooled_buffers={} pooled_bytes={}",
            stats.creates,
            stats.reuses,
            stats.returns,
            stats.drops,
            stats.evictions,
            stats.pooled_buffers,
            stats.pooled_bytes
        )
    }
}

/// Whether a release request may destroy the tracked entry.
///
/// `expected_generation == 0` means the caller cannot identify the object
/// (a legacy/raw handle). That is only trusted for an entry that is itself
/// untracked (`entry_generation == 0`): accepting it for a generational entry
/// is exactly how a stale handle frees a newer object that reused its handle.
fn release_is_stale(entry_generation: u32, expected_generation: u32) -> bool {
    entry_generation != 0 && entry_generation != expected_generation
}

#[cfg(test)]
mod generation_guard {
    use super::release_is_stale;

    #[test]
    fn generation_zero_cannot_release_a_generation_tracked_object() {
        assert!(
            release_is_stale(7, 0),
            "an unidentified handle must not free a tracked object"
        );
        assert!(release_is_stale(7, 6), "a stale generation must be refused");
        assert!(!release_is_stale(7, 7), "the live generation must release");
        assert!(
            !release_is_stale(0, 0),
            "legacy untracked entries stay releasable"
        );
        assert!(!release_is_stale(0, 3));
    }
}
