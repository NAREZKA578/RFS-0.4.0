//! Submission plumbing: frame ring, one-shot transfers and semaphore handover.

use super::FRAMES_IN_FLIGHT;
use crate::backend::vulkan::instance::vk_fail;
use crate::error::{RhiError, RhiResult};
use ash::vk;

impl super::VulkanLogicalDeviceResource {
    /// Record and submit a one-shot transfer on the graphics queue and block
    /// until it has completed.
    ///
    /// Bug №177: this used a single `command_pool` and a single
    /// `command_buffer` shared by the whole device, with no lock. Two threads
    /// submitting at once would reset the pool out from under each other, hand
    /// the same buffer to two `vkBeginCommandBuffer` calls, and produce
    /// undefined behaviour rather than an error.
    ///
    /// The lock covers the whole record-and-wait window, not just the pool
    /// reset: the buffer is in use from `begin` to `end`, and reusing it while
    /// a previous submission is still in flight is the same hazard. One frame
    /// in flight today makes this unobservable, which is exactly why it was
    /// worth fixing now rather than after the race reports itself as visual
    /// corruption nobody can reproduce.
    /// Submit one-shot work: an upload, a copy, a readback, a legacy direct draw.
    ///
    /// Bug #643: this path must not touch the presentation signal.
    ///
    /// It used to swap `presentation_signal_armed` and take the *frame* slot's
    /// semaphores — `image_acquired[frame_slot]` to wait on and
    /// `render_finished[frame_slot]` to signal — while submitting into the
    /// reserved one-shot slot, which is a different slot entirely
    /// (`advances_frame = false`, so the slot is chosen further down).
    ///
    /// A one-shot submit between the arm and the frame's submit therefore
    /// consumed the presentation engine's handover signal, so the frame's submit
    /// waited on nothing; it raised the semaphore the present waits on, so the
    /// frame was shown on a signal from an upload rather than from the rendering;
    /// and it cleared the flag, so the frame's submit signalled nothing at all.
    /// The frame could be drawn into an image the compositor had not handed over,
    /// and shown half-drawn.
    ///
    /// The frame path is `submit_frame`, and it is the only one that may read the
    /// arming flag. One-shot work has no presentation of its own, so it waits on
    /// nothing and signals nothing.
    pub(super) fn submit_one_shot(
        &self,
        record: impl FnOnce(vk::CommandBuffer) -> RhiResult<()>,
    ) -> RhiResult<()> {
        let (wait, signal) = submit_semaphores(SubmitKind::OneShot, 0, &self.image_acquired, None);
        let waits: &[vk::Semaphore] = match &wait {
            Some(semaphore) => std::slice::from_ref(semaphore),
            None => &[],
        };
        let signal = signal.unwrap_or_else(vk::Semaphore::null);
        self.submit_recorded_signalling(record, waits, signal, true, false)
    }

    /// Submit the recorded frame without waiting for the GPU.
    ///
    /// Bug №282: the only caller that must not block. Everything else on this
    /// path — uploads, copies, staging helpers — reads its result on return.
    pub(super) fn submit_frame(
        &self,
        record: impl FnOnce(vk::CommandBuffer) -> RhiResult<()>,
    ) -> RhiResult<()> {
        use std::sync::atomic::Ordering;
        // `swap` rather than `load`: the flag belongs to exactly one submit, and a
        // `load` would let two consecutive submits both signal the same
        // semaphore, which Vulkan forbids (a semaphore may only be signalled once
        // per wait).
        //
        // Bug №282: the semaphore is now chosen per slot, because one shared
        // semaphore cannot serve two frames — re-signalling it while the previous
        // present is still waiting is VUID-vkQueueSubmit-pSignalSemaphores-00067.
        let armed = self.presentation_signal_armed.swap(false, Ordering::AcqRel);
        let slot = self.next_frame.load(Ordering::Relaxed) % FRAMES_IN_FLIGHT;
        // The present waits on the semaphore of the *image* this frame
        // renders into, not of the frame slot.
        //
        // A frame slot comes round again after `FRAMES_IN_FLIGHT` frames,
        // while the present that consumed its semaphore may still be
        // pending — and re-signalling a semaphore the swapchain still holds
        // is VUID-vkQueueSubmit-pSignalSemaphores-00067. A swapchain image
        // does not have that problem: it is handed out again only after its
        // present completed.
        let image = self.present_image.load(Ordering::Acquire) as usize;
        // An unarmed frame is not going to the swapchain — an offscreen frame,
        // or a frame whose presentation was cancelled — so it takes no
        // semaphore either.
        let (wait, signal) = if armed {
            submit_semaphores(
                SubmitKind::Frame,
                slot,
                &self.image_acquired,
                self.render_finished_for(image),
            )
        } else {
            (None, None)
        };
        let waits: &[vk::Semaphore] = match &wait {
            Some(semaphore) => std::slice::from_ref(semaphore),
            None => &[],
        };
        let signal = signal.unwrap_or_else(vk::Semaphore::null);
        let result = self.submit_recorded_signalling(record, waits, signal, false, true);
        // The present asks for the semaphore right after this submit, so the
        // submit has to record which image it signalled for. Only on success:
        // a failed submit signals nothing, and a present waiting on that
        // semaphore would wait forever.
        if result.is_ok() && armed {
            self.last_present_image
                .store(image as u32, Ordering::Release);
        }
        result
    }

    /// Submit and signal an optional semaphore in addition to the submit fence.
    ///
    /// Bug №282: the fence only covers `queue_submit`, and `vkQueuePresentKHR` was
    /// called with no wait semaphores at all. Nothing therefore connected the two
    /// halves of a frame — render to image, then show that image — so the driver
    /// had no way to know when an image became reusable and `acquire` stopped
    /// handing out more than one of them. The observed symptom was the acquired
    /// index moving from 0 to 2 and then sticking at 2 forever, which is also why
    /// a frame could be rendered into an image that had already been presented.
    ///
    /// The fence stays, because the CPU still needs to know the command buffer can
    /// be reset. The semaphore is what presentation waits on, and consuming it is
    /// what releases the image.
    ///
    /// A null semaphore means there is nothing to signal, which is the correct
    /// answer for offscreen work with no presentation: submitting with a signal
    /// semaphore nobody waits on would leak a signal forever.
    pub(super) fn submit_recorded_signalling(
        &self,
        record: impl FnOnce(vk::CommandBuffer) -> RhiResult<()>,
        waits: &[vk::Semaphore],
        signal: vk::Semaphore,
        block_until_complete: bool,
        advances_frame: bool,
    ) -> RhiResult<()> {
        let _guard = lock_submit_lock(&self.submit_lock, &self.submit_lock_poison_reported);
        // Bug #317: one-shot work gets a reserved slot of its own and never advances the
        // frame counter. Sharing the ring's counter let a texture upload steal a
        // frame slot between the acquire and the frame's submit, so the submit
        // waited on the wrong acquire semaphore and the right one stayed pending.
        let slot = if advances_frame {
            self.next_frame.load(std::sync::atomic::Ordering::Relaxed) % FRAMES_IN_FLIGHT
        } else {
            FRAMES_IN_FLIGHT
        };
        let fence = self.submit_fences[slot];

        // V5: one-shot work (uploads, downloads, copies) touches the same
        // buffers and images the frame ring may still be reading or writing,
        // and it goes to the same queue. `advances_frame = false` skips the
        // per-slot wait below, which only protects the reserved one-shot slot
        // from its own previous submission -- not the resource from the frames
        // in flight. With FRAMES_IN_FLIGHT = 2 a copy submitted right after
        // frame N can execute before frame N finished.
        //
        // Wait for every frame slot that has been submitted at least once.
        // The fences are *not* reset here: the frame submit that reuses a slot
        // waits on its fence and resets it, and resetting another path's slot
        // would race with `image_acquired_semaphore`, which waits on the same
        // fence before the acquire. Waiting twice on a signalled fence is
        // legal.
        if !advances_frame {
            let submitted = self
                .next_frame
                .load(std::sync::atomic::Ordering::Relaxed)
                .min(FRAMES_IN_FLIGHT);
            if submitted > 0 {
                // SAFETY: fences belong to this device and every one in the
                // prefix has been submitted to at least once, so the wait
                // cannot block forever.
                unsafe {
                    self.device
                        .wait_for_fences(&self.submit_fences[..submitted], true, u64::MAX)
                }
                .map_err(|e| vk_fail(e, "wait for the frame ring before a one-shot submit"))?;
            }
        }

        // A fresh fence starts *unsignalled*, so waiting on one that has never been
        // submitted to blocks forever. On the very first turn around the
        // ring there is nothing outstanding to wait for, and that is not a
        // special case bolted on: slots are visited round-robin, so slot `i`
        // has no previous submission exactly while fewer than
        // `FRAMES_IN_FLIGHT` frames have been submitted.
        //
        // Getting this wrong hangs the process rather than corrupting it —
        // which is how it was found, by watching a test suite time out.
        let frame_number = self.next_frame.load(std::sync::atomic::Ordering::Relaxed);
        let first_use_of_slot = frame_number < FRAMES_IN_FLIGHT || !advances_frame;

        // The CPU may only reuse a slot once its previous submit finished.
        // This is the one wait that remains, and it is the right one: it
        // blocks the frame from `FRAMES_IN_FLIGHT` submissions ago, not the
        // frame being recorded now. Before this existed the wait sat at the
        // end of the submit, which meant the CPU could never get ahead of the
        // GPU at all.
        //
        // Reset follows the wait, never precedes it: a fence cannot be reset
        // while the GPU may still be using it.
        if advances_frame {
            if !first_use_of_slot {
                // SAFETY: fences array valid and owned by this device; wait parameters valid.
                unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) }
                    .map_err(|e| vk_fail(e, "wait for frame fence"))?;
                // SAFETY: fences belong to this device and are not in use by pending submits.
                unsafe { self.device.reset_fences(&[fence]) }
                    .map_err(|e| vk_fail(e, "reset frame fence"))?;
            }
        } else {
            // One-shot work does not wait before submitting, because the
            // previous one-shot call already blocked until its fence was
            // signalled. It must still reset: handing `queue_submit` an
            // already-signalled fence is undefined, and the fence is never
            // fresh after the first call.
            // SAFETY: fence valid and owned by this device; previous one-shot call already
            // waited for completion, so fence is not pending.
            unsafe { self.device.reset_fences(&[fence]) }
                .map_err(|e| vk_fail(e, "reset one-shot fence"))?;
        }

        // Per-buffer reset, not a pool reset. `vkResetCommandPool` invalidates
        // every buffer allocated from it, so resetting the pool here would
        // destroy the buffers belonging to the other in-flight frames — the
        // exact opposite of what a ring needs.
        //
        // `pWaitDstStageMask` must not be null when there is a wait: the
        // stage mask is what says *which* stage waits, and there is nothing
        // sensible to point it at otherwise. Kept as a local because Vulkan
        // reads it at submit time, not at construction. Declared before the
        // recording closure because the recovery submit below needs it too.
        let wait_stage = vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT;
        let recorded = (|| -> RhiResult<()> {
            // SAFETY: command buffer is allocated from a valid pool and not currently pending on GPU.
            unsafe {
                self.device.reset_command_buffer(
                    self.command_buffers[slot],
                    vk::CommandBufferResetFlags::empty(),
                )
            }
            .map_err(|e| vk_fail(e, "reset command buffer"))?;

            let begin = vk::CommandBufferBeginInfo::default();
            // SAFETY: command buffer valid and reset; begin info valid.
            unsafe {
                self.device
                    .begin_command_buffer(self.command_buffers[slot], &begin)
            }
            .map_err(|e| vk_fail(e, "begin command buffer"))?;
            record(self.command_buffers[slot])?;
            // SAFETY: command buffer was in recording state and all commands recorded are valid.
            unsafe { self.device.end_command_buffer(self.command_buffers[slot]) }
                .map_err(|e| vk_fail(e, "end command buffer"))?;
            Ok(())
        })();
        if let Err(e) = recorded {
            // The fence was reset above and no submit will signal it, so the
            // next frame would wait on it forever. An empty submit signals it
            // (the slot becomes reusable) and the error still travels.
            //
            // V3: the recovery must wait on the same semaphores the real
            // submit would have waited on. When this is a frame, `waits`
            // holds `image_acquired[slot]`, already signalled by the acquire:
            // an empty submit that ignores it leaves the semaphore signalled
            // with nothing left to consume it, and the next acquire of that
            // slot is VUID-vkAcquireNextImageKHR-semaphore-01779 ("must not
            // have any pending operations"). `presentation_signal_armed` was
            // cleared before this submit, so `cancel_presentation_frame`
            // cannot drain it afterwards. Waiting here consumes the signal,
            // and signalling the fence is what tells the next acquire when
            // that drain completed. No render-finished semaphore is signalled:
            // nothing was rendered, and `frame_submitted` stays false so the
            // present will not wait on it either.
            let recovery = vk::SubmitInfo {
                wait_semaphore_count: waits.len() as u32,
                p_wait_semaphores: if waits.is_empty() {
                    std::ptr::null()
                } else {
                    waits.as_ptr()
                },
                p_wait_dst_stage_mask: if waits.is_empty() {
                    std::ptr::null()
                } else {
                    &wait_stage as *const _
                },
                ..Default::default()
            };
            // SAFETY: queue, semaphores and fence are valid and owned by this device;
            // the stage-mask pointer lives for the duration of the call.
            if let Err(recovery_error) =
                unsafe { self.device.queue_submit(self.queue, &[recovery], fence) }
            {
                // Bug №375: this error used to be dropped with `let _ =`.
                // Nothing is pending on the fence, but it stays unsignalled,
                // so the next wait on this slot could hang. The device is most
                // likely lost; both failures are reported instead of only the
                // first.
                eprintln!(
                    "[rhi/vulkan] recovery submit after a recording failure also failed: \
                     {recovery_error}; the slot fence may never signal"
                );
                return Err(RhiError::BackendError(format!(
                    "{e}; the recovery submit also failed ({recovery_error})"
                )));
            }
            return Err(e);
        }

        let command_buffer = self.command_buffers[slot];

        // A signal semaphore nobody waits on would stay signalled forever, so
        // the signal is only attached when there is one.
        let submit = vk::SubmitInfo {
            command_buffer_count: 1,
            p_command_buffers: &command_buffer,
            wait_semaphore_count: waits.len() as u32,
            p_wait_semaphores: if waits.is_empty() {
                std::ptr::null()
            } else {
                waits.as_ptr()
            },
            p_wait_dst_stage_mask: if waits.is_empty() {
                std::ptr::null()
            } else {
                &wait_stage as *const _
            },
            signal_semaphore_count: u32::from(signal != vk::Semaphore::null()),
            p_signal_semaphores: if signal == vk::Semaphore::null() {
                std::ptr::null()
            } else {
                &signal
            },
            ..Default::default()
        };
        // SAFETY: all semaphores, command buffers and fence in submit are valid and belong to this device;
        // wait stage masks valid when waits present; pointers in submit live as long as call.
        if let Err(e) = unsafe { self.device.queue_submit(self.queue, &[submit], fence) } {
            // Two things must be unwound or the next frame breaks:
            //  * the fence may be left unsignalled - the next wait would hang;
            //  * the acquire semaphore was signalled but never waited on - the
            //    next acquire of that slot fails "semaphore must not have any
            //    pending operations" (VUID-vkAcquireNextImageKHR-semaphore-01779).
            // One no-op submission that waits on the same semaphores and
            // signals the fence does both.
            let recovery = vk::SubmitInfo {
                wait_semaphore_count: waits.len() as u32,
                p_wait_semaphores: waits.as_ptr(),
                p_wait_dst_stage_mask: if waits.is_empty() {
                    std::ptr::null()
                } else {
                    &wait_stage as *const _
                },
                ..Default::default()
            };
            // SAFETY: queue, semaphores and fence are valid and owned by this device.
            if let Err(recovery_error) =
                unsafe { self.device.queue_submit(self.queue, &[recovery], fence) }
            {
                // Bug №375: the recovery failure used to be discarded. The
                // slot fence may never signal now, and the caller must hear
                // about both failures, not just the first.
                eprintln!(
                    "[rhi/vulkan] recovery submit after a failed submit also failed: \
                     {recovery_error}; the slot fence may never signal"
                );
                return Err(RhiError::BackendError(format!(
                    "queue submit failed ({e}); the recovery submit also failed ({recovery_error})"
                )));
            }
            return Err(vk_fail(e, "queue submit"));
        }
        // `present` runs after this returns and must wait on the semaphore
        // *this* submit signalled, so the slot is recorded rather than
        // recomputed. Only a frame records one: a one-shot submit uses the
        // reserved slot, which has no render-finished semaphore at all, and
        // storing it here would index past the end of that vector.
        if advances_frame {
            self.last_submitted_slot
                .store(slot, std::sync::atomic::Ordering::Release);
            // Bug #649: the frame *was* submitted, so the present may wait
            // on this slot's render-finished semaphore. Set only after the
            // submit succeeded: a failed submit signals nothing, and a
            // present waiting on that semaphore would wait forever.
            self.frame_submitted
                .store(true, std::sync::atomic::Ordering::Release);
        }

        // Two kinds of caller share this path, and they need opposite
        // behaviour.
        //
        // One-shot work — texture uploads, buffer copies, the staging helpers
        // — reads its result the moment the call returns. It relied on the
        // submit having completed, which is what the wait at the end of this
        // function used to provide for *every* caller. Removing that wait for
        // the ring silently broke those paths: they mapped staging memory and
        // destroyed buffers while the copy was still queued, which the
        // validation layer reports as a buffer in use and which ended in
        // ERROR_DEVICE_LOST.
        //
        // The frame loop is the opposite case: it must *not* wait, or there
        // is no ring at all.
        if block_until_complete {
            // SAFETY: fence valid and owned by this device; wait parameters valid (allFences=true,
            // single-element array); no concurrent use of this fence elsewhere.
            unsafe { self.device.wait_for_fences(&[fence], true, u64::MAX) }
                .map_err(|e| vk_fail(e, "wait for one-shot submit"))?;
        }

        // One-shot work never moves the frame counter, so the next frame gets
        // the same slot it would have had.
        if advances_frame {
            self.next_frame
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }
}

/// Take the submit lock, and say so if the mutex was poisoned. Bug №662.
///
/// A poisoned mutex means the previous holder panicked. The submit lock covers
/// the whole record-and-submit window, so that panic happened in the middle of
/// recording, and the device may be in a state nobody has checked.
///
/// Continuing is better than refusing to work: a renderer that stops drawing
/// is a renderer with a black screen, and the recording path is a place where
/// a panic is more likely than in most. But the fact must not be silent —
/// "everything is fine" and "we survived a panic" look identical from outside,
/// and only one of them is true.
///
/// The report happens once. On every frame after it, the same line would say
/// the same thing, and the line that matters would be lost among the copies.
///
/// Taken as a free function so it can be tested without a device: poisoning a
/// mutex and then taking it is exactly what a panicking recorder does, and the
/// test does it in a thread.
pub(super) fn lock_submit_lock<'a>(
    lock: &'a std::sync::Mutex<()>,
    poison_reported: &std::sync::atomic::AtomicBool,
) -> std::sync::MutexGuard<'a, ()> {
    match lock.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            if !poison_reported.swap(true, std::sync::atomic::Ordering::AcqRel) {
                eprintln!(
                    "[rhi/vulkan] the submit lock was poisoned by an earlier panic; the \
                     device is continuing after an interrupted recording"
                );
            }
            poisoned.into_inner()
        }
    }
}

/// What kind of work a submit carries. Bug #643.
///
/// The two kinds differ in whether they take part in presentation at all, and
/// they used to differ in nothing else — which is how a one-shot upload ended
/// up waiting on the presentation engine's handover semaphore and raising the
/// semaphore the present waits on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum SubmitKind {
    /// A frame that will be presented to the swapchain.
    Frame,
    /// One-shot work: an upload, a copy, a readback, a legacy direct draw.
    OneShot,
}

/// The semaphores a submit waits on and signals. Bug #643.
///
/// A frame bound for the swapchain waits on the presentation engine's handover
/// and signals the semaphore the present waits on; both belong to the frame's
/// slot, and both are per-slot because one shared semaphore cannot serve two
/// frames (re-signalling it while the previous present is still waiting is
/// `VUID-vkQueueSubmit-pSignalSemaphores-00067`).
///
/// One-shot work has no presentation of its own, so it takes no semaphore and
/// signals none. It used to take the frame's: it swapped the arming flag and
/// used the *frame* slot's semaphores while submitting into the reserved
/// one-shot slot. A one-shot submit between the arm and the frame's submit
/// then consumed the handover signal, raised the present's semaphore, and
/// cleared the flag, so the frame itself waited on nothing and signalled
/// nothing.
///
/// `None` means "no semaphore"; the caller turns that into a null semaphore,
/// which is what `vkQueueSubmit` wants for "nothing to wait on, nothing to
/// signal".
pub(super) fn submit_semaphores(
    kind: SubmitKind,
    slot: usize,
    image_acquired: &[vk::Semaphore],
    render_finished: Option<vk::Semaphore>,
) -> (Option<vk::Semaphore>, Option<vk::Semaphore>) {
    match kind {
        SubmitKind::Frame => (Some(image_acquired[slot]), render_finished),
        SubmitKind::OneShot => (None, None),
    }
}
