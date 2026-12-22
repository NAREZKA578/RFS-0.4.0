//! The reliable send ledger and its retransmit pass.

use super::{
    channel_from_u8, Connection, OutgoingPacket, RETRANSMIT_MAX_PER_PASS, RETRANSMIT_MAX_RETRIES,
};
use rfs_core::packet::{ChannelType, HeartbeatPacket, PacketHeader, PacketType, Serializable};
use std::time::Duration;

impl Connection {
    /// Bug №215: mirror a reliable send into the Channel ledger. The payload
    /// bytes mirror what the wire helper serializes; retransmit passes of the
    /// same sequence just refresh the stamp. Unreliable channels are not
    /// mirrored — their loss is by design, and mirroring them would burn
    /// ledger space for nothing.
    pub fn register_reliable_send(&self, header: &PacketHeader, payload: &[u8]) {
        let channel_type = channel_from_u8(header.channel);
        if !matches!(
            channel_type,
            ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
        ) {
            return;
        }
        let Some(channel) = self.get_channel(channel_type) else {
            return; // no ledger configured for this channel type
        };
        channel.register_sent(header.sequence, header.packet_type, payload);
    }

    /// Bug №215: retransmit pass over the reliable ledgers.
    ///
    /// The ORIGINAL sequence is preserved — the receiver's SACK accounting
    /// (№167) is keyed on it, so a retransmit slots into the same hole it
    /// fell out of — while the header carries OUR CURRENT receive state, so
    /// the retransmit doubles as fresh ack traffic for the peer's own queue
    /// GC. Bug №898/899: adaptive RTO from smoothed RTT (EWMA), clamped.
    /// Keeps fast LAN recovery while bounding retries on high-latency links.
    pub fn collect_retransmits(&self) -> Vec<OutgoingPacket> {
        let rtt = *self.rtt.lock();
        let rto = rtt
            .saturating_mul(2)
            .clamp(Duration::from_millis(50), Duration::from_millis(500));
        self.collect_retransmits_with(rto, RETRANSMIT_MAX_RETRIES, RETRANSMIT_MAX_PER_PASS)
    }

    /// Bug №215: the same pass with injectable timing. Exposed because the
    /// fixed cadence above is honest production behaviour but useless for
    /// tests — sleeping a 250 ms RTO in a unit test would be the test
    /// writing the poller, not the poller being tested.
    pub fn collect_retransmits_with(
        &self,
        timeout: Duration,
        max_retries: u32,
        max_count: usize,
    ) -> Vec<OutgoingPacket> {
        const MAX_PER_PASS: usize = RETRANSMIT_MAX_PER_PASS;

        // The caller's budget is the pass's budget: the old loop capped the
        // whole pass at the constant and only applied `max_count` inside one
        // channel, so a small requested budget was multiplied by the number
        // of channels.
        let cap = max_count.min(MAX_PER_PASS);
        let mut result = Vec::new();
        for channel in &self.channels {
            if result.len() >= cap {
                break;
            }
            if !matches!(
                channel.config().channel_type,
                ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
            ) {
                continue;
            }
            for (sequence, packet_type, data) in channel.collect_retransmits(
                timeout,
                max_retries,
                cap.saturating_sub(result.len()).max(1),
            ) {
                let Some(ptype) = PacketType::from_u8(packet_type) else {
                    continue;
                };
                // A retransmitted heartbeat is stamped anew: the ack that
                // answers it must not be priced from the original send plus a
                // whole RTO (see `HeartbeatTracker::refresh`).
                if ptype == PacketType::Heartbeat {
                    if let Ok(beat) = HeartbeatPacket::deserialize(&data) {
                        self.heartbeat_tracker.refresh(beat.client_time);
                    }
                }
                let header = self.ack_header(
                    ptype,
                    channel.config().channel_type,
                    sequence,
                    data.len() as u16,
                );
                if let Some(packet) = OutgoingPacket::raw(header, data) {
                    result.push(packet);
                }
            }
        }
        result
    }

    /// Bug №1057: a collected retransmit spends its retry only once it was
    /// really sent. The sequence identifies the channel entry.
    pub fn note_retransmit_sent(&self, sequence: u32) {
        for channel in &self.channels {
            channel.note_retransmit_sent(sequence);
        }
    }

    #[cfg(test)]
    pub(super) fn tracked_gap_count(&self) -> usize {
        self.reliable_gaps.lock().len()
    }
}
