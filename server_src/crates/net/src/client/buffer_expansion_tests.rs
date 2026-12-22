use super::*;

/// №755: the merge-base ring and the interpolator both build from this
/// default; the size is the client's resident snapshot budget.
#[test]
fn the_client_ring_default_is_pinned() {
    assert_eq!(ClientConfig::default().snapshot_history, 512);
}
