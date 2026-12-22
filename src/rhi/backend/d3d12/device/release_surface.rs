//! Bug №731: the raw `(kind, handle)` release surface.
//!
//! `backend()` is private to this crate by design — `Device::release_many`
//! takes resource references instead — so the kind-matching half of the
//! release contract cannot be reached from the client tests without
//! exposing handles. It is checked here, where the handle table itself
//! decides what a release is.

use crate::backend::common::ReleaseKind;
use crate::backend::d3d12::D3D12Backend;
use crate::backend::Backend;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::types::{BufferUsage, Format, TextureUsage};

fn d3d12_test_device() -> Device {
    let b = D3D12Backend::new(&RhiConfig::default()).unwrap();
    let devices = b.enumerate_physical_devices().unwrap();
    b.create_device(&devices[0], &DeviceDesc::default())
        .unwrap()
}

/// A release must remove the entry whose kind matches the handle it was
/// given, stay a no-op for a kind mismatch, an unknown handle, and a
/// repeat, and clear the texture through the public red-texture path.
#[test]
fn release_removes_only_the_matching_kind() {
    let device = d3d12_test_device();
    let backend = device.backend_resource().unwrap();
    let before = device.tracked_object_count();

    // The host-visible buffer lands in the UPLOAD heap with a persistent
    // mapping, so its release also exercises the unmap-before-drop path.
    let buffer = device
        .create_buffer(256, BufferUsage::UNIFORM, true)
        .unwrap();
    let texture = device
        .create_texture(8, 8, 1, Format::RGBA8_UNORM, TextureUsage::TRANSFER_SRC, 1)
        .unwrap();
    assert_eq!(
        device.tracked_object_count(),
        before + 2,
        "the created buffer and texture must be tracked"
    );

    // A kind that does not own the handle must not release it: the
    // handle vocabulary and the handle table must agree, or a stray call
    // would destroy an object of the wrong kind.
    backend.release(
        ReleaseKind::Image,
        buffer
            .backend()
            .expect("the buffer has a GPU backing")
            .handle,
    );
    assert_eq!(
        device.tracked_object_count(),
        before + 2,
        "an Image release over a buffer handle must be a no-op"
    );
    backend.release(
        ReleaseKind::Buffer,
        texture
            .backend()
            .expect("the texture has a GPU backing")
            .handle,
    );
    assert_eq!(
        device.tracked_object_count(),
        before + 2,
        "a Buffer release over a texture handle must be a no-op"
    );

    // Matching kinds release exactly one entry each, and a repeated
    // release must not re-insert or panic.
    backend.release(
        ReleaseKind::Buffer,
        buffer
            .backend()
            .expect("the buffer has a GPU backing")
            .handle,
    );
    assert_eq!(
        device.tracked_object_count(),
        before + 1,
        "the released buffer must leave the handle table"
    );
    backend.release(
        ReleaseKind::Buffer,
        buffer
            .backend()
            .expect("the buffer has a GPU backing")
            .handle,
    );
    assert_eq!(
        device.tracked_object_count(),
        before + 1,
        "a repeated release must stay harmless"
    );

    device.release_texture(&texture);
    assert_eq!(
        device.tracked_object_count(),
        before,
        "the released texture must leave the handle table"
    );
}

/// The summary must keep reporting the truth after releases: the counting
/// side reads the same handle table the release side edits.
#[test]
fn release_texture_summary_reports_the_removal() {
    let device = d3d12_test_device();
    let texture = device
        .create_texture(8, 8, 1, Format::RGBA8_UNORM, TextureUsage::TRANSFER_SRC, 1)
        .unwrap();
    assert_eq!(tracked_textures_of(&device), 1);
    device.release_texture(&texture);
    assert_eq!(tracked_textures_of(&device), 0);
}

/// Bug #979: a release must not destroy or recycle anything when the
/// idle wait failed. The old path ignored the wait result (`.ok()`) and
/// removed the handle anyway, so this test goes RED without the fix:
/// the tracked count drops by one.
#[test]
fn a_failed_idle_wait_keeps_the_release_batch_tracked() {
    let device = d3d12_test_device();
    let backend = device.backend_resource().unwrap();
    let buffer = device
        .create_buffer(256, BufferUsage::UNIFORM, true)
        .unwrap();
    let handle = buffer
        .backend()
        .expect("the buffer has a GPU backing")
        .handle;
    let before = device.tracked_object_count();

    super::FAIL_NEXT_WAIT.with(|flag| flag.set(true));
    backend.release(ReleaseKind::Buffer, handle);
    assert_eq!(
        device.tracked_object_count(),
        before,
        "a failed idle wait must keep the batch tracked instead of \
         destroying it under the GPU"
    );

    // The retry (wait healthy again) releases it for real.
    backend.release(ReleaseKind::Buffer, handle);
    assert_eq!(
        device.tracked_object_count(),
        before - 1,
        "the retried release must remove the handle"
    );
}

/// The batch must take the submit lock: the guard's exclusivity is
/// unit-tested, but only the call site proves it is actually taken
/// around a release.
#[test]
fn a_release_batch_takes_the_submit_lock() {
    let device = d3d12_test_device();
    let backend = device.backend_resource().unwrap();
    let buffer = device
        .create_buffer(256, BufferUsage::UNIFORM, true)
        .unwrap();
    let handle = buffer
        .backend()
        .expect("the buffer has a GPU backing")
        .handle;
    let before = super::RELEASE_BATCHES.with(|count| count.get());
    backend.release(ReleaseKind::Buffer, handle);
    assert_eq!(
        super::RELEASE_BATCHES.with(|count| count.get()),
        before + 1,
        "release_many must run its batch under the submit lock"
    );
}

/// Read the tracked-texture part of the summary without parsing the
/// string: the release side must edit the entry the summary counts, and
/// the public count is the closest observable to it.
fn tracked_textures_of(device: &Device) -> usize {
    let summary = device.tracked_object_summary();
    match summary.rsplit_once("textures: ") {
        Some((_, tail)) => tail
            .split(',')
            .next()
            .and_then(|head| head.trim().parse::<usize>().ok())
            .unwrap_or(usize::MAX),
        None => usize::MAX,
    }
}
