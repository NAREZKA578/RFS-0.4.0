use super::*;

#[test]
fn a_full_channel_defers_the_packet_instead_of_dropping_it() {
    let (tx, mut rx) = mpsc::channel::<u8>(1);
    let overflow = Mutex::new(VecDeque::new());
    let normal_overflow = Mutex::new(VecDeque::new());
    let (_normal_tx, mut normal_rx) = mpsc::channel::<u8>(1);
    let dropped = AtomicU64::new(0);

    assert_eq!(
        offer_outbox_item(&tx, &overflow, &dropped, 1),
        OutboxAdmission::Queued
    );
    assert_eq!(
        offer_outbox_item(&tx, &overflow, &dropped, 2),
        OutboxAdmission::Deferred,
        "a full outbox discarded a packet instead of recovering it"
    );
    assert_eq!(dropped.load(Ordering::Relaxed), 0);
    // The channel holds the OLDER packet: it must leave before the deferred
    // one, or the wire reorders the stream.
    assert_eq!(
        take_queued_outbox_item(&mut rx, &overflow, &mut normal_rx, &normal_overflow, false),
        Some((1, true))
    );
    assert_eq!(
        take_queued_outbox_item(&mut rx, &overflow, &mut normal_rx, &normal_overflow, false),
        Some((2, true))
    );
    assert_eq!(
        take_queued_outbox_item(&mut rx, &overflow, &mut normal_rx, &normal_overflow, false),
        None
    );
}

#[test]
fn critical_overflow_is_drained_before_normal_overflow() {
    let critical = Mutex::new(VecDeque::from(vec![10u8, 11]));
    let normal = Mutex::new(VecDeque::from(vec![20u8]));
    let (_critical_tx, mut critical_rx) = mpsc::channel::<u8>(1);
    let (_normal_tx, mut normal_rx) = mpsc::channel::<u8>(1);
    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, false),
        Some((10, true))
    );
    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, false),
        Some((11, true))
    );
    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, false),
        Some((20, false))
    );
    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, false),
        None
    );
}

/// The fairness streak may serve one normal slot first, but it must not
/// reorder a class against itself: a normal channel still precedes its
/// overflow.
#[test]
fn force_normal_still_keeps_a_class_in_order() {
    let critical = Mutex::new(VecDeque::from(vec![10u8]));
    let normal = Mutex::new(VecDeque::from(vec![20u8]));
    let (critical_tx, mut critical_rx) = mpsc::channel::<u8>(1);
    let (normal_tx, mut normal_rx) = mpsc::channel::<u8>(1);
    normal_tx.try_send(19).unwrap();
    critical_tx.try_send(9).unwrap();

    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, true),
        Some((19, false)),
        "the fairness slot serves the normal channel first"
    );
    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, true),
        Some((20, false)),
        "the normal overflow comes after its channel"
    );
    assert_eq!(
        take_queued_outbox_item(&mut critical_rx, &critical, &mut normal_rx, &normal, true),
        Some((9, true))
    );
}

#[test]
fn the_recovery_queue_is_itself_bounded() {
    let (tx, _rx) = mpsc::channel::<u8>(1);
    let overflow = Mutex::new(VecDeque::new());
    let dropped = AtomicU64::new(0);
    assert_eq!(
        offer_outbox_item(&tx, &overflow, &dropped, 0),
        OutboxAdmission::Queued
    );
    for _ in 0..OUTBOX_OVERFLOW_LIMIT {
        assert_eq!(
            offer_outbox_item(&tx, &overflow, &dropped, 7u8),
            OutboxAdmission::Deferred
        );
    }
    assert_eq!(
        offer_outbox_item(&tx, &overflow, &dropped, 255),
        OutboxAdmission::Dropped,
        "the overflow grew without a bound"
    );
    assert_eq!(dropped.load(Ordering::Relaxed), 1);
}
