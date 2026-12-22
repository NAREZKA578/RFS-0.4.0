use super::*;
use crate::fragment::{make_fragments, FragmentAssembler};

fn test_connection() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

/// Exact copy of the receiver's predicate, so the test checks the real
/// contract rather than a re-statement of it.
fn is_seq_acked(seq: u32, ack: u32, bitfield: u32) -> bool {
    if seq == ack || !seq_is_newer(seq, ack) {
        return true;
    }
    let distance = seq.wrapping_sub(ack);
    distance <= MAX_RELIABLE_WINDOW && (bitfield & (1 << (distance & 31))) != 0
}

#[test]
fn in_order_reliable_advances_the_contiguous_mark() {
    let conn = test_connection();
    for seq in 1..=5 {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    let (ack, bits) = conn.ack_info();
    assert_eq!(ack, 5, "contiguous run must advance the cumulative mark");
    assert_eq!(bits, 0, "nothing outstanding above the mark");
}

#[test]
fn unreliable_traffic_never_advances_the_mark() {
    // Bug №167: this is the original defect — an unreliable packet bumped
    // the value peers treated as "everything up to here arrived".
    let conn = test_connection();
    conn.track_received_reliable(9, ChannelType::UnreliableSequenced);
    let (ack, _) = conn.ack_info();
    assert_eq!(ack, 0, "unreliable packets must not be acknowledged");

    // A reliable packet that arrives first cannot advance the mark either:
    // 1..=3 were never seen, so claiming them would be a lie. It is
    // reported as a gap instead.
    conn.track_received_reliable(4, ChannelType::ReliableOrdered);
    let (ack, bits) = conn.ack_info();
    assert_eq!(ack, 0);
    assert!(
        is_seq_acked(4, ack, bits),
        "the one reliable packet is still reported"
    );
    assert!(
        !is_seq_acked(1, ack, bits),
        "a packet never seen is not acknowledged"
    );
}

#[test]
fn an_unreliable_send_between_reliable_ones_leaves_no_hole() {
    // Bug №1059: both channel classes drew from one local counter, but
    // the receiver's tracker only ever sees reliable sequences. The
    // unreliable number therefore stayed a hole forever, `reliable_hcr`
    // froze at it, and the sender's ledger retransmitted up to its budget.
    let sender = test_connection();
    let first = sender.next_sequence(ChannelType::ReliableOrdered);
    let unreliable = sender.next_sequence(ChannelType::UnreliableSequenced);
    let second = sender.next_sequence(ChannelType::ReliableOrdered);

    assert_eq!(unreliable, 1, "the unreliable stream numbers itself");
    assert_eq!(
        second,
        first.wrapping_add(1),
        "an unreliable datagram must not consume a reliable number"
    );

    let receiver = test_connection();
    receiver.track_received_reliable(first, ChannelType::ReliableOrdered);
    receiver.track_received_reliable(unreliable, ChannelType::UnreliableSequenced);
    receiver.track_received_reliable(second, ChannelType::ReliableOrdered);
    let (ack, bits) = receiver.ack_info();
    assert_eq!(
        ack, second,
        "the cumulative mark must cover both reliable arrivals"
    );
    assert_eq!(bits, 0, "nothing stays outstanding above the mark");
}

#[test]
fn a_real_state_send_between_heartbeats_keeps_the_reliable_stream_contiguous() {
    // The same defect through the real builders, not the raw counter: a
    // State (unreliable) goes out between two Heartbeats (reliable), and
    // the peer must still be able to acknowledge the heartbeat pair
    // cumulatively.
    let conn = test_connection();
    let first = conn.send_heartbeat().expect("heartbeat serializes");
    let state = conn.send_state(StatePacket {
        server_tick: 1,
        server_time: 0.0,
        entities: Vec::new(),
        projectiles: Vec::new(),
    });
    assert!(!state.is_empty(), "the state send must reach the wire");
    let second = conn.send_heartbeat().expect("heartbeat serializes");

    assert_eq!(
        second.header.sequence,
        first.header.sequence.wrapping_add(1),
        "the interleaved unreliable send moved the reliable counter"
    );

    let receiver = test_connection();
    receiver.track_received_reliable(first.header.sequence, ChannelType::ReliableOrdered);
    receiver.track_received_reliable(second.header.sequence, ChannelType::ReliableOrdered);
    assert_eq!(
        receiver.ack_info(),
        (second.header.sequence, 0),
        "the heartbeat pair must be acknowledged cumulatively"
    );
}

#[test]
fn gap_is_reported_as_sack_bit_and_does_not_pin_the_queue() {
    let conn = test_connection();
    // 1,2 received, 3 lost, 4..7 received.
    for seq in [1u32, 2, 4, 5, 6, 7] {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    let (ack, bits) = conn.ack_info();
    assert_eq!(ack, 2, "mark stops at the gap");
    assert_ne!(bits, 0, "the received-above-gap sequences must be reported");

    // The whole point: everything after the lost packet is acked even
    // though the cumulative mark is stuck behind it.
    let mut still_pending: Vec<u32> = (1u32..=7)
        .filter(|seq| !is_seq_acked(*seq, ack, bits))
        .collect();
    still_pending.sort_unstable();
    assert_eq!(
        still_pending,
        vec![3],
        "only the genuinely lost sequence stays"
    );
}

#[test]
fn gap_filling_advances_the_mark_and_clears_the_bit() {
    let conn = test_connection();
    for seq in [1u32, 2, 4] {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    assert_eq!(conn.ack_info().0, 2);

    // The straggler shows up: the mark must jump and the bit disappear.
    conn.track_received_reliable(3, ChannelType::ReliableOrdered);
    let (ack, bits) = conn.ack_info();
    assert_eq!(ack, 4);
    assert_eq!(bits, 0);
}

#[test]
fn bit_layout_agrees_with_the_receiver_across_the_whole_window() {
    // Guards the off-by-one a hand-written bitfield invites: the sender's
    // mapping must equal the receiver's for every offset in the window.
    //
    // Offset 1 is deliberately absent: with a contiguous mark, a packet at
    // hcr+1 is absorbed into the mark the moment it arrives, so bit 1 can
    // never legitimately be set. `gap_filling_advances_the_mark_and_clears_
    // the_bit` covers that case.
    const BASE: u32 = 100;

    for offset in 2u32..=32 {
        let conn = test_connection();
        // Contiguous run up to BASE, then the missing BASE+1, then one
        // packet at BASE+offset.
        for seq in 1..=BASE {
            conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
        }
        conn.track_received_reliable(BASE + offset, ChannelType::ReliableOrdered);

        let (ack, bits) = conn.ack_info();
        assert_eq!(ack, BASE, "offset {offset}: mark must stall at the gap");
        assert!(
            is_seq_acked(BASE + offset, ack, bits),
            "offset {offset}: sender bit layout disagrees with the receiver"
        );
        assert!(
            !is_seq_acked(BASE + 1, ack, bits),
            "offset {offset}: the missing sequence must not be acknowledged"
        );
    }
}

#[test]
fn the_next_sequence_is_absorbed_into_the_mark() {
    // The counterpart of the note in `bit_layout_agrees_...`: offset 1 can
    // never appear as a SACK bit, because receiving hcr+1 advances hcr.
    let conn = test_connection();
    for seq in 1..=10 {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    conn.track_received_reliable(12, ChannelType::ReliableOrdered);
    assert_eq!(conn.ack_info(), (10, 1 << 2));

    // Filling 11 collapses both the mark and the 12 bit.
    conn.track_received_reliable(11, ChannelType::ReliableOrdered);
    assert_eq!(conn.ack_info(), (12, 0));
}

#[test]
fn duplicate_and_stale_packets_do_not_corrupt_the_mark() {
    let conn = test_connection();
    for seq in [1u32, 2, 3] {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    // Reordered retransmits of already-delivered sequences.
    for seq in [1u32, 2, 3, 2, 1] {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    let (ack, bits) = conn.ack_info();
    assert_eq!((ack, bits), (3, 0));
}

#[test]
fn gaps_beyond_the_window_do_not_grow_without_bound() {
    let conn = test_connection();
    for seq in 2u32..5000 {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    let (ack, bits) = conn.ack_info();
    assert_eq!(ack, 0, "mark stays behind the never-delivered 1");
    assert!(
        conn.tracked_gap_count() <= SACK_TRACKED_GAPS,
        "an attacker sending a flood of sequences must not grow the set without bound"
    );
    // The bitfield is 32 wide: far-out arrivals are not claimed as
    // acknowledged through bit aliasing (bit 0 is ack+32, not ack+4992).
    assert!(
        !is_seq_acked(4999, ack, bits),
        "a sequence beyond the SACK window was claimed as acknowledged"
    );
    // And the peer still makes progress: filling the hole at the mark
    // advances it over the contiguous run that was kept.
    conn.track_received_reliable(1, ChannelType::ReliableOrdered);
    assert!(
        conn.ack_info().0 > 1,
        "the mark did not advance over the delivered hole"
    );
}

#[test]
fn reset_clears_the_mark() {
    let conn = test_connection();
    for seq in 1..=10 {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    conn.reset_reliable_tracking();
    assert_eq!(conn.ack_info(), (0, 0));
    assert_eq!(conn.tracked_gap_count(), 0);
}

/// One msg_id counter for the whole connection let a busy type push a
/// quiet type's next id past the assembler's `MAX_FORWARD_JUMP`. The
/// rejected fragment never advances `latest_seen`, so every later fragment
/// of that type was dropped too, until the connection was recreated.
#[test]
fn fragment_ids_are_per_type_so_a_busy_type_cannot_brick_a_quiet_one() {
    let conn = test_connection();
    let mut assembler = FragmentAssembler::new();

    let first = conn.next_fragment_id_for(PacketType::Event);
    let piece = make_fragments(PacketType::Event, &[1, 2], first, 64)
        .pop()
        .expect("a small event is one fragment");
    assert_eq!(
        assembler.push(&piece),
        Some((PacketType::Event, vec![1, 2])),
        "the first event must assemble"
    );

    // A busy type burns more ids than the receiver's forward-jump bound.
    for _ in 0..=1024 {
        conn.next_fragment_id_for(PacketType::State);
    }

    let next = conn.next_fragment_id_for(PacketType::Event);
    let piece = make_fragments(PacketType::Event, &[3, 4], next, 64)
        .pop()
        .expect("a small event is one fragment");
    assert_eq!(
        assembler.push(&piece),
        Some((PacketType::Event, vec![3, 4])),
        "the quiet type's id jumped past the anti-poison limit because a busy type shares its counter"
    );
}

/// `process_acks` shares the receiver predicate: bit 0 names ack+32 and
/// must not retire ack+64/ack+96 from the pending mirror.
#[test]
fn process_acks_cannot_retire_entries_beyond_the_sack_window() {
    let conn = test_connection();
    for seq in [10u32, 42, 74, 106] {
        conn.track_reliable(seq);
    }
    *conn.remote_ack.lock() = 10;
    *conn.remote_ack_bitfield.lock() = 1 << 0;

    conn.process_acks();

    let pending = conn.pending_acks.lock();
    assert!(!pending.contains(&42), "bit 0 describes ack + 32");
    assert!(
        pending.contains(&74),
        "ack + 64 aliased onto bit 0 and was dropped as acked"
    );
    assert!(
        pending.contains(&106),
        "ack + 96 aliased onto bit 0 and was dropped as acked"
    );
}

/// Two datagrams can repeat the same cumulative ack while each carries a
/// different subset of the SACK set. The second subset must merge, not be
/// discarded as "stale ack state".
#[test]
fn sack_bits_at_the_same_ack_accumulate_instead_of_being_ignored() {
    let conn = test_connection();
    let first = conn.send_command_ack(7, true, None);
    let second = conn.send_command_ack(8, true, None);
    let ack = first[0].header.sequence;
    let second_seq = second[0].header.sequence;

    // First header: cumulative ack of the first send, no SACK.
    let header = PacketHeader::new(
        PacketType::Heartbeat,
        ChannelType::UnreliableSequenced,
        991,
        ack,
        0,
        0,
    );
    conn.handle_packet(header, &[0u8; 4]).unwrap();
    assert!(
        conn.get_channel(ChannelType::ReliableOrdered)
            .unwrap()
            .contains(second_seq),
        "the second send is not covered cumulatively"
    );

    // Second header: the SAME ack, now SACKing the second send.
    let bit = 1 << (second_seq.wrapping_sub(ack) & 31);
    let header = PacketHeader::new(
        PacketType::Heartbeat,
        ChannelType::UnreliableSequenced,
        992,
        ack,
        bit,
        0,
    );
    conn.handle_packet(header, &[0u8; 4]).unwrap();
    assert!(
        !conn
            .get_channel(ChannelType::ReliableOrdered)
            .unwrap()
            .contains(second_seq),
        "the same-ack SACK bit was ignored, pinning a delivered packet"
    );
}

#[test]
fn reliable_tracking_survives_the_sequence_wrap() {
    let conn = test_connection();
    let start = u32::MAX - 2;
    for seq in start..=u32::MAX {
        conn.track_received_reliable(seq, ChannelType::ReliableOrdered);
    }
    // Wraps past MAX to 0 and 1 — still newer, so the mark must follow.
    conn.track_received_reliable(0, ChannelType::ReliableOrdered);
    conn.track_received_reliable(1, ChannelType::ReliableOrdered);
    let (ack, bits) = conn.ack_info();
    assert_eq!(
        ack, 1,
        "the contiguous mark must wrap with the sequence space"
    );
    assert_eq!(bits, 0);
}

#[test]
fn a_duplicate_reliable_arrival_is_suppressed() {
    let conn = test_connection();
    let header = PacketHeader::new(
        PacketType::Command,
        ChannelType::ReliableOrdered,
        5,
        0,
        0,
        0,
    );

    let first = conn.handle_packet(header, &[0u8; 8]).unwrap();
    assert_eq!(first.reliable_arrival, Some(ReliableArrival::New));

    let again = conn.handle_packet(header, &[0u8; 8]).unwrap();
    assert_eq!(
        again.reliable_arrival,
        Some(ReliableArrival::Duplicate),
        "a retransmitted Command must not apply twice"
    );

    // The gap-filling neighbour is new; from now on 5 is behind the mark,
    // so even a THIRD copy of it stays suppressed.
    let mut filler = header;
    filler.sequence = 6;
    let third = conn.handle_packet(filler, &[0u8; 8]).unwrap();
    assert_eq!(third.reliable_arrival, Some(ReliableArrival::New));
    let old_again = conn.handle_packet(header, &[0u8; 8]).unwrap();
    assert_eq!(old_again.reliable_arrival, Some(ReliableArrival::Duplicate));
}

#[test]
fn unreliable_channels_return_no_arrival_verdict() {
    let conn = test_connection();
    let header = PacketHeader::new(
        PacketType::Input,
        ChannelType::UnreliableSequenced,
        3,
        0,
        0,
        0,
    );
    let outcome = conn.handle_packet(header, &[0u8; 4]).unwrap();
    assert_eq!(
        outcome.reliable_arrival, None,
        "unreliable traffic has no verdict - and duplicates by design"
    );
}

/// `remote_sequence` is diagnostic state: it records the peer's highest
/// datagram number and must never be rewound by a reordered or duplicated one.
#[test]
fn the_remote_sequence_high_water_mark_never_moves_backwards() {
    let conn = test_connection();
    conn.record_remote(7, 0, 0);
    assert_eq!(conn.remote_sequence(), 7);
    conn.record_remote(3, 0, 0);
    assert_eq!(
        conn.remote_sequence(),
        7,
        "a reordered datagram rewound the high-water mark"
    );
    conn.record_remote(9, 0, 0);
    assert_eq!(conn.remote_sequence(), 9, "a newer datagram advances it");
}
