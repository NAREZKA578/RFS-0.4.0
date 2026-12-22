//! Presentation: acquire/present semaphores, surfaces, swapchains and the
//! presentation render pass.

use super::tracking::TrackedKind;
use super::{VulkanLogicalDeviceResource, FRAMES_IN_FLIGHT};
use crate::error::{RhiError, RhiResult};
use crate::resource::TextureLayout;
use crate::types::{Format, SampleCount};
use ash::vk;
use ash::vk::Handle;

impl VulkanLogicalDeviceResource {
    /// The present semaphore of a swapchain image, if the pool covers it.
    ///
    /// `None` means the pool does not reach that image — the chain was built
    /// with more images than the pool was told about — and the honest answer is
    /// that there is no semaphore to signal, rather than the semaphore of some
    /// other image.
    pub(super) fn render_finished_for(&self, image: usize) -> Option<vk::Semaphore> {
        let pool = self.render_finished.lock().ok()?;
        pool.get(image).copied()
    }

    /// Bug №282: see `presentation_signal_armed`.
    pub(super) fn arm_presentation_signal(&self) {
        self.presentation_signal_armed
            .store(true, std::sync::atomic::Ordering::Release);
        // Bug #649: a new frame is pending and nothing has been submitted for
        // it yet. Until a submit says otherwise, the present must not wait on
        // a render-finished semaphore.
        self.frame_submitted
            .store(false, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn render_finished_semaphore(&self) -> vk::Semaphore {
        // Bug №282: per slot. This used to return one shared handle, which is
        // only correct while a single frame is in flight — the second frame would
        // re-signal a semaphore the first present is still waiting on.
        //
        // Bug #649: and only when the current frame was actually submitted. If
        // the graph recorded nothing, or the submit failed, there is no
        // semaphore to wait on: the last submit's semaphore was already
        // consumed by the previous present, and waiting on it again is
        // `VUID-vkQueuePresentKHR-pWaitSemaphores-01271`. A null semaphore
        // means "present without waiting", which is the honest answer for a
        // frame that rendered nothing.
        if !self
            .frame_submitted
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return vk::Semaphore::null();
        }
        self.render_finished_for(
            self.last_present_image
                .load(std::sync::atomic::Ordering::Acquire) as usize,
        )
        .unwrap_or_else(vk::Semaphore::null)
    }

    /// The swapchain image the frame being recorded will be presented into.
    ///
    /// Set by the renderer right after the acquire: only the renderer knows
    /// which image was acquired, and the submit has to signal the semaphore
    /// belonging to *that* image.
    pub(super) fn set_present_image(&self, image_index: u32) {
        self.present_image
            .store(image_index, std::sync::atomic::Ordering::Release);
    }

    /// Make the pool of present semaphores cover `count` swapchain images.
    ///
    /// The pool only grows. A semaphore that a pending present of a retired
    /// chain still holds must not be destroyed, and a chain is replaced by a
    /// resize at any time; the old semaphores are released with the device.
    pub(super) fn ensure_presentation_images(&self, count: usize) {
        let mut pool = match self.render_finished.lock() {
            Ok(pool) => pool,
            Err(_) => return,
        };
        while pool.len() < count {
            // SAFETY: device valid.
            let semaphore = match unsafe {
                self.device
                    .create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
            } {
                Ok(semaphore) => semaphore,
                Err(e) => {
                    eprintln!("[rhi/vulkan] create render-finished semaphore: {e}");
                    return;
                }
            };
            let raw = semaphore.as_raw();
            pool.push(semaphore);
            drop(pool);
            self.track(TrackedKind::Semaphore, raw, None);
            // Re-acquire for the next iteration.
            pool = match self.render_finished.lock() {
                Ok(pool) => pool,
                Err(_) => return,
            };
        }
    }

    /// The semaphore `vkAcquireNextImageKHR` should signal for the next frame.
    ///
    /// Bug №282: `acquire` used to block on a fence instead, so the CPU never
    /// got ahead of the presentation engine. Passing the semaphore lets the
    /// submit wait for the handover on the GPU timeline.
    ///
    /// Bug: the slot's fence is waited on **here**, before the acquire, and
    /// not only in the submit. The acquire signals `image_acquired[slot]`, and
    /// the frame that used that slot before is still waiting on it — so
    /// signalling it again is `VUID-vkAcquireNextImageKHR-semaphore-01779`,
    /// "semaphore must not have any pending operations". Waiting in the
    /// submit was too late: the submit happens *after* the acquire.
    ///
    /// The wait is on the slot's fence, which is signalled when the frame
    /// that used the slot finished. The submit resets the fence afterwards,
    /// so handing it to `queue_submit` is still legal.
    pub(super) fn image_acquired_semaphore(&self) -> vk::Semaphore {
        let slot = self.next_frame.load(std::sync::atomic::Ordering::Relaxed) % FRAMES_IN_FLIGHT;
        // The first turn around the ring has no previous frame, and a fence
        // that was never submitted to would never be signalled.
        if self.next_frame.load(std::sync::atomic::Ordering::Relaxed) >= FRAMES_IN_FLIGHT {
            // SAFETY: the fence belongs to this device and is not in use by a
            // pending submit, because the frame that used it has finished.
            if let Err(e) = unsafe {
                self.device
                    .wait_for_fences(&[self.submit_fences[slot]], true, u64::MAX)
            } {
                // A lost device is the only way this fails; the frame will fail
                // at submit too, but the reason belongs in the log.
                eprintln!("[rhi/vulkan] waiting for the frame slot's fence failed: {e}");
            }
        }
        self.image_acquired[slot]
    }

    /// Bug №282: drain a presentation frame that will not be submitted.
    ///
    /// The acquire already signalled `image_acquired[slot]`. With no submit to
    /// wait on it, the semaphore stays signalled, and the slot's next acquire
    /// fails VUID-vkAcquireNextImageKHR-semaphore-01779. Draining is the only
    /// way back: a semaphore cannot be reset, only waited on.
    pub(super) fn cancel_presentation_frame(&self) {
        let armed = self
            .presentation_signal_armed
            .swap(false, std::sync::atomic::Ordering::AcqRel);
        // Bug #649: a cancelled frame was not submitted, so the present must
        // not wait on a render-finished semaphore for it. The arm already
        // cleared this, but the cancel can also be reached without an arm —
        // and the answer has to be the same either way.
        self.frame_submitted
            .store(false, std::sync::atomic::Ordering::Release);
        if !armed {
            return;
        }
        let slot = self.next_frame.load(std::sync::atomic::Ordering::Relaxed) % FRAMES_IN_FLIGHT;
        let semaphore = self.image_acquired[slot];
        // The signal of a **binary** semaphore can only be consumed by a
        // *submission* that waits on it. `vkWaitSemaphores` is for timeline
        // semaphores only
        // (`VUID-VkSemaphoreWaitInfo-pSemaphores-03256`), and so is
        // `vkCmdWaitSemaphores` — so the drain is a one-shot submission whose
        // `pWaitSemaphores` names the semaphore, and the one-shot path waits
        // for its fence, so the drain is finished when this returns.
        let _ = self.submit_recorded_signalling(
            |_cb| Ok(()),
            &[semaphore],
            vk::Semaphore::null(),
            true,
            false,
        );
    }

    pub(super) fn create_window_surface(
        &self,
        hinstance: u64,
        hwnd: u64,
    ) -> RhiResult<crate::present::WindowSurface> {
        let surface = crate::backend::vulkan::WindowSurface::new_win32(
            &self.instance_guard,
            hinstance as vk::HINSTANCE,
            hwnd as vk::HWND,
        )?;
        // Bug №663: the trait speaks the neutral presentation types; the Vulkan
        // object rides inside the enum and keeps its owner semantics there.
        Ok(crate::present::WindowSurface::vulkan(surface))
    }

    pub(super) fn create_swapchain(
        &self,
        surface: &crate::present::WindowSurface,
        request: crate::present::SwapchainRequest,
        mut old: Option<&mut crate::present::Swapchain>,
    ) -> RhiResult<crate::present::Swapchain> {
        let Some(vulkan_surface) = surface.as_vulkan() else {
            return Err(RhiError::BackendError(
                "creating a Vulkan swapchain for a surface from another backend".into(),
            ));
        };
        let vulkan_request = crate::backend::vulkan::SwapchainRequest {
            width: request.width,
            height: request.height,
            present_mode: request.present_mode.as_vulkan(),
        };
        // A chain replaced through `oldSwapchain` must genuinely be this
        // backend's chain; one from another backend cannot be crossed over.
        let vulkan_old = old.as_mut().and_then(|chain| chain.as_vulkan_mut());
        // SAFETY: device valid; queue_family_index was validated at device creation (advertised family);
        // index 0 matches the single queue requested in DeviceQueueCreateInfo.
        let queue = unsafe { self.device.get_device_queue(self.queue_family_index, 0) };
        let swapchain = crate::backend::vulkan::Swapchain::create(
            &self.instance_guard,
            self.device.clone(),
            vulkan_surface,
            self.physical_device,
            queue,
            vulkan_request,
            vulkan_old,
        )?;
        Ok(crate::present::Swapchain::vulkan(swapchain))
    }

    pub(super) fn presentation_render_pass_desc(
        &self,
        format: Format,
    ) -> RhiResult<crate::command::pass::render::RenderPassDesc> {
        // Identical in shape to any single-colour-attachment pass; it exists
        // here so the render pass always matches the format the *surface*
        // actually gave us, which is negotiated and not chosen by us.
        Ok(crate::command::pass::render::RenderPassDesc {
            attachments: vec![crate::command::pass::render::AttachmentDescription {
                format,
                samples: SampleCount::X1,
                load_op: crate::command::pass::render::LoadOp::Clear,
                store_op: crate::command::pass::render::StoreOp::Store,
                stencil_load_op: crate::command::pass::render::LoadOp::DontCare,
                stencil_store_op: crate::command::pass::render::StoreOp::DontCare,
                initial_layout: TextureLayout::Undefined,
                // `PresentSrc`, not `ColorAttachmentOptimal`.
                //
                // This is what the pass is for: the image has to end the frame
                // in a layout the presentation engine can read. Leaving it as a
                // colour attachment hands `vkQueuePresentKHR` an image in a
                // layout it must not present from. That is a validation
                // violation, and what the compositor then shows is undefined —
                // in practice a violently flickering window, which is the
                // symptom that finally made this visible.
                final_layout: TextureLayout::PresentSrc,
            }],
            subpasses: vec![crate::command::pass::render::SubpassDescription {
                pipeline_bind_point: crate::command::pass::render::PipelineBindPoint::Graphics,
                color_attachments: vec![crate::command::pass::render::AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![],
        })
    }

    pub(super) fn presentation_render_pass_desc_with_depth(
        &self,
        format: Format,
        depth_format: Format,
    ) -> RhiResult<crate::command::pass::render::RenderPassDesc> {
        // Same colour attachment as the depth-less version, plus the depth one.
        // The depth attachment is *not* cleared by load-op alone: a depth
        // attachment with a load operation and no clear value is invalid, so
        // `clear` is mandatory and the value must reach the CPU.
        let mut desc = self.presentation_render_pass_desc(format)?;
        desc.attachments
            .push(crate::command::pass::render::AttachmentDescription {
                format: depth_format,
                samples: SampleCount::X1,
                load_op: crate::command::pass::render::LoadOp::Clear,
                store_op: crate::command::pass::render::StoreOp::Store,
                stencil_load_op: crate::command::pass::render::LoadOp::DontCare,
                stencil_store_op: crate::command::pass::render::StoreOp::DontCare,
                initial_layout: TextureLayout::Undefined,
                // Stays a depth attachment: nothing else reads it, and the next
                // frame clears it again anyway.
                final_layout: TextureLayout::DepthStencilAttachmentOptimal,
            });
        desc.subpasses[0].depth_stencil_attachment =
            Some(crate::command::pass::render::AttachmentReference {
                attachment: 1,
                layout: TextureLayout::DepthStencilAttachmentOptimal,
            });
        Ok(desc)
    }
}
