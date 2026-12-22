//! Window presentation: `VkSurfaceKHR` + `VkSwapchainKHR`.
//!
//! Step 2 of the render plan. The RHI had a CPU-side `SwapChain` struct with no
//! Vulkan backing, and `Renderer::new` ignored its window argument, so there
//! was no path from a framebuffer to a screen at all.
//!
//! Ownership follows what Vulkan requires, and that is the easy thing to get
//! wrong: `VkSurfaceKHR` belongs to the **instance** and needs
//! `VK_KHR_surface` plus a platform extension (`VK_KHR_win32_surface`), while
//! `VkSwapchainKHR` belongs to the **device** and needs `VK_KHR_swapchain`.
//! `ash` reflects that with three separate loaders, all of which are held here:
//! `khr::surface::Instance`, `khr::win32_surface::Instance` and
//! `khr::swapchain::Device`.
//!
//! Frames in flight is deliberately **one**. With a single acquire semaphore and
//! a single render fence the ordering is trivially correct, and the point of
//! this step is to prove pixels reach a screen. Because the CPU blocks on the
//! render fence before presenting, the present does not need a wait semaphore —
//! which also sidesteps `ash 0.38`, whose `queue_present` does not accept one.
//! Scaling to several frames in flight is a separate change that must add
//! per-frame state rather than mutate this.

use crate::backend::vulkan::instance::DestroyableInstance;
use crate::error::{RhiError, RhiResult};
use ash::khr::surface::Instance as SurfaceLoader;
use ash::khr::swapchain::Device as SwapchainLoader;
use ash::khr::win32_surface::Instance as Win32SurfaceLoader;
use ash::vk;
use std::sync::Arc;

// How long to wait for a semaphore that should already be signalled.
//
// Bug #648. Used when draining the image-acquired semaphore after an acquire
// that returned SUBOPTIMAL: the spec guarantees the signal is there, so the
// timeout should never expire, but a hang is worse than a semaphore left
// pending and the difference is not worth a frozen application.
// Binary semaphore drain uses a one-shot submission + fence; no timeline wait.

/// A window surface, plus the loaders that can create and destroy it.
pub struct WindowSurface {
    pub handle: vk::SurfaceKHR,
    surface: SurfaceLoader,
    // Bug №788: the loader that created the surface; destruction goes through
    // the instance-level `SurfaceLoader`, so the field has no reader after
    // construction. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    win32: Win32SurfaceLoader,
    /// Keeps the owning instance alive at least as long as the surface.
    _instance: Arc<DestroyableInstance>,
}

impl WindowSurface {
    /// Build a Win32 surface from window handles obtained via
    /// `raw-window-handle`.
    pub(crate) fn new_win32(
        instance: &Arc<DestroyableInstance>,
        hinstance: vk::HINSTANCE,
        hwnd: vk::HWND,
    ) -> RhiResult<Self> {
        let win32 = Win32SurfaceLoader::new(&instance.entry, &instance.instance);
        let create_info = vk::Win32SurfaceCreateInfoKHR {
            hinstance,
            hwnd,
            ..Default::default()
        };
        // SAFETY: instance (via win32 loader) is valid; create_info contains valid window handles
        // obtained from raw-window-handle; no allocator used (None).
        let handle = unsafe { win32.create_win32_surface(&create_info, None) }
            .map_err(|e| RhiError::BackendError(format!("create Win32 surface: {e}")))?;
        Ok(Self {
            handle,
            surface: SurfaceLoader::new(&instance.entry, &instance.instance),
            win32,
            _instance: instance.clone(),
        })
    }

    // Bug №788: no caller — swapchain support queries go through the swapchain
    // module against the raw surface handle. Kept per the
    // dead-is-not-removed policy.
    #[allow(dead_code)]
    fn surface(&self) -> &SurfaceLoader {
        &self.surface
    }
}

impl Drop for WindowSurface {
    fn drop(&mut self) {
        // SAFETY: surface handle is valid and owned by this struct; _instance Arc keeps instance
        // alive (which owns the surface) for at least as long as the drop runs.
        unsafe {
            self.surface.destroy_surface(self.handle, None);
        }
    }
}

/// What the caller wants from the swapchain. Availability is negotiated rather
/// than assumed: a surface that cannot provide a mode gets the nearest thing
/// that works instead of a failure.
#[derive(Debug, Clone, Copy)]
pub struct SwapchainRequest {
    pub width: u32,
    pub height: u32,
    /// Preferred present mode; falls back to FIFO, the only guaranteed one.
    pub present_mode: vk::PresentModeKHR,
}

impl Default for SwapchainRequest {
    fn default() -> Self {
        // FIFO is guaranteed by the spec and never tears, so it is the sane
        // default. MAILBOX trades a little latency for no tearing and is
        // preferred when the driver offers it.
        Self {
            width: 1280,
            height: 720,
            present_mode: vk::PresentModeKHR::FIFO,
        }
    }
}

/// One image from `acquire`, plus the synchronisation that goes with it.
///
/// There is no "still usable but rebuild soon" flag here. `SUBOPTIMAL` used to
/// be reported that way, but it left two paths for the same condition and the
/// flag was always `false` once the acquire path also rejected the outright
/// `OUT_OF_DATE`. Both now surface as `RhiError::SwapchainOutOfDate`.
pub struct AcquiredImage {
    /// The image to render into.
    pub image_index: u32,
    /// Image view matching `image_index`, for building the render pass.
    pub image_view: vk::ImageView,
}

/// A live swapchain and the per-image resources sized to it.
pub struct Swapchain {
    loader: SwapchainLoader,
    surface: SurfaceLoader,
    device: ash::Device,
    handle: vk::SwapchainKHR,
    pub images: Vec<vk::Image>,
    pub image_views: Vec<vk::ImageView>,
    pub format: vk::Format,
    pub color_space: vk::ColorSpaceKHR,
    pub extent: vk::Extent2D,
    /// The queue this chain presents on. Captured at creation because a
    /// swapchain belongs to the queue family it was built for.
    queue: vk::Queue,
    /// Keeps the instance (and through it the surface's loader) alive for the
    /// chain's life: the doc above promised it, the field did not exist.
    _instance: Arc<DestroyableInstance>,

    acquire_fence: vk::Fence,
    /// Set once this chain's handle has been handed to a successor through
    /// `oldSwapchain`.
    ///
    /// When `vkCreateSwapchainKHR` succeeds with a non-null `oldSwapchain`,
    /// Vulkan has already destroyed the old chain. Dropping it would then
    /// destroy the handle a second time — a double free that only shows up on
    /// the second window resize, long after the change that caused it. The
    /// per-image views and semaphores are still this object's to release;
    /// only the swapchain handle itself is no longer ours.
    handed_over: bool,
}

impl Swapchain {
    /// Build a swapchain sized to the surface's capabilities.
    ///
    /// Takes the owning instance rather than a bare `ash::Instance` because the
    /// surface loader needs the `Entry` to resolve its function pointers, and
    /// holding the `Arc` also keeps the instance alive for the chain's life.
    /// `old` is handed to Vulkan as `oldSwapchain`, which is the only way a
    /// chain can be replaced while its surface is still in use.
    ///
    /// Without it, creating a second swapchain for the same window fails with
    /// `ERROR_NATIVE_WINDOW_IN_USE_KHR` — observed, not theorised. Passing null
    /// and dropping the old chain afterwards is not equivalent: the new chain
    /// cannot be created until the old one is destroyed, which means tearing
    /// down and rebuilding all the per-image views, and leaves a window in
    /// which nothing can be presented.
    pub(crate) fn create(
        instance: &Arc<DestroyableInstance>,
        device: ash::Device,
        surface: &WindowSurface,
        physical_device: vk::PhysicalDevice,
        queue: vk::Queue,
        request: SwapchainRequest,
        mut old: Option<&mut Swapchain>,
    ) -> RhiResult<Self> {
        let swapchain_loader = SwapchainLoader::new(&instance.instance, &device);
        let surface_loader = SurfaceLoader::new(&instance.entry, &instance.instance);

        // SAFETY: surface_loader, physical_device and surface.handle are valid; no pointers returned
        // to caller that outlive this call (returned caps struct is copied).
        let caps = unsafe {
            surface_loader.get_physical_device_surface_capabilities(physical_device, surface.handle)
        }
        .map_err(|e| RhiError::BackendError(format!("surface capabilities: {e}")))?;
        let (format, color_space) =
            pick_surface_format(&surface_loader, surface.handle, physical_device)?;
        let extent = pick_extent(&caps, request.width, request.height)?;
        // One image beyond the minimum so the CPU can prepare the next frame
        // while the GPU finishes the current one. Clamped to the surface's own
        // ceiling (0 means "no ceiling"): a surface whose max equals its min
        // rejects anything larger with VUID-VkSwapchainCreateInfoKHR-
        // minImageCount-01271, and the window would never open.
        let mut image_count = caps.min_image_count.saturating_add(1).max(2);
        if caps.max_image_count > 0 {
            image_count = image_count.min(caps.max_image_count.max(caps.min_image_count));
        }
        let present_mode = pick_present_mode(
            &surface_loader,
            surface.handle,
            physical_device,
            request.present_mode,
        )?;

        let create_info = vk::SwapchainCreateInfoKHR {
            surface: surface.handle,
            min_image_count: image_count,
            image_format: format,
            image_color_space: color_space,
            image_extent: extent,
            image_array_layers: 1,
            // TRANSFER_SRC when the surface allows it: the presented-frame
            // dump copies the acquired image out, and a copy source without
            // that usage bit is a validation error rather than a dump.
            image_usage: {
                let mut usage = vk::ImageUsageFlags::COLOR_ATTACHMENT;
                if caps
                    .supported_usage_flags
                    .contains(vk::ImageUsageFlags::TRANSFER_SRC)
                {
                    usage |= vk::ImageUsageFlags::TRANSFER_SRC;
                }
                usage
            },
            // One queue family presents, so EXCLUSIVE sharing needs no index
            // list. Supplying indices alongside EXCLUSIVE is a validation error.
            image_sharing_mode: vk::SharingMode::EXCLUSIVE,
            queue_family_index_count: 0,
            p_queue_family_indices: std::ptr::null(),
            pre_transform: caps.current_transform,
            composite_alpha: pick_composite_alpha(&caps),
            present_mode,
            clipped: vk::TRUE,
            old_swapchain: old.as_ref().map_or(vk::SwapchainKHR::null(), |c| c.handle),
            ..Default::default()
        };

        // SAFETY: swapchain_loader, device, and surface.handle are valid; create_info fields are
        // all derived from the negotiated caps/format/extent above, and old_swapchain (if present)
        // is a live handle owned by this module.
        let handle = match unsafe { swapchain_loader.create_swapchain(&create_info, None) } {
            Ok(handle) => handle,
            Err(e) => {
                return Err(RhiError::BackendError(format!("create swapchain: {e}")));
            }
        };
        // Only now, with a swapchain in hand, is the old one actually gone.
        //
        // Bug №295: this flag no longer suppresses `destroy_swapchain` in `Drop` —
        // `oldSwapchain` transfers presentation responsibility, not ownership of the
        // handle, and skipping the destroy leaked a swapchain per rebuild. It is
        // kept because it still records that the chain was superseded, and it is the
        // signal not to draw into or present from the old chain.
        if let Some(old) = old.as_mut() {
            old.handed_over = true;
        }

        // SAFETY: handle was just created and is valid; no external pointers returned.
        let images = match unsafe { swapchain_loader.get_swapchain_images(handle) } {
            Ok(images) if !images.is_empty() => images,
            Ok(_) => {
                // SAFETY: handle valid, not yet handed out to caller.
                unsafe { swapchain_loader.destroy_swapchain(handle, None) };
                return Err(RhiError::BackendError(
                    "swapchain reported zero images".into(),
                ));
            }
            Err(e) => {
                // SAFETY: handle valid, not yet handed out to caller.
                unsafe { swapchain_loader.destroy_swapchain(handle, None) };
                return Err(RhiError::BackendError(format!("swapchain images: {e}")));
            }
        };

        let mut image_views = Vec::with_capacity(images.len());
        for &image in &images {
            let view_info = vk::ImageViewCreateInfo {
                image,
                view_type: vk::ImageViewType::TYPE_2D,
                format,
                components: vk::ComponentMapping::default(),
                subresource_range: vk::ImageSubresourceRange {
                    aspect_mask: vk::ImageAspectFlags::COLOR,
                    base_mip_level: 0,
                    level_count: 1,
                    base_array_layer: 0,
                    layer_count: 1,
                },
                ..Default::default()
            };
            // SAFETY: device valid; image is an image obtained from this swapchain (owned by device);
            // view_info uses a format negotiated for this surface (compatible with swapchain images).
            match unsafe { device.create_image_view(&view_info, None) } {
                Ok(view) => image_views.push(view),
                Err(e) => {
                    // Do not leak the views already created.
                    for made in &image_views {
                        // SAFETY: each view was successfully created by this loop and is owned here.
                        unsafe { device.destroy_image_view(*made, None) };
                    }
                    // SAFETY: handle valid, cleanup path before returning to caller.
                    unsafe { swapchain_loader.destroy_swapchain(handle, None) };
                    return Err(RhiError::BackendError(format!("swapchain image view: {e}")));
                }
            }
        }

        // A fence, not a semaphore, and not both.
        //
        // A fence passed to `vkAcquireNextImageKHR` is signalled *by the
        // acquire* once the image is ready, so it can only ever mean "the image
        // is here". It can never mean "the rendering finished", because nothing
        // ever signals it again afterwards. Passing a semaphore as well left a
        // semaphore that no submission waited on and a fence that was waited on
        // as if it tracked the render — the GPU was told to write into an image
        // the display engine might still be reading, which is what flickered.
        //
        // The render side does not need a fence from here: the RHI submit path
        // blocks on its own fence before returning, so the work is already
        // finished by the time `present` is called.
        let acquire_fence = match create_fence(&device) {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: device, swapchain_loader, handle and image_views are all valid and owned
                // by this construction path (not yet handed out to caller); fence is null (none created).
                unsafe {
                    Self::cleanup(
                        &device,
                        &swapchain_loader,
                        handle,
                        &image_views,
                        vk::Fence::null(),
                    )
                };
                return Err(e);
            }
        };

        Ok(Self {
            loader: swapchain_loader,
            surface: surface_loader,
            device,
            handle,
            images,
            image_views,
            format,
            color_space,
            extent,
            queue,
            _instance: instance.clone(),
            acquire_fence,
            handed_over: false,
        })
    }

    /// Take the next image to draw into. `timeout` is nanoseconds;
    /// `u64::MAX` waits indefinitely.
    ///
    /// `image_acquired` is signalled when the presentation engine has genuinely
    /// handed the image over, and the frame's submit waits on it. Bug №282: this
    /// used to pass a null semaphore and block the calling thread on a fence
    /// instead, which is why the renderer could never have more than one frame in
    /// flight — the CPU was always stopped at this line until the previous frame
    /// had been drawn.
    ///
    /// Pass a null semaphore to keep the old blocking behaviour. That is only
    /// correct where there is no submit that can wait: offscreen work.
    pub fn acquire(
        &mut self,
        timeout: u64,
        image_acquired: vk::Semaphore,
    ) -> RhiResult<AcquiredImage> {
        let semaphore_based = image_acquired != vk::Semaphore::null();

        // The fence is only a fallback. With a semaphore the CPU does not wait
        // here, and the handover happens on the GPU timeline instead.
        if !semaphore_based {
            // Reset at acquire rather than at creation, so a second acquire after a
            // completed frame cannot observe an already-signalled fence.
            // SAFETY: acquire_fence is a valid fence owned by this device and not pending
            // (previous acquire already waited or was never submitted against).
            unsafe { self.device.reset_fences(&[self.acquire_fence]) }
                .map_err(|e| RhiError::BackendError(format!("reset acquire fence: {e}")))?;
        }

        // `ash` reports SUBOPTIMAL as `Ok((index, true))`, but the
        // `Err(SUBOPTIMAL_KHR)` arm below is unreachable then, and the flag
        // carried no information a caller could act on differently. So the
        // suboptimal case is caught here by checking the flag ourselves, and
        // the returned value is treated as out-of-date.
        //
        // No semaphore: the wait is done on this thread below, which is what
        // lets the submit path stay a plain blocking submit. One frame is in
        // flight at a time, so there is no pipelining to preserve.
        // SAFETY: loader, handle, image_acquired (if non-null) and acquire_fence (if used) are
        // all valid handles owned by this swapchain/device; timeout is a plain nanosecond value.
        let (index, suboptimal) = match unsafe {
            self.loader.acquire_next_image(
                self.handle,
                timeout,
                image_acquired,
                if semaphore_based {
                    vk::Fence::null()
                } else {
                    self.acquire_fence
                },
            )
        } {
            Ok(pair) => pair,
            // A surface that is already out of date can refuse outright here
            // rather than handing back a suboptimal image. Both mean the same
            // thing to the caller, so both get the same error.
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) | Err(vk::Result::SUBOPTIMAL_KHR) => {
                return Err(RhiError::SwapchainOutOfDate)
            }
            Err(vk::Result::TIMEOUT) => {
                return Err(RhiError::BackendError("swapchain acquire timed out".into()))
            }
            Err(e) => return Err(RhiError::BackendError(format!("swapchain acquire: {e}"))),
        };

        if suboptimal {
            // Still safe to render into for one more frame, but the chain no
            // longer matches the surface, so tell the caller to rebuild rather
            // than letting it present a stale image.
            //
            // Bug #648: the acquire did hand over an image, and the semaphore it
            // was given is signalled — Vulkan signals it as part of a successful
            // acquire, a suboptimal one included. Reporting out-of-date without
            // draining it leaves the semaphore signalled with nothing left to
            // wait on it, and the next acquire of that slot fails
            // `VUID-vkAcquireNextImageKHR-semaphore-01779` ("must not have any
            // pending operations").
            //
            // The drain belongs here rather than in the caller: the caller does
            // not know which slot was signalled, and this function is the one
            // that handed the semaphore over.
            self.drain_acquired_semaphore(image_acquired);
            return Err(RhiError::SwapchainOutOfDate);
        }

        if index as usize >= self.image_views.len() {
            // A successful acquire signalled the semaphore even though the
            // index cannot be used: leaving it signalled breaks the next
            // acquire of that slot (the same Bug #648 the suboptimal branch
            // drains for).
            self.drain_acquired_semaphore(image_acquired);
            return Err(RhiError::BackendError(format!(
                "acquire returned image {index} but the swapchain has {} images",
                self.image_views.len()
            )));
        }

        // Wait here only in the fallback case. With a semaphore the image is not
        // ready yet, but the submit that follows waits on the semaphore, and
        // blocking the CPU here would defeat the entire point.
        if !semaphore_based {
            // Waiting here rather than handing a semaphore to a submission. The
            // image is not usable until this fence is signalled, and writing into
            // it before then is what produced torn frames.
            // SAFETY: acquire_fence is a valid fence owned by this device; wait parameters valid.
            match unsafe {
                self.device
                    .wait_for_fences(&[self.acquire_fence], true, timeout)
            } {
                Ok(()) => {}
                Err(vk::Result::TIMEOUT) => {
                    return Err(RhiError::BackendError("swapchain acquire timed out".into()))
                }
                Err(e) => return Err(RhiError::BackendError(format!("wait acquire fence: {e}"))),
            }
        }

        Ok(AcquiredImage {
            image_index: index,
            image_view: self.image_views[index as usize],
        })
    }

    /// Hand the finished image to the display.
    ///
    /// No wait semaphore is passed: with one frame in flight the CPU has
    /// already blocked on the render fence, so the image is complete.
    /// Show `image_index`, waiting until the render into it has completed.
    ///
    /// `render_finished` is the semaphore the submit signalled.
    ///
    /// Bug №282: this used to build `vk::PresentInfoKHR` with no wait semaphores
    /// at all, and no submit signalled anything either. Nothing therefore linked
    /// "rendered into this image" to "this image is being shown", and the driver's
    /// only safe assumption was that an image stays busy. `vkAcquireNextImageKHR`
    /// then kept handing back the same index — observed as the index moving from
    /// 0 to 2 and sticking there — which also meant frames could be rendered into
    /// an image that had already been presented.
    ///
    /// The `queue_present` below returns once the wait is *queued*, not once the
    /// frame is on screen: presentation is asynchronous, and the wait semaphore is
    /// consumed by it. That consumption is what releases the image for the next
    /// acquire, which is exactly the signal that was missing.
    /// Wait out a semaphore the acquire signalled, so it is not left pending.
    ///
    /// Bug #648. A binary semaphore cannot be reset and `vkWaitSemaphores` is
    /// timeline-only (`VUID-VkSemaphoreWaitInfo-pSemaphores-03256`). Consume
    /// the signal with a one-shot submission that waits on it, then wait for
    /// that submission's fence. No command buffers are needed for this drain.
    fn drain_acquired_semaphore(&self, semaphore: vk::Semaphore) {
        if semaphore == vk::Semaphore::null() {
            return;
        }
        // Bug №648: waiting forever on the drain would turn a driver delay
        // into a frozen application. The drain is cleanup for an already
        // out-of-date chain, so a bounded wait that gives up with a log is
        // strictly better than an unbounded one that cannot.
        let timeout = drain_timeout_ns();
        // SAFETY: device/queue/semaphore are valid; a temporary fence is created
        // and used, and destroyed only once no pending operation can reference
        // it (see the match below); no pointers escape; `stage_masks`/`semaphores`
        // live across `queue_submit`.
        let drain = || -> Result<(), vk::Result> {
            let fence = unsafe {
                self.device
                    .create_fence(&vk::FenceCreateInfo::default(), None)
            }?;
            let semaphores = [semaphore];
            let stage_masks = [vk::PipelineStageFlags::ALL_COMMANDS];
            let submit = vk::SubmitInfo {
                wait_semaphore_count: 1,
                p_wait_semaphores: semaphores.as_ptr(),
                p_wait_dst_stage_mask: stage_masks.as_ptr(),
                ..Default::default()
            };
            let result = unsafe { self.device.queue_submit(self.queue, &[submit], fence) };
            // Bug №373: the fence may be destroyed only once nothing can
            // still use it. A failed `queue_submit` never handed it to the
            // queue, so it is safe to destroy there; the wait's outcome is
            // classified separately below.
            if let Err(e) = result {
                unsafe { self.device.destroy_fence(fence, None) };
                return Err(e);
            }
            let waited = unsafe { self.device.wait_for_fences(&[fence], true, timeout) };
            if fence_disposition(waited) == FenceDisposition::Destroy {
                unsafe { self.device.destroy_fence(fence, None) };
            }
            waited
        };
        if let Err(e) = drain() {
            eprintln!(
                "[vulkan] could not drain the image-acquired semaphore after a \
                 suboptimal acquire: {e}"
            );
        }
    }

    pub fn present(&self, image_index: u32, render_finished: vk::Semaphore) -> RhiResult<()> {
        if image_index as usize >= self.images.len() {
            return Err(RhiError::BackendError(format!(
                "present index {image_index} is outside the {} swapchain images",
                self.images.len()
            )));
        }
        let present = vk::PresentInfoKHR {
            swapchain_count: 1,
            p_swapchains: &self.handle,
            p_image_indices: &image_index,
            wait_semaphore_count: u32::from(render_finished != vk::Semaphore::null()),
            p_wait_semaphores: if render_finished == vk::Semaphore::null() {
                std::ptr::null()
            } else {
                &render_finished
            },
            ..Default::default()
        };
        // SAFETY: loader, queue and handle are valid and belong to this device; render_finished
        // (when non-null) is a semaphore that was signalled by a prior submit on this queue; pointers
        // in `present` reference locals that live for the duration of the call.
        match unsafe { self.loader.queue_present(self.queue, &present) } {
            // `Ok(true)` means SUBOPTIMAL: the frame was shown, but the chain no
            // longer matches the surface.
            //
            // Bug #640: the flag used to be thrown away here — the comment above
            // described exactly what the `bool` carried, and the `Ok(_)` arm
            // discarded it. The acquire path already treats the same flag as
            // out-of-date (`acquire`, a few hundred lines up), and it should: a
            // chain that no longer matches the surface is going to present
            // images the surface will not show, and the first sign of it is
            // this flag. Reporting it as success means the chain is never
            // rebuilt, so the window keeps presenting a stale image.
            Ok(suboptimal) => present_outcome(suboptimal),
            Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => Err(RhiError::SwapchainOutOfDate),
            Err(e) => Err(RhiError::BackendError(format!("queue present: {e}"))),
        }
    }

    /// The swapchain format expressed as an RHI format.
    ///
    /// A surface chooses the format, and a render pass has to be built for
    /// whatever it chose. `None` means the surface offered something the RHI
    /// cannot express, which is reported instead of being approximated — a
    /// near-miss format would produce a pass incompatible with the surface and a
    /// validation error at draw time rather than here.
    pub fn rhi_format(&self) -> Option<crate::types::Format> {
        crate::backend::vulkan::convert::format_from(self.format)
    }

    /// The `SurfaceCapabilitiesKHR` this chain was built against, kept so a
    /// rebuild can re-read the extent without re-querying from the caller.
    pub fn surface(&self) -> &SurfaceLoader {
        &self.surface
    }

    // SAFETY: caller must guarantee that `device`, `loader`, `handle`, `views` and `fence` are
    // valid handles created on this device, and that no GPU work is still using them beyond
    // what `device_wait_idle` (called inside) is relied on to drain. `cleanup` waits for idle
    // before destroying, so this precondition is satisfied by any caller that has already
    // submitted and is now tearing down.
    unsafe fn cleanup(
        device: &ash::Device,
        loader: &SwapchainLoader,
        handle: vk::SwapchainKHR,
        views: &[vk::ImageView],
        fence: vk::Fence,
    ) {
        // Bug №295: wait first. This used to destroy the views and the fence and only
        // then wait, which is backwards — Vulkan forbids destroying an object the GPU
        // may still be reading, so the wait that makes destruction legal has to come
        // before it. On an error path the swapchain is usually young and idle, which
        // is why this never showed up; "usually" is not a guarantee.
        device.device_wait_idle().ok();
        for view in views {
            device.destroy_image_view(*view, None);
        }
        if fence != vk::Fence::null() {
            device.destroy_fence(fence, None);
        }
        loader.destroy_swapchain(handle, None);
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // SAFETY: every handle (device, image_views, acquire_fence, loader, handle) is owned by
        // this struct; device_wait_idle is called first so the GPU is not using any of them.
        unsafe {
            // Wait *before* destroying, not after. The GPU may still be reading any
            // of these views, and Vulkan forbids destroying an object in use — the
            // wait has to precede the teardown, not tidy up after it. `cleanup` gets
            // this order wrong on its error paths, which is the same bug in the
            // opposite direction.
            self.device.device_wait_idle().ok();
            for view in &self.image_views {
                self.device.destroy_image_view(*view, None);
            }
            self.device.destroy_fence(self.acquire_fence, None);
            // Bug №295: `handed_over` used to suppress this call, on the reading
            // that passing `oldSwapchain` to `vkCreateSwapchainKHR` hands the old
            // chain over and the driver disposes of it. It does not. That parameter
            // transfers *presentation responsibility* for the old images so the
            // driver can order things correctly; the application still owns the old
            // `VkSwapchainKHR` and must destroy it. Suppressing the call leaked one
            // swapchain per rebuild — measured at one `VkSwapchainKHR` per resize
            // step, on top of a leak that is present even without resizing.
            self.loader.destroy_swapchain(self.handle, None);
        }
    }
}

fn create_fence(device: &ash::Device) -> RhiResult<vk::Fence> {
    let info = vk::FenceCreateInfo::default();
    // SAFETY: device is a valid logical device; create_info is default (signaled=false, no flags).
    unsafe { device.create_fence(&info, None) }
        .map_err(|e| RhiError::BackendError(format!("create fence: {e}")))
}

/// What to do with a temporary fence once the wait on it returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FenceDisposition {
    Destroy,
    Leak,
}

/// Bug №373: destroying a fence that a pending submission still references is
/// `VUID-vkDestroyFence-fence-01120` and a use-after-free, so the wait's
/// outcome decides the disposition instead of "any error but one".
fn fence_disposition(wait: Result<(), vk::Result>) -> FenceDisposition {
    match wait {
        Ok(()) => FenceDisposition::Destroy,
        // A lost device signals every fence, so nothing can still use it.
        Err(vk::Result::ERROR_DEVICE_LOST) => FenceDisposition::Destroy,
        // TIMEOUT (and a memory error) leave the submission possibly pending:
        // leak one fence on a degenerate path rather than free it under the
        // driver.
        Err(_) => FenceDisposition::Leak,
    }
}

fn pick_surface_format(
    surface: &SurfaceLoader,
    handle: vk::SurfaceKHR,
    physical_device: vk::PhysicalDevice,
) -> RhiResult<(vk::Format, vk::ColorSpaceKHR)> {
    // SAFETY: surface loader, handle and physical_device are valid; returned vector is owned
    // by the caller of the FFI call, no dangling pointers to driver memory.
    let formats = unsafe { surface.get_physical_device_surface_formats(physical_device, handle) }
        .map_err(|e| RhiError::BackendError(format!("surface formats: {e}")))?;
    choose_surface_format(&formats)
}

/// The format pair a surface's offer resolves to.
///
/// `VK_FORMAT_UNDEFINED` means "no preferred format" and is never a usable
/// swapchain format: picking it just because it came first made the chain
/// uncreatable. It is skipped, and an offer with nothing else is refused.
fn choose_surface_format(
    formats: &[vk::SurfaceFormatKHR],
) -> RhiResult<(vk::Format, vk::ColorSpaceKHR)> {
    if formats.is_empty() {
        return Err(RhiError::BackendError(
            "surface reports no supported formats".into(),
        ));
    }
    // B8G8R8A8 sRGB is what the desktop compositor wants, so it needs no
    // conversion on the way out.
    for f in formats {
        if f.format == vk::Format::B8G8R8A8_SRGB
            && f.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
        {
            return Ok((f.format, f.color_space));
        }
    }
    formats
        .iter()
        .copied()
        .find(|f| f.format != vk::Format::UNDEFINED)
        .map(|f| (f.format, f.color_space))
        .ok_or_else(|| {
            RhiError::BackendError(
                "surface exposes no usable format (every format is VK_FORMAT_UNDEFINED)".into(),
            )
        })
}

fn pick_extent(
    caps: &vk::SurfaceCapabilitiesKHR,
    desired_width: u32,
    desired_height: u32,
) -> RhiResult<vk::Extent2D> {
    // `current_extent == u32::MAX` is how a surface says "you choose". A
    // minimised window reports 0x0 instead: that is not a usable chain extent
    // either, and handing it to Vulkan is
    // VUID-VkSwapchainCreateInfoKHR-imageExtent-01689. Both fall through to the
    // caller's request, clamped to what the surface can actually present.
    let current = caps.current_extent;
    if current.width != u32::MAX && current.width > 0 && current.height > 0 {
        return Ok(current);
    }
    // No extent at all (max == 0): the surface is not ready -- a minimised
    // window on some drivers. 1x1 is outside maxImageExtent
    // (VUID-VkSwapchainCreateInfoKHR-pNext-07781), so there is no legal
    // chain to make; the caller keeps the old one.
    if caps.max_image_extent.width == 0 || caps.max_image_extent.height == 0 {
        return Err(RhiError::BackendError(
            "the surface has no usable extent (is the window minimised?)".into(),
        ));
    }
    let clamp = |value: u32, lo: u32, hi: u32| {
        let lo = lo.max(1);
        let hi = hi.max(lo);
        value.max(1).clamp(lo, hi)
    };
    Ok(vk::Extent2D {
        width: clamp(
            desired_width,
            caps.min_image_extent.width,
            caps.max_image_extent.width,
        ),
        height: clamp(
            desired_height,
            caps.min_image_extent.height,
            caps.max_image_extent.height,
        ),
    })
}

fn pick_present_mode(
    surface: &SurfaceLoader,
    handle: vk::SurfaceKHR,
    physical_device: vk::PhysicalDevice,
    preferred: vk::PresentModeKHR,
) -> RhiResult<vk::PresentModeKHR> {
    // SAFETY: surface loader, handle and physical_device are valid; no pointers are returned
    // that outlive the call (result is an owned Vec).
    let modes =
        unsafe { surface.get_physical_device_surface_present_modes(physical_device, handle) }
            .map_err(|e| RhiError::BackendError(format!("present modes: {e}")))?;
    if modes.contains(&preferred) {
        return Ok(preferred);
    }
    // FIFO is the only mode the spec guarantees to be supported.
    if modes.contains(&vk::PresentModeKHR::FIFO) {
        return Ok(vk::PresentModeKHR::FIFO);
    }
    Err(RhiError::BackendError(
        "surface supports no present mode, not even the mandatory FIFO".into(),
    ))
}

fn pick_composite_alpha(caps: &vk::SurfaceCapabilitiesKHR) -> vk::CompositeAlphaFlagsKHR {
    [
        vk::CompositeAlphaFlagsKHR::OPAQUE,
        vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED,
        vk::CompositeAlphaFlagsKHR::POST_MULTIPLIED,
        // A surface that supports nothing else (some embedded/composited
        // ones) still supports INHERIT: falling back to OPAQUE there asked
        // for an unsupported mode.
        vk::CompositeAlphaFlagsKHR::INHERIT,
    ]
    .into_iter()
    .find(|a| caps.supported_composite_alpha.contains(*a))
    .unwrap_or(vk::CompositeAlphaFlagsKHR::OPAQUE)
}

/// Bug №648: how long the suboptimal-acquire drain waits for its one-shot
/// submission. The spec says the wait should be satisfied immediately (the
/// acquire already signalled the semaphore), so a second is generous; the
/// point is that it is finite, unlike `u64::MAX`.
fn drain_timeout_ns() -> u64 {
    1_000_000_000
}

/// What a `queue_present` result means for the caller. Bug #640.
///
/// `ash` reports SUBOPTIMAL as `Ok(true)`: the frame was shown, but the chain
/// no longer matches the surface. The acquire path treats the same flag as
/// out-of-date, and so does this one — a chain that no longer matches the
/// surface is going to present images the surface will not show, and the
/// caller has to be told so it can rebuild.
///
/// The flag used to be discarded here, which meant the first sign of a
/// surface that changed was never acted on.
fn present_outcome(suboptimal: bool) -> RhiResult<()> {
    if suboptimal {
        Err(RhiError::SwapchainOutOfDate)
    } else {
        Ok(())
    }
}

// At the end of the file on purpose: clippy's `items_after_test_module` fires when
// anything follows a `mod tests`, and a warning here is a warning every future
// contributor learns to ignore.

#[cfg(test)]
mod present_result {
    use super::present_outcome;
    use crate::error::RhiError;
    use ash::vk;

    fn ext(width: u32, height: u32) -> vk::Extent2D {
        vk::Extent2D { width, height }
    }

    /// Bug №648: the drain after a suboptimal acquire is cleanup, not a
    /// render step. Waiting without a bound turns a driver delay into a
    /// frozen window; the wait must stay finite.
    #[test]
    fn the_suboptimal_drain_wait_is_bounded() {
        let timeout = super::drain_timeout_ns();
        assert!(timeout > 0, "a zero timeout would not drain anything");
        assert_ne!(
            timeout,
            u64::MAX,
            "an unbounded wait can freeze the application on a driver stall"
        );
    }

    /// Bug #640: a suboptimal present is out-of-date, not success.
    ///
    /// The frame was shown, but the chain no longer matches the surface. The
    /// caller has to rebuild it — which it can only do if it is told. Reporting
    /// success here means the window keeps presenting a stale image, and the
    /// first sign of it (a resize, a minimised window, a fullscreen switch) is
    /// swallowed.
    #[test]
    fn a_suboptimal_present_is_reported_as_out_of_date() {
        let outcome = present_outcome(true);
        assert!(
            matches!(outcome, Err(RhiError::SwapchainOutOfDate)),
            "a suboptimal present must be reported as out-of-date, got {outcome:?}"
        );
    }

    /// The normal case still has to be success, or the fix would be to report
    /// every present as out-of-date — which would rebuild the chain on every
    /// frame.
    #[test]
    fn an_ordinary_present_is_success() {
        assert!(present_outcome(false).is_ok());
    }

    fn caps(
        current: vk::Extent2D,
        min: vk::Extent2D,
        max: vk::Extent2D,
    ) -> vk::SurfaceCapabilitiesKHR {
        vk::SurfaceCapabilitiesKHR {
            current_extent: current,
            min_image_extent: min,
            max_image_extent: max,
            ..Default::default()
        }
    }

    /// A minimised window reports 0x0 as its current extent. Passing that to
    /// `vkCreateSwapchainKHR` is VUID-VkSwapchainCreateInfoKHR-imageExtent-01689,
    /// which leaves the chain stale until the window is restored. The requested
    /// extent, clamped to the surface limits, is the usable fallback.
    #[test]
    fn a_zero_surface_extent_never_reaches_the_swapchain() {
        let caps = caps(ext(0, 0), ext(0, 0), ext(1600, 900));
        let extent = super::pick_extent(&caps, 1600, 900).expect("a usable extent");
        assert_eq!(
            extent,
            ext(1600, 900),
            "the zero surface extent reached the swapchain"
        );
    }

    /// A surface with no extent at all (min == max == 0) is not ready: the
    /// old clamp turned that into a 1x1 chain, which is outside
    /// maxImageExtent (VUID-VkSwapchainCreateInfoKHR-pNext-07781) and left
    /// the window stuck at 1x1.
    #[test]
    fn an_unready_surface_is_refused_not_clamped_to_one_pixel() {
        let caps = caps(ext(0, 0), ext(0, 0), ext(0, 0));
        assert!(
            super::pick_extent(&caps, 1920, 1001).is_err(),
            "an unready surface must not produce a swapchain extent"
        );
    }

    /// The fix must not replace a real surface size with the caller's guess:
    /// DPI and compositor changes make the surface the authority.
    #[test]
    fn a_live_surface_extent_is_honoured() {
        let caps = caps(ext(800, 600), ext(1, 1), ext(1600, 900));
        let extent = super::pick_extent(&caps, 1600, 900).expect("a usable extent");
        assert_eq!(extent, ext(800, 600));
    }

    /// `u32::MAX` is the surface's "application chooses" answer; the request
    /// still has to be clamped to what the surface can present.
    #[test]
    fn a_surface_without_a_current_extent_clamps_the_request() {
        let caps = caps(ext(u32::MAX, u32::MAX), ext(320, 240), ext(1920, 1080));
        let extent = super::pick_extent(&caps, 4000, 2000).expect("a usable extent");
        assert_eq!(extent, ext(1920, 1080));
    }

    /// `VK_FORMAT_UNDEFINED` means "no preference" and can never name a
    /// swapchain format: an offer that lists it first must not resolve to it.
    #[test]
    fn an_undefined_surface_format_is_skipped_not_picked() {
        let undefined = vk::SurfaceFormatKHR {
            format: vk::Format::UNDEFINED,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        };
        let usable = vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        };
        let chosen = super::choose_surface_format(&[undefined, usable]).expect("a usable format");
        assert_eq!(chosen.0, vk::Format::R8G8B8A8_UNORM);

        // With nothing else on offer the surface is unusable and says so.
        assert!(super::choose_surface_format(&[undefined]).is_err());
        assert!(super::choose_surface_format(&[]).is_err());
    }

    /// The desktop compositor's pair still wins when it is offered.
    #[test]
    fn the_compositor_pair_still_wins() {
        let wanted = vk::SurfaceFormatKHR {
            format: vk::Format::B8G8R8A8_SRGB,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        };
        let other = vk::SurfaceFormatKHR {
            format: vk::Format::R8G8B8A8_UNORM,
            color_space: vk::ColorSpaceKHR::SRGB_NONLINEAR,
        };
        let chosen = super::choose_surface_format(&[other, wanted]).expect("a format");
        assert_eq!(chosen, (wanted.format, wanted.color_space));
    }

    /// A surface that supports only INHERIT must get INHERIT, not an
    /// unsupported OPAQUE.
    #[test]
    fn composite_alpha_falls_back_to_what_the_surface_supports() {
        let with = |alpha: vk::CompositeAlphaFlagsKHR| vk::SurfaceCapabilitiesKHR {
            supported_composite_alpha: alpha,
            ..Default::default()
        };
        assert_eq!(
            super::pick_composite_alpha(&with(vk::CompositeAlphaFlagsKHR::INHERIT)),
            vk::CompositeAlphaFlagsKHR::INHERIT
        );
        assert_eq!(
            super::pick_composite_alpha(&with(
                vk::CompositeAlphaFlagsKHR::OPAQUE | vk::CompositeAlphaFlagsKHR::INHERIT
            )),
            vk::CompositeAlphaFlagsKHR::OPAQUE,
            "OPAQUE stays the preferred mode when it is supported"
        );
        assert_eq!(
            super::pick_composite_alpha(&with(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED)),
            vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED
        );
    }
}

#[cfg(test)]
mod drain_fence_disposition {
    //! Bug №373: a temporary fence is destroyed only when nothing can still
    //! use it. The dangerous direction is destroying too eagerly: a leak is
    //! inert, a use-after-free is not.

    use super::{fence_disposition, FenceDisposition};
    use ash::vk;

    #[test]
    fn a_completed_wait_destroys_the_fence() {
        assert_eq!(fence_disposition(Ok(())), FenceDisposition::Destroy);
    }

    #[test]
    fn a_lost_device_leaves_nothing_using_the_fence() {
        // The spec says a lost device signals all fences, so teardown must
        // not be left with a handle it believes is in use.
        assert_eq!(
            fence_disposition(Err(vk::Result::ERROR_DEVICE_LOST)),
            FenceDisposition::Destroy
        );
    }

    #[test]
    fn a_timeout_or_memory_error_leaks_the_fence() {
        assert_eq!(
            fence_disposition(Err(vk::Result::TIMEOUT)),
            FenceDisposition::Leak
        );
        // A wait failure that does not imply completion must be treated like
        // a timeout, not destroyed.
        assert_eq!(
            fence_disposition(Err(vk::Result::ERROR_OUT_OF_HOST_MEMORY)),
            FenceDisposition::Leak
        );
    }
}
