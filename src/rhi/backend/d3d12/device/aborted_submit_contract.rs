//! BUGS №760 contracts: an aborted `record` leaves the command list in
//! the recording state, and the next call's allocator reset fails with
//! 0x80004005 — every later refusal afterwards surfaces as that garbage
//! allocator error instead of the honest one. The cleanup closes the
//! discarded list and clears the allocator's pending state, and the
//! contracts here prove the pair survives an aborted record on a real
//! device.
use super::*;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::{D3D12CreateDevice, ID3D12Device};

fn direct_trio() -> (
    ID3D12Device,
    ID3D12CommandAllocator,
    ID3D12GraphicsCommandList,
) {
    let mut device: Option<ID3D12Device> = None;
    unsafe { D3D12CreateDevice::<_, ID3D12Device>(None, D3D_FEATURE_LEVEL_12_0, &mut device) }
        .expect("the contract device must come up on feature level 12.0");
    let device = device.expect("D3D12CreateDevice returned no device");
    let allocator: ID3D12CommandAllocator = unsafe {
        device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT)
    }
    .expect("the contract allocator must come up");
    let list: ID3D12GraphicsCommandList = unsafe {
        device.CreateCommandList::<_, _, ID3D12GraphicsCommandList>(
            0,
            D3D12_COMMAND_LIST_TYPE_DIRECT,
            &allocator,
            None,
        )
    }
    .expect("the contract list must come up");
    (device, allocator, list)
}

#[test]
fn an_aborted_list_must_not_poison_the_next_submit() {
    let (device, allocator, list) = direct_trio();
    let _ = device;
    // A freshly created list sits in the recording state, the same state
    // `submit_sequential` leaves after a refused `record`.
    D3D12Device::discard_aborted_list(&list, &allocator);
    unsafe { allocator.Reset() }.expect(
        "the scavenged iterator must leave the allocator reusable: the \
         0x80004005 of a poisoned allocator is the mask that turns every \
         later refusal into garbage (BUGS №760)",
    );
    unsafe { list.Reset(&allocator, None) }.expect(
        "the next submit's command list reset must succeed after an \
         aborted record was cleaned up",
    );
}
