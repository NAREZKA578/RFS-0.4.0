//! D3D12 resource-contract regressions.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use rhi::backend::d3d12::D3D12Backend;
use rhi::backend::Backend;
use rhi::config::RhiConfig;
use rhi::core::device::{Device, DeviceDesc};
use rhi::resource::TextureDesc;
use rhi::types::{Format, SampleCount, SharingMode, TextureDimensions, TextureUsage};

fn d3d12_test_device() -> Option<Device> {
    let b = D3D12Backend::new(&RhiConfig::default()).ok()?;
    let devices = b.enumerate_physical_devices().ok()?;
    let dev = b
        .create_device(devices.first()?, &DeviceDesc::default())
        .ok()?;
    Some(dev)
}

// D6: a block-compressed row is one BLOCK tall, not one texel. The download
// used to size its readback by the texel height (and hand-build a footprint
// the runtime refused), so this pins the driver-derived footprint on both a
// single mip and a mip chain.
#[test]
fn d3d12_block_compressed_texture_upload_download_round_trip() {
    let Some(device) = d3d12_test_device() else {
        eprintln!("skip: D3D12 device unavailable");
        return;
    };
    // 16x16 BC1 with two mips: mip0 is 4x4 blocks (128 bytes), mip1 is
    // 2x2 blocks (32 bytes).
    let texture = device
        .create_texture_from_desc(&TextureDesc {
            width: 16,
            height: 16,
            depth: 1,
            mip_levels: 2,
            array_layers: 1,
            format: Format::BC1_RGB_UNORM,
            usage: TextureUsage::TRANSFER_SRC | TextureUsage::TRANSFER_DST,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
        .unwrap();
    let data: Vec<u8> = (0..160u32).map(|i| (i * 37 % 251) as u8).collect();
    device.upload_texture(&texture, &data).unwrap();
    let mip0 = device.download_texture(&texture, 0, 0).unwrap();
    assert_eq!(mip0, data[..128], "D6: mip 0 is the block-row geometry");
    let mip1 = device.download_texture(&texture, 1, 0).unwrap();
    assert_eq!(mip1, data[128..], "D6: the mip's rows, not its texels");
}
