use super::*;

// Bug №710: the queue's own contract — dedupe, cap, FIFO admission with
// a budget, and the pruning of dead ids — tested on the bare type. The
// admission stage that consumes it is tested in
// `first_full_admission_tests`.

#[test]
fn discovery_of_one_client_queues_it_exactly_once() {
    let mut q = FirstFullQueue::default();
    assert!(q.push(7));
    // The same client is discovered again next round while still waiting:
    // a second copy would double its place in the line.
    assert!(!q.push(7));
    assert_eq!(q.waiting_len(), 1);
    assert_eq!(q.admit(1, |_| true), vec![7]);
    assert_eq!(q.waiting_len(), 0);
}

#[test]
fn the_queue_is_finite_even_under_a_never_ending_storm() {
    let mut q = FirstFullQueue::default();
    for id in 0..FirstFullQueue::CAP as u32 {
        assert!(q.push(id));
    }
    // The 257th simultaneously waiting client is refused instead of
    // growing the line: it will be re-discovered the next round, when
    // earlier clients have been admitted and the queue has room again.
    assert!(!q.push(FirstFullQueue::CAP as u32));
    assert_eq!(q.waiting_len(), FirstFullQueue::CAP);
}

#[test]
fn admission_respects_the_budget_and_keeps_the_line() {
    let mut q = FirstFullQueue::default();
    for id in 1..=6u32 {
        q.push(id);
    }
    assert_eq!(q.admit(4, |_| true), vec![1, 2, 3, 4]);
    assert_eq!(q.waiting_len(), 2);
    // FIFO order is preserved for the rest of the line.
    assert_eq!(q.admit(4, |_| true), vec![5, 6]);
    assert_eq!(q.waiting_len(), 0);
}

#[test]
fn a_dead_queued_client_is_pruned_without_costing_a_slot() {
    let mut q = FirstFullQueue::default();
    for id in 1..=4u32 {
        q.push(id);
    }
    // Client 1 disconnected while queued. It must neither be admitted
    // (an unready base is the №164 shape) nor consume a budget slot —
    // the budget belongs to the clients who can actually start.
    let alive = |id: u32| id != 1;
    assert_eq!(q.admit(2, alive), vec![2, 3]);
    assert_eq!(q.waiting_len(), 1);
    assert_eq!(q.admit(2, alive), vec![4]);
    assert_eq!(q.waiting_len(), 0);
}
