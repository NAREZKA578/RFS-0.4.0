//! Descriptor Allocator
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::layout::{DescriptorSetLayout, DescriptorType};
use super::set::DescriptorSet;
use std::collections::HashMap;

/// Descriptor pool description
#[derive(Debug, Clone, Default)]
pub struct DescriptorPoolDesc {
    pub max_sets: u32,
    pub pool_sizes: Vec<DescriptorPoolSize>,
}

impl DescriptorPoolDesc {
    /// Returns the total number of descriptors across all pool sizes.
    pub fn total_descriptors(&self) -> u32 {
        self.pool_sizes.iter().map(|p| p.count).sum()
    }
}

/// Descriptor pool size
#[derive(Debug, Clone)]
pub struct DescriptorPoolSize {
    pub ty: DescriptorType,
    pub count: u32,
}

/// Descriptor pool
pub struct DescriptorPool {
    desc: DescriptorPoolDesc,
    allocated_sets: u32,
    allocated_descriptors: u32,
    allocated_by_type: HashMap<DescriptorType, u32>,
}

impl DescriptorPool {
    pub fn new(desc: DescriptorPoolDesc) -> Self {
        Self {
            desc,
            allocated_sets: 0,
            allocated_descriptors: 0,
            allocated_by_type: HashMap::new(),
        }
    }

    pub fn desc(&self) -> &DescriptorPoolDesc {
        &self.desc
    }

    /// Returns the number of sets allocated from this pool so far.
    pub fn allocated_sets(&self) -> u32 {
        self.allocated_sets
    }

    /// Returns `true` if the pool has room for the given layout, including
    /// per-type pool sizing (Bug #991).
    pub fn can_allocate_layout(&self, layout: &DescriptorSetLayout) -> bool {
        if self.allocated_sets >= self.desc.max_sets {
            return false;
        }
        let needed_total = layout.total_descriptors();
        if self.allocated_descriptors + needed_total > self.desc.total_descriptors() {
            return false;
        }
        for (ty, needed) in layout.type_counts() {
            let capacity = self
                .desc
                .pool_sizes
                .iter()
                .filter(|p| p.ty == ty)
                .map(|p| p.count)
                .sum::<u32>();
            let used = self.allocated_by_type.get(&ty).copied().unwrap_or(0);
            if used + needed > capacity {
                return false;
            }
        }
        true
    }

    /// Returns `true` if the pool has room for the given amount of descriptors.
    /// Note: this is a coarse total-count check; prefer `can_allocate_layout`.
    pub fn can_allocate(&self, descriptors: u32) -> bool {
        self.allocated_sets < self.desc.max_sets
            && self.allocated_descriptors + descriptors <= self.desc.total_descriptors()
    }

    /// Allocates a descriptor set for the given layout, or `None` when the
    /// pool is exhausted or type capacity is insufficient.
    pub fn allocate(&mut self, layout: &DescriptorSetLayout) -> Option<DescriptorSet> {
        if !self.can_allocate_layout(layout) {
            return None;
        }
        let needed = layout.total_descriptors();
        for (ty, count) in layout.type_counts() {
            *self.allocated_by_type.entry(ty).or_insert(0) += count;
        }
        self.allocated_sets += 1;
        self.allocated_descriptors += needed;
        Some(DescriptorSet::new(layout.clone()))
    }

    /// Releases all allocations back to the pool.
    pub fn reset(&mut self) {
        self.allocated_sets = 0;
        self.allocated_descriptors = 0;
        self.allocated_by_type.clear();
    }
}

/// Descriptor allocator
pub struct DescriptorAllocator {
    pools: Vec<DescriptorPool>,
}

impl DescriptorAllocator {
    pub fn new() -> Self {
        Self { pools: Vec::new() }
    }

    /// Returns the number of managed pools.
    pub fn pool_count(&self) -> usize {
        self.pools.len()
    }

    /// Adds a pool to the allocator.
    pub fn add_pool(&mut self, pool: DescriptorPool) {
        self.pools.push(pool);
    }

    fn pool_desc_for_layout(layout: &DescriptorSetLayout) -> DescriptorPoolDesc {
        let mut counts = layout.type_counts();
        if counts.is_empty() {
            // Empty layout: keep a minimal valid pool so allocation is tracked.
            counts.insert(DescriptorType::UniformBuffer, 1);
        }
        let pool_sizes = counts
            .into_iter()
            .map(|(ty, count)| DescriptorPoolSize { ty, count })
            .collect();
        DescriptorPoolDesc {
            max_sets: 1,
            pool_sizes,
        }
    }

    /// Allocates a descriptor set, creating a layout-sized pool when no existing
    /// pool has room. Bug #991: fallback pool must be sized for the layout and
    /// allocation must remain pool-accounted.
    pub fn allocate(&mut self, layout: &DescriptorSetLayout) -> DescriptorSet {
        for pool in &mut self.pools {
            if let Some(set) = pool.allocate(layout) {
                return set;
            }
        }

        let mut pool = DescriptorPool::new(Self::pool_desc_for_layout(layout));
        let set = pool.allocate(layout).unwrap_or_else(|| {
            // Should not happen for a layout-sized pool; keep accounting honest by
            // creating an emergency pool that can hold the exact layout.
            let mut emergency = DescriptorPool::new(Self::pool_desc_for_layout(layout));
            let s = emergency
                .allocate(layout)
                .expect("layout-sized emergency pool must allocate");
            self.pools.push(emergency);
            s
        });
        self.pools.push(pool);
        set
    }

    /// Resets every managed pool.
    pub fn reset_all(&mut self) {
        for pool in &mut self.pools {
            pool.reset();
        }
    }
}

impl Default for DescriptorAllocator {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::descriptor::layout::DescriptorBinding;
    use crate::shader::ShaderStage;

    fn layout_sampler() -> DescriptorSetLayout {
        DescriptorSetLayout::new(crate::descriptor::layout::DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty: DescriptorType::Sampler,
                count: 1,
                stages: ShaderStage::FRAGMENT,
                immutable_samplers: None,
            }],
        })
    }

    #[test]
    fn fallback_pool_is_sized_for_layout_types() {
        let mut alloc = DescriptorAllocator::new();
        let layout = layout_sampler();
        let _set = alloc.allocate(&layout);
        assert_eq!(alloc.pool_count(), 1);
        let pool = &alloc.pools[0];
        assert!(pool
            .desc()
            .pool_sizes
            .iter()
            .any(|p| p.ty == DescriptorType::Sampler && p.count >= 1));
    }

    #[test]
    fn per_type_capacity_is_enforced() {
        let mut pool = DescriptorPool::new(DescriptorPoolDesc {
            max_sets: 2,
            pool_sizes: vec![DescriptorPoolSize {
                ty: DescriptorType::UniformBuffer,
                count: 2,
            }],
        });
        let layout = layout_sampler();
        assert!(pool.allocate(&layout).is_none());
    }

    /// The pool sizing and the layout total must use the same counting rule;
    /// they disagreed on a binding declared with zero descriptors.
    #[test]
    fn a_zero_count_binding_is_sized_as_one() {
        let layout = DescriptorSetLayout::new(crate::descriptor::layout::DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty: DescriptorType::Sampler,
                count: 0,
                stages: ShaderStage::FRAGMENT,
                immutable_samplers: None,
            }],
        });
        assert_eq!(layout.total_descriptors(), 1);
        let pool_desc = DescriptorAllocator::pool_desc_for_layout(&layout);
        assert_eq!(pool_desc.total_descriptors(), 1);
        let mut pool = DescriptorPool::new(pool_desc);
        assert!(pool.allocate(&layout).is_some());
    }
}
