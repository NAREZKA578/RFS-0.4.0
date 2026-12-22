//! Owned-object tracking: kinds, registries, slot generations and teardown order.

use super::layout::LayoutState;
use super::VulkanLogicalDeviceResource;
use crate::backend::common::ReleaseKind;
use crate::backend::vulkan::memory::VulkanAllocation;
use ash::vk;
use ash::vk::Handle;

/// One GPU object owned by the logical device, with enough information to destroy it.
///
/// Bug №277. The kind is explicit rather than inferred from which handle is
/// non-zero, because several of these share the `GpuResource` shape and a wrong
/// destroy call on the wrong kind is undefined behaviour rather than a crash
/// that points at itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackedKind {
    ImageView,
    Image,
    Buffer,
    Sampler,
    ShaderModule,
    DescriptorSetLayout,
    DescriptorSet,
    DescriptorPool,
    /// Bug №277, second pass: a pipeline layout was left untracked, so it was one
    /// of the objects still leaking after every other creation site was recorded.
    PipelineLayout,
    RenderPass,
    Framebuffer,
    GraphicsPipeline,
    ComputePipeline,
    /// Device-lifetime command pool. Tracked for consistent lifetime accounting
    /// (#177/#277). Destroyed during teardown; command buffers allocated from it
    /// are freed by the pool.
    CommandPool,
    /// Command buffer allocated from a tracked pool. Tracked for accounting; the
    /// actual Vulkan object is freed when its pool is destroyed.
    CommandBuffer,
    Fence,
    Semaphore,
}

impl TrackedKind {
    /// Translate the backend-neutral release vocabulary into this backend's own
    /// tracking kind. Bug №294.
    ///
    /// Exhaustive on purpose: adding a `ReleaseKind` without deciding what it means
    /// here should be a compile error, not a runtime no-op that quietly leaks.
    pub(super) fn from_release(kind: ReleaseKind) -> TrackedKind {
        match kind {
            ReleaseKind::Image => TrackedKind::Image,
            ReleaseKind::ImageView => TrackedKind::ImageView,
            ReleaseKind::Framebuffer => TrackedKind::Framebuffer,
            ReleaseKind::Buffer => TrackedKind::Buffer,
            ReleaseKind::Sampler => TrackedKind::Sampler,
            ReleaseKind::ShaderModule => TrackedKind::ShaderModule,
            ReleaseKind::DescriptorSetLayout => TrackedKind::DescriptorSetLayout,
            ReleaseKind::DescriptorSet => TrackedKind::DescriptorSet,
            ReleaseKind::DescriptorPool => TrackedKind::DescriptorPool,
            ReleaseKind::PipelineLayout => TrackedKind::PipelineLayout,
            ReleaseKind::RenderPass => TrackedKind::RenderPass,
            ReleaseKind::GraphicsPipeline => TrackedKind::GraphicsPipeline,
            ReleaseKind::ComputePipeline => TrackedKind::ComputePipeline,
            ReleaseKind::CommandPool => TrackedKind::CommandPool,
            ReleaseKind::CommandBuffer => TrackedKind::CommandBuffer,
            ReleaseKind::Fence => TrackedKind::Fence,
            ReleaseKind::Semaphore => TrackedKind::Semaphore,
        }
    }

    /// Human-readable, for the leak report. Without a name a count of 400 is
    /// not actionable.
    pub(super) fn name(self) -> &'static str {
        match self {
            TrackedKind::ImageView => "image view",
            TrackedKind::Image => "image",
            TrackedKind::Buffer => "buffer",
            TrackedKind::Sampler => "sampler",
            TrackedKind::ShaderModule => "shader module",
            TrackedKind::DescriptorSetLayout => "descriptor set layout",
            TrackedKind::DescriptorSet => "descriptor set",
            TrackedKind::DescriptorPool => "descriptor pool",
            TrackedKind::PipelineLayout => "pipeline layout",
            TrackedKind::RenderPass => "render pass",
            TrackedKind::Framebuffer => "framebuffer",
            TrackedKind::GraphicsPipeline => "graphics pipeline",
            TrackedKind::ComputePipeline => "compute pipeline",
            TrackedKind::CommandPool => "command pool",
            TrackedKind::CommandBuffer => "command buffer",
            TrackedKind::Fence => "fence",
            TrackedKind::Semaphore => "semaphore",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct TrackedObject {
    pub kind: TrackedKind,
    #[allow(dead_code)]
    pub handle: vk::DeviceMemory,
    pub object: u64,
    /// Optional owning/related native handle, e.g. command pool for command buffers (#248).
    pub pool: u64,
    pub memory: vk::DeviceMemory,
    pub memory_offset: u64,
    pub alloc_size: u64,
    pub memory_type_index: u32,
    pub mapped: usize,
    /// Per-subresource layout state (meaningful for `TrackedKind::Image`
    /// only). It answers "the whole image is in L" only when that is true;
    /// a partial barrier leaves the rest at their own layouts.
    pub layouts: LayoutState,
    /// Backend-private slot index for generation validation. 0 = legacy/untracked slot.
    pub slot: u32,
    /// Generation for stale/double-release detection. 0 = legacy/raw fallback.
    pub generation: u32,
}

impl TrackedObject {
    fn new(kind: TrackedKind, object: u64, alloc: Option<VulkanAllocation>) -> Self {
        let (memory, memory_offset, alloc_size, memory_type_index, mapped) = match alloc {
            Some(a) => (
                a.memory,
                a.offset,
                a.size,
                a.memory_type_index,
                a.mapped_ptr,
            ),
            None => (vk::DeviceMemory::null(), 0, 0, 0, 0),
        };
        Self {
            kind,
            handle: vk::DeviceMemory::null(),
            object,
            pool: 0,
            memory,
            memory_offset,
            alloc_size,
            memory_type_index,
            mapped,
            layouts: {
                // A fresh image is UNDEFINED, and the tracker has always said
                // so: callers distinguish "unknown" (None) from "undefined"
                // and take different barrier paths.
                let mut layouts = LayoutState::default();
                layouts.note_whole(vk::ImageLayout::UNDEFINED);
                layouts
            },
            slot: 0,
            generation: 0,
        }
    }

    fn with_pool(mut self, pool: u64) -> Self {
        self.pool = pool;
        self
    }

    fn allocation(&self) -> Option<VulkanAllocation> {
        if self.alloc_size == 0 {
            None
        } else {
            Some(VulkanAllocation {
                memory: self.memory,
                offset: self.memory_offset,
                size: self.alloc_size,
                memory_type_index: self.memory_type_index,
                mapped_ptr: self.mapped,
            })
        }
    }
}

impl VulkanLogicalDeviceResource {
    /// Record a created object so `Drop` can destroy it.
    ///
    /// Best-effort: a poisoned lock means a previous panic while tracking, and
    /// refusing to create the resource would turn a bookkeeping problem into an
    /// unusable device. Leaking is the lesser failure here, which is why the
    /// error is reported and creation continues.
    /// Returns (slot, generation) for GpuResource plumbing; (0,0) on failure.
    pub(super) fn track(
        &self,
        kind: TrackedKind,
        object: u64,
        alloc: Option<VulkanAllocation>,
    ) -> (u32, u32) {
        self.track_with_pool(kind, object, alloc, 0)
    }

    /// Track an object with an associated owning/related native handle (#248/#277).
    /// For command buffers, `pool` is the owning `VkCommandPool`.
    /// Returns (slot, generation) for GpuResource plumbing; (0,0) on failure.
    pub(super) fn track_with_pool(
        &self,
        kind: TrackedKind,
        object: u64,
        alloc: Option<VulkanAllocation>,
        pool: u64,
    ) -> (u32, u32) {
        let (slot, generation) = match self.slot_registry.lock() {
            Ok(mut reg) => reg.allocate(),
            Err(e) => {
                eprintln!(
                    "[rhi/vulkan] cannot allocate slot for {}: slot registry poisoned ({e}); \
                     falling back to legacy untracked slot",
                    kind.name()
                );
                (0, 0)
            }
        };
        match self.tracked.lock() {
            Ok(mut objects) => {
                let mut entry = TrackedObject::new(kind, object, alloc).with_pool(pool);
                entry.slot = slot;
                entry.generation = generation;
                objects.push(entry);
                (slot, generation)
            }
            Err(e) => {
                if generation != 0 {
                    if let Ok(mut reg) = self.slot_registry.lock() {
                        reg.release(slot, generation);
                    }
                }
                eprintln!(
                    "[rhi/vulkan] cannot track a new {}: the tracked-object list is \
                     poisoned ({e}); this object will leak",
                    kind.name()
                );
                (0, 0)
            }
        }
    }

    /// Destroy a single tracked Vulkan object and its memory (#177/#277).
    ///
    /// SAFETY: caller must guarantee the handle was created by this device and is not in GPU use.
    pub(super) unsafe fn destroy_tracked_entry(&self, entry: &TrackedObject) {
        let raw = entry.object;
        match entry.kind {
            TrackedKind::ImageView => {
                self.device
                    .destroy_image_view(vk::ImageView::from_raw(raw), None);
            }
            TrackedKind::Image => {
                self.device.destroy_image(vk::Image::from_raw(raw), None);
            }
            TrackedKind::Buffer => {
                self.device.destroy_buffer(vk::Buffer::from_raw(raw), None);
            }
            TrackedKind::Sampler => {
                self.device
                    .destroy_sampler(vk::Sampler::from_raw(raw), None);
            }
            TrackedKind::ShaderModule => {
                self.device
                    .destroy_shader_module(vk::ShaderModule::from_raw(raw), None);
            }
            TrackedKind::DescriptorSetLayout => {
                self.device
                    .destroy_descriptor_set_layout(vk::DescriptorSetLayout::from_raw(raw), None);
            }
            // Vulkan descriptor sets are freed when their pool is destroyed.
            TrackedKind::DescriptorSet => {}
            TrackedKind::DescriptorPool => {
                self.device
                    .destroy_descriptor_pool(vk::DescriptorPool::from_raw(raw), None);
            }
            TrackedKind::PipelineLayout => {
                self.device
                    .destroy_pipeline_layout(vk::PipelineLayout::from_raw(raw), None);
            }
            TrackedKind::RenderPass => {
                self.device
                    .destroy_render_pass(vk::RenderPass::from_raw(raw), None);
            }
            TrackedKind::Framebuffer => {
                self.device
                    .destroy_framebuffer(vk::Framebuffer::from_raw(raw), None);
            }
            TrackedKind::GraphicsPipeline | TrackedKind::ComputePipeline => {
                self.device
                    .destroy_pipeline(vk::Pipeline::from_raw(raw), None);
            }
            TrackedKind::CommandBuffer => {
                // Pool-owned; freed when the command pool is destroyed.
            }
            TrackedKind::CommandPool => {
                self.device
                    .destroy_command_pool(vk::CommandPool::from_raw(raw), None);
            }
            TrackedKind::Fence => {
                self.device.destroy_fence(vk::Fence::from_raw(raw), None);
            }
            TrackedKind::Semaphore => {
                self.device
                    .destroy_semaphore(vk::Semaphore::from_raw(raw), None);
            }
        }
        if let Some(alloc) = entry.allocation() {
            self.allocator.free(&alloc);
        } else if entry.memory != vk::DeviceMemory::null() {
            if entry.mapped != 0 {
                self.device.unmap_memory(entry.memory);
            }
            self.device.free_memory(entry.memory, None);
        }
    }

    /// Destroy every tracked object in dependency order.
    pub(super) fn destroy_tracked(&self) -> usize {
        let objects = match self.tracked.lock() {
            Ok(objects) => objects,
            Err(e) => {
                eprintln!(
                    "[rhi/vulkan] cannot destroy tracked objects at teardown: tracked list poisoned ({e})"
                );
                return 0;
            }
        };
        let count = objects.len();
        for kind in TEARDOWN_ORDER {
            for object in objects.iter().filter(|o| o.kind == kind) {
                // SAFETY: device teardown after wait_idle; handles were created by this device.
                unsafe {
                    self.destroy_tracked_entry(object);
                }
            }
        }
        count
    }
}

/// Order in which tracked objects may legally be destroyed.
///
/// Bug №277, second correction. The first version walked the list backwards,
/// which is only a heuristic: it assumes creation order matches dependency
/// order, and that assumption is false. A view created after the framebuffer that
/// uses it is perfectly legal to write, and unwinding backwards then destroys the
/// view first — which showed up as `STATUS_ACCESS_VIOLATION`, "memory cannot be
/// read", at teardown. That is a strictly worse failure than the leak it fixed,
/// because a leak is inert and a wrong free is not.
///
/// So the order below is by dependency, not by age:
///
/// 1. Pipelines — reference layouts, render passes, descriptor sets and modules.
/// 2. Descriptor pools, which free every set allocated from them, then the
///    layouts the sets were written against.
/// 3. Framebuffers — reference the render pass and the views they attach.
/// 4. Render passes and pipeline layouts — reference descriptor set layouts.
/// 5. Samplers and image views — views reference their image.
/// 6. Shader modules.
/// 7. Images and buffers last, each followed by its own device memory.
pub(super) const TEARDOWN_ORDER: [TrackedKind; 17] = [
    TrackedKind::GraphicsPipeline,
    TrackedKind::ComputePipeline,
    TrackedKind::DescriptorSet,
    TrackedKind::DescriptorPool,
    TrackedKind::DescriptorSetLayout,
    TrackedKind::Framebuffer,
    TrackedKind::RenderPass,
    TrackedKind::PipelineLayout,
    TrackedKind::Sampler,
    TrackedKind::ImageView,
    TrackedKind::ShaderModule,
    TrackedKind::Image,
    // Bug №284: `Buffer` was missing from this list while `create_buffer` was
    // tracking it, so `destroy_tracked` iterated eleven kinds and never reached
    // the twelfth. Every buffer and its memory survived to `vkDestroyDevice`,
    // which reported VUID-vkDestroyDevice-device-05137 on exit. It only showed up
    // at process exit, so no windowed run could see it.
    //
    // Last among RHI resources because buffers depend on nothing else here and
    // nothing depends on them. The position within the tail is not critical; the
    // presence is.
    //
    // `teardown_order_covers_every_tracked_kind` exists so this cannot recur by
    // omission: adding a kind to `TrackedKind` without adding it here fails that
    // test rather than silently leaking.
    TrackedKind::Buffer,
    // Device-lifetime sync/command objects (#177/#277). Destroy after RHI
    // resources; idle has already been waited. Command buffers are pool-owned
    // and are skipped in destroy_tracked.
    TrackedKind::CommandBuffer,
    TrackedKind::CommandPool,
    TrackedKind::Fence,
    TrackedKind::Semaphore,
];

/// Every kind the backend can track, for the coverage test below.
///
/// Duplicated on purpose. Deriving it from the enum would need a derive and a
/// registry, and the point of the test is to catch a hand-written list drifting,
/// so the second list is written out and compared against the real one.
///
/// Bug №788: the list is consumed only by the `#[cfg(test)]` module (the №284
/// coverage test), so it is compiled for tests only instead of warning as dead
/// in every non-test build.
#[cfg(test)]
pub(super) const ALL_TRACKED_KINDS: [TrackedKind; 17] = [
    TrackedKind::ImageView,
    TrackedKind::Image,
    TrackedKind::Buffer,
    TrackedKind::Sampler,
    TrackedKind::ShaderModule,
    TrackedKind::DescriptorSetLayout,
    TrackedKind::DescriptorSet,
    TrackedKind::DescriptorPool,
    TrackedKind::PipelineLayout,
    TrackedKind::RenderPass,
    TrackedKind::Framebuffer,
    TrackedKind::GraphicsPipeline,
    TrackedKind::ComputePipeline,
    TrackedKind::CommandPool,
    TrackedKind::CommandBuffer,
    TrackedKind::Fence,
    TrackedKind::Semaphore,
];

/// Backend-private generational slot registry for Vulkan resource handles.
///
/// Slice 1 of lifecycle/ownership redesign (#177/#248/#277): detect stale/double
/// release of tracked resources. Generation 0 is reserved for legacy/raw handles
/// (adopted or not-yet-migrated paths) and is never validated by this registry.
#[derive(Debug, Default)]
pub(super) struct SlotRegistry {
    /// Slot 0 is reserved (legacy sentinel). Real slots start at 1.
    slots: Vec<u32>,
    free: Vec<u32>,
}

impl SlotRegistry {
    pub(super) fn new() -> Self {
        Self {
            slots: vec![0], // slot 0 reserved
            free: Vec::new(),
        }
    }

    /// Allocate a slot, returning (slot, generation). Generation is always >= 1.
    pub(super) fn allocate(&mut self) -> (u32, u32) {
        if let Some(slot) = self.free.pop() {
            let gen = self.slots[slot as usize].max(1);
            (slot, gen)
        } else {
            let slot = self.slots.len() as u32;
            self.slots.push(1);
            (slot, 1)
        }
    }

    /// Validate and retire a slot. Returns true if the slot/generation is live.
    /// Generation 0 is treated as legacy/raw fallback (no registry validation).
    pub(super) fn release(&mut self, slot: u32, generation: u32) -> bool {
        if generation == 0 || slot == 0 {
            return true; // legacy/raw fallback
        }
        let Some(current) = self.slots.get_mut(slot as usize) else {
            return false;
        };
        if *current != generation {
            return false;
        }
        // Bump generation, keep it non-zero and avoid u32 wrap to 0.
        let next = current.wrapping_add(1);
        *current = if next == 0 { 1 } else { next };
        self.free.push(slot);
        true
    }

    #[cfg(test)]
    pub(super) fn is_alive(&self, slot: u32, generation: u32) -> bool {
        if generation == 0 || slot == 0 {
            return false;
        }
        self.slots.get(slot as usize).copied() == Some(generation)
    }
}
