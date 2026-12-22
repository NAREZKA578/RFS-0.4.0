//! The register a descriptor write lands on, and the register kind a buffer
//! write takes from its layout binding.
//!
//! Two silent losses motivated these contracts: every element of a
//! descriptor array wrote to the binding's own register (only the last one
//! survived), and a buffer carrying both `UNIFORM` and `STORAGE` bound as a
//! constant buffer inside a storage binding.

use crate::descriptor::layout::DescriptorType;
use crate::types::BufferUsage;

use super::descriptor_slot;
use super::descriptors::{buffer_bind, texture_binds_as_uav, BufferBind};

#[test]
fn an_array_element_lands_on_its_own_register() {
    assert_eq!(descriptor_slot(3, 0), 3);
    assert_eq!(descriptor_slot(3, 2), 5);
    // A hostile element index saturates instead of wrapping onto register 0.
    assert_eq!(descriptor_slot(u32::MAX, 1), u32::MAX);
}

#[test]
fn a_buffer_with_both_usage_bits_follows_the_layout_binding() {
    let both = BufferUsage::UNIFORM | BufferUsage::STORAGE;
    assert_eq!(
        buffer_bind(DescriptorType::StorageBuffer, both).unwrap(),
        BufferBind::Storage,
        "a storage binding must not become a constant buffer just because \
         the buffer can also be read as one"
    );
    assert_eq!(
        buffer_bind(DescriptorType::UniformBuffer, both).unwrap(),
        BufferBind::Constant
    );
    // A usage that cannot serve the declared binding is refused, not bound
    // as the other kind.
    assert!(buffer_bind(DescriptorType::StorageBuffer, BufferUsage::UNIFORM).is_err());
    assert!(buffer_bind(DescriptorType::UniformBuffer, BufferUsage::STORAGE).is_err());
    // Non-buffer bindings have no buffer register.
    assert!(buffer_bind(DescriptorType::Sampler, both).is_err());
}

#[test]
fn a_storage_texture_binds_as_its_uav_not_its_srv() {
    assert!(texture_binds_as_uav(DescriptorType::StorageTexture));
    // Every read-only texture binding keeps the SRV.
    assert!(!texture_binds_as_uav(DescriptorType::SampledTexture));
    assert!(!texture_binds_as_uav(
        DescriptorType::CombinedTextureSampler
    ));
    assert!(!texture_binds_as_uav(DescriptorType::InputAttachment));
}
