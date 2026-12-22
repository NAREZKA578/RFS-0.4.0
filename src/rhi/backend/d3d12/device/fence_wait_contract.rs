//! Bugs №376/№377: the fence arithmetic must not wrap and the wait must
//! stop on a removed device instead of spinning on `u64::MAX`.

use super::*;

#[test]
fn bug_376_the_fence_value_never_wraps() {
    assert_eq!(D3D12Device::next_fence_value(41).unwrap(), 42);
    assert_eq!(
        D3D12Device::next_fence_value(u64::MAX - 1).unwrap(),
        u64::MAX
    );
    let exhausted = D3D12Device::next_fence_value(u64::MAX).unwrap_err();
    assert!(
        format!("{exhausted}").contains("u64::MAX"),
        "the error must name the exhausted counter, got: {exhausted}"
    );
}

#[test]
fn bug_377_a_removed_device_is_not_a_pending_wait() {
    assert_eq!(fence_poll(u64::MAX, 7), FencePoll::DeviceLost);
    // The normal cases keep their meaning.
    assert_eq!(fence_poll(7, 7), FencePoll::Reached);
    assert_eq!(fence_poll(8, 7), FencePoll::Reached);
    assert_eq!(fence_poll(6, 7), FencePoll::Pending);
}
