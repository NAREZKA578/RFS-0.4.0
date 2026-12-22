//! Vulkan memory allocation utilities.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::backend::vulkan::instance::vk_fail;
use crate::core::MemoryProperties;
use crate::error::*;
use crate::types::MemoryPropertyFlags;
use ash::vk;
use std::collections::HashMap;
use std::sync::Mutex;

/// A suballocation within a Vulkan device memory page.
#[derive(Debug, Clone, Copy)]
pub(crate) struct VulkanAllocation {
    pub memory: vk::DeviceMemory,
    pub offset: u64,
    pub size: u64,
    pub memory_type_index: u32,
    /// Host pointer to the start of this suballocation (0 if not mapped).
    pub mapped_ptr: usize,
}

impl VulkanAllocation {
    #[allow(dead_code)] // kept for the mapping contract; not every backend path asks
    pub fn is_mapped(&self) -> bool {
        self.mapped_ptr != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FreeRun {
    offset: u64,
    size: u64,
}

struct MemoryPage {
    memory: vk::DeviceMemory,
    size: u64,
    memory_type_index: u32,
    /// Whether this page was allocated with `VK_MEMORY_ALLOCATE_DEVICE_ADDRESS_BIT`.
    /// A buffer created for shader device addresses cannot be bound to a page
    /// without it; keep those pages in a separate pool instead of hoping every
    /// page happens to carry the flag.
    device_address: bool,
    free_runs: Vec<FreeRun>,
    live: HashMap<u64, u64>, // offset -> size
    used_bytes: u64,
    mapped_base: usize,
}

impl MemoryPage {
    fn is_empty(&self) -> bool {
        self.used_bytes == 0 && self.live.is_empty()
    }
}

struct AllocatorState {
    pages: Vec<MemoryPage>,
    non_coherent_atom_size: u64,
}

impl AllocatorState {
    fn new(non_coherent_atom_size: u64) -> Self {
        Self {
            pages: Vec::new(),
            non_coherent_atom_size: non_coherent_atom_size.max(1),
        }
    }
}

/// Page-based Vulkan memory suballocator.
///
/// Bug #720: replaces dedicated 1:1 vkAllocateMemory with suballocation from
/// large pages to avoid hitting maxMemoryAllocationCount. Host-visible pages
/// are persistently mapped; suballocations return mapped_ptr = base + offset.
pub(crate) struct MemoryAllocator {
    device: ash::Device,
    types: Vec<MemoryPropertyFlags>,
    state: Mutex<AllocatorState>,
}

const DEFAULT_PAGE_SIZE_DEVICE_LOCAL: u64 = 64 * 1024 * 1024;
const DEFAULT_PAGE_SIZE_HOST_VISIBLE: u64 = 16 * 1024 * 1024;
const MIN_PAGE_SIZE: u64 = 1024 * 1024;

impl MemoryAllocator {
    pub(crate) fn new(
        device: ash::Device,
        memory: &MemoryProperties,
        non_coherent_atom_size: u64,
    ) -> Self {
        Self {
            device,
            types: memory.memory_types.iter().map(|mt| mt.flags).collect(),
            state: Mutex::new(AllocatorState::new(non_coherent_atom_size)),
        }
    }

    pub(crate) fn find_memory_type(
        &self,
        allowed_bits: u32,
        required: MemoryPropertyFlags,
    ) -> Option<u32> {
        select_memory_type(&self.types, allowed_bits, required)
    }

    #[allow(dead_code)]
    pub(crate) fn is_coherent(&self, index: u32) -> bool {
        self.types
            .get(index as usize)
            .is_some_and(|flags| flags.contains(MemoryPropertyFlags::HOST_COHERENT))
    }

    fn page_size_for(&self, memory_type_index: u32, request_size: u64) -> u64 {
        let flags = self
            .types
            .get(memory_type_index as usize)
            .copied()
            .unwrap_or_else(MemoryPropertyFlags::empty);
        let base = if flags.contains(MemoryPropertyFlags::HOST_VISIBLE) {
            DEFAULT_PAGE_SIZE_HOST_VISIBLE
        } else {
            DEFAULT_PAGE_SIZE_DEVICE_LOCAL
        };
        page_size_for_request(base, request_size)
    }

    fn align_up(v: u64, a: u64) -> u64 {
        if a <= 1 {
            v
        } else {
            let r = v % a;
            if r == 0 {
                v
            } else {
                v.saturating_add(a - r)
            }
        }
    }

    fn allocate_from_page(page: &mut MemoryPage, size: u64, alignment: u64) -> Option<u64> {
        let align = alignment.max(1);
        for i in 0..page.free_runs.len() {
            let run = page.free_runs[i];
            let start = Self::align_up(run.offset, align);
            // Overflow in ONE run says nothing about the others: it must not
            // end the search. Saturating the run end makes an overflowing run
            // simply fail the fit check below.
            let Some(end) = start.checked_add(size) else {
                continue;
            };
            let run_end = run.offset.saturating_add(run.size);
            if end > run_end {
                continue;
            }
            let mut new_runs: Vec<FreeRun> = Vec::new();
            if start > run.offset {
                new_runs.push(FreeRun {
                    offset: run.offset,
                    size: start - run.offset,
                });
            }
            if end < run_end {
                new_runs.push(FreeRun {
                    offset: end,
                    size: run_end - end,
                });
            }
            page.free_runs.remove(i);
            for (j, nr) in new_runs.into_iter().enumerate() {
                page.free_runs.insert(i + j, nr);
            }
            page.used_bytes = page.used_bytes.saturating_add(size);
            page.live.insert(start, size);
            return Some(start);
        }
        None
    }

    fn release_to_page(page: &mut MemoryPage, offset: u64, size: u64) -> bool {
        match page.live.get(&offset) {
            Some(&s) if s == size => {
                page.live.remove(&offset);
            }
            _ => return false, // stale/double free - ignore
        }
        let mut runs = std::mem::take(&mut page.free_runs);
        runs.push(FreeRun { offset, size });
        runs.sort_by_key(|r| r.offset);
        let mut merged: Vec<FreeRun> = Vec::with_capacity(runs.len());
        for run in runs {
            if let Some(last) = merged.last_mut() {
                if last.offset.saturating_add(last.size) == run.offset {
                    last.size = last.size.saturating_add(run.size);
                    continue;
                }
            }
            merged.push(run);
        }
        page.free_runs = merged;
        page.used_bytes = page.used_bytes.saturating_sub(size);
        true
    }

    fn create_page(
        &self,
        size: u64,
        memory_type_index: u32,
        device_address: bool,
        dedicated: Option<vk::MemoryDedicatedAllocateInfo>,
    ) -> RhiResult<MemoryPage> {
        // VK_BUFFER_USAGE_SHADER_DEVICE_ADDRESS_BIT requires the memory behind
        // the buffer to be allocated with this flag in the pNext chain. It is a
        // property of the VkDeviceMemory object, so staging/texture pages must
        // not silently inherit it from a buffer page sharing the same type.
        let mut allocate_info = vk::MemoryAllocateInfo {
            allocation_size: size,
            memory_type_index,
            ..Default::default()
        };
        let mut flags_info = vk::MemoryAllocateFlagsInfo {
            flags: vk::MemoryAllocateFlags::DEVICE_ADDRESS,
            ..Default::default()
        };
        // Bug #720: a resource whose requirements demand a dedicated
        // allocation must be the only tenant of its VkDeviceMemory and the
        // allocation must name it (VkMemoryDedicatedAllocateInfo). Both
        // structures may be needed at once (a device-address buffer can also
        // require dedicated memory), so they are chained rather than chosen.
        let has_dedicated = dedicated.is_some();
        let mut dedicated_info = dedicated.unwrap_or_default();
        let mut next: *const std::ffi::c_void = std::ptr::null();
        if device_address {
            flags_info.p_next = next as *mut std::ffi::c_void;
            next = &flags_info as *const _ as *const std::ffi::c_void;
        }
        if has_dedicated {
            dedicated_info.p_next = next as *mut std::ffi::c_void;
            next = &dedicated_info as *const _ as *const std::ffi::c_void;
        }
        allocate_info.p_next = next;
        let memory = unsafe { self.device.allocate_memory(&allocate_info, None) }
            .map_err(|e| vk_fail(e, "allocate device memory page"))?;

        let flags = self
            .types
            .get(memory_type_index as usize)
            .copied()
            .unwrap_or_else(MemoryPropertyFlags::empty);
        let mapped_base = if flags.contains(MemoryPropertyFlags::HOST_VISIBLE) {
            let ptr = unsafe {
                self.device
                    .map_memory(memory, 0, size, vk::MemoryMapFlags::empty())
            };
            match ptr {
                Ok(p) => p as usize,
                Err(e) => {
                    unsafe { self.device.free_memory(memory, None) };
                    return Err(vk_fail(e, "map device memory page"));
                }
            }
        } else {
            0
        };

        Ok(MemoryPage {
            memory,
            size,
            memory_type_index,
            device_address,
            free_runs: vec![FreeRun { offset: 0, size }],
            live: HashMap::new(),
            used_bytes: 0,
            mapped_base,
        })
    }

    /// Allocate a suballocation. `alignment` must be a power-of-two or 1.
    pub(crate) fn allocate(
        &self,
        size: u64,
        alignment: u64,
        allowed_bits: u32,
        required: MemoryPropertyFlags,
        device_address: bool,
    ) -> RhiResult<VulkanAllocation> {
        if size == 0 {
            return Err(RhiError::BackendError(
                "cannot allocate zero sized device memory".into(),
            ));
        }
        let memory_type_index = self
            .find_memory_type(allowed_bits, required)
            .ok_or_else(|| {
                RhiError::BackendError(
                    "no memory type satisfies the requested properties on this device".into(),
                )
            })?;
        let align = alignment.max(1);
        let alloc_size = Self::align_up(size, align);

        let mut state = self
            .state
            .lock()
            .map_err(|_| RhiError::BackendError("vulkan memory allocator lock poisoned".into()))?;

        // Try existing pages of the same memory type and the same device-address
        // contract. A page without the allocation flag cannot serve a buffer
        // that needs shader device addresses.
        for page in state.pages.iter_mut() {
            if page.memory_type_index != memory_type_index || page.device_address != device_address
            {
                continue;
            }
            if let Some(offset) = Self::allocate_from_page(page, alloc_size, align) {
                let mapped_ptr = if page.mapped_base != 0 {
                    page.mapped_base + offset as usize
                } else {
                    0
                };
                return Ok(VulkanAllocation {
                    memory: page.memory,
                    offset,
                    size: alloc_size,
                    memory_type_index,
                    mapped_ptr,
                });
            }
        }

        // Create a new page.
        let page_size = self.page_size_for(memory_type_index, alloc_size);
        let mut page = self.create_page(page_size, memory_type_index, device_address, None)?;
        let offset = Self::allocate_from_page(&mut page, alloc_size, align).ok_or_else(|| {
            RhiError::BackendError("fresh page could not satisfy allocation".into())
        })?;
        let mapped_ptr = if page.mapped_base != 0 {
            page.mapped_base + offset as usize
        } else {
            0
        };
        let memory = page.memory;
        state.pages.push(page);

        Ok(VulkanAllocation {
            memory,
            offset,
            size: alloc_size,
            memory_type_index,
            mapped_ptr,
        })
    }

    /// Allocate memory dedicated to exactly one buffer or image (#720).
    ///
    /// `VkMemoryDedicatedRequirements::requiresDedicatedAllocation` is not a
    /// hint: the object's memory must be the only one of that VkDeviceMemory and
    /// the allocation must name the object in `VkMemoryDedicatedAllocateInfo`.
    /// Suballocating such memory (the normal path) is rejected by the driver at
    /// bind time at best and is undefined at worst.
    ///
    /// The dedicated allocation is a page of its own, exactly the requested
    /// size, so releasing it goes through the same empty-page rule as any other
    /// allocation: `free` drops the whole VkDeviceMemory.
    ///
    /// Exactly one of `image`/`buffer` is non-null, matching the object the
    /// requirements came from.
    #[allow(clippy::too_many_arguments)] // mirrors the Vulkan requirement struct fields
    pub(crate) fn allocate_dedicated(
        &self,
        size: u64,
        alignment: u64,
        allowed_bits: u32,
        required: MemoryPropertyFlags,
        device_address: bool,
        image: vk::Image,
        buffer: vk::Buffer,
    ) -> RhiResult<VulkanAllocation> {
        if size == 0 {
            return Err(RhiError::BackendError(
                "cannot allocate zero sized device memory".into(),
            ));
        }
        let memory_type_index = self
            .find_memory_type(allowed_bits, required)
            .ok_or_else(|| {
                RhiError::BackendError(
                    "no memory type satisfies the requested properties on this device".into(),
                )
            })?;
        let align = alignment.max(1);
        let alloc_size = Self::align_up(size, align);

        let mut state = self
            .state
            .lock()
            .map_err(|_| RhiError::BackendError("vulkan memory allocator lock poisoned".into()))?;

        let dedicated_info = vk::MemoryDedicatedAllocateInfo {
            image,
            buffer,
            ..Default::default()
        };
        let mut page = self.create_page(
            alloc_size,
            memory_type_index,
            device_address,
            Some(dedicated_info),
        )?;
        let offset = Self::allocate_from_page(&mut page, alloc_size, align).ok_or_else(|| {
            RhiError::BackendError("fresh dedicated page could not satisfy allocation".into())
        })?;
        let mapped_ptr = if page.mapped_base != 0 {
            page.mapped_base + offset as usize
        } else {
            0
        };
        let memory = page.memory;
        state.pages.push(page);

        Ok(VulkanAllocation {
            memory,
            offset,
            size: alloc_size,
            memory_type_index,
            mapped_ptr,
        })
    }

    /// Free a suballocation. Frees the underlying page when it becomes empty.
    pub(crate) fn free(&self, alloc: &VulkanAllocation) {
        let mut state = match self.state.lock() {
            Ok(s) => s,
            Err(_) => return, // best-effort in drop paths
        };
        let page_idx = state.pages.iter().position(|p| {
            p.memory == alloc.memory && p.memory_type_index == alloc.memory_type_index
        });
        let Some(idx) = page_idx else {
            return;
        };
        let released = Self::release_to_page(&mut state.pages[idx], alloc.offset, alloc.size);
        if !released {
            return;
        }
        if state.pages[idx].is_empty() {
            let page = state.pages.remove(idx);
            unsafe {
                if page.mapped_base != 0 {
                    self.device.unmap_memory(page.memory);
                }
                self.device.free_memory(page.memory, None);
            }
        }
    }

    /// Flush host writes for a non-coherent suballocation.
    pub(crate) fn flush(&self, alloc: &VulkanAllocation, size: u64) -> RhiResult<()> {
        self.flush_range(alloc.memory, alloc.offset, size)
    }

    pub(crate) fn invalidate(&self, alloc: &VulkanAllocation, size: u64) -> RhiResult<()> {
        self.invalidate_range(alloc.memory, alloc.offset, size)
    }

    fn aligned_non_coherent_range(
        &self,
        memory: vk::DeviceMemory,
        offset: u64,
        size: u64,
    ) -> (u64, u64) {
        let (atom, page_size) = self
            .state
            .lock()
            .map(|s| {
                let atom = s.non_coherent_atom_size.max(1);
                let page_size = s.pages.iter().find(|p| p.memory == memory).map(|p| p.size);
                (atom, page_size)
            })
            .unwrap_or((64, None));
        let aligned_offset = (offset / atom) * atom;
        let end = offset.saturating_add(size);
        let mut aligned_end =
            Self::align_up(end.saturating_sub(aligned_offset), atom).saturating_add(aligned_offset);
        if let Some(ps) = page_size {
            // Bug #1011: Vulkan mapped ranges must stay within the mapped memory object.
            // If alignment would overflow page, clamp to page end (VK allows end==memory size).
            if aligned_end > ps {
                aligned_end = ps;
            }
        }
        let aligned_size = aligned_end.saturating_sub(aligned_offset);
        (aligned_offset, aligned_size)
    }

    pub(crate) fn flush_range(
        &self,
        memory: vk::DeviceMemory,
        offset: u64,
        size: u64,
    ) -> RhiResult<()> {
        // V11: a zero-length mapped range is VUID-VkMappedMemoryRange-size-00685
        // ("size must be greater than 0"), and there is nothing to flush.
        if size == 0 {
            return Ok(());
        }
        let (aligned_offset, aligned_size) = self.aligned_non_coherent_range(memory, offset, size);
        let range = vk::MappedMemoryRange {
            memory,
            offset: aligned_offset,
            size: aligned_size,
            ..Default::default()
        };
        unsafe { self.device.flush_mapped_memory_ranges(&[range]) }
            .map_err(|e| vk_fail(e, "flush mapped memory"))
    }

    pub(crate) fn invalidate_range(
        &self,
        memory: vk::DeviceMemory,
        offset: u64,
        size: u64,
    ) -> RhiResult<()> {
        // V11: same zero-length rule as `flush_range`
        // (VUID-VkMappedMemoryRange-size-00685); nothing was written, so
        // nothing needs invalidating.
        if size == 0 {
            return Ok(());
        }
        let (aligned_offset, aligned_size) = self.aligned_non_coherent_range(memory, offset, size);
        let range = vk::MappedMemoryRange {
            memory,
            offset: aligned_offset,
            size: aligned_size,
            ..Default::default()
        };
        unsafe { self.device.invalidate_mapped_memory_ranges(&[range]) }
            .map_err(|e| vk_fail(e, "invalidate mapped memory"))
    }
}

/// Page size for a suballocation request of `request_size` bytes (#720).
///
/// Rounded up to a power of two so later requests fit the same page, with the
/// per-heap baseline and the minimum. The rounding is fallible on purpose: a
/// request above 2^63 has no next power of two, and `next_power_of_two` would
/// panic on it. A request that large is absurd, but it must fail as a Vulkan
/// error (or an oversized page), not as a panic in the allocator.
fn page_size_for_request(base: u64, request_size: u64) -> u64 {
    let rounded = request_size
        .checked_next_power_of_two()
        .unwrap_or(request_size);
    base.max(rounded.max(MIN_PAGE_SIZE))
}

/// Above this size a driver's "prefers dedicated" hint is honoured (#720).
///
/// A preference is not a requirement: honouring it for every small object
/// would recreate the 1:1 object/allocation layout this suballocator exists to
/// remove. For an object this large, suballocation has nothing to gain anyway
/// (the page would be dominated by this one allocation).
const PREFERRED_DEDICATED_THRESHOLD: u64 = 64 * 1024 * 1024;

/// Whether a resource's dedicated-allocation hints are honoured (#720).
///
/// `requires` is a Vulkan requirement and is always honoured. `prefers` is a
/// performance hint and is honoured only when the object is large enough that
/// suballocation cannot amortise anything.
pub(crate) fn use_dedicated_allocation(requires: bool, prefers: bool, size: u64) -> bool {
    requires || (prefers && size >= PREFERRED_DEDICATED_THRESHOLD)
}

/// Choose a memory type from a property table, preferring a coherent one.
fn select_memory_type(
    types: &[MemoryPropertyFlags],
    allowed_bits: u32,
    required: MemoryPropertyFlags,
) -> Option<u32> {
    let required_bits = required.bits();
    let usable = |index: u32| {
        index < types.len() as u32
            && allowed_bits & (1 << index) != 0
            && (types[index as usize].bits() & required_bits) == required_bits
    };
    (0..types.len() as u32)
        .find(|&i| usable(i) && types[i as usize].contains(MemoryPropertyFlags::HOST_COHERENT))
        .or_else(|| (0..types.len() as u32).find(|&i| usable(i)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const VISIBLE: MemoryPropertyFlags = MemoryPropertyFlags::HOST_VISIBLE;
    const COHERENT: MemoryPropertyFlags = MemoryPropertyFlags::HOST_COHERENT;
    const DEVICE_LOCAL: MemoryPropertyFlags = MemoryPropertyFlags::DEVICE_LOCAL;

    #[test]
    fn a_coherent_type_is_preferred_over_an_earlier_visible_one() {
        let types = [VISIBLE, VISIBLE | COHERENT];
        assert_eq!(select_memory_type(&types, 0b11, VISIBLE), Some(1));
    }

    #[test]
    fn a_non_coherent_type_is_still_chosen_when_it_is_all_there_is() {
        let types = [VISIBLE, DEVICE_LOCAL];
        assert_eq!(select_memory_type(&types, 0b11, VISIBLE), Some(0));
    }

    #[test]
    fn a_type_outside_the_allowed_mask_is_never_chosen() {
        let types = [VISIBLE, VISIBLE | COHERENT];
        assert_eq!(select_memory_type(&types, 0b10, VISIBLE), Some(1));
    }

    #[test]
    fn a_type_missing_a_required_property_is_rejected() {
        let types = [VISIBLE, DEVICE_LOCAL];
        assert_eq!(
            select_memory_type(&types, 0b11, VISIBLE | DEVICE_LOCAL),
            None
        );
    }

    #[test]
    fn nothing_is_returned_for_an_empty_table() {
        assert_eq!(select_memory_type(&[], 0b11, VISIBLE), None);
    }

    #[test]
    fn a_required_coherent_allocation_is_not_silently_downgraded() {
        let types = [VISIBLE, DEVICE_LOCAL];
        assert_eq!(select_memory_type(&types, 0b11, VISIBLE | COHERENT), None);
    }

    fn test_page(size: u64) -> MemoryPage {
        MemoryPage {
            memory: vk::DeviceMemory::null(),
            size,
            memory_type_index: 0,
            device_address: false,
            free_runs: vec![FreeRun { offset: 0, size }],
            live: HashMap::new(),
            used_bytes: 0,
            mapped_base: 0,
        }
    }

    #[test]
    fn suballocation_reuses_freed_space() {
        let mut page = test_page(1024);
        let a = MemoryAllocator::allocate_from_page(&mut page, 128, 64).expect("a");
        let b = MemoryAllocator::allocate_from_page(&mut page, 128, 64).expect("b");
        assert_eq!(a, 0);
        assert_eq!(b, 128);
        MemoryAllocator::release_to_page(&mut page, a, 128);
        let c = MemoryAllocator::allocate_from_page(&mut page, 64, 64).expect("c");
        assert_eq!(c, 0, "freed run should be reused");
        assert!(!page.is_empty());
    }

    #[test]
    fn page_becomes_empty_after_all_frees() {
        let mut page = test_page(256);
        let a = MemoryAllocator::allocate_from_page(&mut page, 64, 64).expect("a");
        let b = MemoryAllocator::allocate_from_page(&mut page, 64, 64).expect("b");
        assert!(!page.is_empty());
        MemoryAllocator::release_to_page(&mut page, a, 64);
        assert!(!page.is_empty());
        MemoryAllocator::release_to_page(&mut page, b, 64);
        assert!(page.is_empty());
        assert_eq!(page.free_runs.len(), 1);
        assert_eq!(page.free_runs[0].offset, 0);
        assert_eq!(page.free_runs[0].size, 256);
    }

    #[test]
    fn suballocation_respects_alignment() {
        let mut page = test_page(1024);
        let a = MemoryAllocator::allocate_from_page(&mut page, 13, 1).expect("a");
        assert_eq!(a, 0);
        let b = MemoryAllocator::allocate_from_page(&mut page, 64, 64).expect("b");
        assert_eq!(b % 64, 0);
        assert!(b >= 13);
    }

    #[test]
    fn release_coalesces_neighbors() {
        let mut page = test_page(256);
        let a = MemoryAllocator::allocate_from_page(&mut page, 64, 1).expect("a");
        let b = MemoryAllocator::allocate_from_page(&mut page, 64, 1).expect("b");
        let c = MemoryAllocator::allocate_from_page(&mut page, 64, 1).expect("c");
        assert!(MemoryAllocator::release_to_page(&mut page, b, 64));
        assert!(MemoryAllocator::release_to_page(&mut page, a, 64));
        assert!(MemoryAllocator::release_to_page(&mut page, c, 64));
        assert!(page.is_empty());
        assert_eq!(page.free_runs.len(), 1);
        assert_eq!(page.free_runs[0].size, 256);
    }

    /// #720: a page size that would need `next_power_of_two` on a huge request
    /// must not panic; the request itself is the floor.
    #[test]
    fn page_size_rounding_does_not_panic_on_extreme_requests() {
        // The 1 MiB minimum dominates tiny requests.
        assert_eq!(page_size_for_request(4096, 0), MIN_PAGE_SIZE);
        assert_eq!(page_size_for_request(4096, 100), MIN_PAGE_SIZE);
        assert_eq!(
            page_size_for_request(1024 * 1024, 2 * 1024 * 1024),
            2 * 1024 * 1024
        );
        assert_eq!(page_size_for_request(16, 1 << 40), 1 << 40);
        // Above 2^63 there is no next power of two; the raw size is kept.
        assert_eq!(page_size_for_request(4096, u64::MAX), u64::MAX);
        let above_half = (1u64 << 63) + 1;
        assert_eq!(page_size_for_request(4096, above_half), above_half);
        assert_eq!(page_size_for_request(4096, 1u64 << 63), 1u64 << 63);
    }

    /// #720: a required dedicated allocation is never declined, and a mere
    /// preference only wins where suballocation has nothing to amortise.
    #[test]
    fn dedicated_allocation_policy_separates_requirements_from_preferences() {
        assert!(
            use_dedicated_allocation(true, false, 1),
            "a requirement is not negotiable, whatever the size"
        );
        assert!(
            use_dedicated_allocation(true, true, u64::MAX),
            "a requirement stays honoured at any size"
        );
        assert!(
            !use_dedicated_allocation(false, true, 4096),
            "honouring every preference would rebuild the 1:1 object/allocation \
             layout the suballocator exists to remove"
        );
        assert!(
            use_dedicated_allocation(false, true, PREFERRED_DEDICATED_THRESHOLD),
            "at the threshold the allocation dominates any page, so the hint wins"
        );
        assert!(
            !use_dedicated_allocation(false, false, u64::MAX),
            "without a hint there is nothing to honour"
        );
    }

    #[test]
    fn stale_or_double_free_is_rejected() {
        let mut page = test_page(256);
        let a = MemoryAllocator::allocate_from_page(&mut page, 64, 1).expect("a");
        assert!(MemoryAllocator::release_to_page(&mut page, a, 64));
        assert!(
            !MemoryAllocator::release_to_page(&mut page, a, 64),
            "double free must be rejected"
        );
        let b = MemoryAllocator::allocate_from_page(&mut page, 32, 1).expect("b");
        assert_eq!(b, a, "reused same slot start");
        assert!(
            !MemoryAllocator::release_to_page(&mut page, a, 64),
            "stale larger size must be rejected"
        );
        assert!(MemoryAllocator::release_to_page(&mut page, b, 32));
        assert!(page.is_empty());
    }
}
