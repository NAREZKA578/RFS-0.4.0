//! Descriptor Set
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::layout::{DescriptorSetLayout, DescriptorType};
use crate::resource::acceleration::AccelerationStructure;
use crate::resource::{Buffer, GpuResource, Sampler, TextureView};

/// Descriptor set
#[derive(Debug, Clone)]
pub struct DescriptorSet {
    layout: DescriptorSetLayout,
    pub(crate) backend: Option<GpuResource>,
}

impl DescriptorSet {
    pub fn new(layout: DescriptorSetLayout) -> Self {
        Self {
            layout,
            backend: None,
        }
    }

    /// Attaches native handles produced by the active backend. The `memory`
    /// field of the attachment carries the owning descriptor pool handle.
    pub(crate) fn set_backend(&mut self, backend: GpuResource) {
        self.backend = Some(backend);
    }

    /// Returns `true` when the set has been allocated on the backend.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    #[allow(dead_code)] // kept alongside `backend()` for descriptor-set mutation
    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    pub fn layout(&self) -> &DescriptorSetLayout {
        &self.layout
    }

    /// Whether `other` denotes this same set.
    ///
    /// A write carries its target set, so before the write is applied the
    /// target has to be this set and not merely a set built from an equal
    /// layout. Two sets that share a layout but were allocated separately have
    /// different native handles, and writing into the wrong one is silent
    /// corruption of an unrelated set.
    pub(crate) fn same_identity(&self, other: &DescriptorSet) -> bool {
        self.layout == other.layout
            && match (self.backend, other.backend) {
                (Some(a), Some(b)) => a.handle == b.handle,
                (None, None) => true,
                _ => false,
            }
    }

    /// Check one write against the set's layout before it reaches a backend.
    ///
    /// The backends each validate what they receive, but a mistake should be
    /// the same error on every API and should be caught before any of them
    /// touches a native descriptor: an out-of-range array element or a
    /// texture written into a sampler slot is a programming error, not a
    /// backend difference. Pure, so it is testable without a device.
    pub fn validate_write(&self, write: &DescriptorWrite) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if !self.same_identity(&write.dst_set) {
            return Err(RhiError::ValidationError(
                "descriptor write targets a different set than the one it is applied to".into(),
            ));
        }
        let Some(binding) = self.layout.binding(write.dst_binding) else {
            return Err(RhiError::ValidationError(format!(
                "descriptor binding {} is not declared in the set layout",
                write.dst_binding
            )));
        };
        if write.descriptors.is_empty() {
            return Err(RhiError::ValidationError(format!(
                "the write to binding {} carries no descriptors",
                write.dst_binding
            )));
        }
        let end = write.dst_array_element as u64 + write.descriptors.len() as u64;
        if end > binding.count as u64 {
            return Err(RhiError::ValidationError(format!(
                "the write to binding {} covers elements {}..{} and the binding declares {}",
                write.dst_binding, write.dst_array_element, end, binding.count
            )));
        }
        for info in &write.descriptors {
            // A write's value must be one the binding's type can hold. The
            // texel-buffer types have no `DescriptorInfo` of their own, so a
            // write into them is refused here rather than at a backend.
            let fits = matches!(
                (binding.ty, info),
                (DescriptorType::Sampler, DescriptorInfo::Sampler(_))
                    | (
                        DescriptorType::UniformBuffer
                            | DescriptorType::DynamicUniformBuffer
                            | DescriptorType::StorageBuffer
                            | DescriptorType::DynamicStorageBuffer,
                        DescriptorInfo::Buffer(..)
                    )
                    // A sampled image may carry a separate sampler alongside
                    // it: the sampler is not part of the image descriptor on
                    // Vulkan, but the RHI uses it to decide legality (a
                    // comparison sampler over a depth image). The backend owns
                    // that rule; this gate only checks that the value is an
                    // image at all.
                    | (
                        DescriptorType::SampledTexture
                            | DescriptorType::StorageTexture
                            | DescriptorType::InputAttachment,
                        DescriptorInfo::Texture(..)
                    )
                    | (
                        DescriptorType::CombinedTextureSampler,
                        DescriptorInfo::Texture(_, Some(_))
                    )
                    | (
                        DescriptorType::AccelerationStructure,
                        DescriptorInfo::AccelerationStructure(_)
                    )
                    | (
                        DescriptorType::InlineUniformBlock,
                        DescriptorInfo::InlineUniformBlock(_)
                    )
            );
            if !fits {
                return Err(RhiError::ValidationError(format!(
                    "a {info:?} descriptor was written into binding {} of type {:?}",
                    write.dst_binding, binding.ty
                )));
            }
        }
        Ok(())
    }
}

/// Descriptor write
#[derive(Debug, Clone)]
pub struct DescriptorWrite {
    pub dst_set: DescriptorSet,
    pub dst_binding: u32,
    pub dst_array_element: u32,
    pub descriptors: Vec<DescriptorInfo>,
}

/// Descriptor info
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // the sizes are the types the RHI hands out
pub enum DescriptorInfo {
    Sampler(Sampler),
    Buffer(Buffer, u64, u64),
    Texture(TextureView, Option<Sampler>),
    AccelerationStructure(AccelerationStructure),
    InlineUniformBlock(Vec<u8>),
}

#[cfg(test)]
mod write_validation {
    //! The layout checks run before any backend sees a write, so they can be
    //! driven with the cheapest descriptor there is (an inline block) and no
    //! device at all.

    use super::*;
    use crate::descriptor::layout::{DescriptorBinding, DescriptorSetLayoutDesc};
    use crate::types::ShaderStage;

    fn set(ty: DescriptorType, count: u32) -> DescriptorSet {
        DescriptorSet::new(DescriptorSetLayout::new(DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty,
                count,
                stages: ShaderStage::FRAGMENT,
                immutable_samplers: None,
            }],
        }))
    }

    fn write(element: u32, descriptors: Vec<DescriptorInfo>) -> DescriptorWrite {
        DescriptorWrite {
            dst_set: set(DescriptorType::InlineUniformBlock, 2),
            dst_binding: 0,
            dst_array_element: element,
            descriptors,
        }
    }

    #[test]
    fn a_well_formed_write_passes() {
        let target = set(DescriptorType::InlineUniformBlock, 2);
        assert!(target
            .validate_write(&write(
                0,
                vec![DescriptorInfo::InlineUniformBlock(vec![1, 2, 3, 4])]
            ))
            .is_ok());
        // The second element of a two-element binding.
        assert!(target
            .validate_write(&write(1, vec![DescriptorInfo::InlineUniformBlock(vec![0])]))
            .is_ok());
    }

    #[test]
    fn an_unknown_binding_is_refused() {
        let target = set(DescriptorType::InlineUniformBlock, 1);
        let mut bad = write(0, vec![DescriptorInfo::InlineUniformBlock(vec![0])]);
        bad.dst_set = target.clone();
        bad.dst_binding = 7;
        let reason = target
            .validate_write(&bad)
            .expect_err("binding 7 does not exist");
        assert!(format!("{reason:?}").contains('7'), "{reason:?}");
    }

    #[test]
    fn an_empty_write_is_refused() {
        let target = set(DescriptorType::InlineUniformBlock, 1);
        assert!(target.validate_write(&write(0, vec![])).is_err());
    }

    #[test]
    fn an_array_overflow_is_refused() {
        let target = set(DescriptorType::InlineUniformBlock, 2);
        // Elements 2..3 in a binding that declares 0..2.
        let reason = target
            .validate_write(&write(2, vec![DescriptorInfo::InlineUniformBlock(vec![0])]))
            .expect_err("element 2 is past the binding's count");
        assert!(format!("{reason:?}").contains('2'), "{reason:?}");
    }

    #[test]
    fn a_descriptor_of_the_wrong_type_is_refused() {
        // An inline block written into a sampler binding.
        let target = set(DescriptorType::Sampler, 1);
        let mut bad = write(0, vec![DescriptorInfo::InlineUniformBlock(vec![0])]);
        bad.dst_set = target.clone();
        let reason = target
            .validate_write(&bad)
            .expect_err("a block is not a sampler");
        assert!(format!("{reason:?}").contains("Sampler"), "{reason:?}");
    }

    /// The write names its own target set; applying it to another one is a
    /// mistake even when both sets were built from the same layout.
    #[test]
    fn a_write_for_another_layout_is_refused() {
        let target = set(DescriptorType::InlineUniformBlock, 2);
        let mut bad = write(0, vec![DescriptorInfo::InlineUniformBlock(vec![0])]);
        bad.dst_set = set(DescriptorType::Sampler, 2);
        let reason = target
            .validate_write(&bad)
            .expect_err("the write targets a different set");
        assert!(
            format!("{reason:?}").contains("different set"),
            "{reason:?}"
        );
    }

    /// Same layout is not the same set: the native handles must agree too.
    #[test]
    fn a_write_for_another_backed_set_is_refused() {
        use crate::resource::GpuResource;

        let mut target = set(DescriptorType::InlineUniformBlock, 2);
        target.set_backend(GpuResource {
            handle: 1,
            ..Default::default()
        });
        let mut other = set(DescriptorType::InlineUniformBlock, 2);
        other.set_backend(GpuResource {
            handle: 2,
            ..Default::default()
        });
        let mut bad = write(0, vec![DescriptorInfo::InlineUniformBlock(vec![0])]);
        bad.dst_set = other;
        assert!(target.validate_write(&bad).is_err());

        // A write against the same set is fine.
        bad.dst_set = target.clone();
        assert!(target.validate_write(&bad).is_ok());
    }
}
