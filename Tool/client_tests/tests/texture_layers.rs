//! Can a multi-layer texture be filled and read back layer by layer?
//!
//! `upload_texture` refused `array_layers > 1`, so a cube map could be created
//! but never hold data: `TextureLoader::load_cube` uploaded six white faces and
//! silently got `None`. The fix copies each (plane, mip, layer) from its own
//! region; this test is the proof that layer N holds layer N's bytes and not
//! the first layer repeated.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::png::encode_rgba8;
use rfs_client::render::textures::loader::TextureLoader;
use rhi::core::device::DeviceDesc;
use rhi::types::{Features, Format, SampleCount, SharingMode, TextureDimensions, TextureUsage};
use rhi::{RhiConfig, TextureDesc};

fn open_device() -> Arc<rhi::Device> {
    let backend = rhi::backend::create_backend(&RhiConfig {
        validation: true,
        ..RhiConfig::default()
    })
    .expect("backend");
    let devices = backend.enumerate_physical_devices().expect("enumerate");
    assert!(!devices.is_empty(), "no Vulkan device available");
    Arc::new(
        backend
            .create_device(
                &devices[0],
                &DeviceDesc {
                    features: Features::default(),
                    ..Default::default()
                },
            )
            .expect("create device"),
    )
}

#[test]
fn every_layer_holds_its_own_bytes() {
    let device = open_device();
    let layer_count = 6u32;
    let texture = device
        .create_texture_from_desc(&TextureDesc {
            width: 2,
            height: 2,
            depth: 1,
            mip_levels: 1,
            array_layers: layer_count,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: vec![],
        })
        .expect("the layered texture must be created");

    // One solid colour per layer, layer after layer.
    let colour = |layer: u32| (layer as u8 + 1) * 10;
    let mut data = Vec::new();
    for layer in 0..layer_count {
        for _ in 0..4 {
            data.extend_from_slice(&[colour(layer), colour(layer), colour(layer), 255]);
        }
    }
    device
        .upload_texture(&texture, &data)
        .expect("a multi-layer upload must succeed");

    let mut layers = Vec::new();
    for layer in 0..layer_count {
        let bytes = device
            .download_texture(&texture, 0, layer)
            .expect("download layer");
        assert!(
            bytes.chunks_exact(4).all(|px| px[0] == colour(layer)),
            "layer {layer} holds {:?}, expected {}",
            bytes.first(),
            colour(layer)
        );
        layers.push(bytes);
    }
    // Negative control: the layers really differ, so the assertions above
    // cannot pass on a texture where every layer got the first one's data.
    assert_ne!(layers[0], layers[1]);
    assert_ne!(layers[1], layers[5]);
}

/// The cube loader end to end: six real PNG files become six distinct faces.
/// It used to upload white placeholder data for every face.
#[test]
fn a_cube_map_loads_six_distinct_faces() {
    let device = open_device();
    let dir = std::env::temp_dir().join(format!("rfs-cube-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let colours: [[u8; 4]; 6] = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [0, 255, 255, 255],
        [255, 0, 255, 255],
    ];
    let mut paths = Vec::new();
    for (face, colour) in colours.iter().enumerate() {
        let pixels: Vec<u8> = colour.iter().copied().cycle().take(2 * 2 * 4).collect();
        let path = dir.join(format!("face{face}.png"));
        std::fs::write(&path, encode_rgba8(2, 2, &pixels)).expect("write png");
        paths.push(path);
    }
    let face_paths: [&Path; 6] = std::array::from_fn(|index| paths[index].as_path());

    let mut loader = TextureLoader::new();
    loader.set_device(device.clone());
    let cube = loader
        .load_cube(face_paths, &device)
        .expect("six same-sized faces load");

    for (face, colour) in colours.iter().enumerate() {
        let bytes = device
            .download_texture(cube.rhi_texture(), 0, face as u32)
            .expect("download face");
        assert_eq!(&bytes[..4], colour, "face {face} holds the wrong colour");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
