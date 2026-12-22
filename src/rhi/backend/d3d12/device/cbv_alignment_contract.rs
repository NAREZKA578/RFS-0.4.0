//! BUGS №761's rule: D3D12 requires a constant buffer view's
//! `SizeInBytes` to be a multiple of 256. A sixteen-byte cbuffer range
//! written raw faulted the device — the removal surfaced on the next
//! pipeline creation as 0x887A0005 in the descriptor-table pixel test.
//! The rounded view covers the padding, the shader reads the same first
//! bytes.
use super::*;

#[test]
fn the_view_size_rounds_declared_bytes_up_to_the_alignment() {
    assert_eq!(
        D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT, 256,
        "the D3D12 constant buffer alignment this rule adjusts to is 256"
    );
    assert_eq!(
        D3D12Device::cbv_view_size(16),
        256,
        "a 16-byte cbuffer range must write a 256-byte view — the raw 16 \
         is the fault D3D12 names (BUGS №761)"
    );
    assert_eq!(
        D3D12Device::cbv_view_size(255),
        256,
        "one byte under the alignment rounds up to a full window"
    );
    assert_eq!(
        D3D12Device::cbv_view_size(256),
        256,
        "an already aligned range stays itself"
    );
    assert_eq!(
        D3D12Device::cbv_view_size(257),
        512,
        "one byte over the alignment grows the window by one more"
    );
}
