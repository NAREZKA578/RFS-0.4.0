//! The wire budget and the small sequence/estimate arithmetic shared by both
//! directions.

use super::ConnectionConfig;
use rfs_core::packet::*;
use std::time::Duration;

/// Bug №700: what one datagram may carry as payload — the wire budget
/// (the number the builders fragment against, `max_packet_size`) minus the
/// packet header and minus the authentication block both sides now pay
/// before the header. One statement, here, so the seven packet builders
/// never grow private copies of the arithmetic.
pub fn max_payload_len(config: &ConnectionConfig) -> usize {
    config
        .max_packet_size
        .saturating_sub(HEADER_SIZE + rfs_core::packet::AUTH_WIRE_LEN)
}
pub const CONNECTION_TIMEOUT: Duration = Duration::from_secs(10);
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

pub const RETRANSMIT_MAX_RETRIES: u32 = 10;
/// Entries one pass may re-emit per connection; the next pass 33 ms later
/// naturally throttles a burst instead of spending a whole tick socket on it.
pub const RETRANSMIT_MAX_PER_PASS: usize = 16;
pub const MAX_RELIABLE_WINDOW: u32 = 32;

/// Wrap-aware "is `a` newer than `b`?" for u32 transport sequences
/// (bug №11): plain `>` freezes at the MAX->0 wrap, this doesn't.
pub fn seq_is_newer(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < (1 << 31)
}

/// Bug №176: a sample can be nonsensical — a heartbeat ack that arrives long
/// after we gave up waiting, or a clock reading of zero. Left unclamped, one
/// such sample poisons the smoothed average for a long time and any adaptive
/// logic driven by it (interpolation delay, resync cadence) drifts with it.
pub const RTT_MIN: Duration = Duration::from_millis(1);
pub const RTT_MAX: Duration = Duration::from_secs(5);

/// EWMA with a 3/4 weight on history, clamped to [RTT_MIN, RTT_MAX].
pub fn smooth_rtt(current: Duration, sample: Duration) -> Duration {
    let sample = sample.clamp(RTT_MIN, RTT_MAX);
    let blended = (current.as_millis() as u64 * 3 + sample.as_millis() as u64) / 4;
    Duration::from_millis(blended.clamp(RTT_MIN.as_millis() as u64, RTT_MAX.as_millis() as u64))
}

/// Decode the channel byte from a wire header. Unknown values are treated as
/// unreliable, which keeps the SACK tracker from advancing on garbage.
pub fn channel_from_u8(value: u8) -> ChannelType {
    match value {
        x if x == ChannelType::Unreliable as u8 => ChannelType::Unreliable,
        x if x == ChannelType::ReliableOrdered as u8 => ChannelType::ReliableOrdered,
        x if x == ChannelType::ReliableUnordered as u8 => ChannelType::ReliableUnordered,
        _ => ChannelType::UnreliableSequenced,
    }
}

/// Does this channel promise delivery?
///
/// Used to decide whether an exhausted bandwidth budget may discard a packet
/// (bug №171): unreliable traffic is replaceable, reliable traffic is not
/// until a retransmit queue exists.
pub fn is_reliable_channel(channel: u8) -> bool {
    matches!(
        channel_from_u8(channel),
        ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
    )
}
