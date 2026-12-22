//! Device lifetime: raw handle, idle, and teardown.

use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::instance::vk_fail;
use crate::types::GraphicsApi;
use ash::vk::Handle;

impl VulkanLogicalDeviceResource {
    pub(super) fn as_raw(&self) -> *const () {
        self.device.handle().as_raw() as usize as *const ()
    }

    pub(super) fn backend_type(&self) -> GraphicsApi {
        GraphicsApi::Vulkan
    }

    pub(super) fn wait_idle(&self) -> crate::error::RhiResult<()> {
        // SAFETY: device is a valid logical device owned by this struct.
        unsafe { self.device.device_wait_idle() }.map_err(|e| vk_fail(e, "device wait idle"))
    }
}

impl Drop for VulkanLogicalDeviceResource {
    fn drop(&mut self) {
        // SAFETY: every tracked object, fence, semaphore and command pool owned by this device;
        // device_wait_idle is called first so nothing is in GPU use during destruction.
        unsafe {
            // Idle first: every tracked object, the fence and the pool belong to
            // this device, and destroying any of them while the GPU still refers
            // to it is undefined.
            self.device.device_wait_idle().ok();
            // Bug №787: the pipeline cache goes first, while the device handle
            // is still valid — stored as a plain field it would only run its
            // own `Drop` after this body, i.e. after `vkDestroyDevice` below.
            drop(self.pipeline_cache.take());
            // #177/#277: device-lifetime sync/command objects are tracked, so
            // destroy_tracked releases them consistently with RHI resources.
            let leaked = self.destroy_tracked();
            if leaked > 0 {
                eprintln!(
                    "[rhi/vulkan] released {leaked} GPU objects at device teardown: {}",
                    self.tracked_object_summary()
                );
            }
            // #834/#805: destroy reusable staging buffers. They are not tracked
            // as RHI resources, so drain them explicitly before device teardown.
            let staging = match self.staging_pool.lock() {
                Ok(mut pool) => std::mem::take(&mut *pool),
                Err(poisoned) => {
                    eprintln!(
                        "[rhi/vulkan] staging pool lock poisoned during teardown; draining recovered pool"
                    );
                    std::mem::take(&mut *poisoned.into_inner())
                }
            };
            if !staging.is_empty() {
                let staging_bytes: u64 = staging.iter().map(|b| b.buffer_size).sum();
                eprintln!(
                    "[rhi/vulkan] draining {} pooled staging buffer(s) ({} bytes) at device teardown",
                    staging.len(),
                    staging_bytes
                );
            }
            for buf in staging {
                self.device.destroy_buffer(buf.buffer, None);
                self.allocator.free(&buf.alloc);
            }
            self.device.destroy_device(None);
        }
    }
}
