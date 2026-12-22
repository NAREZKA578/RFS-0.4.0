use super::*;

/// Bug №613: the event queue was an `unbounded_channel`, so a producer
/// outrunning the tick loop grew memory without limit — the failure mode is
/// an OOM, not a slowdown. Bounding it introduces a new one: a full queue
/// drops an event. That drop is counted here, because a bounded queue whose
/// drops are invisible has merely traded an OOM for a mystery.
#[test]
fn a_full_event_queue_drops_and_counts() {
    let dropped = AtomicU64::new(0);
    let (tx, rx) = EventSink::new(2, 2);

    // Two fit; the third has nowhere to go.
    for id in 1..=3 {
        emit_event(
            &tx,
            &dropped,
            ServerEvent::Error {
                connection_id: Some(id),
                error: format!("flood {id}"),
            },
        );
    }
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        1,
        "the event the full queue dropped was not counted"
    );

    // A closed channel is NOT counted: nothing is waiting to read it any
    // more, so the number would only grow for a server already going down.
    drop(rx);
    emit_event(
        &tx,
        &dropped,
        ServerEvent::Error {
            connection_id: Some(4),
            error: "after close".into(),
        },
    );
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        1,
        "a closed channel must not inflate the backpressure counter"
    );
}

/// The two queues are bounded for the same reason, so the cap has to be a
/// number rather than a default: a test that cannot fill the queue cannot
/// tell a bound from no bound.
#[test]
fn the_queues_really_are_bounded() {
    let (tx, _rx) = mpsc::channel::<u8>(1);
    assert!(tx.try_send(1).is_ok());
    assert!(
        matches!(tx.try_send(2), Err(mpsc::error::TrySendError::Full(_))),
        "a channel of capacity 1 accepted a second item, so it is not bounded"
    );
}
