//! D3D12 submit sequencing, resource transitions and fence waits.

use super::*;

impl D3D12Device {
    /// The sequential submit path: reset the one allocator and command list,
    /// record the caller's list, close, execute on the direct queue and wait
    /// on the fence. Strictly sequential by the M1/M2 plan (Баг№706):
    /// every call owns the whole list from reset to completion,
    /// and `submit_commands` (M2) rides the same path — a recorded command
    /// list and a copy are the same shape here until a frame ring (Vulkan
    /// №282's shape) replaces the waits.
    pub(super) fn submit_sequential(
        &self,
        record: impl FnOnce(&ID3D12GraphicsCommandList) -> RhiResult<()>,
    ) -> RhiResult<()> {
        self.submit_tracked(|list, _tracker| record(list))
    }

    /// `submit_sequential` for callers that transition tracked resources.
    ///
    /// BUGS №1067: the tracker is snapshotted and committed while the
    /// submit lock is held for the whole submit. A snapshot taken outside
    /// the lock is stale the moment another submit commits, and the later
    /// whole-map commit silently drops that update. The tracker is
    /// published only after the list executed: an aborted record or a
    /// failed `Close` never becomes the device's belief (D2).
    pub(super) fn submit_tracked(
        &self,
        record: impl FnOnce(&ID3D12GraphicsCommandList, &mut StateTracker) -> RhiResult<()>,
    ) -> RhiResult<()> {
        // D5: the allocator and the command list are single instances shared
        // by every caller of this Send+Sync device. Without the lock two
        // submits interleave Reset/record/Close on the same list.
        // №1067: `tracker_session` also holds it across the tracker snapshot
        // and commit, so no concurrent submit can lose this one's update.
        tracker_session(&self.submit, &self.states, |tracker| unsafe {
            self.allocator
                .0
                .Reset()
                .map_err(|e| RhiError::BackendError(format!("command allocator Reset: {e}")))?;
            self.command_list
                .0
                .Reset(&self.allocator.0, None)
                .map_err(|e| RhiError::BackendError(format!("command list Reset: {e}")))?;
            let outcome = record(&self.command_list.0, tracker);
            // BUGS №760: an aborted record leaves the list in the recording
            // state. The next call's `allocator Reset` then fails with
            // 0x80004005, and every later refusal comes back as that garbage
            // allocator error instead of the honest one — even passes that
            // happened before the first failure walked through it. Close the
            // discarded list and clear the allocator's pending state; the
            // caller's own error goes back untouched.
            if let Err(record_error) = outcome {
                Self::discard_aborted_list(&self.command_list.0, &self.allocator.0);
                return Err(record_error);
            }
            self.command_list
                .0
                .Close()
                .map_err(|e| RhiError::BackendError(format!("command list Close: {e}")))?;
            let list: ID3D12CommandList = self.command_list.0.cast().map_err(|e| {
                RhiError::InternalError(format!("command list cast to raw list: {e}"))
            })?;
            self.queue.0.ExecuteCommandLists(&[Some(list)]);
            self.wait_idle()?;
            Ok(())
        })
    }

    /// BUGS №760's cleanup: close a command list whose `record` wrote only
    /// part of itself, and reset the allocator it sits on. Without this the
    /// list stays in the recording state and the next submit's allocator
    /// reset fails with 0x80004005 — masking every later refusal with that
    /// garbage error. Both calls are best-effort: the honest outcome here is
    /// the caller's own error, not a newer one about the scavenger.
    pub(super) fn discard_aborted_list(
        command_list: &ID3D12GraphicsCommandList,
        allocator: &ID3D12CommandAllocator,
    ) {
        unsafe {
            let _ = command_list.Close();
            let _ = allocator.Reset();
        }
    }

    /// Transition a tracked resource that is not being replayed by the
    /// recorded-list translator (upload/download staging paths), returning the
    /// state to pass to a second call when the temporary use is over.
    ///
    /// D2: those paths used to transition from a hardcoded COMMON, which is
    /// wrong for a resource a recorded pass left in PRESENT (or any other
    /// final layout). Reading the persistent tracker keeps `StateBefore`
    /// exact, and the second call restores the state the resource was in.
    ///
    /// The tracker belongs to the enclosing `submit_tracked` call (BUGS
    /// №1067), which publishes it only after the submit succeeded (D2). A
    /// list that fails to close never executed, and its transitions must not
    /// outlive it.
    pub(crate) fn tracked_transition(
        &self,
        tracker: &mut StateTracker,
        list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        handle: u64,
        home: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) -> D3D12_RESOURCE_STATES {
        let restore = tracker.uniform(handle).unwrap_or(home);
        tracker.go(self, list, resource, handle, home, after);
        restore
    }

    /// A transition barrier from `before` to `after` on all subresources.
    pub(crate) fn transition(
        &self,
        list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        self.transition_subresource(
            list,
            resource,
            D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            before,
            after,
        );
    }

    /// A transition barrier from `before` to `after` on one subresource, or on
    /// `D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES`. D3D12 requires `StateBefore`
    /// to match the subresource's current state exactly.
    pub(crate) fn transition_subresource(
        &self,
        list: &ID3D12GraphicsCommandList,
        resource: &ID3D12Resource,
        subresource: u32,
        before: D3D12_RESOURCE_STATES,
        after: D3D12_RESOURCE_STATES,
    ) {
        #[cfg(test)]
        TRANSITIONS.with(|t| t.borrow_mut().push((before, after)));
        let inner = D3D12_RESOURCE_TRANSITION_BARRIER {
            pResource: std::mem::ManuallyDrop::new(Some(resource.clone())),
            Subresource: subresource,
            StateBefore: before,
            StateAfter: after,
        };
        let mut barrier = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(inner),
            },
        };
        unsafe {
            // Borrow, not a temporary array: the barrier must stay ours to
            // unwrap its COM reference after the call.
            list.ResourceBarrier(std::slice::from_ref(&barrier));
            // ResourceBarrier copies what it needs and keeps nothing. The
            // cloned COM reference inside the barrier is ours, and the
            // ManuallyDrop exists only because the struct cannot own it -
            // unwrapping and dropping it is what releases the reference.
            // Without this every transition leaked one, so the resource never
            // reached refcount zero.
            let mut transition = std::mem::ManuallyDrop::take(&mut barrier.Anonymous.Transition);
            let resource_ref = std::mem::ManuallyDrop::take(&mut transition.pResource);
            drop(resource_ref);
        }
    }

    /// One signal that advances the fence, then a polling wait for it.
    ///
    /// Bug №190's Vulkan lesson, applied up front: a single reusable fence
    /// value per wait, advanced on every wait, not a zero-reset race. The
    /// polling wait is deliberate for M1/M2: it needs no extra window
    /// handle and no `Win32_System_Threading` feature in the manifest, and
    /// `wait_idle` in this backend is a rare, mostly test-facing path. The
    /// in-flight frame ring (Vulkan №282's shape) will replace this when
    /// recording and submission become independent.
    pub(crate) fn fence_signal_wait(&self) -> RhiResult<()> {
        #[cfg(test)]
        if FAIL_NEXT_WAIT.with(|flag| flag.replace(false)) {
            return Err(RhiError::BackendError(
                "injected idle-wait failure (test only)".into(),
            ));
        }
        // Bug №376: `GetCompletedValue() + 1` wrapped at u64::MAX (a debug
        // panic, a silent wrap in release), and Bug №377: the spin below had
        // no timeout and never checked whether the device was removed.
        const FENCE_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
        const FENCE_SPIN_LIMIT: u32 = 1024;
        unsafe {
            let future = Self::next_fence_value(self.fence.0.GetCompletedValue())?;
            self.queue
                .0
                .Signal(&self.fence.0, future)
                .map_err(|e| RhiError::BackendError(format!("fence signal failed: {e}")))?;
            let deadline = std::time::Instant::now() + FENCE_WAIT_TIMEOUT;
            let mut spins = 0u32;
            loop {
                match fence_poll(self.fence.0.GetCompletedValue(), future) {
                    FencePoll::Reached => break,
                    FencePoll::DeviceLost => {
                        return Err(RhiError::BackendError(
                            "the D3D12 device was removed while waiting for its fence \
                             (GetCompletedValue reads u64::MAX)"
                                .into(),
                        ))
                    }
                    FencePoll::Pending => {}
                }
                if std::time::Instant::now() >= deadline {
                    // A removed device and a slow GPU both look like "not
                    // signalled yet"; the device's own reason separates them.
                    if let Err(e) = self.device.0.GetDeviceRemovedReason() {
                        return Err(RhiError::BackendError(format!(
                            "the D3D12 device was removed while waiting for its fence: {e}"
                        )));
                    }
                    return Err(RhiError::BackendError(format!(
                        "timed out after {FENCE_WAIT_TIMEOUT:?} waiting for the D3D12 fence \
                         to reach {future}"
                    )));
                }
                spins = spins.saturating_add(1);
                if spins < FENCE_SPIN_LIMIT {
                    std::thread::yield_now();
                } else {
                    // Past the first spins a full core is wasted on a wait
                    // that is expected to be long: back off to a short sleep.
                    std::thread::sleep(std::time::Duration::from_micros(50));
                }
            }
        }
        Ok(())
    }

    /// The next fence value, refusing to wrap (Bug №376).
    ///
    /// `u64::MAX` is not a value to increment: `GetCompletedValue` returns it
    /// when the device is removed, and the counter itself could only reach it
    /// after 2^64 signals. Both cases mean the same thing for a caller: there
    /// is no next value to wait for.
    pub(super) fn next_fence_value(completed: u64) -> RhiResult<u64> {
        if completed == u64::MAX {
            return Err(RhiError::BackendError(
                "no next fence value: u64::MAX means the device was removed or the \
                 counter is exhausted"
                    .into(),
            ));
        }
        completed
            .checked_add(1)
            .ok_or_else(|| RhiError::BackendError("fence value overflow".into()))
    }

    /// The one signal that makes `wait_idle` work.
    pub(crate) fn wait_idle(&self) -> RhiResult<()> {
        self.fence_signal_wait()
    }
}
