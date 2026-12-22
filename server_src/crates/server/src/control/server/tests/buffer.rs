//! №755: the control-plane queues expanded with the rest of the order.

#[test]
fn the_control_buffer_budget_is_pinned() {
    assert_eq!(super::super::QUEUE_CAP, 256);
    assert_eq!(crate::control::ring::SUBSCRIBER_QUEUE, 4096);
    assert_eq!(crate::control::journal::RING_CAP, 2048);
}
