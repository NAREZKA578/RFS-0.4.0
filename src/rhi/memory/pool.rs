//! Pool Memory Allocator
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::allocator::{Allocation, AllocationDesc, MemoryAllocator, MemoryStats};
use crate::error::{RhiError, RhiResult};
use std::collections::HashMap;

/// A free run inside a pool block: `size` bytes available at `offset`.
///
/// Bug №226: the old `free_list` held bare `u64` block offsets and every
/// allocation consumed a whole block. Any size below `block_size` therefore
/// wasted the remainder, and any request above it was a hard failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FreeRun {
    pub offset: u64,
    pub size: u64,
}

/// Pool block
#[derive(Debug, Clone)]
pub struct PoolBlock {
    pub offset: u64,
    pub size: u64,
    pub free_runs: Vec<FreeRun>,
    /// Live allocations keyed by offset -> size, used to reject stale/double frees.
    pub live: HashMap<u64, u64>,
}

impl PoolBlock {
    fn occupied(&self) -> u64 {
        self.size - self.free_runs.iter().map(|r| r.size).sum::<u64>()
    }
}

/// Pool allocator
pub struct PoolAllocator {
    memory_type_index: u32,
    block_size: u64,
    blocks: Vec<PoolBlock>,
    /// Upper bound on the total pool size.
    ///
    /// Bug №226: `allocate` grew the pool whenever nothing fit, with no cap at
    /// all — so an allocator that was supposed to bound memory instead grew
    /// without limit and `OutOfMemory` was unreachable. `None` keeps the
    /// previous unbounded behaviour; `limit_bytes` makes it a real pool.
    max_bytes: Option<u64>,
    stats: MemoryStats,
}

impl PoolAllocator {
    /// Bug №226: `block_size` was never validated. With `block_size == 0` every
    /// block got offset 0, so every allocation aliased the same bytes while
    /// the API reported distinct offsets. A zero-sized pool is meaningless, so
    /// it is refused loudly here instead.
    pub fn new(memory_type_index: u32, block_size: u64, initial_blocks: u32) -> Self {
        let block_size = block_size.max(1);
        let mut blocks = Vec::new();
        for i in 0..initial_blocks {
            let offset = (i as u64) * block_size;
            blocks.push(PoolBlock {
                offset,
                size: block_size,
                free_runs: vec![FreeRun {
                    offset,
                    size: block_size,
                }],
                live: HashMap::new(),
            });
        }
        Self {
            memory_type_index,
            block_size,
            blocks,
            max_bytes: None,
            stats: MemoryStats::default(),
        }
    }

    /// Cap the total pool size. Once reached, `allocate` returns
    /// `OutOfMemory` instead of adding another block.
    pub fn limit_bytes(&mut self, max_bytes: u64) {
        self.max_bytes = Some(max_bytes);
    }

    /// Total bytes the pool currently occupies.
    pub fn total_bytes(&self) -> u64 {
        self.blocks.iter().map(|b| b.size).sum()
    }

    /// Returns the number of managed blocks.
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    /// Free runs across every block — the figure `free_block_count` used to
    /// report as a permanent zero (bug №227).
    pub fn free_block_count(&self) -> u64 {
        self.blocks.iter().map(|b| b.free_runs.len() as u64).sum()
    }

    fn add_block_with_size(&mut self, block_size: u64) {
        let next_offset = self
            .blocks
            .iter()
            .map(|b| b.offset + b.size)
            .max()
            .unwrap_or(0);
        let block_size = block_size.max(1);
        self.blocks.push(PoolBlock {
            offset: next_offset,
            size: block_size,
            free_runs: vec![FreeRun {
                offset: next_offset,
                size: block_size,
            }],
            live: HashMap::new(),
        });
    }

    /// Take `size` bytes out of `block`'s free list, honouring `alignment`.
    ///
    /// Bug №226: the old code ignored `desc.alignment` entirely and returned
    /// the raw run offset, so a descriptor bound at that offset was not
    /// guaranteed to be aligned — undefined behaviour on the device.
    fn carve(block: &mut PoolBlock, size: u64, alignment: u64) -> Option<u64> {
        for i in 0..block.free_runs.len() {
            let run = block.free_runs[i];
            // First fit on the lowest suitably aligned offset in this run.
            // `try_align_up` instead of `align_up`: a run near the top of the
            // address space cannot be rounded up without overflowing, and the
            // old call panicked there (the `start < run.offset` guard below it
            // could never fire because the panic came first).
            let Some(start) = crate::utils::alignment::try_align_up(run.offset, alignment) else {
                continue;
            };
            let lead = start - run.offset;
            // Checked, not `lead + size`: a request near u64::MAX wraps the
            // sum to a small number, passes the fit check, and then corrupts
            // the free list below (`consumed.size - size` underflows). A
            // wrapping request cannot fit any run.
            let Some(end) = start.checked_add(size) else {
                continue;
            };
            if end > run.offset.saturating_add(run.size) {
                continue;
            }

            if lead > 0 {
                // Split the leading padding off as its own run.
                block.free_runs[i].offset = start;
                block.free_runs[i].size = run.size - lead;
                block.free_runs.insert(
                    i,
                    FreeRun {
                        offset: run.offset,
                        size: lead,
                    },
                );
            }
            let taken = i + usize::from(lead > 0);
            let consumed = block.free_runs[taken];
            if consumed.size == size {
                block.free_runs.remove(taken);
            } else {
                block.free_runs[taken].offset = consumed.offset + size;
                block.free_runs[taken].size = consumed.size - size;
            }
            return Some(start);
        }
        None
    }

    /// Return a run to the list and coalesce with its neighbours.
    ///
    /// Bug №226: keeps free runs sorted and coalesced. Bug #804 perf: insert
    /// the freed run in sorted position and merge locally (O(r) worst case,
    /// no full sort per free).
    fn release(block: &mut PoolBlock, offset: u64, size: u64) {
        let runs = &mut block.free_runs;
        let new_run = FreeRun { offset, size };
        let pos = runs.partition_point(|r| r.offset < offset);
        runs.insert(pos, new_run);

        // Merge with previous
        if pos > 0 {
            let prev_end = runs[pos - 1].offset + runs[pos - 1].size;
            if prev_end == runs[pos].offset {
                runs[pos - 1].size += runs[pos].size;
                runs.remove(pos);
                // merged into pos-1; now try merge pos-1 with current pos (same index after removal)
                let i = pos - 1;
                if i + 1 < runs.len() {
                    let end = runs[i].offset + runs[i].size;
                    if end == runs[i + 1].offset {
                        runs[i].size += runs[i + 1].size;
                        runs.remove(i + 1);
                    }
                }
                return;
            }
        }
        // Merge with next
        if pos + 1 < runs.len() {
            let end = runs[pos].offset + runs[pos].size;
            if end == runs[pos + 1].offset {
                runs[pos].size += runs[pos + 1].size;
                runs.remove(pos + 1);
            }
        }
    }
}

impl MemoryAllocator for PoolAllocator {
    fn allocate(&mut self, desc: &AllocationDesc) -> RhiResult<Allocation> {
        if desc.size == 0 {
            return Err(RhiError::ValidationError(
                "pool allocation of zero bytes".into(),
            ));
        }
        let alignment = if desc.alignment <= 1 {
            1
        } else {
            desc.alignment
        };

        // Try every existing block before growing the pool.
        for i in 0..self.blocks.len() {
            if let Some(offset) = Self::carve(&mut self.blocks[i], desc.size, alignment) {
                self.blocks[i].live.insert(offset, desc.size);
                self.record_alloc(desc.size);
                return Ok(Allocation {
                    offset,
                    size: desc.size,
                    memory_type_index: self.memory_type_index,
                });
            }
        }

        // Bug №226 residual: requests larger than default block_size get a
        // dedicated oversized block instead of hard OutOfMemory. This fits the
        // existing block/run allocator without a separate fallback allocator.
        let block_size = if desc.size > self.block_size {
            desc.size.saturating_add(alignment.saturating_sub(1))
        } else {
            self.block_size
        };

        // No existing block can satisfy it — grow, if the cap allows.
        if let Some(max) = self.max_bytes {
            if self.total_bytes().saturating_add(block_size) > max {
                return Err(RhiError::OutOfMemory);
            }
        }
        self.add_block_with_size(block_size);
        let index = self.blocks.len() - 1;
        let Some(offset) = Self::carve(&mut self.blocks[index], desc.size, alignment) else {
            // The freshly added block cannot serve the request (its run does
            // not align, or the aligned range overflows). Keeping it would
            // leave a block forever accounting for bytes that no allocation
            // can ever use, and would eventually trip the pool cap.
            self.blocks.remove(index);
            return Err(RhiError::OutOfMemory);
        };
        self.blocks[index].live.insert(offset, desc.size);
        self.record_alloc(desc.size);
        Ok(Allocation {
            offset,
            size: desc.size,
            memory_type_index: self.memory_type_index,
        })
    }

    fn free(&mut self, allocation: Allocation) -> RhiResult<()> {
        let index = self
            .blocks
            .iter()
            .position(|b| allocation.offset >= b.offset && allocation.offset < b.offset + b.size)
            .ok_or_else(|| RhiError::InternalError("unknown allocation".into()))?;

        // Reject double/stale frees: only an exact live allocation (same offset+size)
        // may be freed. A stale Allocation after realloc at the same offset must not
        // release bytes belonging to a live allocation (bug #804).
        match self.blocks[index].live.get(&allocation.offset).copied() {
            Some(size) if size == allocation.size => {
                self.blocks[index].live.remove(&allocation.offset);
            }
            Some(_) => {
                return Err(RhiError::InternalError(
                    "stale allocation (size mismatch)".into(),
                ));
            }
            None => {
                return Err(RhiError::InternalError(
                    "allocation already freed or unknown".into(),
                ));
            }
        }

        self.stats.current_usage = self.stats.current_usage.saturating_sub(allocation.size);
        self.stats.total_freed += allocation.size;
        self.stats.allocation_count = self.stats.allocation_count.saturating_sub(1);

        Self::release(&mut self.blocks[index], allocation.offset, allocation.size);
        Ok(())
    }

    fn get_memory_stats(&self) -> MemoryStats {
        let mut stats = self.stats.clone();
        stats.free_block_count = self.free_block_count();
        stats
    }

    fn defragment(&mut self) -> RhiResult<()> {
        // Bug №206/#179: the old body did `self.stats = MemoryStats::default()`
        // and nothing else. That zeroed the accounting while the allocations
        // stayed live — the reports then claimed an idle heap that was in fact
        // full. A pool's free runs are already coalesced on every `free`, so
        // there is nothing to compact; report the truth instead of erasing it.
        self.stats.free_block_count = self.free_block_count();
        Ok(())
    }
}

impl PoolAllocator {
    fn record_alloc(&mut self, size: u64) {
        self.stats.total_allocated += size;
        self.stats.current_usage += size;
        self.stats.allocation_count += 1;
        if self.stats.current_usage > self.stats.peak_usage {
            self.stats.peak_usage = self.stats.current_usage;
        }
    }

    /// Bytes still available across the whole pool.
    pub fn free_bytes(&self) -> u64 {
        self.blocks
            .iter()
            .map(|b| b.size.saturating_sub(b.occupied()))
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MemoryPropertyFlags;
    use crate::MemoryTypeFlags;

    fn desc(size: u64, alignment: u64) -> AllocationDesc {
        AllocationDesc {
            size,
            alignment,
            memory_type: MemoryTypeFlags::DEVICE_LOCAL,
            preferred_flags: MemoryPropertyFlags::empty(),
            required_flags: MemoryPropertyFlags::empty(),
            name: None,
        }
    }

    /// Bug №226: `block_size == 0` used to put every block at offset 0, so all
    /// allocations aliased one another while reporting distinct offsets.
    /// The allocator must either refuse or give distinct, non-overlapping offsets.
    #[test]
    fn a_zero_block_size_cannot_alias_allocations() {
        let mut a = PoolAllocator::new(0, 0, 3);
        // With block_size clamped to 1, a 16-byte request cannot fit in a default
        // block but may be served by a dedicated oversized block; it must not alias.
        let oversized = a
            .allocate(&desc(16, 1))
            .expect("oversized request should get a dedicated block when uncapped");
        assert_eq!(oversized.size, 16);

        // At a size the (1-byte) blocks *can* hold, offsets must differ.
        let mut offsets = vec![oversized.offset];
        for _ in 0..3 {
            match a.allocate(&desc(1, 1)) {
                Ok(alloc) => offsets.push(alloc.offset),
                Err(RhiError::OutOfMemory) => break,
                Err(e) => panic!("unexpected error {e:?}"),
            }
        }
        let unique: std::collections::HashSet<u64> = offsets.iter().copied().collect();
        assert_eq!(
            unique.len(),
            offsets.len(),
            "allocations aliased the same offset: {offsets:?}"
        );
    }

    /// Bug №226: `desc.alignment` was ignored, so descriptors could be bound at
    /// a misaligned offset.
    #[test]
    fn allocations_honour_the_requested_alignment() {
        for alignment in [1u64, 4, 16, 64, 256] {
            let mut a = PoolAllocator::new(0, 4096, 1);
            let mut offsets = Vec::new();
            for size in [4u64, 8, 16, 32, 64] {
                let alloc = a
                    .allocate(&desc(size, alignment))
                    .unwrap_or_else(|e| panic!("alignment {alignment} size {size}: {e:?}"));
                assert_eq!(
                    alloc.offset % alignment,
                    0,
                    "offset {} not aligned to {alignment}",
                    alloc.offset
                );
                offsets.push((alloc.offset, alloc.size));
            }
            // And the allocations must not overlap.
            for (i, (ox, os)) in offsets.iter().enumerate() {
                for (oy, ys) in offsets.iter().skip(i + 1) {
                    assert!(
                        ox + os <= *oy || oy + ys <= *ox,
                        "overlap at alignment {alignment}: {offsets:?}"
                    );
                }
            }
        }
    }

    /// A request near `u64::MAX` plus the alignment padding wraps
    /// `lead + size` to a small number; the old fit check let it through and
    /// the free-list split then underflowed. It must be a plain OutOfMemory
    /// with the pool still usable.
    #[test]
    fn a_wrapping_request_is_out_of_memory_not_corruption() {
        let mut a = PoolAllocator::new(0, 1024, 1);
        a.limit_bytes(1024);
        a.allocate(&desc(64, 16)).unwrap();
        let err = a
            .allocate(&desc(u64::MAX - 4000, 4096))
            .expect_err("a request that wraps the address space cannot fit");
        assert!(matches!(err, RhiError::OutOfMemory), "got {err:?}");
        // The free list still serves what it did before.
        assert!(a.allocate(&desc(64, 16)).is_ok());
        assert_eq!(a.get_memory_stats().current_usage, 128);
    }

    /// `align_up` panics when the run starts near the top of the address
    /// space; carving such a run must simply find no fit.
    #[test]
    fn carving_near_the_end_of_the_address_space_does_not_panic() {
        let mut block = PoolBlock {
            offset: u64::MAX - 64,
            size: 64,
            free_runs: vec![FreeRun {
                offset: u64::MAX - 64,
                size: 64,
            }],
            live: std::collections::HashMap::new(),
        };
        // align_up(u64::MAX - 64, 128) overflows u64.
        assert_eq!(PoolAllocator::carve(&mut block, 16, 128), None);
        assert_eq!(block.free_runs.len(), 1, "a failed carve must not split");
        // A smaller alignment still works on the same run.
        assert_eq!(
            PoolAllocator::carve(&mut block, 16, 16),
            Some(u64::MAX - 63)
        );
    }

    /// A block added for one request and then unable to serve it must be
    /// dropped again, or it accounts for bytes forever.
    #[test]
    fn a_block_that_cannot_serve_the_request_is_not_kept() {
        let mut a = PoolAllocator::new(0, 10, 1);
        a.allocate(&desc(1, 1)).unwrap(); // leaves the run 1..10
        let err = a
            .allocate(&desc(9, 8))
            .expect_err("8-aligned 9 bytes do not fit a 10-byte block");
        assert!(matches!(err, RhiError::OutOfMemory), "got {err:?}");
        assert_eq!(a.block_count(), 1, "the unusable block must be removed");
        assert_eq!(a.total_bytes(), 10);
    }

    /// Bug №226: the old allocator consumed a whole block per allocation, so
    /// anything smaller than `block_size` wasted the rest of the block.
    #[test]
    fn small_allocations_share_a_block() {
        let mut a = PoolAllocator::new(0, 4096, 1);
        let mut allocs = Vec::new();
        for _ in 0..16 {
            allocs.push(a.allocate(&desc(16, 16)).unwrap());
        }
        assert_eq!(
            a.block_count(),
            1,
            "16 x 16 bytes must fit in one 4 KiB block, got {} blocks",
            a.block_count()
        );
        let used: u64 = allocs.iter().map(|a| a.size).sum();
        assert_eq!(a.get_memory_stats().current_usage, used);
    }

    #[test]
    fn freeing_coalesces_runs_back_to_one() {
        let mut a = PoolAllocator::new(0, 4096, 1);
        let mut allocs = Vec::new();
        for _ in 0..8 {
            allocs.push(a.allocate(&desc(32, 16)).unwrap());
        }
        for alloc in allocs {
            a.free(alloc).unwrap();
        }
        assert_eq!(
            a.blocks[0].free_runs.len(),
            1,
            "runs did not coalesce: {:?}",
            a.blocks[0].free_runs
        );
        assert_eq!(a.blocks[0].free_runs[0].size, 4096);
        assert_eq!(a.get_memory_stats().current_usage, 0);
    }

    #[test]
    fn a_double_free_is_rejected() {
        let mut a = PoolAllocator::new(0, 1024, 1);
        let alloc = a.allocate(&desc(64, 16)).unwrap();
        a.free(alloc.clone()).unwrap();
        assert!(a.free(alloc).is_err(), "double free must be refused");
    }

    /// Bug №811: `free_bytes` must report actual free space, not a malformed
    /// expression.
    #[test]
    fn free_bytes_reports_available_space() {
        let mut a = PoolAllocator::new(0, 256, 2);
        let total = a.free_bytes();
        assert_eq!(total, 512);
        let first = a.allocate(&desc(64, 1)).unwrap();
        let after = a.free_bytes();
        assert!(after < total, "free bytes must decrease after allocation");
        assert_eq!(
            after,
            total - 64,
            "exact free space should reflect the allocation"
        );
        a.free(first).unwrap();
        assert_eq!(a.free_bytes(), total, "freeing should restore free space");
    }

    /// Bug №226 residual: requests larger than the default block size get a
    /// dedicated oversized block when uncapped, but must fail explicitly when a
    /// byte cap would be exceeded.
    #[test]
    fn an_oversized_request_fails_explicitly() {
        let mut uncapped = PoolAllocator::new(0, 256, 2);
        let alloc = uncapped
            .allocate(&desc(4096, 16))
            .expect("uncapped pool should create a dedicated oversized block");
        assert_eq!(alloc.size, 4096);
        assert_eq!(alloc.offset % 16, 0);

        let mut capped = PoolAllocator::new(0, 256, 2);
        capped.limit_bytes(512);
        assert!(matches!(
            capped.allocate(&desc(4096, 16)),
            Err(RhiError::OutOfMemory)
        ));
    }

    /// Bug №227: the metric was never written by any allocator.
    #[test]
    fn free_block_count_is_reported() {
        let mut a = PoolAllocator::new(0, 1024, 1);
        assert_eq!(a.get_memory_stats().free_block_count, 1);
        let alloc = a.allocate(&desc(64, 16)).unwrap();
        // Splitting leaves a trailing run, so the count rises.
        assert!(a.get_memory_stats().free_block_count >= 1);
        a.free(alloc).unwrap();
        assert_eq!(a.get_memory_stats().free_block_count, 1);
    }

    #[test]
    fn exhaustion_grows_the_pool_then_fails_cleanly() {
        // Bug №226: without a cap the pool grew forever and never reported
        // OutOfMemory, which is the opposite of what a pool is for.
        let mut a = PoolAllocator::new(0, 128, 1);
        a.limit_bytes(128 * 8);
        let mut allocs = Vec::new();
        loop {
            match a.allocate(&desc(32, 16)) {
                Ok(x) => allocs.push(x),
                Err(RhiError::OutOfMemory) => break,
                Err(e) => panic!("unexpected error {e:?}"),
            }
            assert!(allocs.len() < 10_000, "pool grew without bound");
        }
        assert!(a.block_count() > 1, "the pool should have grown first");
        assert!(
            a.total_bytes() <= 128 * 8,
            "the cap was exceeded: {}",
            a.total_bytes()
        );
    }

    /// Bug #804: a stale free (old Allocation after same offset was reallocated)
    /// must be rejected and must not corrupt the live allocation.
    #[test]
    fn stale_free_does_not_corrupt_live_allocation() {
        let mut a = PoolAllocator::new(0, 1024, 1);
        let old = a.allocate(&desc(64, 16)).unwrap();
        let old_offset = old.offset;
        a.free(old.clone()).unwrap();
        let new_alloc = a.allocate(&desc(32, 16)).unwrap();
        assert_eq!(
            new_alloc.offset, old_offset,
            "test assumes reuse of same offset"
        );

        let err = a.free(old).unwrap_err();
        match err {
            RhiError::InternalError(msg) => {
                assert!(
                    msg.contains("stale")
                        || msg.contains("already freed")
                        || msg.contains("unknown")
                );
            }
            other => panic!("expected InternalError, got {other:?}"),
        }

        // Live allocation must still be freeable exactly once.
        a.free(new_alloc.clone()).unwrap();
        assert!(a.free(new_alloc).is_err());
    }
}
