use super::*;

fn test_connection() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

#[test]
fn a_heartbeat_sample_names_the_send_it_answers() {
    let conn = test_connection();
    let first = conn.heartbeat_token();
    let second = conn.heartbeat_token();
    assert_ne!(first, second, "each send gets its own token");
    assert!(
        conn.resolve_heartbeat(first).is_some(),
        "the first send is resolvable"
    );
    assert!(
        conn.resolve_heartbeat(first).is_none(),
        "one token resolves once; a retransmitted ack cannot be priced twice"
    );
    assert!(conn.resolve_heartbeat(second).is_some());
    assert!(conn.resolve_heartbeat(f64::NAN).is_none());
    assert!(conn.resolve_heartbeat(-1.0).is_none());
    assert!(
        conn.resolve_heartbeat(999_999.0).is_none(),
        "an unknown token names no send"
    );
}

#[test]
fn the_outstanding_token_list_is_bounded() {
    let conn = test_connection();
    let first = conn.heartbeat_token();
    for _ in 0..(HeartbeatTracker::MAX_OUTSTANDING + 2) {
        conn.heartbeat_token();
    }
    assert!(
        conn.resolve_heartbeat(first).is_none(),
        "the oldest send must be evicted, or a silent peer grows the list"
    );
}

/// A heartbeat that sat in the retransmit ledger for a whole RTO and was
/// then resent must be priced from the resend. Pricing it from the first
/// transmission added the RTO to the sample and inflated the EWMA.
#[test]
fn a_retransmitted_heartbeat_is_priced_from_the_resend() {
    let conn = test_connection();
    let sent = conn.send_heartbeat().expect("heartbeat serializes");
    let token = HeartbeatPacket::deserialize(&sent.payload)
        .expect("our own heartbeat parses")
        .client_time;

    // The RTO has elapsed since the original send.
    {
        let mut inner = conn.heartbeat_tracker.inner.lock();
        inner.outstanding.front_mut().expect("one send").1 =
            Instant::now() - Duration::from_secs(1);
    }

    let retransmits = conn.collect_retransmits_with(Duration::ZERO, 10, 16);
    assert_eq!(retransmits.len(), 1, "the heartbeat is retransmitted");

    let sample = conn
        .resolve_heartbeat(token)
        .expect("the ack resolves against the retransmitted send");
    assert!(
        sample < Duration::from_millis(200),
        "the RTO leaked into the RTT sample: {sample:?}"
    );
}

#[test]
fn a_heartbeat_ack_advertises_the_real_ack_pair() {
    // Bug №982: `ack` echoed the heartbeat's own sequence while the
    // bitfield was relative to `hcr`. The peer reads both halves against
    // one base, so the pair described sequences it had not seen.
    let conn = test_connection();
    for seq in [1u32, 2, 4] {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    let (ack, bits) = conn.ack_info();
    let mut packets = conn.send_heartbeat_ack(0.0).expect("the ack serializes");
    let packet = packets.pop().expect("one datagram");

    assert_eq!(packet.header.ack, ack, "ack must be the real mark");
    assert_eq!(packet.header.ack_bitfield, bits, "bits must share the base");
    assert_eq!(
        PacketType::from_u8(packet.header.packet_type),
        Some(PacketType::HeartbeatAck)
    );
}

#[test]
fn a_heartbeat_ack_is_liveness_and_enters_no_reliable_ledger() {
    // Bug №992: the answer went out `ReliableOrdered` without
    // `track_reliable`/`register_reliable_send`, so the receiver waited
    // for a reliable sequence this side would never resend.
    let sender = test_connection();
    let mut packets = sender.send_heartbeat_ack(0.0).expect("the ack serializes");
    let packet = packets.pop().expect("one datagram");
    let channel = channel_from_u8(packet.header.channel);

    assert_eq!(channel, ChannelType::UnreliableSequenced);

    let receiver = test_connection();
    assert_eq!(
        receiver.track_received_reliable(packet.header.sequence, channel),
        None,
        "unreliable traffic must not be tracked"
    );
    assert_eq!(
        receiver.ack_info(),
        (0, 0),
        "an ack must not create a hole the sender never fills"
    );
}

#[test]
fn a_wildly_late_rtt_sample_is_clamped() {
    // Bug №176: unclamped, one late ack permanently inflated the average
    // used for interpolation and resync pacing.
    let start = Duration::from_millis(50);
    let late = smooth_rtt(start, Duration::from_secs(30));
    assert!(
        late <= RTT_MAX,
        "a 30 s sample must not survive smoothing, got {late:?}"
    );
    assert!(late > start, "but the average should still move upward");
}

#[test]
fn a_zero_rtt_sample_is_floored() {
    let zero = smooth_rtt(Duration::from_millis(50), Duration::ZERO);
    assert!(
        zero >= RTT_MIN,
        "a zero sample must not drag the average to zero, got {zero:?}"
    );
}

#[test]
fn rtt_smoothing_converges_on_a_steady_sample() {
    let mut current = Duration::from_millis(100);
    let sample = Duration::from_millis(40);
    for _ in 0..200 {
        current = smooth_rtt(current, sample);
    }
    let drift = current.abs_diff(sample);
    assert!(
        drift < Duration::from_millis(2),
        "EWMA must settle on a steady sample, got {current:?}"
    );
}

#[test]
fn a_heartbeat_stamp_actually_moves() {
    // Bug №176, server side: `update_heartbeat` was never called there, so
    // the stamp sat at construction time and elapsed() grew forever.
    //
    // No sleep: the earlier version slept 5 ms and then demanded that
    // less than 5 ms had passed since the refresh, which is a flaky proxy
    // on a loaded machine. Backdate the stamp instead and assert it moved
    // forward by real time.
    let conn = test_connection();
    let stale = Instant::now()
        .checked_sub(Duration::from_secs(10))
        .unwrap_or_else(Instant::now);
    *conn.last_heartbeat.lock() = stale;
    let before = *conn.last_heartbeat.lock();
    conn.update_heartbeat();
    let after = *conn.last_heartbeat.lock();
    assert!(
        after > before,
        "the send stamp must be refreshed: {before:?} -> {after:?}"
    );
}
