//! Explicit release of tracked D3D12 objects.

use super::*;

impl D3D12Device {
    /// Destroy a tracked buffer or texture now instead of at device teardown.
    ///
    /// Bug №731: the defaults are no-ops, which leaked every explicitly
    /// released object until the device was dropped — the D3D12 edition of
    /// the leak bug №289 fixed for Vulkan. The handle table is this
    /// backend's single bookkeeping, so a release removes the entry, which
    /// also drops the last carried COM reference and destroys the committed
    /// resource.
    ///
    /// Untracked handles and kinds this backend does not own are no-ops,
    /// which is what makes a repeated `release` harmless rather than a
    /// double free (the same contract the Vulkan backend follows). Handles
    /// stay private to this crate by design — see `Device::release_many` —
    /// so the kind-matching half of the contract is covered by the in-crate
    /// tests below this impl.
    pub(super) fn release(&self, kind: ReleaseKind, object: u64) {
        self.release_many(&[(kind, object)]);
    }

    /// Bug №731: see [`BackendResource::release_many`]; the batch is one
    /// removal pass, one `wait_idle` for the whole batch, and one destroy
    /// pass — the same shape `Device::release_many` documents for the
    /// per-batch wait.
    pub(super) fn release_many(&self, objects: &[(ReleaseKind, u64)]) {
        if objects.is_empty() {
            return;
        }
        // The whole batch is exclusive with recording and submitting: see
        // `release_batch_guard` for what a concurrent submit would do to it.
        let _submit = release_batch_guard(&self.submit);
        // Bug #979: the idle wait used to be `.ok()`-ed *after* the handles
        // were already removed. A failed wait (device removal is the only
        // failure `fence_signal_wait` reports) then destroyed the objects and
        // handed their descriptor-heap blocks back for reuse while the GPU
        // could still read them, and the batch was lost either way. Wait
        // first and refuse the whole batch on failure: nothing is removed
        // from the handle table, so a later release or teardown retries
        // instead of silently dropping the objects.
        if let Err(error) = self.wait_idle() {
            eprintln!(
                "[rhi/d3d12] release deferred: the GPU did not go idle before a batch of {} \
                 object(s): {error}",
                objects.len()
            );
            return;
        }
        // Collect first, destroy second: removing and destroying while
        // holding the lock would serialise driver calls behind the mutex,
        // and removing inline already makes a repeated handle in one batch
        // a no-op rather than a double remove.
        let mut dead: Vec<D3DObject> = Vec::new();
        let mut dead_handles: Vec<u64> = Vec::new();
        let Ok(mut handles) = self.handles.lock() else {
            return;
        };
        for (kind, object) in objects {
            let matches = match kind {
                ReleaseKind::Buffer => matches!(handles.get(object), Some(D3DObject::Buffer(_))),
                ReleaseKind::Image => matches!(handles.get(object), Some(D3DObject::Texture(_))),
                ReleaseKind::ImageView => matches!(handles.get(object), Some(D3DObject::View(_))),
                ReleaseKind::Framebuffer => {
                    matches!(handles.get(object), Some(D3DObject::Framebuffer(_)))
                }
                ReleaseKind::Sampler => matches!(handles.get(object), Some(D3DObject::Sampler(_))),
                ReleaseKind::ShaderModule => {
                    matches!(handles.get(object), Some(D3DObject::Shader(_)))
                }
                ReleaseKind::DescriptorSetLayout => {
                    matches!(handles.get(object), Some(D3DObject::Layout(_)))
                }
                ReleaseKind::DescriptorSet => {
                    matches!(handles.get(object), Some(D3DObject::Set(_)))
                }
                ReleaseKind::PipelineLayout => {
                    // D3D12 does not track a separate pipeline layout object; ignore.
                    false
                }
                ReleaseKind::RenderPass => matches!(handles.get(object), Some(D3DObject::Pass(_))),
                ReleaseKind::GraphicsPipeline => {
                    matches!(handles.get(object), Some(D3DObject::GraphicsPipeline(_)))
                }
                ReleaseKind::ComputePipeline => {
                    // The compute PSO and its root signature live in one
                    // ComputePipeline entry; dropping it frees both.
                    matches!(handles.get(object), Some(D3DObject::ComputePipeline(_)))
                }
                ReleaseKind::CommandPool
                | ReleaseKind::CommandBuffer
                | ReleaseKind::Fence
                | ReleaseKind::Semaphore
                | ReleaseKind::DescriptorPool => false,
            };
            if matches {
                if let Some(entry) = handles.remove(object) {
                    dead.push(entry);
                    dead_handles.push(*object);
                }
            }
        }
        drop(handles);
        // The barrier tracker keeps one belief per tracked handle. A destroyed
        // resource's handle is never reused, so keeping the entry would only
        // grow the map for the life of the device.
        if !dead_handles.is_empty() {
            if let Ok(mut states) = self.states.lock() {
                for handle in dead_handles {
                    states.forget(handle);
                }
            }
        }
        if dead.is_empty() {
            return;
        }
        // Bug #979: the GPU was brought idle at the top of this batch, before
        // anything was removed from the handle table. Returning descriptor-
        // heap blocks for reuse is only legal after that wait: shader-visible
        // slots must not be overwritten by later descriptor writes while the
        // GPU may still read them.
        for entry in &dead {
            match entry {
                D3DObject::Set(set) => {
                    if let Some(base) = set.block_base {
                        self.heaps.free(
                            super::super::descriptor::DescriptorKind::CbvSrvUav,
                            base,
                            set.layout.cbv_srv_uav_count as usize,
                        );
                    }
                    if let Some(base) = set.sampler_block_base {
                        self.heaps.free(
                            super::super::descriptor::DescriptorKind::Sampler,
                            base,
                            set.layout.sampler_count as usize,
                        );
                    }
                }
                D3DObject::Framebuffer(fb) => {
                    for slot in &fb.rtv_slots {
                        self.heaps
                            .free(super::super::descriptor::DescriptorKind::Rtv, *slot, 1);
                    }
                    if let Some(slot) = fb.dsv_slot {
                        self.heaps
                            .free(super::super::descriptor::DescriptorKind::Dsv, slot, 1);
                    }
                }
                _ => {}
            }
        }
        for entry in dead {
            if let D3DObject::Buffer(entry) = &entry {
                if entry.upload_heap && !entry.mapped.is_null() {
                    // An upload-heap buffer is persistently mapped; the
                    // mapping must not outlive the resource it points into.
                    // Result ignored: nothing sensible can be done if the
                    // driver reports a range issue, and the release stands.
                    unsafe { entry.resource.0.Unmap(0, None) };
                }
            }
            // Dropping the entry drops the last COM reference, which
            // releases the committed resource itself.
            drop(entry);
        }
    }

    /// See [`BackendResource::release_texture`]; overrides the no-op default
    /// that leaked the texture until device teardown (bug №731).
    pub(super) fn release_texture(&self, texture: &crate::resource::Texture) {
        let Some(gpu) = texture.backend() else {
            return;
        };
        self.release(ReleaseKind::Image, gpu.handle);
    }

    /// See [`BackendResource::release_buffer`]; explicit release for buffers
    /// replaced on resize/rebuild.
    pub(super) fn release_buffer(&self, buffer: &crate::resource::Buffer) {
        let Some(gpu) = buffer.backend() else {
            return;
        };
        self.release(ReleaseKind::Buffer, gpu.handle);
    }

    pub(super) fn release_texture_view(&self, view: &crate::resource::TextureView) {
        let Some(gpu) = view.backend() else {
            return;
        };
        self.release(ReleaseKind::ImageView, gpu.handle);
    }

    pub(super) fn release_framebuffer(
        &self,
        framebuffer: &crate::command::pass::render::Framebuffer,
    ) {
        let Some(gpu) = framebuffer.backend() else {
            return;
        };
        self.release(ReleaseKind::Framebuffer, gpu.handle);
    }

    pub(super) fn release_sampler(&self, sampler: &crate::resource::Sampler) {
        let Some(gpu) = sampler.backend() else {
            return;
        };
        self.release(ReleaseKind::Sampler, gpu.handle);
    }

    pub(super) fn release_shader_module(&self, module: &crate::shader::module::ShaderModule) {
        let Some(gpu) = module.backend() else {
            return;
        };
        self.release(ReleaseKind::ShaderModule, gpu.handle);
    }

    pub(super) fn release_descriptor_set_layout(
        &self,
        layout: &crate::descriptor::layout::DescriptorSetLayout,
    ) {
        let Some(gpu) = layout.backend() else {
            return;
        };
        self.release(ReleaseKind::DescriptorSetLayout, gpu.handle);
    }

    pub(super) fn release_descriptor_set(&self, set: &crate::descriptor::set::DescriptorSet) {
        let Some(gpu) = set.backend() else {
            return;
        };
        // Bug #979: remove descriptor set handle from handle table. The
        // `ReleaseKind::DescriptorSet` path in `release_many` returns the
        // CBV/SRV/UAV + sampler heap blocks to the free list after `wait_idle`.
        self.release(ReleaseKind::DescriptorSet, gpu.handle);
        if gpu.memory != 0 {
            self.release(ReleaseKind::DescriptorPool, gpu.memory);
        }
    }

    pub(super) fn release_render_pass(&self, pass: &crate::command::pass::render::RenderPass) {
        let Some(gpu) = pass.backend() else {
            return;
        };
        self.release(ReleaseKind::RenderPass, gpu.handle);
    }

    pub(super) fn release_graphics_pipeline(&self, pipeline: &crate::pipeline::GraphicsPipeline) {
        let Some(gpu) = pipeline.backend() else {
            return;
        };
        self.release(ReleaseKind::GraphicsPipeline, gpu.handle);
    }

    pub(super) fn release_compute_pipeline(
        &self,
        pipeline: &crate::pipeline::compute::ComputePipeline,
    ) {
        let Some(gpu) = pipeline.backend() else {
            return;
        };
        self.release(ReleaseKind::ComputePipeline, gpu.handle);
    }

    pub(super) fn tracked_object_count(&self) -> usize {
        self.handles.lock().unwrap().len()
    }

    pub(super) fn tracked_object_summary(&self) -> String {
        let handles = self.handles.lock().unwrap();
        let mut buffers = 0usize;
        let mut textures = 0usize;
        let mut others = 0usize;
        for object in handles.values() {
            match object {
                D3DObject::Buffer(_) => buffers += 1,
                D3DObject::Texture(_) => textures += 1,
                D3DObject::View(_)
                | D3DObject::Sampler(_)
                | D3DObject::Shader(_)
                | D3DObject::GraphicsPipeline(_)
                | D3DObject::ComputePipeline(_)
                | D3DObject::Pass(_)
                | D3DObject::Framebuffer(_)
                | D3DObject::Layout(_)
                | D3DObject::Set(_) => others += 1,
            }
        }
        format!(
            "buffers: {}, textures: {}, others: {}",
            buffers, textures, others
        )
    }
}
