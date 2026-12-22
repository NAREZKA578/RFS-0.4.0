//! Instance extension selection, logical device creation and the
//! `VulkanLogicalDeviceResource` constructor.

use super::tracking::{SlotRegistry, TrackedKind};
use super::{VulkanLogicalDeviceResource, FRAMES_IN_FLIGHT};
use crate::backend::vulkan::instance::{vk_fail, DestroyableInstance};
use crate::backend::vulkan::memory::MemoryAllocator;
use crate::backend::vulkan::pipeline_cache;
use crate::core::{DeviceDesc, MemoryProperties, PhysicalDevice, Queue};
use crate::error::{RhiError, RhiResult};
use crate::types::QueueFlags;
use ash::vk;
use ash::vk::Handle;
use std::ffi::{c_char, c_void, CStr};
use std::sync::Arc;

pub const KHR_SWAPCHAIN: &CStr = c"VK_KHR_swapchain";
pub const KHR_MAINTENANCE_1: &CStr = c"VK_KHR_maintenance1";
pub const KHR_MAINTENANCE_4: &CStr = c"VK_KHR_maintenance4";

const DEVICE_EXTENSIONS: &[&CStr] = &[KHR_SWAPCHAIN, KHR_MAINTENANCE_1, KHR_MAINTENANCE_4];

/// The minimum Vulkan version this backend records against.
///
/// `PhysicalDeviceVulkan12Features` is chained into `VkDeviceCreateInfo`
/// unconditionally and Vulkan 1.2 entry points (`vkCmdNextSubpass2`,
/// `vkGetBufferDeviceAddress`) are used, so a 1.1 device is not a reduced
/// feature set: the structures in use are not valid there at all.
pub(crate) const MIN_DEVICE_API_VERSION: u32 = vk::API_VERSION_1_2;

/// Refuse a physical device older than [`MIN_DEVICE_API_VERSION`] with a
/// message that says what is wrong instead of a driver error from a structure
/// the device does not know.
pub(crate) fn require_device_api_version(api_version: u32) -> RhiResult<()> {
    if api_version < MIN_DEVICE_API_VERSION {
        return Err(RhiError::DeviceCreationError(format!(
            "the physical device supports Vulkan {}.{}.{}, but this backend needs at least \
             1.2: VkPhysicalDeviceVulkan12Features is chained unconditionally and Vulkan 1.2 \
             entry points are used",
            vk::api_version_major(api_version),
            vk::api_version_minor(api_version),
            vk::api_version_patch(api_version),
        )));
    }
    Ok(())
}

pub(crate) fn supported_device_extensions(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
) -> RhiResult<Vec<&'static CStr>> {
    // SAFETY: instance and physical are valid Vulkan handles; the returned array lifetime is tied
    // to the call and we borrow properties locally.
    let properties = unsafe { instance.enumerate_device_extension_properties(physical) }
        .map_err(|e| vk_fail(e, "enumerate device extensions"))?;
    Ok(DEVICE_EXTENSIONS
        .iter()
        .filter(|candidate| {
            properties
                .iter()
                // SAFETY: p.extension_name is a valid null-terminated C string returned by Vulkan
                // for this enumeration; its lifetime persists for as long as properties vector.
                .any(|p| unsafe { CStr::from_ptr(p.extension_name.as_ptr()) } == **candidate)
        })
        .copied()
        .collect())
}

pub(crate) struct LogicalDevice {
    pub device: ash::Device,
    pub queues: Vec<Queue>,
}

pub(crate) fn create_logical_device(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    physical_report: &PhysicalDevice,
    desc: &DeviceDesc,
    extensions: &[&CStr],
) -> RhiResult<LogicalDevice> {
    // SAFETY: instance and physical are valid Vulkan handles.
    let properties = unsafe { instance.get_physical_device_properties(physical) };
    require_device_api_version(properties.api_version)?;
    let requested_families: Vec<u32> = if desc.queue_family_indices.is_empty() {
        physical_report
            .get_queue_family(QueueFlags::GRAPHICS)
            .map(|family| vec![family.index])
            .unwrap_or_default()
    } else {
        desc.queue_family_indices.clone()
    };

    if requested_families.is_empty() {
        return Err(RhiError::DeviceCreationError(
            "no queue family with graphics support found on physical device".into(),
        ));
    }
    for &family in &requested_families {
        if !physical_report
            .queue_families
            .iter()
            .any(|q| q.index == family)
        {
            return Err(RhiError::DeviceCreationError(format!(
                "queue family {family} was not advertised by the physical device"
            )));
        }
    }

    let priority = [1.0f32];
    let queue_create_infos: Vec<vk::DeviceQueueCreateInfo> = requested_families
        .iter()
        .map(|&family| vk::DeviceQueueCreateInfo {
            queue_family_index: family,
            queue_count: 1,
            p_queue_priorities: priority.as_ptr(),
            ..Default::default()
        })
        .collect();

    let mut features = vk::PhysicalDeviceFeatures::default();
    features.geometry_shader = desc.features.geometry_shader as vk::Bool32;
    features.tessellation_shader = desc.features.tessellation_shader as vk::Bool32;
    features.shader_float64 = desc.features.shader_float64 as vk::Bool32;
    features.shader_int64 = desc.features.shader_int64 as vk::Bool32;
    features.multi_draw_indirect = desc.features.multi_draw_indirect as vk::Bool32;
    features.depth_bounds = desc.features.depth_bounds as vk::Bool32;
    features.depth_clamp = desc.features.depth_clamp as vk::Bool32;
    features.texture_compression_bc = desc.features.texture_compression_bc as vk::Bool32;
    features.texture_compression_astc_ldr = desc.features.texture_compression_astc as vk::Bool32;
    features.texture_compression_etc2 = desc.features.texture_compression_etc2 as vk::Bool32;
    features.sampler_anisotropy = desc.features.sampler_anisotropy as vk::Bool32;
    features.vertex_pipeline_stores_and_atomics = desc.features.storage_buffer as vk::Bool32;
    features.fragment_stores_and_atomics = desc.features.storage_image as vk::Bool32;
    features.sparse_binding = desc.features.sparse_binding as vk::Bool32;

    // Enable buffer device addresses (Vulkan 1.2 feature) so persistent
    // buffers can expose `VkDeviceAddress` to shaders.
    let vulkan_12 = vk::PhysicalDeviceVulkan12Features {
        buffer_device_address: desc.features.buffer_device_address as vk::Bool32,
        ..Default::default()
    };

    let extension_ptrs: Vec<*const c_char> = extensions.iter().map(|e| e.as_ptr()).collect();

    let create_info = vk::DeviceCreateInfo {
        queue_create_info_count: queue_create_infos.len() as u32,
        p_queue_create_infos: queue_create_infos.as_ptr(),
        enabled_extension_count: extension_ptrs.len() as u32,
        pp_enabled_extension_names: if extension_ptrs.is_empty() {
            std::ptr::null()
        } else {
            extension_ptrs.as_ptr()
        },
        p_enabled_features: &features,
        p_next: &vulkan_12 as *const vk::PhysicalDeviceVulkan12Features as *const c_void,
        ..Default::default()
    };

    // SAFETY: all pointers in create_info (queue create infos, extension names, p_next chain) are valid
    // for the duration of the call; instance and physical are valid. Memory pools/allocators not used (None).
    let device = unsafe { instance.create_device(physical, &create_info, None) }.map_err(|e| {
        RhiError::DeviceCreationError(format!("Vulkan device creation failed: {e:?}"))
    })?;

    let queues: Vec<Queue> = requested_families
        .iter()
        .map(|&family| {
            let flags = physical_report
                .queue_families
                .iter()
                .find(|q| q.index == family)
                .map(|q| q.flags)
                .unwrap_or(QueueFlags::empty());
            Queue {
                family_index: family,
                index: 0,
                flags,
            }
        })
        .collect();

    Ok(LogicalDevice { device, queues })
}

/// Destroys the device and everything created from it if
/// [`VulkanLogicalDeviceResource::new`] returns early.
///
/// `ash::Device` has no `Drop`: a device that `create_logical_device`
/// produced and that was then abandoned because the pipeline cache, the
/// command pool, the fences or the semaphores failed to create leaked for the
/// life of the process, and Vulkan reported every object under it at exit.
/// The guard holds the same handles the resource will own, destroys them in
/// dependency order, and is disarmed only once the resource exists.
struct DeviceCreationGuard {
    device: ash::Device,
    command_pool: Option<vk::CommandPool>,
    fences: Vec<vk::Fence>,
    semaphores: Vec<vk::Semaphore>,
    armed: bool,
}

impl DeviceCreationGuard {
    fn new(device: &ash::Device) -> Self {
        Self {
            device: device.clone(),
            command_pool: None,
            fences: Vec::new(),
            semaphores: Vec::new(),
            armed: true,
        }
    }
}

impl Drop for DeviceCreationGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // SAFETY: every handle in here was created from `self.device` and has
        // not been destroyed: the guard is disarmed exactly when the resource
        // takes them over. The pool frees its command buffers; the device is
        // destroyed last, after the objects it owns.
        unsafe {
            if let Some(pool) = self.command_pool.take() {
                self.device.destroy_command_pool(pool, None);
            }
            for fence in self.fences.drain(..) {
                self.device.destroy_fence(fence, None);
            }
            for semaphore in self.semaphores.drain(..) {
                self.device.destroy_semaphore(semaphore, None);
            }
            self.device.destroy_device(None);
        }
    }
}

impl VulkanLogicalDeviceResource {
    pub(crate) fn new(
        device: ash::Device,
        memory: &MemoryProperties,
        queue_family_index: u32,
        physical_device: vk::PhysicalDevice,
        sampler_anisotropy: bool,
        instance_guard: Arc<DestroyableInstance>,
        debug_utils: Option<ash::ext::debug_utils::Device>,
    ) -> RhiResult<Self> {
        // Owns the device until the resource does: every `?` below is an
        // error path that must not leak it. Declared first so everything
        // created afterwards (allocator, pipeline cache) is dropped before
        // the device is destroyed.
        let mut teardown = DeviceCreationGuard::new(&device);
        // SAFETY: device/instance/physical_device are valid here.
        let dev_props = unsafe {
            instance_guard
                .instance
                .get_physical_device_properties(physical_device)
        };
        let allocator = MemoryAllocator::new(
            device.clone(),
            memory,
            dev_props.limits.non_coherent_atom_size,
        );
        // Bug №787/#790: the driver-level cache shared by every pipeline creation
        // call. Created with the device (seeded from a per-user on-disk blob when
        // available), handed to `create_graphics_pipelines` and
        // `create_compute_pipelines`, saved atomically and destroyed in `Drop`.
        // SAFETY: device/instance/physical_device are valid here.
        let cache_props = dev_props;
        let cache_path = pipeline_cache::PipelineCache::default_persist_path(&cache_props);
        let cache_initial = cache_path
            .as_deref()
            .and_then(|path| pipeline_cache::PipelineCache::load_initial_data(path, &cache_props));
        let pipeline_cache = Some(pipeline_cache::PipelineCache::new_with_persistence(
            device.clone(),
            cache_initial.as_deref(),
            cache_path,
        )?);
        // SAFETY: device is valid; queue_family_index is a valid family for this device; index 0 is valid
        // as created by this device.
        let queue = unsafe { device.get_device_queue(queue_family_index, 0) };
        let allocate_info = vk::CommandPoolCreateInfo {
            queue_family_index,
            // Bug №282: required now that buffers are reset individually. The
            // submit path used to call `vkResetCommandPool`, which resets every
            // buffer at once and needs no flag — but it cannot be used with a
            // ring, because it would invalidate the command buffers belonging to
            // the other frames still in flight.
            //
            // Resetting a single buffer without this flag is
            // VUID-vkResetCommandBuffer-commandBuffer-00046, which the validator
            // reported once the reset moved from pool to buffer.
            flags: vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER,
            ..Default::default()
        };
        // Both of these used to fall back to a null handle, so a device whose
        // pool or buffer could not be created still came up "successfully" and
        // then failed on every submit with an error that pointed at the wrong
        // thing. Failing here names the actual cause.
        // SAFETY: device valid; allocate_info fields consistent (queue_family_index valid).
        let command_pool = unsafe { device.create_command_pool(&allocate_info, None) }
            .map_err(|e| vk_fail(e, "create command pool"))?;
        teardown.command_pool = Some(command_pool);
        let allocate_info = vk::CommandBufferAllocateInfo {
            command_pool,
            level: vk::CommandBufferLevel::PRIMARY,
            command_buffer_count: (FRAMES_IN_FLIGHT + 1) as u32,
            ..Default::default()
        };
        // SAFETY: device and command_pool (referenced by allocate_info) valid; count within limits.
        let command_buffers = unsafe { device.allocate_command_buffers(&allocate_info) }
            .map_err(|e| vk_fail(e, "allocate command buffers"))?;
        if command_buffers.len() != FRAMES_IN_FLIGHT + 1 {
            return Err(RhiError::BackendError(format!(
                "asked for {} command buffers, got {}",
                FRAMES_IN_FLIGHT,
                command_buffers.len()
            )));
        }

        // One of each per slot, not one shared. Bug №282.
        //
        // Everything below used to be a single handle shared by every frame,
        // which is only correct while exactly one frame is in flight at a time —
        // and the submit path enforced that by blocking on a fence before it
        // returned. So the single-fence rule was not a design choice, it was the
        // thing preventing more than one frame from existing.
        //
        // A Vulkan semaphore may be signalled only once per wait, and may not be
        // signalled again while an earlier wait is still pending. That is
        // VUID-vkQueueSubmit-pSignalSemaphores-00067, and it is why one semaphore
        // cannot serve N frames: re-signalling it next frame trips the rule
        // immediately. Per-slot semaphores remove the sharing, and the blocking
        // wait goes away with them.
        let mut submit_fences = Vec::with_capacity(FRAMES_IN_FLIGHT + 1);
        let mut render_finished = Vec::with_capacity(FRAMES_IN_FLIGHT);
        let mut image_acquired = Vec::with_capacity(FRAMES_IN_FLIGHT);
        // One extra buffer and fence, reserved for one-shot work.
        //
        // Bug #317: one-shot submits used to share the frame ring's counter. That
        // silently stole frame slots — a texture upload between the acquire and the
        // frame's submit advanced the counter, so the submit waited on the *next*
        // slot's acquire semaphore while the one just signalled stayed pending. The
        // next acquire of that slot then failed
        // VUID-vkAcquireNextImageKHR-semaphore-01779. The frame ring and the
        // transfers now have disjoint resources, which is the only way the frame
        // slot is stable for the whole of a frame.
        for slot in 0..=FRAMES_IN_FLIGHT {
            // SAFETY: device valid.
            let fence = unsafe { device.create_fence(&vk::FenceCreateInfo::default(), None) }
                .map_err(|e| vk_fail(e, format!("create submit fence for slot {slot}")))?;
            teardown.fences.push(fence);
            submit_fences.push(fence);
            // The presentation semaphores belong to frame slots only; the one-shot
            // slot has no image to present and nothing to wait for.
            if slot < FRAMES_IN_FLIGHT {
                // SAFETY: device valid.
                let finished =
                    unsafe { device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
                        .map_err(|e| {
                        vk_fail(
                            e,
                            format!("create render-finished semaphore for slot {slot}"),
                        )
                    })?;
                teardown.semaphores.push(finished);
                // SAFETY: device valid.
                let acquired =
                    unsafe { device.create_semaphore(&vk::SemaphoreCreateInfo::default(), None) }
                        .map_err(|e| {
                        vk_fail(
                            e,
                            format!("create image-acquired semaphore for slot {slot}"),
                        )
                    })?;
                teardown.semaphores.push(acquired);
                render_finished.push(finished);
                image_acquired.push(acquired);
            }
        }

        let resource = Self {
            device,
            render_finished: std::sync::Mutex::new(render_finished),
            present_image: std::sync::atomic::AtomicU32::new(0),
            last_present_image: std::sync::atomic::AtomicU32::new(0),
            image_acquired,
            presentation_signal_armed: std::sync::atomic::AtomicBool::new(false),
            tracked: std::sync::Mutex::new(Vec::new()),
            slot_registry: std::sync::Mutex::new(SlotRegistry::new()),
            allocator,
            queue_family_index,
            queue,
            physical_device,
            command_pool,
            command_buffers,
            submit_lock: std::sync::Mutex::new(()),
            submit_lock_poison_reported: std::sync::atomic::AtomicBool::new(false),
            submit_fences,
            next_frame: std::sync::atomic::AtomicUsize::new(0),
            last_submitted_slot: std::sync::atomic::AtomicUsize::new(0),
            frame_submitted: std::sync::atomic::AtomicBool::new(false),
            // The device was created with exactly the features the caller
            // asked for, so this is the same flag that went into the
            // `DeviceCreateInfo` — and if the physical device did not support
            // it, the device creation would have failed rather than silently
            // created without it.
            sampler_anisotropy,
            instance_guard,
            debug_utils,
            pipeline_cache,
            staging_pool: std::sync::Mutex::new(Vec::new()),
            staging_epoch: std::sync::atomic::AtomicU64::new(0),
            staging_creates: std::sync::atomic::AtomicU64::new(0),
            staging_reuses: std::sync::atomic::AtomicU64::new(0),
            staging_returns: std::sync::atomic::AtomicU64::new(0),
            staging_drops: std::sync::atomic::AtomicU64::new(0),
            staging_evictions: std::sync::atomic::AtomicU64::new(0),
        };
        // #177/#277/#248: track device-lifetime command/sync objects for consistent
        // lifetime accounting. Command buffers are pool-owned (freed with pool);
        // tracking them records their existence and owning pool association.
        resource.track(TrackedKind::CommandPool, command_pool.as_raw(), None);
        for &cb in &resource.command_buffers {
            resource.track_with_pool(
                TrackedKind::CommandBuffer,
                cb.as_raw(),
                None,
                command_pool.as_raw(),
            );
        }
        for &fence in &resource.submit_fences {
            resource.track(TrackedKind::Fence, fence.as_raw(), None);
        }
        if let Ok(pool) = resource.render_finished.lock() {
            for &sem in pool.iter() {
                resource.track(TrackedKind::Semaphore, sem.as_raw(), None);
            }
        }
        for &sem in &resource.image_acquired {
            resource.track(TrackedKind::Semaphore, sem.as_raw(), None);
        }
        // The resource owns everything now; the guard must not destroy it.
        teardown.armed = false;
        Ok(resource)
    }
}

#[cfg(test)]
mod tests {
    use super::{require_device_api_version, MIN_DEVICE_API_VERSION};
    use ash::vk;

    /// The backend chains `PhysicalDeviceVulkan12Features` unconditionally
    /// and calls Vulkan 1.2 entry points, so a 1.1 device must be refused up
    /// front with a clear message instead of failing later inside the driver.
    #[test]
    fn a_device_older_than_vulkan_1_2_is_refused() {
        for version in [vk::API_VERSION_1_0, vk::API_VERSION_1_1] {
            let error = require_device_api_version(version)
                .expect_err("a pre-1.2 device must not be accepted");
            let message = error.to_string();
            assert!(
                message.contains("1.2"),
                "the error must say what is required, got: {message}"
            );
            assert!(
                message.contains("Vulkan"),
                "the error must name the API, got: {message}"
            );
        }
    }

    #[test]
    fn vulkan_1_2_and_newer_are_accepted() {
        assert_eq!(MIN_DEVICE_API_VERSION, vk::API_VERSION_1_2);
        require_device_api_version(vk::API_VERSION_1_2).expect("1.2 is the minimum");
        require_device_api_version(vk::API_VERSION_1_3).expect("1.3 is newer");
        // A driver reporting a high version with a vendor patch number is
        // still newer: the comparison is on the whole packed value.
        require_device_api_version(vk::make_api_version(0, 1, 2, 250))
            .expect("a 1.2 patch release is 1.2");
    }
}
