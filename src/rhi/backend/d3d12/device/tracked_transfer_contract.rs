//! BUGS №1068: a device-local upload/download transitions through the
//! tracked state instead of a hardcoded COMMON pair. The preceding
//! recorded list leaves the buffer in VERTEX_AND_CONSTANT_BUFFER; with
//! the hardcoded pair the D3D12 debug layer rejects the barrier's
//! StateBefore and the command list fails to close.

use crate::backend::d3d12::D3D12Backend;
use crate::backend::Backend;
use crate::command::commands::Command;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::resource::BufferDesc;
use crate::sync::barrier::{BufferBarrier, PipelineBarrier};
use crate::types::{AccessFlags, BufferUsage, MemoryPropertyFlags, PipelineStage, SharingMode};

fn d3d12_test_device() -> Device {
    // No validation request here on purpose: the D3D12 debug layer is
    // process-global and, once enabled, poisons the other backends' tests
    // in the same process (a Vulkan presentation test aborts after it).
    // The barrier contract below is checked through the tracked
    // TRANSITIONS pairs, which do not need the debug layer.
    let backend = D3D12Backend::new(&RhiConfig::default()).unwrap();
    let devices = backend.enumerate_physical_devices().unwrap();
    backend
        .create_device(&devices[0], &DeviceDesc::default())
        .unwrap()
}

#[test]
fn a_transfer_after_a_recorded_barrier_starts_from_the_tracked_state() {
    let device = d3d12_test_device();
    let buffer = device
        .create_buffer_from_desc(&BufferDesc {
            size: 256,
            usage: BufferUsage::TRANSFER_SRC | BufferUsage::TRANSFER_DST,
            memory_flags: MemoryPropertyFlags::DEVICE_LOCAL,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
        .unwrap();
    let payload: Vec<u32> = (0..64).map(|i| 0x10_000 + i as u32).collect();
    device.upload_buffer::<u32>(&buffer, &payload).unwrap();

    // The recorded list commits VERTEX_AND_CONSTANT_BUFFER as the belief.
    let barrier = BufferBarrier {
        buffer: buffer.clone(),
        src_access: AccessFlags::NONE,
        dst_access: AccessFlags::UNIFORM_READ,
        ..Default::default()
    };
    device
        .submit_recorded(&[Command::PipelineBarrier(PipelineBarrier {
            src_stage: PipelineStage::TOP_OF_PIPE,
            dst_stage: PipelineStage::BOTTOM_OF_PIPE,
            buffer_barriers: vec![barrier],
            ..Default::default()
        })])
        .unwrap();

    // Both directions must start from the tracked state and restore it.
    // The transition pairs are the observable: the debug layer does not
    // fail the list on a wrong StateBefore for a buffer here, so a wrong
    // pair would go unnoticed at runtime.
    super::TRANSITIONS.with(|t| t.borrow_mut().clear());
    let out = device.download_buffer(&buffer, 0, 256).unwrap();
    let pairs = super::TRANSITIONS.with(|t| t.borrow().clone());
    let vertex =
        windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    assert!(
        pairs.contains(&(vertex, super::D3D12_RESOURCE_STATE_COPY_SOURCE)),
        "the download must transition from the tracked VERTEX_AND_CONSTANT_BUFFER, saw {pairs:?}"
    );
    assert!(
        pairs.contains(&(super::D3D12_RESOURCE_STATE_COPY_SOURCE, vertex)),
        "the download must restore the tracked state, saw {pairs:?}"
    );
    let back: Vec<u32> = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| u32::from_le_bytes(*c))
        .collect();
    assert_eq!(back, payload, "the download must not lose the payload");
    super::TRANSITIONS.with(|t| t.borrow_mut().clear());
    device.upload_buffer::<u32>(&buffer, &payload).unwrap();
    let pairs = super::TRANSITIONS.with(|t| t.borrow().clone());
    assert!(
        pairs.contains(&(vertex, super::D3D12_RESOURCE_STATE_COPY_DEST)),
        "the upload must transition from the tracked VERTEX_AND_CONSTANT_BUFFER, saw {pairs:?}"
    );
    assert!(
        pairs.contains(&(super::D3D12_RESOURCE_STATE_COPY_DEST, vertex)),
        "the upload must restore the tracked state, saw {pairs:?}"
    );
    device.wait_idle().unwrap();
}
