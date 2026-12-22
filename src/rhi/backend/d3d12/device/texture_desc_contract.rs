//! Bug №737: `texture_desc` must build depth resources from the typeless
//! base `convert.rs` promises. convert.rs carries the pair
//! `typeless_base`/`depth_srv_format` with its own unit test; the creator
//! ignoring the base would leave a typed depth resource whose vigilance
//! — DSV/SRV views of M3 — never lands on it.

use super::super::convert;
use super::D3D12Device;
use crate::resource::TextureDesc;
use crate::types::{Format, SampleCount, SharingMode, TextureDimensions, TextureUsage};

#[test]
fn a_depth_texture_resource_desc_is_typeless() {
    for format in [
        Format::D16_UNORM,
        Format::D24_UNORM,
        Format::D24_UNORM_S8_UINT,
        Format::D32_SFLOAT,
        Format::D32_SFLOAT_S8_UINT,
    ] {
        let desc = TextureDesc {
            width: 8,
            height: 8,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format,
            usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        };
        let resource = D3D12Device::texture_desc(&desc)
            .expect("the depth texture description must build")
            .Format;
        let want = convert::typeless_base(format)
            .expect("every depth format of the table has a typeless base");
        assert_eq!(
            resource, want,
            "{format:?} must be created as typeless {want:?}, not as {resource:?}"
        );
    }

    // Non-depth formats keep their typed format: the typeless base
    // exists only for the depth family.
    for format in [
        Format::RGBA8_UNORM,
        Format::B8G8R8A8_UNORM,
        Format::R32_SFLOAT,
        Format::RGBA32_SFLOAT,
    ] {
        let desc = TextureDesc {
            width: 8,
            height: 8,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format,
            usage: TextureUsage::TRANSFER_SRC,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        };
        let resource = D3D12Device::texture_desc(&desc)
            .expect("the color texture description must build")
            .Format;
        let want = convert::dxgi_format(format)
            .expect("every color format of the table has a DX12 format");
        assert_eq!(
            resource, want,
            "{format:?} is not a depth format: it must keep {want:?}, not {resource:?}"
        );
    }
}
