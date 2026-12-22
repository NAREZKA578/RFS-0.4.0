use super::*;
use crate::bandwidth::Admission;

fn test_connection() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

#[test]
fn the_retransmit_budget_is_the_whole_pass_not_one_channel() {
    let conn = test_connection();
    conn.get_channel(ChannelType::ReliableOrdered)
        .unwrap()
        .register_sent(1, PacketType::CommandAck as u8, &[1, 2, 3]);
    conn.get_channel(ChannelType::ReliableUnordered)
        .unwrap()
        .register_sent(2, PacketType::Event as u8, &[4, 5, 6]);

    assert_eq!(
        conn.collect_retransmits_with(Duration::ZERO, 10, 1).len(),
        1,
        "a budget of one must mean one packet for the pass, not one per channel"
    );
    assert_eq!(
        conn.collect_retransmits_with(Duration::ZERO, 10, 16).len(),
        2,
        "the wider pass still collects both"
    );
}

#[test]
fn connections_do_not_share_a_send_budget() {
    // Bug №176: one server-wide limiter meant a single noisy client spent
    // everyone else's budget. Each connection must get its own bucket.
    let a = test_connection();
    let b = test_connection();

    // Drain A's budget completely.
    let a_limit = a.config.max_bandwidth_bps as usize;
    assert!(a.bandwidth_limiter().try_consume(a_limit));

    assert_eq!(
        a.bandwidth_limiter().admit(1_000, false),
        Admission::Drop,
        "A is out of budget"
    );
    assert_eq!(
        b.bandwidth_limiter().admit(1_000, false),
        Admission::Send,
        "B must be unaffected by A's traffic"
    );
}

// ---------- Bug №215: retransmit ledger ----------

#[test]
fn a_lost_command_retransmits_with_the_original_sequence() {
    let conn = test_connection();
    let sent = conn.send_command_ack(7, true, None);
    assert_eq!(sent.len(), 1, "a CommandAck must be built");
    let seq = sent[0].header.sequence;

    let ledger = conn.get_channel(ChannelType::ReliableOrdered).unwrap();
    assert!(ledger.contains(seq), "the send must reach the ledger");

    // Zero timeout = "the timeout already elapsed". The retransmit keeps
    // the ORIGINAL sequence (receiver SACK accounting is keyed on it) and
    // re-wraps the SAME payload bytes.
    let retransmits = conn.collect_retransmits_with(Duration::ZERO, 10, 16);
    assert_eq!(retransmits.len(), 1);
    assert_eq!(retransmits[0].header.sequence, seq);
    assert_eq!(
        retransmits[0].header.packet_type,
        sent[0].header.packet_type
    );
    assert!(retransmits[0].header.ack <= seq, "fresh ack state");
    assert_eq!(retransmits[0].payload, sent[0].payload);

    // The ledger still holds it: the peer has not confirmed anything yet.
    assert!(ledger.contains(seq));
}

#[test]
fn the_ledger_is_cleared_by_the_peers_ack_header() {
    let conn = test_connection();
    let sent = conn.send_command_ack(7, true, None);
    let seq = sent[0].header.sequence;

    // The peer's next datagram acknowledges our sequence. Its own channel
    // is unreliable, so the arrival itself must not touch our mark.
    let header = PacketHeader::new(
        PacketType::Heartbeat,
        ChannelType::UnreliableSequenced,
        991,
        seq,
        0,
        0,
    );
    conn.handle_packet(header, &[0u8; 4]).unwrap();

    let ledger = conn.get_channel(ChannelType::ReliableOrdered).unwrap();
    assert!(
        !ledger.contains(seq),
        "an ack header must retire the ledger entry"
    );
    assert!(conn
        .collect_retransmits_with(Duration::ZERO, 10, 16)
        .is_empty());
}

/// The server's admission gate records the datagram; `handle_packet`
/// must not record it again (the totals doubled and the inbound budget
/// was spent twice).
#[test]
fn the_admission_gate_owns_the_inbound_bandwidth_sample() {
    let conn = test_connection();
    assert!(conn.bandwidth.admit_received(8, 1_000_000.0));
    let header = PacketHeader::new(
        PacketType::Heartbeat,
        ChannelType::UnreliableSequenced,
        991,
        5,
        0,
        0,
    );
    conn.handle_packet(header, &[0u8; 8]).unwrap();
    assert_eq!(
        conn.bandwidth.stats().received_bytes_total,
        8,
        "one datagram must be counted once"
    );
}

#[test]
fn the_lightweight_record_remote_also_feeds_the_send_ledgers() {
    // Bug №697: `record_remote` is the client's stand-in for
    // `handle_packet`'s header bookkeeping, but it retired only the ack
    // mark and never fed it to the send ledgers. The client then kept
    // retransmitting every reliable packet until the retry budget gave
    // up (11 copies of each heartbeat), and every duplicate's ack went
    // into the RTT EWMA as an ever-growing sample — the fabricated
    // ~300 ms "round trip" of the stress runs.
    let conn = test_connection();
    let sent = conn.send_command_ack(7, true, None);
    let seq = sent[0].header.sequence;

    // The client's inbound path in miniature: header bookkeeping WITHOUT
    // dispatching the payload (how the receive loop treats snapshots and
    // heartbeats it answers elsewhere). The peer's header acks `seq`.
    conn.record_remote(991, seq, 0);

    let ledger = conn.get_channel(ChannelType::ReliableOrdered).unwrap();
    assert!(
        !ledger.contains(seq),
        "the light-weight bookkeeping must retire ledger entries too"
    );
    assert!(conn
        .collect_retransmits_with(Duration::ZERO, 10, 16)
        .is_empty());
}

#[test]
fn unreliable_sends_never_reach_the_ledger() {
    let conn = test_connection();

    // Events (small and fragmenting — lent to CompartmentSealed, the
    // smallest packet variant) go out UNRELIABLE since №272 (canceled warnings registry); the retransmit
    // ledger must never resurrect them.
    //
    // The fragment mapping below is the other half of this guard: if
    // Event/InputAck ever re-entered the reliable bucket there, the
    // ledger assertions at the end of this test go red.
    let small = conn.send_event(EventPacket {
        events: vec![GameEvent::CompartmentSealed {
            compartment: EntityId(1),
        }],
    });
    assert!(!small.is_empty(), "a small event must serialize");
    for packet in small {
        assert_eq!(
            channel_from_u8(packet.header.channel),
            ChannelType::UnreliableSequenced,
            "small events ride unreliable"
        );
    }
    assert!(
        conn.get_channel(ChannelType::ReliableUnordered)
            .unwrap()
            .pending_count()
            == 0
    );

    let big = conn.send_event(EventPacket {
        events: vec![
            GameEvent::CompartmentSealed {
                compartment: EntityId(1),
            };
            8_000
        ],
    });
    assert!(big.len() > 1, "an 8k-event payload must fragment");
    for packet in big {
        assert_eq!(
            channel_from_u8(packet.header.channel),
            ChannelType::UnreliableSequenced,
            "fragmented events must not resurrect into the reliable bucket"
        );
    }

    assert!(
        conn.get_channel(ChannelType::ReliableUnordered)
            .unwrap()
            .pending_count()
            == 0
            && conn
                .get_channel(ChannelType::ReliableOrdered)
                .unwrap()
                .pending_count()
                == 0,
        "events (small or fragmented) never enter the ledger"
    );
}

/// The map and the weather are part of a complete handshake answer. The
/// client stops retransmitting Connect once it sees the accept, so a lost
/// unreliable copy is never recovered; both must ride the reliable ledger
/// exactly like the accept does.
#[test]
fn the_map_and_weather_enter_the_reliable_ledger() {
    let conn = test_connection();
    let map = conn.send_map_description(&rfs_core::world::MapDescription {
        name: "world".into(),
        bounds_min: rfs_core::math::Vec3f::ZERO,
        bounds_max: rfs_core::math::Vec3f::new(1.0, 1.0, 1.0),
        obstacles: Vec::new(),
    });
    assert_eq!(map.len(), 1, "a small map is one datagram");
    assert_eq!(
        channel_from_u8(map[0].header.channel),
        ChannelType::ReliableOrdered
    );

    let weather = conn.send_weather(&rfs_core::weather::WeatherState {
        seed: 1,
        kind: rfs_core::weather::WeatherKind::Calm,
        storm_force: 0.0,
        wind_x: 0.0,
        wind_z: 0.0,
        wind_speed: 0.0,
        precipitation: 0.0,
        fog: 0.0,
        visibility: rfs_core::weather::WEATHER_BASE_VISIBILITY,
    });
    assert_eq!(weather.len(), 1);
    assert_eq!(
        channel_from_u8(weather[0].header.channel),
        ChannelType::ReliableOrdered
    );

    let ledger = conn.get_channel(ChannelType::ReliableOrdered).unwrap();
    assert!(ledger.contains(map[0].header.sequence));
    assert!(ledger.contains(weather[0].header.sequence));

    let retransmits = conn.collect_retransmits_with(Duration::ZERO, 10, 16);
    assert!(retransmits
        .iter()
        .any(|p| p.header.packet_type == PacketType::MapDescription as u8));
    assert!(retransmits
        .iter()
        .any(|p| p.header.packet_type == PacketType::Weather as u8));
}
