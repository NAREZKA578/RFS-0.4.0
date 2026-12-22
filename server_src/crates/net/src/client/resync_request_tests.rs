//! Bug №267 (A): the client-side arming of a resync request.
//!
//! A stalled layer must ask once (not once per rejected delta), the ask
//! must survive until the receive loop drains it, and the drain must hand
//! back exactly the layers that were armed.

use super::*;

#[test]
fn the_first_arm_fires_immediately() {
    let channel = ResyncRequestChannel::new();
    assert!(
        channel.arm(0),
        "a fresh client must not wait out the cooldown before its first ask"
    );
}

#[test]
fn the_cooldown_blocks_an_immediate_re_arm() {
    let channel = ResyncRequestChannel::new();
    assert!(channel.arm(0));
    assert!(
        !channel.arm(0),
        "a long stall must ask once per cooldown, not once per rejected delta"
    );
    assert!(channel.arm(1), "the cooldown is per layer");
}

#[test]
fn an_armed_layer_is_due_exactly_once() {
    let channel = ResyncRequestChannel::new();
    channel.arm(2);
    assert_eq!(channel.take_due(), vec![2]);
    assert!(
        channel.take_due().is_empty(),
        "a drained arm must not come back on its own"
    );
}

#[test]
fn a_layer_outside_the_range_cannot_be_armed() {
    let channel = ResyncRequestChannel::new();
    assert!(!channel.arm(LAYER_COUNT));
    assert!(!channel.arm(usize::MAX));
    assert!(channel.take_due().is_empty());
}

#[test]
fn several_layers_can_be_due_at_once() {
    let channel = ResyncRequestChannel::new();
    channel.arm(0);
    channel.arm(3);
    let mut due = channel.take_due();
    due.sort_unstable();
    assert_eq!(due, vec![0, 3]);
}
