//! Cube layer counting and multisample refusals on a real D3D11 device.
//!
//! A cube's `array_layers` is a face count; the creator used to multiply it
//! by six again. And `sample_count > 1` was only checked on the 2D branch:
//! 1D and 3D textures silently dropped to one sample.

use crate::backend::d3d11::D3D11Backend;
use crate::backend::Backend;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::error::RhiError;
use crate::resource::TextureDesc;
use crate::types::{Format, SampleCount, SharingMode, TextureDimensions, TextureUsage};

fn d3d11_test_device() -> Device {
    let backend = D3D11Backend::new(&RhiConfig::default()).unwrap();
    let devices = backend.enumerate_physical_devices().unwrap();
    backend
        .create_device(&devices[0], &DeviceDesc::default())
        .unwrap()
}

fn desc(dimensions: TextureDimensions, layers: u32, samples: SampleCount) -> TextureDesc {
    TextureDesc {
        width: 8,
        height: 8,
        depth: 1,
        mip_levels: 1,
        array_layers: layers,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::SAMPLED,
        sample_count: samples,
        dimensions,
        sharing_mode: SharingMode::Exclusive,
        queue_family_indices: Vec::new(),
    }
}

#[test]
fn a_cube_texture_has_one_resource_layer_per_face() {
    let device = d3d11_test_device();
    let texture = device
        .create_texture_from_desc(&desc(TextureDimensions::Cube, 6, SampleCount::X1))
        .expect("a six-face cube");
    for face in 0..6 {
        device
            .download_texture(&texture, 0, face)
            .unwrap_or_else(|e| panic!("face {face} is inside the cube: {e}"));
    }
    assert!(
        device.download_texture(&texture, 0, 6).is_err(),
        "a six-face cube has no seventh layer; a 36-layer resource would"
    );
    device.release_texture(&texture);
}

#[test]
fn multisampling_is_refused_for_every_dimension_d3d11_cannot_create_it_for() {
    let device = d3d11_test_device();
    for dimensions in [
        TextureDimensions::D1,
        TextureDimensions::D2,
        TextureDimensions::D3,
    ] {
        let mut texture = desc(dimensions, 1, SampleCount::X2);
        match dimensions {
            TextureDimensions::D1 => texture.height = 1,
            TextureDimensions::D3 => texture.depth = 4,
            _ => {}
        }
        let error = device
            .create_texture_from_desc(&texture)
            .expect_err("multisampled textures are not supported by D3D11 here");
        assert!(
            matches!(error, RhiError::NotSupported(_)),
            "{dimensions:?}: expected an honest NotSupported, got {error:?}"
        );
    }
}
