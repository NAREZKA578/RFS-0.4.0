//! Descriptor Set Layout
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use crate::resource::sampler::Sampler;
use crate::resource::GpuResource;
use crate::types::*;
use bitflags::bitflags;

/// Descriptor type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DescriptorType {
    Sampler,
    UniformBuffer,
    DynamicUniformBuffer,
    StorageBuffer,
    DynamicStorageBuffer,
    SampledTexture,
    StorageTexture,
    UniformTexelBuffer,
    StorageTexelBuffer,
    CombinedTextureSampler,
    InputAttachment,
    InlineUniformBlock,
    AccelerationStructure,
}

/// Descriptor binding
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DescriptorBinding {
    pub binding: u32,
    pub ty: DescriptorType,
    pub count: u32,
    pub stages: ShaderStage,
    pub immutable_samplers: Option<Vec<Sampler>>,
}

impl DescriptorBinding {
    /// Descriptors this binding requires.
    ///
    /// `count == 0` is not a valid Vulkan descriptor count, so every consumer
    /// (pool sizing, capacity checks, totals) treats it as one. Keeping that
    /// rule in one place is what stops the allocator and the layout from
    /// disagreeing about how big a set is.
    pub fn descriptor_count(&self) -> u32 {
        self.count.max(1)
    }
}

/// Descriptor set layout description
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct DescriptorSetLayoutDesc {
    pub bindings: Vec<DescriptorBinding>,
}

// Descriptor set layout flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct DescriptorSetLayoutFlags: u32 {
        const DESCRIPTOR_BUFFER = 1 << 0;
        const PUSH_DESCRIPTOR = 1 << 1;
        const UPDATE_AFTER_BIND = 1 << 2;
    }
}

/// Descriptor set layout
#[derive(Debug, Clone)]
pub struct DescriptorSetLayout {
    desc: DescriptorSetLayoutDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl PartialEq for DescriptorSetLayout {
    fn eq(&self, other: &Self) -> bool {
        self.desc == other.desc
    }
}

impl Eq for DescriptorSetLayout {}

impl Hash for DescriptorSetLayout {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.desc.hash(state);
    }
}

impl DescriptorSetLayout {
    pub fn new(desc: DescriptorSetLayoutDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Attaches a native handle produced by the active backend.
    pub(crate) fn set_backend(&mut self, backend: GpuResource) {
        self.backend = Some(backend);
    }

    /// Returns `true` when the layout has a native backend handle.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    pub fn desc(&self) -> &DescriptorSetLayoutDesc {
        &self.desc
    }

    /// Returns the bindings in declaration order.
    pub fn bindings(&self) -> &[DescriptorBinding] {
        &self.desc.bindings
    }

    /// Returns the binding with the given index.
    pub fn binding(&self, binding: u32) -> Option<&DescriptorBinding> {
        self.desc.bindings.iter().find(|b| b.binding == binding)
    }

    /// Returns the number of declared bindings.
    pub fn binding_count(&self) -> usize {
        self.desc.bindings.len()
    }

    /// Returns the total number of descriptors required by all bindings.
    ///
    /// This is the sum of [`DescriptorBinding::descriptor_count`], i.e. the
    /// same figure [`Self::type_counts`] reports per type. The pool allocator
    /// used to count `count.max(1)` while this summed the raw count, so a
    /// binding declared with zero descriptors was charged once by one check
    /// and zero times by the other.
    pub fn total_descriptors(&self) -> u32 {
        self.type_counts().values().sum()
    }

    /// Descriptors required per descriptor type, with the same zero-count
    /// rule as [`DescriptorBinding::descriptor_count`].
    pub fn type_counts(&self) -> HashMap<DescriptorType, u32> {
        let mut counts: HashMap<DescriptorType, u32> = HashMap::new();
        for binding in &self.desc.bindings {
            *counts.entry(binding.ty).or_insert(0) += binding.descriptor_count();
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::ShaderStage;

    fn layout(count: u32) -> DescriptorSetLayout {
        DescriptorSetLayout::new(DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty: DescriptorType::Sampler,
                count,
                stages: ShaderStage::FRAGMENT,
                immutable_samplers: None,
            }],
        })
    }

    #[test]
    fn a_zero_count_binding_counts_as_one_everywhere() {
        let l = layout(0);
        assert_eq!(l.total_descriptors(), 1);
        assert_eq!(l.type_counts().get(&DescriptorType::Sampler), Some(&1));
    }

    #[test]
    fn type_counts_sums_bindings_of_the_same_type() {
        let l = DescriptorSetLayout::new(DescriptorSetLayoutDesc {
            bindings: vec![
                DescriptorBinding {
                    binding: 0,
                    ty: DescriptorType::Sampler,
                    count: 2,
                    stages: ShaderStage::FRAGMENT,
                    immutable_samplers: None,
                },
                DescriptorBinding {
                    binding: 1,
                    ty: DescriptorType::Sampler,
                    count: 3,
                    stages: ShaderStage::FRAGMENT,
                    immutable_samplers: None,
                },
                DescriptorBinding {
                    binding: 2,
                    ty: DescriptorType::UniformBuffer,
                    count: 1,
                    stages: ShaderStage::VERTEX,
                    immutable_samplers: None,
                },
            ],
        });
        assert_eq!(l.total_descriptors(), 6);
        assert_eq!(l.type_counts().get(&DescriptorType::Sampler), Some(&5));
        assert_eq!(
            l.type_counts().get(&DescriptorType::UniformBuffer),
            Some(&1)
        );
    }
}
