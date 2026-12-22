//! E2: the raw `(kind, handle)` release surface on a real D3D11 device.
//!
//! `backend()` is crate-private, so the kind-matching half of the
//! contract cannot be reached from the client tests. The old release
//! ignored the kind and removed whatever handle it was handed; these
//! contracts pin that a mismatched kind no longer destroys the object.

use crate::backend::common::ReleaseKind;
use crate::backend::d3d11::D3D11Backend;
use crate::backend::Backend;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::types::{BufferUsage, Format, TextureUsage};

fn d3d11_test_device() -> Device {
    let b = D3D11Backend::new(&RhiConfig::default()).unwrap();
    let devices = b.enumerate_physical_devices().unwrap();
    b.create_device(&devices[0], &DeviceDesc::default())
        .unwrap()
}

#[test]
fn release_removes_only_the_matching_kind() {
    let device = d3d11_test_device();
    let backend = device.backend_resource().unwrap();
    let before = device.tracked_object_count();
    let buffer = device
        .create_buffer(256, BufferUsage::UNIFORM, true)
        .unwrap();
    let texture = device
        .create_texture(
            8,
            8,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
            1,
        )
        .unwrap();
    assert_eq!(device.tracked_object_count(), before + 2);

    let buffer_handle = buffer.backend().unwrap().handle;
    let texture_handle = texture.backend().unwrap().handle;
    // The defect: an Image release over a buffer handle removed the
    // buffer from the table. It must be a no-op now.
    backend.release(ReleaseKind::Image, buffer_handle);
    assert_eq!(
        device.tracked_object_count(),
        before + 2,
        "an Image release over a buffer handle must not destroy the buffer"
    );
    backend.release(ReleaseKind::Buffer, texture_handle);
    assert_eq!(
        device.tracked_object_count(),
        before + 2,
        "a Buffer release over a texture handle must be a no-op"
    );

    backend.release(ReleaseKind::Buffer, buffer_handle);
    assert_eq!(device.tracked_object_count(), before + 1);
    backend.release(ReleaseKind::Image, texture_handle);
    assert_eq!(device.tracked_object_count(), before);
    device.wait_idle().unwrap();
}
