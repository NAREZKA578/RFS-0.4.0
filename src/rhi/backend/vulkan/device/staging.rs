//! Reusable host-visible staging buffers and their pool policy.

use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::instance::vk_fail;
use crate::backend::vulkan::memory::VulkanAllocation;
use crate::error::{RhiError, RhiResult};
use ash::vk;

/// Bug №284: a tracked kind missing from the teardown order is a silent leak.
///
/// It fails only when the device is destroyed, which no test that renders a frame
/// can observe — so the invariant is asserted directly instead. Without this, the
/// omission I made went unnoticed through a full round of leak work.
/// Reusable staging buffer for upload/download paths (#834/#805).
///
/// One-shot staging used to create and destroy a vkBuffer + suballocation on
/// every upload/download. These buffers are reused across calls; they are
/// returned to the pool after the synchronous submit completes.
pub(super) struct PooledStagingBuffer {
    pub(super) buffer: vk::Buffer,
    pub(super) alloc: VulkanAllocation,
    /// Actual Vulkan buffer size (size-class rounded).
    pub(super) buffer_size: u64,
    /// Usage flags the vkBuffer was created with. A pooled buffer may only be
    /// handed out for a request whose usage it covers: size alone is not
    /// enough once anything but the transfer bits is asked for (#834).
    usage: vk::BufferUsageFlags,
    /// Monotonic epoch for LRU aging/pressure trim (#834).
    last_used_epoch: u64,
}

/// Pick a pooled staging buffer for a request (#834).
///
/// Best fit by capacity among buffers whose creation usage covers the request.
/// Pure so the policy is testable without a Vulkan device: the pool itself
/// cannot be unit-tested, and an untested policy here silently hands out a
/// buffer with the wrong usage bits.
pub(super) fn pick_pooled_staging(
    entries: &[(u64, vk::BufferUsageFlags)],
    size: u64,
    usage: vk::BufferUsageFlags,
) -> Option<usize> {
    entries
        .iter()
        .enumerate()
        .filter(|(_, (buffer_size, buffer_usage))| {
            *buffer_size >= size && buffer_usage.contains(usage)
        })
        .min_by_key(|(_, (buffer_size, _))| *buffer_size)
        .map(|(index, _)| index)
}

/// Decide what returning a staging buffer does to the pool (#834).
///
/// Input is the pool as (buffer size, last-used epoch) pairs, oldest first is
/// not assumed. Returns the epochs to evict (in eviction order) and whether the
/// returned buffer is kept. Mirrors the count/byte caps exactly: evict the LRU
/// buffer while the pool is at capacity or the incoming buffer would overflow
/// the byte budget, then keep the incoming one if it fits.
pub(super) fn plan_staging_return(
    pool: &[(u64, u64)],
    incoming_size: u64,
    max_count: usize,
    max_bytes: u64,
) -> (Vec<u64>, bool) {
    let mut remaining: Vec<(u64, u64)> = pool.to_vec();
    let mut evicted = Vec::new();
    while !remaining.is_empty() {
        let bytes: u64 = remaining.iter().map(|(size, _)| size).sum();
        if remaining.len() < max_count && bytes.saturating_add(incoming_size) <= max_bytes {
            break;
        }
        let Some((index, _)) = remaining
            .iter()
            .enumerate()
            .min_by_key(|(_, (_, epoch))| *epoch)
        else {
            break;
        };
        let (_, epoch) = remaining.swap_remove(index);
        evicted.push(epoch);
    }
    let bytes: u64 = remaining.iter().map(|(size, _)| size).sum();
    let accepted = remaining.len() < max_count && bytes.saturating_add(incoming_size) <= max_bytes;
    (evicted, accepted)
}

#[derive(Debug, Clone, Copy, Default)]
#[allow(dead_code)] // fields read by diagnostics/tests; accessor is also dead_code-allowed
pub(crate) struct StagingPoolStats {
    pub creates: u64,
    pub reuses: u64,
    pub returns: u64,
    pub drops: u64,
    /// Subset of `drops`: buffers evicted by aging/pressure trim (#834).
    pub evictions: u64,
    pub pooled_buffers: usize,
    pub pooled_bytes: u64,
}

/// RAII guard for one-shot staging buffers (#277).
///
/// Upload/download paths create staging, submit, then destroy it. An early
/// `?` or panic between create and destroy leaks the VkBuffer and its
/// allocation until device teardown. The guard destroys on drop unless
/// explicitly released.
pub(super) struct StagingBufferGuard<'a> {
    pub(super) device: &'a VulkanLogicalDeviceResource,
    pub(super) buffer: vk::Buffer,
    pub(super) alloc: VulkanAllocation,
    pub(super) size: u64,
    /// Usage the buffer was created with; needed to pool it under the same
    /// contract it was lent out with (#834).
    pub(super) usage: vk::BufferUsageFlags,
    pub(super) armed: bool,
}

impl Drop for StagingBufferGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.device
                .destroy_staging_buffer(self.buffer, self.alloc, self.size, self.usage);
        }
    }
}

const MAX_POOLED_STAGING_BUFFERS: usize = 8;
const MAX_POOLED_STAGING_BYTES: u64 = 64 * 1024 * 1024;
const STAGING_SIZE_CLASS_MIN: u64 = 4096;

pub(super) fn staging_size_class(size: u64) -> u64 {
    let s = size.max(STAGING_SIZE_CLASS_MIN);
    // Defensive: `next_power_of_two()` panics when the next power of two is not
    // representable. Staging sizes should never be that large, but a corrupted or
    // hostile value must not panic the device path (#834/#805 hardening).
    s.checked_next_power_of_two().unwrap_or(s)
}

impl VulkanLogicalDeviceResource {
    /// Acquire a host-visible staging buffer for `size` bytes (#834/#805).
    ///
    /// Reuses a pooled buffer when possible to avoid per-upload vkCreateBuffer/
    /// vkDestroyBuffer churn. Buffers are created with TRANSFER_SRC|TRANSFER_DST
    /// so they can be reused for both uploads and downloads. Allocation size is
    /// rounded to a size class for better reuse. Returns
    /// (buffer, allocation, mapped_ptr, buffer_size).
    #[allow(clippy::while_let_loop)] // the loop body borrows `pool` mutably
    pub(super) fn create_staging_buffer(
        &self,
        size: u64,
        usage: vk::BufferUsageFlags,
    ) -> RhiResult<(
        vk::Buffer,
        VulkanAllocation,
        *mut u8,
        u64,
        vk::BufferUsageFlags,
    )> {
        if size == 0 {
            return Err(RhiError::BackendError(
                "cannot create a zero-sized staging buffer".into(),
            ));
        }
        let alloc_size = staging_size_class(size);
        let buffer_usage =
            usage | vk::BufferUsageFlags::TRANSFER_SRC | vk::BufferUsageFlags::TRANSFER_DST;
        // Try pool first (best fit by actual buffer size, and only a buffer
        // whose creation usage covers this request).
        if let Ok(mut pool) = self.staging_pool.lock() {
            loop {
                let entries: Vec<(u64, vk::BufferUsageFlags)> =
                    pool.iter().map(|b| (b.buffer_size, b.usage)).collect();
                let Some(idx) = pick_pooled_staging(&entries, size, buffer_usage) else {
                    break;
                };
                let epoch = self
                    .staging_epoch
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                pool[idx].last_used_epoch = epoch;
                let buf = pool.swap_remove(idx);
                if buf.alloc.mapped_ptr == 0 {
                    // Should not happen for host-visible staging, but be safe.
                    unsafe { self.device.destroy_buffer(buf.buffer, None) };
                    self.allocator.free(&buf.alloc);
                    self.staging_drops
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    continue;
                }
                self.staging_reuses
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                return Ok((
                    buf.buffer,
                    buf.alloc,
                    buf.alloc.mapped_ptr as *mut u8,
                    buf.buffer_size,
                    buf.usage,
                ));
            }
        }

        let info = vk::BufferCreateInfo {
            size: alloc_size,
            usage: buffer_usage,
            sharing_mode: vk::SharingMode::EXCLUSIVE,
            ..Default::default()
        };
        let buffer = unsafe { self.device.create_buffer(&info, None) }
            .map_err(|e| vk_fail(e, "create staging buffer"))?;
        let requirements = unsafe { self.device.get_buffer_memory_requirements(buffer) };
        let alloc = match self.allocator.allocate(
            requirements.size,
            requirements.alignment.max(1),
            requirements.memory_type_bits,
            crate::types::MemoryPropertyFlags::HOST_VISIBLE,
            false,
        ) {
            Ok(alloc) => alloc,
            Err(e) => {
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err(RhiError::BufferCreationError(format!(
                    "staging memory: {e}"
                )));
            }
        };
        if let Err(e) = unsafe {
            self.device
                .bind_buffer_memory(buffer, alloc.memory, alloc.offset)
        } {
            unsafe { self.device.destroy_buffer(buffer, None) };
            self.allocator.free(&alloc);
            return Err(RhiError::BufferCreationError(format!(
                "bind staging memory: {e:?}"
            )));
        }
        if alloc.mapped_ptr == 0 {
            unsafe { self.device.destroy_buffer(buffer, None) };
            self.allocator.free(&alloc);
            return Err(RhiError::BackendError(
                "staging allocation is not host-mapped".into(),
            ));
        }
        self.staging_creates
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok((
            buffer,
            alloc,
            alloc.mapped_ptr as *mut u8,
            alloc_size,
            buffer_usage,
        ))
    }

    /// Return a staging buffer to the reuse pool, or destroy it if the pool is full (#834/#805).
    ///
    /// Applies simple pressure trim: if the pool is at count/byte capacity, evict oldest
    /// pooled buffers (LRU by epoch) until the returned buffer fits. This keeps reuse
    /// effective under mixed upload sizes without unbounded growth. Safety relies on the
    /// current synchronous one-shot submit path: callers return staging only after submit
    /// completion/fence wait, so pooled buffers have no in-flight GPU use.
    pub(super) fn destroy_staging_buffer(
        &self,
        buffer: vk::Buffer,
        alloc: VulkanAllocation,
        buffer_size: u64,
        usage: vk::BufferUsageFlags,
    ) {
        let epoch = self
            .staging_epoch
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let pooled = PooledStagingBuffer {
            buffer,
            alloc,
            buffer_size,
            usage,
            last_used_epoch: epoch,
        };
        let mut to_destroy = Vec::new();
        let mut pooled_buf = Some(pooled);
        if let Ok(mut pool) = self.staging_pool.lock() {
            let snapshot: Vec<(u64, u64)> = pool
                .iter()
                .map(|b| (b.buffer_size, b.last_used_epoch))
                .collect();
            let (evict_epochs, accepted) = plan_staging_return(
                &snapshot,
                buffer_size,
                MAX_POOLED_STAGING_BUFFERS,
                MAX_POOLED_STAGING_BYTES,
            );
            if !evict_epochs.is_empty() {
                let mut kept = Vec::with_capacity(pool.len());
                for buf in pool.drain(..) {
                    if evict_epochs.contains(&buf.last_used_epoch) {
                        to_destroy.push(buf);
                        self.staging_evictions
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    } else {
                        kept.push(buf);
                    }
                }
                *pool = kept;
            }
            if accepted {
                if let Some(buf) = pooled_buf.take() {
                    pool.push(buf);
                    self.staging_returns
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
            }
        }
        if let Some(buf) = pooled_buf {
            to_destroy.push(buf);
        }
        for old in to_destroy {
            unsafe {
                self.device.destroy_buffer(old.buffer, None);
            }
            self.allocator.free(&old.alloc);
            self.staging_drops
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Snapshot staging pool metrics (#834/#805).
    #[allow(dead_code)] // useful for diagnostics/tests; tracked for bug metrics requirement
    pub(super) fn staging_pool_stats(&self) -> StagingPoolStats {
        let (pooled_buffers, pooled_bytes) = match self.staging_pool.lock() {
            Ok(pool) => (pool.len(), pool.iter().map(|b| b.buffer_size).sum::<u64>()),
            Err(_) => (0, 0),
        };
        StagingPoolStats {
            creates: self
                .staging_creates
                .load(std::sync::atomic::Ordering::Relaxed),
            reuses: self
                .staging_reuses
                .load(std::sync::atomic::Ordering::Relaxed),
            returns: self
                .staging_returns
                .load(std::sync::atomic::Ordering::Relaxed),
            drops: self
                .staging_drops
                .load(std::sync::atomic::Ordering::Relaxed),
            evictions: self
                .staging_evictions
                .load(std::sync::atomic::Ordering::Relaxed),
            pooled_buffers,
            pooled_bytes,
        }
    }
}
