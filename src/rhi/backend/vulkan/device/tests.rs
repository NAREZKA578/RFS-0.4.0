//! Unit tests that used to live at the end of the monolithic `device.rs`.
//!
//! Each test module imports what it exercises from the submodule that now owns
//! it; the assertions themselves are unchanged.

#[cfg(test)]
mod teardown_coverage {
    use super::super::tracking::{TrackedKind, ALL_TRACKED_KINDS, TEARDOWN_ORDER};
    use crate::backend::common::ReleaseKind;
    #[test]
    fn teardown_order_covers_every_tracked_kind() {
        for kind in ALL_TRACKED_KINDS {
            assert!(
                TEARDOWN_ORDER.contains(&kind),
                "{:?} is tracked at creation but absent from TEARDOWN_ORDER, so it \
                 would never be destroyed and Vulkan would report it as leaked at \
                 vkDestroyDevice",
                kind
            );
        }
    }

    #[test]
    fn teardown_order_has_no_duplicates() {
        for (i, kind) in TEARDOWN_ORDER.iter().enumerate() {
            let first = TEARDOWN_ORDER.iter().position(|k| k == kind);
            assert_eq!(
                first,
                Some(i),
                "{:?} appears twice in TEARDOWN_ORDER; the object would be destroyed \
                 twice, which is undefined behaviour",
                kind
            );
        }
    }

    /// Bug №295: every `ReleaseKind` must mean something to this backend.
    ///
    /// `TrackedKind::from_release` is exhaustive, so a new variant cannot be added
    /// without deciding what it maps to. This test guards the other direction — that
    /// the mapping is total and never collapses two release kinds onto one tracked
    /// kind, which would release the wrong object without any compile error.
    #[test]
    fn every_release_kind_maps_to_a_distinct_tracked_kind() {
        let all = [
            ReleaseKind::Image,
            ReleaseKind::ImageView,
            ReleaseKind::Framebuffer,
            ReleaseKind::Buffer,
            ReleaseKind::Sampler,
            ReleaseKind::ShaderModule,
            ReleaseKind::DescriptorSetLayout,
            ReleaseKind::DescriptorSet,
            ReleaseKind::DescriptorPool,
            ReleaseKind::PipelineLayout,
            ReleaseKind::RenderPass,
            ReleaseKind::GraphicsPipeline,
            ReleaseKind::ComputePipeline,
            // The device-lifetime kinds were missing from this list: the
            // test claimed totality while checking 13 of 17 variants.
            ReleaseKind::CommandPool,
            ReleaseKind::CommandBuffer,
            ReleaseKind::Fence,
            ReleaseKind::Semaphore,
        ];
        for kind in all {
            let mapped = TrackedKind::from_release(kind);
            assert!(
                ALL_TRACKED_KINDS.contains(&mapped),
                "{kind:?} maps to {mapped:?}, which is not a kind this backend tracks; \
                 releasing it would silently free the wrong object"
            );
            let duplicates = all
                .iter()
                .filter(|other| TrackedKind::from_release(**other) == mapped)
                .count();
            assert_eq!(
                duplicates, 1,
                "{kind:?} and {duplicates} other release kinds all map to {mapped:?}"
            );
        }
    }
}

#[cfg(test)]
mod poisoned_submit_lock {
    use super::super::submit::lock_submit_lock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};

    /// A poisoned submit lock must not stop the device, and must be reported.
    ///
    /// Bug №662. The submit lock covers the whole record-and-submit window, so
    /// a poisoned one means a recorder panicked in the middle of recording.
    /// Two things have to hold at once, and they pull in opposite directions:
    /// the work must go on (a renderer that stops drawing shows a black
    /// screen), and the fact must not be silent (a panic that left the device
    /// in an unknown state looks exactly like a device that is fine).
    #[test]
    fn a_poisoned_lock_is_taken_anyway_and_reported_once() {
        let lock = Arc::new(Mutex::new(()));
        // Poison it the way a panicking holder would.
        {
            let clone = lock.clone();
            let _ = std::thread::spawn(move || {
                let _guard = clone.lock().unwrap();
                panic!("the recording panicked");
            })
            .join();
        }
        assert!(
            lock.is_poisoned(),
            "the lock must be poisoned for this test to mean anything"
        );

        let reported = AtomicBool::new(false);
        {
            let guard = lock_submit_lock(&lock, &reported);
            assert!(
                lock.try_lock().is_err(),
                "the lock must actually be held while the guard is alive: taking a \
                 poisoned mutex and then not holding it would let two recorders in"
            );
            drop(guard);
        }
        assert!(
            reported.load(Ordering::Acquire),
            "a poisoned lock must be reported: a panic that interrupted the \
             recording looks exactly like a device that is fine"
        );

        // The second acquisition must not report again: the fact has not
        // changed, and a log that repeats itself every frame drowns the line
        // that matters.
        {
            let _guard = lock_submit_lock(&lock, &reported);
        }
        assert!(
            reported.load(Ordering::Acquire),
            "the report flag stays set"
        );
    }

    /// A healthy lock is taken silently.
    ///
    /// The report is about a panic, and a mutex nobody poisoned is not a
    /// finding — reporting it would make the first real report the second
    /// line in the log.
    #[test]
    fn a_healthy_lock_is_taken_without_a_report() {
        let lock = Mutex::new(());
        let reported = AtomicBool::new(false);
        {
            let _guard = lock_submit_lock(&lock, &reported);
        }
        assert!(
            !reported.load(Ordering::Acquire),
            "a lock nobody poisoned must not be reported as poisoned"
        );
    }
}

#[cfg(test)]
mod presentation_semaphores {
    use super::super::submit::{submit_semaphores, SubmitKind};
    // `from_raw` is a method of the `Handle` trait, not an inherent one.
    use ash::vk::{self, Handle};

    /// Bug #643: one-shot work must never take the frame's presentation
    /// semaphores.
    ///
    /// It used to: the one-shot path swapped the arming flag and used the
    /// *frame* slot's `image_acquired` and `render_finished`, while
    /// submitting into the reserved one-shot slot. A one-shot submit between
    /// the arm and the frame's submit therefore consumed the presentation
    /// engine's handover signal, raised the semaphore the present waits on,
    /// and cleared the flag — so the frame itself waited on nothing and
    /// signalled nothing, and could be shown half-drawn.
    #[test]
    fn one_shot_work_takes_no_presentation_semaphores() {
        let image_acquired = [
            vk::Semaphore::from_raw(0x1000),
            vk::Semaphore::from_raw(0x2000),
        ];
        // One-shot work signals nothing, so there is no present semaphore to
        // hand it — the call below does not even take one.

        let (wait, signal) = submit_semaphores(SubmitKind::OneShot, 0, &image_acquired, None);
        assert!(
            wait.is_none(),
            "one-shot work must not wait on the presentation engine's handover \
             semaphore: it would consume the signal the frame's submit is waiting for"
        );
        assert!(
            signal.is_none(),
            "one-shot work must not signal the semaphore the present waits on: \
             the frame would be shown on a signal from an upload rather than from \
             the rendering"
        );
    }

    /// The frame path does take them — otherwise the fix would be to switch
    /// presentation off rather than to separate the two kinds of submit.
    ///
    /// The acquire semaphore is per *slot*: the slot is what owns the command
    /// buffer and the fence, and the frame that used it before has finished by
    /// the time the slot comes round again.
    ///
    /// The present semaphore is per *image*: the present waits on it, and the
    /// swapchain holds it until the present completes. An image is handed out
    /// again only after that, so its semaphore is free — while a frame slot
    /// comes round long before the present of the frame that used it is over,
    /// and re-signalling then is VUID-vkQueueSubmit-pSignalSemaphores-00067.
    #[test]
    fn a_frame_waits_on_its_slot_and_signals_its_image() {
        let image_acquired = [
            vk::Semaphore::from_raw(0x1000),
            vk::Semaphore::from_raw(0x2000),
        ];
        // One semaphore per swapchain image, not per frame slot: the two
        // swapchain images below are not the two frame slots.
        let render_finished = [
            vk::Semaphore::from_raw(0x3000),
            vk::Semaphore::from_raw(0x4000),
            vk::Semaphore::from_raw(0x5000),
        ];

        for slot in 0..2 {
            for image in 0..render_finished.len() {
                let (wait, signal) = submit_semaphores(
                    SubmitKind::Frame,
                    slot,
                    &image_acquired,
                    Some(render_finished[image]),
                );
                assert_eq!(
                    wait,
                    Some(image_acquired[slot]),
                    "the frame must wait on its own slot's acquire semaphore"
                );
                assert_eq!(
                    signal,
                    Some(render_finished[image]),
                    "the frame must signal the semaphore of the image it renders into"
                );
            }
        }
    }
}

#[cfg(test)]
mod depth_stencil_copy_planes {
    use super::super::VulkanLogicalDeviceResource;
    use crate::types::Format;
    use ash::vk;

    /// Bug №177: a dual-aspect format copies through two planes, each sized
    /// by its own aspect — not by `format_size`'s whole-format number.
    #[test]
    fn a_dual_aspect_format_copies_two_planes_each_with_its_own_size() {
        let planes = VulkanLogicalDeviceResource::copy_planes_for(Format::D32_SFLOAT_S8_UINT)
            .expect("a depth/stencil format must be uploadable");
        assert_eq!(
            planes,
            vec![
                (vk::ImageAspectFlags::DEPTH, 4),
                (vk::ImageAspectFlags::STENCIL, 1)
            ],
            "D32S8: the DEPTH plane takes 4 bytes per texel, STENCIL takes 1 — \
             format_size's whole-format 8 describes neither plane"
        );
        let planes = VulkanLogicalDeviceResource::copy_planes_for(Format::D24_UNORM_S8_UINT)
            .expect("a depth/stencil format must be uploadable");
        assert_eq!(
            planes,
            vec![
                (vk::ImageAspectFlags::DEPTH, 4),
                (vk::ImageAspectFlags::STENCIL, 1)
            ]
        );
    }

    /// Single-aspect formats keep one plane each, and the pure depth plane is
    /// its own size, not format_size's (which matches here, but the contract
    /// must not depend on that coincidence).
    #[test]
    fn single_aspect_formats_copy_one_plane() {
        assert_eq!(
            VulkanLogicalDeviceResource::copy_planes_for(Format::D32_SFLOAT),
            Some(vec![(vk::ImageAspectFlags::DEPTH, 4)]),
        );
        assert_eq!(
            VulkanLogicalDeviceResource::copy_planes_for(Format::D16_UNORM),
            Some(vec![(vk::ImageAspectFlags::DEPTH, 2)]),
        );
        assert_eq!(
            VulkanLogicalDeviceResource::copy_planes_for(Format::S8_UINT),
            Some(vec![(vk::ImageAspectFlags::STENCIL, 1)]),
        );
        assert_eq!(
            VulkanLogicalDeviceResource::copy_planes_for(Format::RGBA8_UNORM),
            Some(vec![(vk::ImageAspectFlags::COLOR, 4)]),
        );
        assert_eq!(
            VulkanLogicalDeviceResource::copy_planes_for(Format::BC1_RGB_UNORM),
            None,
            "the compressed formats are refused outright, as before"
        );
    }

    /// The upload layout splits a dual-aspect format into separate regions per
    /// aspect, with the planes back to back and every mip of a plane inside
    /// that plane's own slice of the buffer.
    ///
    /// For a 64x64 D32S8 texture with two mips: the DEPTH plane is
    /// 256*64 + 128*32 = 16384 + 4096 bytes, the STENCIL plane is
    /// 64*64 + 32*32 = 4096 + 1024, in that order.
    #[test]
    fn the_upload_layout_splits_dual_aspects_at_plane_offsets() {
        let (regions, total) = VulkanLogicalDeviceResource::texture_upload_regions(
            Format::D32_SFLOAT_S8_UINT,
            &[(64, 64, 1), (32, 32, 1)],
            1,
        )
        .expect("the layout must build");
        assert_eq!(
            regions.len(),
            4,
            "two mips × two planes — one region per aspect, never both in one"
        );
        assert_eq!(
            regions[0].image_subresource.aspect_mask,
            vk::ImageAspectFlags::DEPTH
        );
        assert_eq!(regions[0].buffer_offset, 0);
        assert_eq!(regions[0].image_subresource.mip_level, 0);
        assert_eq!(regions[0].buffer_row_length, 64, "row pitch in texels");
        assert_eq!(
            regions[1].image_subresource.aspect_mask,
            vk::ImageAspectFlags::DEPTH
        );
        assert_eq!(
            regions[1].buffer_offset, 16384,
            "mip 1 sits after mip 0 of the depth plane"
        );
        assert_eq!(
            regions[2].image_subresource.aspect_mask,
            vk::ImageAspectFlags::STENCIL
        );
        assert_eq!(
            regions[2].buffer_offset, 20480,
            "the stencil plane starts where the depth plane ends"
        );
        assert_eq!(
            regions[3].image_subresource.aspect_mask,
            vk::ImageAspectFlags::STENCIL
        );
        assert_eq!(regions[3].buffer_offset, 24576);
        assert_eq!(total, 25600);
    }

    /// A single-plane format's layout matches the stride math the code has
    /// always staged, so the existing color and pure-depth callers do not
    /// change size.
    #[test]
    fn a_single_plane_layout_keeps_the_previous_stride_math() {
        let (regions, total) = VulkanLogicalDeviceResource::texture_upload_regions(
            Format::RGBA8_UNORM,
            &[(64, 64, 1)],
            1,
        )
        .expect("the layout must build");
        assert_eq!(regions.len(), 1);
        assert_eq!(regions[0].buffer_offset, 0);
        assert_eq!(regions[0].buffer_row_length, 64);
        assert_eq!(total, 64 * 64 * 4);
    }
}

#[cfg(test)]
mod slot_registry_tests {
    use super::super::tracking::SlotRegistry;

    #[test]
    fn allocate_returns_nonzero_slot_and_generation() {
        let mut reg = SlotRegistry::new();
        let (slot, gen) = reg.allocate();
        assert_ne!(slot, 0);
        assert_ne!(gen, 0);
        assert!(reg.is_alive(slot, gen));
    }

    #[test]
    fn release_retires_slot_and_rejects_stale_generation() {
        let mut reg = SlotRegistry::new();
        let (slot, gen) = reg.allocate();
        assert!(reg.release(slot, gen));
        assert!(!reg.is_alive(slot, gen));
        // stale generation must be rejected
        assert!(!reg.release(slot, gen));
    }

    #[test]
    fn reused_slot_gets_new_generation() {
        let mut reg = SlotRegistry::new();
        let (slot, gen1) = reg.allocate();
        assert!(reg.release(slot, gen1));
        let (slot2, gen2) = reg.allocate();
        assert_eq!(slot, slot2, "freed slot should be reused");
        assert_ne!(gen1, gen2, "reused slot must bump generation");
        assert!(reg.is_alive(slot2, gen2));
        assert!(
            !reg.release(slot2, gen1),
            "old generation must not release reused slot"
        );
    }

    #[test]
    fn generation_zero_is_legacy_raw_fallback() {
        let mut reg = SlotRegistry::new();
        assert!(reg.release(0, 0));
        assert!(reg.release(123, 0));
    }
}

#[cfg(test)]
mod staging_pool_helpers {
    use super::super::staging::{pick_pooled_staging, plan_staging_return, staging_size_class};
    use ash::vk;

    /// #834: reuse must be best fit, and must refuse a buffer whose creation
    /// usage does not cover the request. Size alone is not the contract.
    #[test]
    fn staging_reuse_is_best_fit_and_checks_usage() {
        let transfer = vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        let storage = transfer | vk::BufferUsageFlags::STORAGE_BUFFER;
        let pool = [(8192u64, transfer), (4096, transfer), (16384, storage)];
        assert_eq!(
            pick_pooled_staging(&pool, 1024, vk::BufferUsageFlags::TRANSFER_SRC),
            Some(1),
            "the smallest buffer that fits is the one to reuse"
        );
        assert_eq!(
            pick_pooled_staging(&pool, 5000, vk::BufferUsageFlags::TRANSFER_SRC),
            Some(0),
            "the 4096 buffer is too small, so the 8192 one is the best fit"
        );
        assert_eq!(
            pick_pooled_staging(&pool, 5000, vk::BufferUsageFlags::STORAGE_BUFFER),
            Some(2),
            "only the buffer created with STORAGE_BUFFER may serve a storage request"
        );
        assert_eq!(
            pick_pooled_staging(&pool, 20000, vk::BufferUsageFlags::TRANSFER_SRC),
            None,
            "nothing large enough is in the pool"
        );
    }

    /// #834: the return policy is the LRU/count/byte trim that decides whether
    /// the pool grows, evicts, or refuses the returned buffer.
    #[test]
    fn staging_return_trims_oldest_until_the_pool_fits() {
        // Count cap: three pooled, cap two -> evict oldest until one remains
        // (the incoming buffer takes the last slot), then accept.
        let pool = [(4096u64, 1u64), (4096, 2), (4096, 3)];
        let (evicted, accepted) = plan_staging_return(&pool, 4096, 2, u64::MAX);
        assert_eq!(
            evicted,
            vec![1, 2],
            "the oldest are evicted in age order until the incoming buffer fits"
        );
        assert!(accepted);

        // Byte cap: two 8 KiB pooled, 16 KiB budget, incoming 8 KiB -> evict
        // the oldest, which leaves room for the incoming buffer.
        let pool = [(8192u64, 5u64), (8192, 9)];
        let (evicted, accepted) = plan_staging_return(&pool, 8192, 8, 16384);
        assert_eq!(evicted, vec![5]);
        assert!(accepted);

        // An incoming buffer larger than the whole budget is refused, and the
        // pool is emptied trying to make room (same order as the old loop).
        let pool = [(4096u64, 7u64)];
        let (evicted, accepted) = plan_staging_return(&pool, 32768, 8, 16384);
        assert_eq!(evicted, vec![7]);
        assert!(
            !accepted,
            "a buffer that cannot fit the byte budget must not be pooled"
        );

        // Empty pool accepts anything within the caps.
        let (evicted, accepted) = plan_staging_return(&[], 4096, 8, 16384);
        assert!(evicted.is_empty());
        assert!(accepted);
    }

    /// #834: whatever the sequence of returned buffers, the pool must never
    /// exceed its count or byte caps after applying the plan.
    #[test]
    fn repeated_returns_never_exceed_the_caps() {
        let max_count = 4usize;
        let max_bytes = 32 * 1024u64;
        let mut pool: Vec<(u64, u64)> = Vec::new(); // (size, epoch)
        let mut epoch = 0u64;
        for size in [
            4096u64, 8192, 4096, 16384, 4096, 8192, 32768, 4096, 8192, 16384, 1024, 65536,
        ] {
            epoch += 1;
            let (evicted, accepted) = plan_staging_return(&pool, size, max_count, max_bytes);
            pool.retain(|(_, held)| !evicted.contains(held));
            if accepted {
                pool.push((size, epoch));
            }
            let bytes: u64 = pool.iter().map(|(s, _)| s).sum();
            assert!(
                pool.len() <= max_count,
                "pool grew past the count cap: {} > {max_count}",
                pool.len()
            );
            assert!(
                bytes <= max_bytes,
                "pool grew past the byte cap: {bytes} > {max_bytes}"
            );
        }
    }

    /// Bug #834: staging uploads/downloads reuse size-classed buffers. The class
    /// must round up to a power of two and never return zero/smaller than the
    /// minimum class, otherwise a tiny request could thrash allocations or an
    /// oversized request could be placed into an undersized pooled buffer.
    #[test]
    fn staging_size_class_rounds_up_to_power_of_two_with_minimum() {
        assert_eq!(staging_size_class(0), 4096);
        assert_eq!(staging_size_class(1), 4096);
        assert_eq!(staging_size_class(4096), 4096);
        assert_eq!(staging_size_class(4097), 8192);
        assert_eq!(staging_size_class(8192), 8192);
        assert_eq!(staging_size_class(8193), 16384);
        assert_eq!(staging_size_class(64 * 1024), 64 * 1024);
    }

    /// #834/#805 hardening: extreme values must not panic. If the next power of
    /// two is not representable, fall back to the clamped size.
    #[test]
    fn staging_size_class_extreme_values_do_not_panic() {
        assert_eq!(staging_size_class(u64::MAX), u64::MAX);
        let above_half = (1u64 << 63) + 1;
        assert_eq!(staging_size_class(above_half), above_half);
        assert_eq!(staging_size_class(1u64 << 63), 1u64 << 63);
    }
}

#[cfg(test)]
mod subresource_coverage {
    //! A partial barrier must not claim the whole image's layout.

    use super::super::layout::LayoutState;
    use crate::types::TextureAspectFlags;
    use ash::vk;

    const COLOR: u32 = TextureAspectFlags::COLOR.bits();
    const DEPTH: u32 = TextureAspectFlags::DEPTH.bits();
    const STENCIL: u32 = TextureAspectFlags::STENCIL.bits();

    #[test]
    fn a_partial_window_leaves_the_whole_image_unknown() {
        let mut state = LayoutState::default();
        // One mip of a four-mip, two-layer image.
        state.note(
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            COLOR,
            COLOR,
            0,
            1,
            0,
            1,
            4,
            2,
        );
        assert_eq!(state.whole(), None, "the other mips were never named");
        assert_eq!(
            state.query(COLOR, 0, 1, 0, 1),
            Some(vk::ImageLayout::TRANSFER_DST_OPTIMAL),
            "the named window itself is known"
        );
        // A whole statement resolves it.
        state.note_whole(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        assert_eq!(
            state.whole(),
            Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        );
        assert_eq!(
            state.query(COLOR, 0, 4, 0, 2),
            Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        );
    }

    #[test]
    fn an_unnamed_stencil_aspect_leaves_a_combined_image_unknown() {
        let mut state = LayoutState::default();
        state.note_whole(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL);
        state.note(
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            DEPTH,
            DEPTH | STENCIL,
            0,
            1,
            0,
            1,
            1,
            1,
        );
        assert_eq!(
            state.query(DEPTH | STENCIL, 0, 1, 0, 1),
            None,
            "depth and stencil now disagree"
        );
        assert_eq!(
            state.query(DEPTH, 0, 1, 0, 1),
            Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        );
        assert_eq!(
            state.query(STENCIL, 0, 1, 0, 1),
            Some(vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL)
        );
    }

    #[test]
    fn an_oversized_window_is_bounded_and_answers_unknown() {
        let mut state = LayoutState::default();
        state.note_whole(vk::ImageLayout::GENERAL);
        // Past the entry cap the state gives up instead of growing.
        state.note(
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            COLOR,
            COLOR,
            1,
            5_000,
            0,
            1,
            5_001,
            1,
        );
        assert_eq!(state.whole(), None);
        assert_eq!(state.query(COLOR, 0, 1, 0, 1), None);
    }

    #[test]
    fn rewriting_a_window_with_the_summary_keeps_it_uniform() {
        let mut state = LayoutState::default();
        state.note_whole(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL);
        state.note(
            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            COLOR,
            COLOR,
            0,
            1,
            0,
            1,
            4,
            2,
        );
        assert_eq!(
            state.whole(),
            Some(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL),
            "a redundant partial statement carries no change"
        );
    }
}

#[cfg(test)]
mod presentation_cancel_contract {
    //! Bug №676: a cancelled presentation frame drains its acquire semaphore
    //! with a one-shot submission, never with `vkWaitSemaphores` (timeline
    //! semaphores only, `VUID-VkSemaphoreWaitInfo-pSemaphores-03256`).
    //!
    //! The test needs a real surface, so it skips without an adapter or the
    //! validation layer (the same graceful-skip contract as the GPU tests).

    use crate::backend::vulkan::VulkanBackend;
    use crate::backend::Backend;
    use crate::config::RhiConfig;
    use crate::core::device::DeviceDesc;
    use crate::present::SwapchainRequest;
    use windows::core::w;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, CW_USEDEFAULT, WNDCLASSW,
        WS_OVERLAPPEDWINDOW,
    };

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: windows::Win32::Foundation::WPARAM,
        lparam: windows::Win32::Foundation::LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    struct HiddenWindow(HWND);

    impl Drop for HiddenWindow {
        fn drop(&mut self) {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }

    fn hidden_window() -> Option<HiddenWindow> {
        unsafe {
            let module = GetModuleHandleW(None).ok()?;
            let class = w!("rfs-rhi-vulkan-presentation");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: module.into(),
                lpszClassName: class,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
                class,
                w!("rfs hidden"),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                64,
                64,
                None,
                None,
                Some(windows::Win32::Foundation::HINSTANCE(module.0)),
                None,
            )
            .ok()?;
            Some(HiddenWindow(hwnd))
        }
    }

    #[test]
    fn a_cancelled_presentation_frame_drains_its_acquire_semaphore() {
        let backend = VulkanBackend::new(&RhiConfig {
            validation: true,
            ..Default::default()
        })
        .unwrap();
        let devices = backend.enumerate_physical_devices().unwrap();
        if devices.is_empty() {
            eprintln!("skipped: no Vulkan adapter on this machine");
            return;
        }
        let device = backend
            .create_device(&devices[0], &DeviceDesc::default())
            .unwrap();
        if !crate::validation_layer_active() {
            eprintln!("skipped: the validation layer is not available");
            return;
        }
        let Some(window) = hidden_window() else {
            eprintln!("skipped: the hidden test window could not be created");
            return;
        };
        let hinstance = unsafe { GetModuleHandleW(None).unwrap().0 as u64 };
        let surface = device
            .create_window_surface(hinstance, window.0 .0 as u64)
            .unwrap();
        let mut chain = device
            .create_swapchain(
                &surface,
                SwapchainRequest {
                    width: 64,
                    height: 64,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let backend = device.backend_resource().unwrap();
        // The renderer's frame: acquire signals image_acquired, the graph
        // records nothing, so the frame is armed and then cancelled.
        chain
            .acquire(u64::MAX, backend.image_acquired_semaphore())
            .expect("the first acquire");
        device.arm_presentation_signal();
        let before = crate::validation_error_count();
        device.cancel_presentation_frame();
        assert_eq!(
            crate::validation_error_count(),
            before,
            "the cancel drain must consume the binary semaphore by submission, \
             not vkWaitSemaphores (VUID-03256)"
        );
        // The semaphore was consumed: acquiring again must not trip
        // VUID-vkAcquireNextImageKHR-semaphore-01779.
        chain
            .acquire(u64::MAX, backend.image_acquired_semaphore())
            .expect("the acquire after the cancel");
        assert_eq!(
            crate::validation_error_count(),
            before,
            "the acquire after the cancel must be clean"
        );
        device.wait_idle().unwrap();
    }
}

#[cfg(test)]
mod host_barrier_contract {
    //! Bug №375: the host <-> transfer dependencies must name both sides.
    //! A barrier with the wrong stage or access mask is silently useless:
    //! nothing fails, the data is simply not guaranteed to be visible.

    use super::super::transfer::{staging_download_barrier, staging_upload_barrier};
    use ash::vk;
    use ash::vk::Handle;

    #[test]
    fn staging_upload_orders_host_writes_before_the_transfer_read() {
        let buffer = vk::Buffer::from_raw(0x1234);
        let (src_stage, dst_stage, barrier) = staging_upload_barrier(buffer, 4096);
        assert_eq!(src_stage, vk::PipelineStageFlags::HOST);
        assert_eq!(dst_stage, vk::PipelineStageFlags::TRANSFER);
        assert_eq!(barrier.src_access_mask, vk::AccessFlags::HOST_WRITE);
        assert_eq!(barrier.dst_access_mask, vk::AccessFlags::TRANSFER_READ);
        assert_eq!(barrier.buffer, buffer);
        assert_eq!(barrier.offset, 0);
        assert_eq!(barrier.size, 4096);
        assert_eq!(barrier.src_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
        assert_eq!(barrier.dst_queue_family_index, vk::QUEUE_FAMILY_IGNORED);
    }

    #[test]
    fn staging_download_orders_the_transfer_write_before_the_host_read() {
        let buffer = vk::Buffer::from_raw(0x5678);
        let (src_stage, dst_stage, barrier) = staging_download_barrier(buffer, 512);
        assert_eq!(src_stage, vk::PipelineStageFlags::TRANSFER);
        assert_eq!(dst_stage, vk::PipelineStageFlags::HOST);
        assert_eq!(barrier.src_access_mask, vk::AccessFlags::TRANSFER_WRITE);
        assert_eq!(barrier.dst_access_mask, vk::AccessFlags::HOST_READ);
        assert_eq!(barrier.buffer, buffer);
        assert_eq!(barrier.size, 512);
    }

    /// The two directions are not interchangeable: using one in place of the
    /// other orders the dependency the wrong way round.
    #[test]
    fn the_two_directions_are_opposite() {
        let buffer = vk::Buffer::from_raw(1);
        let (up_src, up_dst, _) = staging_upload_barrier(buffer, 8);
        let (down_src, down_dst, _) = staging_download_barrier(buffer, 8);
        assert_eq!(up_src, down_dst);
        assert_eq!(up_dst, down_src);
        assert_ne!(up_src, up_dst);
    }
}

#[cfg(test)]
mod descriptor_write_contract {
    //! Descriptor writes are validated before the driver sees them: a write
    //! that overflows its binding array, mixes an info kind with a binding
    //! type, or filters a depth image would otherwise be a late VUID.

    use super::super::descriptors::{array_write_fits, filters_a_depth_image, info_is_compatible};
    use crate::backend::vulkan::convert;
    use crate::descriptor::DescriptorInfo;
    use crate::resource::{Buffer, BufferDesc};
    use ash::vk;

    #[test]
    fn a_write_must_stay_inside_the_binding_array() {
        assert!(array_write_fits(1, 0, 1));
        assert!(array_write_fits(4, 2, 2));
        assert!(!array_write_fits(1, 1, 1), "element 1 of a 1-element array");
        assert!(
            !array_write_fits(4, u32::MAX, 2),
            "a huge array element must not wrap into fits"
        );
        assert!(array_write_fits(0, 0, 0), "an empty write covers nothing");
    }

    #[test]
    fn the_info_kind_must_match_the_binding_type() {
        use crate::descriptor::DescriptorType;
        // A buffer info is for buffer bindings, not image ones.
        let buffer_info = DescriptorInfo::Buffer(
            Buffer::new(BufferDesc {
                size: 64,
                ..Default::default()
            }),
            0,
            64,
        );
        assert!(info_is_compatible(
            &buffer_info,
            vk::DescriptorType::UNIFORM_BUFFER
        ));
        assert!(info_is_compatible(
            &buffer_info,
            vk::DescriptorType::STORAGE_BUFFER
        ));
        assert!(
            !info_is_compatible(&buffer_info, vk::DescriptorType::SAMPLED_IMAGE),
            "pBufferInfo must not reach an image binding"
        );
        // The RHI-side type is the one the layout declares; this test pins
        // that the conversion and the compatibility check agree on it.
        assert_eq!(
            convert::descriptor_type(DescriptorType::SampledTexture),
            vk::DescriptorType::SAMPLED_IMAGE
        );
    }

    #[test]
    fn both_filters_count_for_the_depth_sampler_rule() {
        use crate::FilterMode::{Linear, Nearest};
        assert!(filters_a_depth_image(true, false, Linear, Nearest));
        assert!(
            filters_a_depth_image(true, false, Nearest, Linear),
            "mag_filter alone was checked before; min_filter = Linear is the same violation"
        );
        assert!(
            !filters_a_depth_image(true, true, Linear, Linear),
            "comparison samplers may filter depth"
        );
        assert!(!filters_a_depth_image(true, false, Nearest, Nearest));
        assert!(
            !filters_a_depth_image(false, false, Linear, Linear),
            "colour images are not covered"
        );
    }
}

#[cfg(test)]
mod readback_layout_window {
    //! A readback restores one subresource window; the tracker must keep the
    //! facts of the other windows instead of collapsing the image to one.

    use crate::backend::vulkan::VulkanBackend;
    use crate::backend::Backend;
    use crate::command::commands::Command;
    use crate::config::RhiConfig;
    use crate::core::device::DeviceDesc;
    use crate::resource::{TextureDesc, TextureLayout};
    use crate::sync::barrier::{PipelineBarrier, TextureBarrier, TextureSubresourceRange};
    use crate::types::{AccessFlags, Format, PipelineStage, TextureAspectFlags, TextureUsage};

    /// Mip 0 is moved to TRANSFER_DST, then read back. The readback restores
    /// mip 0 to the layout it found; a whole-image note would claim mip 1
    /// (still SHADER_READ) is a transfer destination as well.
    #[test]
    fn a_readback_keeps_the_layouts_of_the_other_subresources() {
        let backend = match VulkanBackend::new(&RhiConfig::default()) {
            Ok(backend) => backend,
            Err(_) => {
                eprintln!("skipped: no Vulkan loader");
                return;
            }
        };
        let adapters = backend.enumerate_physical_devices().expect("enumerate");
        let Some(adapter) = adapters.first() else {
            eprintln!("skipped: no Vulkan adapter on this machine");
            return;
        };
        let device = backend
            .create_device(adapter, &DeviceDesc::default())
            .expect("the device must be created");

        let texture = device
            .create_texture_from_desc(&TextureDesc {
                width: 4,
                height: 4,
                depth: 1,
                mip_levels: 2,
                array_layers: 1,
                dimensions: crate::types::TextureDimensions::D2,
                format: Format::RGBA8_UNORM,
                usage: TextureUsage::SAMPLED
                    | TextureUsage::TRANSFER_DST
                    | TextureUsage::TRANSFER_SRC,
                ..Default::default()
            })
            .expect("the texture must be created");
        // mip 0: 4x4x4 = 64 bytes, mip 1: 2x2x4 = 16.
        device
            .upload_texture(&texture, &[0u8; 80])
            .expect("the upload must succeed");
        let handle = texture
            .backend()
            .expect("the texture has GPU backing")
            .handle;

        device
            .submit_recorded(&[Command::PipelineBarrier(PipelineBarrier {
                src_stage: PipelineStage::FRAGMENT_SHADER,
                dst_stage: PipelineStage::TRANSFER,
                memory_barriers: vec![],
                buffer_barriers: vec![],
                texture_barriers: vec![TextureBarrier {
                    texture: texture.clone(),
                    src_access: AccessFlags::SHADER_READ,
                    dst_access: AccessFlags::TRANSFER_WRITE,
                    old_layout: TextureLayout::ShaderReadOnlyOptimal,
                    new_layout: TextureLayout::TransferDstOptimal,
                    subresource_range: TextureSubresourceRange::new(
                        TextureAspectFlags::COLOR,
                        0,
                        1,
                        0,
                        1,
                    ),
                    ..Default::default()
                }],
            })])
            .expect("the barrier must be submitted");

        device
            .download_texture(&texture, 0, 0)
            .expect("the readback must succeed");

        let whole = device
            .backend_resource()
            .expect("the device has a backend resource")
            .image_layout(handle);
        assert_eq!(
            whole, None,
            "the readback erased the other subresources' layouts with a whole-image note"
        );
    }
}
