//! Per-layer and per-mip texture views on a real D3D11 device.
//!
//! `create_texture_view` used to refuse every window narrower than the whole
//! texture, and every view reused the texture's own handle. A view now owns
//! its descriptor window.

use crate::backend::d3d11::D3D11Backend;
use crate::backend::Backend;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::resource::{TextureDesc, TextureViewDesc, TextureViewType};
use crate::types::{
    Format, SampleCount, SharingMode, TextureAspectFlags, TextureDimensions, TextureUsage,
};

fn d3d11_test_device() -> Device {
    let backend = D3D11Backend::new(&RhiConfig::default()).unwrap();
    let devices = backend.enumerate_physical_devices().unwrap();
    backend
        .create_device(&devices[0], &DeviceDesc::default())
        .unwrap()
}

#[test]
fn a_per_layer_per_mip_view_is_created_with_its_own_backing() {
    let device = d3d11_test_device();
    let texture = device
        .create_texture_from_desc(&TextureDesc {
            width: 16,
            height: 16,
            depth: 1,
            mip_levels: 4,
            array_layers: 4,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::SAMPLED | TextureUsage::COLOR_ATTACHMENT,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
        .expect("a 4-layer, 4-mip 2D texture");
    let view = device
        .create_texture_view(
            &texture,
            &TextureViewDesc {
                format: None,
                view_type: TextureViewType::D2Array,
                aspects: TextureAspectFlags::COLOR,
                base_mip_level: 1,
                mip_level_count: 2,
                base_array_layer: 1,
                array_layer_count: 2,
                ..Default::default()
            },
        )
        .expect("a windowed view is supported now");
    assert!(view.has_gpu_backing());
    assert_ne!(
        view.backend().unwrap().handle,
        texture.backend().unwrap().handle,
        "a windowed view cannot reuse the whole-texture handle"
    );
    device.release_texture_view(&view);
    device.release_texture(&texture);
}
