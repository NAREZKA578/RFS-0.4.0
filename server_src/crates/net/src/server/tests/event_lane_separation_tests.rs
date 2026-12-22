use super::*;

fn telemetry(id: u32) -> ServerEvent {
    ServerEvent::PacketSent {
        connection_id: id,
        packet_type: PacketType::Input,
        bytes: 64,
    }
}

#[test]
fn a_telemetry_flood_cannot_drop_a_critical_event() {
    let (sink, mut rx) = EventSink::new(1, 1);
    let dropped = AtomicU64::new(0);

    emit_event(&sink, &dropped, telemetry(1));
    emit_event(&sink, &dropped, telemetry(2));
    let after_flood = dropped.load(Ordering::Relaxed);
    assert_eq!(after_flood, 1, "the telemetry lane was not actually full");

    emit_event(
        &sink,
        &dropped,
        ServerEvent::ClientConnected {
            connection_id: 9,
            addr: "127.0.0.1:31801".parse().unwrap(),
            player_name: "tester".into(),
        },
    );
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        after_flood,
        "a telemetry flood evicted a critical event"
    );
    assert!(
        matches!(rx.try_recv().unwrap(), ServerEvent::ClientConnected { .. }),
        "the critical lane did not win at the consumer"
    );
}

#[test]
fn the_consumer_drains_critical_before_telemetry() {
    let (sink, mut rx) = EventSink::new(4, 4);
    let dropped = AtomicU64::new(0);
    emit_event(&sink, &dropped, telemetry(1));
    emit_event(
        &sink,
        &dropped,
        ServerEvent::ClientTimeout { connection_id: 7 },
    );
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientTimeout { .. }
    ));
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::PacketSent { .. }
    ));
}

#[test]
fn each_event_class_has_its_own_lane_and_bound() {
    let (sink, mut rx) = EventSink::with_lane_capacities(1, 1, 1, 1);
    let dropped = AtomicU64::new(0);
    let classes = [
        ServerEvent::ClientTimeout { connection_id: 1 }, // critical
        ServerEvent::ClientInput {
            connection_id: 1,
            input: rfs_core::packet::InputPacket {
                tick: 1,
                delta_time: 0.0,
                move_forward: 0.0,
                move_right: 0.0,
                move_up: 0.0,
                yaw: 0.0,
                pitch: 0.0,
                roll: 0.0,
                actions: rfs_core::packet::InputActions::NONE,
                station_interaction: None,
                session: 7,
            },
        }, // replication
        ServerEvent::BandwidthStats {
            connection_id: 1,
            stats: BandwidthStats::default(),
        }, // statistics
        ServerEvent::Error {
            connection_id: None,
            error: "diagnostic".into(),
        }, // diagnostics
    ];
    for event in classes {
        emit_event(&sink, &dropped, event);
    }
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        0,
        "a full class stole another class's slot"
    );
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientTimeout { .. }
    ));
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientInput { .. }
    ));
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::BandwidthStats { .. }
    ));
    assert!(matches!(rx.try_recv().unwrap(), ServerEvent::Error { .. }));
    assert!(rx.try_recv().is_err());
}

#[test]
fn a_critical_burst_is_deferred_before_it_is_dropped() {
    let (sink, mut rx) = EventSink::new(1, 1);
    let dropped = AtomicU64::new(0);
    for id in 1..=2 {
        emit_event(
            &sink,
            &dropped,
            ServerEvent::ClientTimeout { connection_id: id },
        );
    }
    assert_eq!(
        dropped.load(Ordering::Relaxed),
        0,
        "a momentarily full critical lane dropped instead of deferring"
    );
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientTimeout { connection_id: 1 }
    ));
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientTimeout { connection_id: 2 }
    ));

    // The second chance is bounded: a sustained flood is still counted.
    for id in 3..=(CRITICAL_EVENT_OVERFLOW_LIMIT + 4) as u32 {
        emit_event(
            &sink,
            &dropped,
            ServerEvent::ClientTimeout { connection_id: id },
        );
    }
    assert!(
        dropped.load(Ordering::Relaxed) > 0,
        "the critical overflow is unbounded"
    );
}

/// The overflow is the tail of the critical stream. Once an event was
/// deferred there, a newer event must not slip into the channel slot the
/// consumer just freed and overtake it.
#[test]
fn a_deferred_critical_event_is_not_overtaken_by_a_newer_one() {
    let (sink, mut rx) = EventSink::new(1, 1);
    let dropped = AtomicU64::new(0);
    emit_event(
        &sink,
        &dropped,
        ServerEvent::ClientConnected {
            connection_id: 1,
            addr: "127.0.0.1:31801".parse().unwrap(),
            player_name: "tester".into(),
        },
    );
    emit_event(
        &sink,
        &dropped,
        ServerEvent::ClientDisconnected {
            connection_id: 1,
            reason: DisconnectReason::ClientQuit,
        },
    );
    assert_eq!(dropped.load(Ordering::Relaxed), 0);

    // Free the channel slot; the Disconnected is still deferred.
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientConnected { .. }
    ));
    // A newer critical event arrives while the overflow is non-empty.
    emit_event(
        &sink,
        &dropped,
        ServerEvent::ClientTimeout { connection_id: 1 },
    );

    assert!(
        matches!(
            rx.try_recv().unwrap(),
            ServerEvent::ClientDisconnected { .. }
        ),
        "a newer critical event overtook the deferred older one"
    );
    assert!(matches!(
        rx.try_recv().unwrap(),
        ServerEvent::ClientTimeout { .. }
    ));
}
