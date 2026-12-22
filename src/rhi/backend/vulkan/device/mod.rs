//! Vulkan logical device creation and backend resources.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

mod backend;
mod commands;
mod creation;
mod descriptors;
mod layout;
mod lifecycle;
mod pipelines;
mod presentation;
mod release;
mod resources;
mod staging;
mod submit;
#[cfg(test)]
mod tests;
mod tracking;
mod transfer;

pub(crate) use creation::{create_logical_device, supported_device_extensions};
pub(crate) use layout::{aspect_key_from_vk, note_command_layouts, LayoutSink, LayoutState};

use crate::backend::vulkan::instance::DestroyableInstance;
use crate::backend::vulkan::memory::MemoryAllocator;
use crate::backend::vulkan::pipeline_cache;
use ash::vk;
use staging::PooledStagingBuffer;
use std::sync::Arc;
use tracking::{SlotRegistry, TrackedObject};

/// How many frames may be recorded before the CPU has to wait for the GPU.
///
/// Bug №282: there was no such number — one command buffer and one fence meant
/// one frame, and the submit path blocked on the fence to keep it that way. Two is
/// the minimum that lets the CPU build frame N+1 while the GPU draws frame N; the
/// usual argument for more is latency hiding rather than correctness, so this is
/// deliberately not larger than it needs to be.
pub const FRAMES_IN_FLIGHT: usize = 2;

pub(crate) struct VulkanLogicalDeviceResource {
    pub device: ash::Device,
    pub allocator: MemoryAllocator,
    /// Graphics queue family and the queue used for one-shot transfers.
    queue_family_index: u32,
    queue: vk::Queue,
    /// Kept because swapchain creation queries the physical device directly
    /// (surface capabilities, formats, present modes). The public
    /// `PhysicalDevice` report carries no native handle, so it would otherwise
    /// be unreachable by the time presentation is set up.
    physical_device: vk::PhysicalDevice,
    // #248: backend-owned native Vulkan objects. Public RHI CommandPool/CommandBuffer
    // types remain logical overlays and do not expose these handles. Internally,
    // command buffers are tracked with their owning pool handle for association
    // (see TrackedObject.pool); full logical-to-native 1:1 association would still
    // require a public RHI/API design change.
    #[allow(dead_code)]
    // tracked/destroyed via TrackedKind; field kept for handle ownership clarity
    command_pool: vk::CommandPool,
    /// One command buffer per frame slot. Bug №282: this was a single buffer,
    /// which forced the submit path to block until the GPU finished before the
    /// CPU could reuse it, and therefore capped the whole renderer at one
    /// frame in flight.
    command_buffers: Vec<vk::CommandBuffer>,
    /// The semaphore `vkQueuePresentKHR` waits on — **one per swapchain
    /// image**, not one per frame slot.
    ///
    /// Bug: it was one per frame slot, and a slot comes round again after
    /// `FRAMES_IN_FLIGHT` frames, while the present that consumed the
    /// semaphore may still be pending. Re-signalling it then is
    /// `VUID-vkQueueSubmit-pSignalSemaphores-00067` — "may still be in use
    /// by VkSwapchainKHR" — and the frame it invalidates is a frame whose
    /// image is shown before the rendering that produced it.
    ///
    /// One per *image* is the arrangement that cannot have that problem: an
    /// image is only handed out again by `vkAcquireNextImageKHR` after its
    /// present completed, so the semaphore belonging to that image is free
    /// by then. The slot-based scheme had no such guarantee: the slot and
    /// the image were unrelated.
    ///
    /// The pool only grows, and nothing is ever destroyed before the
    /// device goes away. A semaphore that a pending present of a retired
    /// chain still holds must not be destroyed, and a chain can be replaced
    /// at any moment by a resize.
    pub render_finished: std::sync::Mutex<Vec<vk::Semaphore>>,
    /// The swapchain image the frame being recorded will be presented into.
    ///
    /// Set by the renderer right after the acquire and before the graph
    /// records, because only the renderer knows which image was acquired.
    present_image: std::sync::atomic::AtomicU32,
    /// The swapchain image the most recent submit signalled for.
    ///
    /// The present asks for the semaphore immediately after the submit that
    /// signals it, so the submit has to record which image it used.
    last_present_image: std::sync::atomic::AtomicU32,
    /// Signalled by `vkAcquireNextImageKHR`, waited by the submit that first
    /// touches the image. One per slot, for the same reason as above: a
    /// semaphore cannot be re-signalled while a previous wait is pending.
    pub image_acquired: Vec<vk::Semaphore>,
    /// Set by the renderer before the graph records, consumed by the next submit.
    ///
    /// Bug №282: only the submit that feeds a swapchain image may signal
    /// `render_finished`. An offscreen submit must not, because a semaphore nobody
    /// waits on stays signalled forever — and then a later present would consume
    /// an already-signalled semaphore and not actually wait for anything.
    presentation_signal_armed: std::sync::atomic::AtomicBool,
    /// Every object created through the RHI, so `Drop` can release them.
    ///
    /// Bug №277: nothing owned a handle, so nothing could be destroyed and
    /// validation reported `VUID-vkDestroyDevice-device-05137: 400 leaked
    /// objects` at process exit.
    ///
    /// A `Drop` on `GpuResource` cannot fix that on its own: `GpuResource` is
    /// copied by value into `Texture`, `Buffer` and `TextureView`, and those are
    /// freely cloned by callers, so one handle has several owners and a
    /// per-value destructor would free it twice. Central ownership here is the
    /// only place with exactly one owner per handle.
    ///
    /// Released in reverse creation order. That is a Vulkan requirement, not
    /// tidiness: a child object must not be destroyed while something that still
    /// references it is alive, and creation order is a reasonable proxy for
    /// dependency order.
    tracked: std::sync::Mutex<Vec<TrackedObject>>,
    /// Backend-private slot registry for generation-validated release (#177/#248/#277 slice 1).
    slot_registry: std::sync::Mutex<SlotRegistry>,
    /// Bug №177: guards `command_pool` and the per-slot command buffers for the
    /// whole record-and-submit window. See `submit_recorded`.
    submit_lock: std::sync::Mutex<()>,
    /// Whether the poisoning of the submit lock has already been reported.
    ///
    /// Bug №662: a poisoned mutex means the previous holder panicked, and the
    /// submit lock covers the whole record-and-submit window — so that panic
    /// happened in the middle of recording, which is exactly the place where
    /// the device could be left in an undefined state. The work continues
    /// anyway (a renderer that stops drawing is a renderer with a black
    /// screen), but the fact is reported once: "everything is fine" and "we
    /// survived a panic" look identical from outside, and only one of them is
    /// true. The report is once, because on every frame after it the log
    /// would say the same thing again and drown everything else.
    submit_lock_poison_reported: std::sync::atomic::AtomicBool,
    /// One fence per frame slot, created once with the device and reset on reuse.
    ///
    /// Bug №282. These used to be a single fence waited on with `u64::MAX` at the
    /// end of every submit, which is what made one frame in flight the only legal
    /// arrangement. The CPU still has to wait on one before reusing its slot —
    /// that wait is the correct place to block, and it no longer blocks the
    /// frame being recorded right now, only the one from `FRAMES_IN_FLIGHT`
    /// submissions ago.
    submit_fences: Vec<vk::Fence>,
    /// The slot the next frame will use.
    ///
    /// Atomic because it is read from two places: the submit path under the
    /// lock, and `image_acquired_semaphore`, which is called by `acquire` before
    /// the submit happens. Relaxed is enough and sufficient: it is a counter
    /// choosing among resources this thread owns, not synchronising anything.
    next_frame: std::sync::atomic::AtomicUsize,
    /// The slot the most recent submit used.
    ///
    /// Bug №282: `present` asks for the render-finished semaphore immediately
    /// after the submit that signals it. Recomputing the slot from `next_frame`
    /// at that point would return the *next* frame's semaphore, and the present
    /// would wait on a semaphore nothing has signalled.
    last_submitted_slot: std::sync::atomic::AtomicUsize,
    /// Whether the frame currently on screen was actually submitted.
    ///
    /// Bug №649: `render_finished_semaphore` used to return the semaphore of
    /// the last submit *ever*, which is the wrong answer whenever the current
    /// frame submitted nothing — the graph recorded no commands, or the submit
    /// failed. Then the present waited on a semaphore that had already been
    /// consumed by the previous present, or on one nothing had ever signalled,
    /// and the chain stalled.
    ///
    /// The arming flag cannot answer this on its own: it is cleared both by a
    /// submit and by a cancel, and "cancelled" and "submitted" need opposite
    /// answers.
    frame_submitted: std::sync::atomic::AtomicBool,
    /// Whether `samplerAnisotropy` is enabled on this device.
    ///
    /// A sampler that asks for anisotropy on a device without the feature is
    /// `VUID-VkSamplerCreateInfo-anisotropyEnable-01070`, so the sampler
    /// creation has to know. The feature is the caller's choice and is off
    /// unless asked for, which means a sampler asking for anisotropy is
    /// clamped rather than refused — the sampler is legal, it just samples
    /// once.
    sampler_anisotropy: bool,
    /// Keeps the owning `VkInstance` alive for as long as this device lives.
    instance_guard: Arc<DestroyableInstance>,
    /// The device-level `VK_EXT_debug_utils` entry points, when the instance
    /// enabled the extension. `None` means debug labels cannot be recorded:
    /// they are then dropped as diagnostics, never turned into a frame error.
    debug_utils: Option<ash::ext::debug_utils::Device>,
    /// The driver-level pipeline cache every pipeline creation call shares.
    ///
    /// Bug №787: the module existed on disk but was declared nowhere, and both
    /// creation sites passed `vk::PipelineCache::null()` — which is "no cache":
    /// every start-up recompiled every shader from SPIR-V to ISA. `Option`
    /// because `Drop` below must destroy the cache *inside its body*, while the
    /// device handle is still valid — a plain field would only run its own
    /// `Drop` after this struct's manual `Drop` body, i.e. after
    /// `vkDestroyDevice`, which is use after destroy. `take()` in `Drop`
    /// handles it; `None` is unreachable while creation code can run.
    pipeline_cache: Option<pipeline_cache::PipelineCache>,
    /// Reusable staging buffers (#834/#805). Synchronous one-shot upload/download
    /// paths return buffers here instead of create/destroy per call.
    staging_pool: std::sync::Mutex<Vec<PooledStagingBuffer>>,
    staging_epoch: std::sync::atomic::AtomicU64,
    staging_creates: std::sync::atomic::AtomicU64,
    staging_reuses: std::sync::atomic::AtomicU64,
    staging_returns: std::sync::atomic::AtomicU64,
    staging_drops: std::sync::atomic::AtomicU64,
    staging_evictions: std::sync::atomic::AtomicU64,
}

impl VulkanLogicalDeviceResource {
    /// The raw Vulkan device, for the command translator (which also reads the
    /// layout state).
    pub(crate) fn raw_device(&self) -> &ash::Device {
        &self.device
    }

    /// The device-level debug-utils entry points, for render-pass markers.
    pub(crate) fn debug_utils(&self) -> Option<&ash::ext::debug_utils::Device> {
        self.debug_utils.as_ref()
    }
}
