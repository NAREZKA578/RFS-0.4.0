//! Inbound dispatch and the sequence/ack bookkeeping both directions share.

use super::{
    channel_from_u8, seq_is_newer, smooth_rtt, Connection, ConnectionError, PacketOutcome,
    ReliableArrival, MAX_RELIABLE_WINDOW, SACK_TRACKED_GAPS,
};
use rfs_core::packet::{ChannelType, HeartbeatPacket, PacketHeader, PacketType, Serializable};
use std::sync::atomic::Ordering;
use std::time::Instant;
use tracing::warn;

impl Connection {
    /// Bug №1059: the next transport sequence for a send on `channel`.
    ///
    /// Reliable and unreliable traffic count separately. The reliable stream
    /// is the one the peer acknowledges cumulatively (`reliable_hcr`) plus by
    /// SACK bits, so it must stay contiguous: an unreliable datagram sharing
    /// the counter leaves a hole that `track_received_reliable` never sees
    /// (it ignores unreliable channels by design), freezing the cumulative
    /// mark and keeping the sender's ledger retransmitting until its budget.
    /// The unreliable stream is not tracked at all, so its numbering is free.
    pub fn next_sequence(&self, channel: ChannelType) -> u32 {
        let counter = if matches!(
            channel,
            ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
        ) {
            &self.reliable_sequence
        } else {
            &self.unreliable_sequence
        };
        let mut seq = counter.lock();
        *seq = seq.wrapping_add(1);
        *seq
    }

    /// Fold one peer header's ack state into our bookkeeping (bug №77/№167).
    ///
    /// Only state that moves forward is accepted (reorder-safe). Equal acks
    /// MERGE their SACK bits instead of being discarded: the bitfield is a
    /// set, and two datagrams with the same cumulative mark can each carry a
    /// different subset of it (UDP reorder, or a receiver whose gaps filled
    /// between two sends). Dropping the second subset left delivered packets
    /// in the retransmit ledger until their budget ran out.
    fn observe_remote_ack(&self, ack: u32, ack_bitfield: u32) {
        let mut remote_ack = self.remote_ack.lock();
        if seq_is_newer(ack, *remote_ack) {
            *remote_ack = ack;
            *self.remote_ack_bitfield.lock() = ack_bitfield;
        } else if ack != 0 && ack == *remote_ack {
            *self.remote_ack_bitfield.lock() |= ack_bitfield;
        }
    }

    /// Bug №77: feed one inbound header into the peer tracking so outbound
    /// packets can carry a real `ack`/`ack_bitfield` and the far side can GC
    /// its reliable queue. The client does not route every packet through
    /// `handle_packet`, so this is the light-weight equivalent of its header
    /// bookkeeping block.
    pub fn record_remote(&self, sequence: u32, ack: u32, ack_bitfield: u32) {
        self.note_remote_sequence(sequence);
        self.observe_remote_ack(ack, ack_bitfield);
        // Bug №697: the ack state must also reach OUR send ledgers — the
        // client does not route datagrams through `handle_packet`, so this
        // light-weight path is the only place it could happen. Before the
        // feed, every reliable packet the client ever sent was retransmitted
        // until the retry budget retired it (11 copies of each heartbeat),
        // and each duplicate's ack then fed the RTT EWMA an ever-growing
        // sample — the fabricated ~300 ms "round trip".
        self.process_acks();
        self.note_send_ack();
    }

    /// Track the peer's highest datagram sequence. This is diagnostics only:
    /// nothing reads it to make decisions, but a reordered or duplicated
    /// datagram never moves it backwards, and the trace records when one was
    /// seen. The accessor below exposes the same high-water mark.
    fn note_remote_sequence(&self, sequence: u32) {
        let mut remote_sequence = self.remote_sequence.lock();
        if seq_is_newer(sequence, *remote_sequence) {
            *remote_sequence = sequence;
        } else if sequence != *remote_sequence {
            tracing::trace!(
                "peer datagram sequence {sequence} is behind the tracked high-water mark {}",
                *remote_sequence
            );
        }
    }

    /// Highest peer datagram sequence observed (wrap-aware), for diagnostics.
    pub fn remote_sequence(&self) -> u32 {
        *self.remote_sequence.lock()
    }

    pub fn handle_packet(
        &self,
        header: PacketHeader,
        payload: &[u8],
    ) -> Result<PacketOutcome, ConnectionError> {
        *self.last_received.lock() = Instant::now();
        // No bandwidth sample here: the server's admission gate already
        // recorded this datagram (`admit_received`), and counting it again
        // doubled the reported totals and spent the inbound budget twice.

        // Bug №167: feed the reliable-sequence tracker before building any ack
        // we may send, so the mark reflects this very packet.
        // Bug №215: the verdict doubles as the caller's duplicate gate.
        let reliable_arrival =
            self.track_received_reliable(header.sequence, channel_from_u8(header.channel));

        self.note_remote_sequence(header.sequence);

        self.observe_remote_ack(header.ack, header.ack_bitfield);
        self.process_acks();

        // Bug №215: the peer's ack state also clears OUR send ledgers — the
        // consumer №167 promised and never had.
        self.note_send_ack();

        let outgoing = match PacketType::from_u8(header.packet_type) {
            Some(PacketType::Heartbeat) => {
                // Echo the peer's token so ITS round-trip sample can name the
                // send this answers.
                let echo = HeartbeatPacket::deserialize(payload)
                    .map(|beat| beat.client_time)
                    .unwrap_or(0.0);
                self.send_heartbeat_ack(echo)?
            }
            Some(PacketType::HeartbeatAck) => {
                // The ack echoes the token of the send it answers. Resolving it
                // against that send (not against "the last heartbeat") keeps a
                // retransmitted beat from being priced as one huge round trip.
                if let Ok(ack) = HeartbeatPacket::deserialize(payload) {
                    if let Some(rtt) = self.heartbeat_tracker.resolve(ack.client_time) {
                        let mut current = self.rtt.lock();
                        *current = smooth_rtt(*current, rtt);
                    }
                }
                Vec::new()
            }
            Some(PacketType::Input) => Vec::new(),
            Some(PacketType::Fragment) => {
                // Reassembled by the caller via `reassemble_fragment`.
                Vec::new()
            }
            Some(PacketType::Command) => Vec::new(),
            Some(PacketType::EventAck) => Vec::new(),
            Some(PacketType::Rpc) => Vec::new(),
            Some(PacketType::LayerSync) => {
                // Bug №753: the applied-layer report is normal, server-handled
                // traffic — the №216 session gate has already checked its echo
                // and `NetServer` applies the report in its own dispatch
                // (№30 (B)). Like Input/EventAck above, the session level owes
                // it no reply and no noise. The old catch-all shouted "Unhandled
                // packet type" per report: ~10 reports a second per connected
                // client (№30 (B) reports every ~100 ms), so a single second of
                // the shutdown flood carried ~1000 warn lines — a storm that
                // teaches the log reader to ignore WARN entirely (the same
                // lesson №272 (canceled warnings registry) already fixed for Disconnect on the normal exit
                // path).
                Vec::new()
            }
            Some(PacketType::ResyncRequest) => {
                // Bug №754: the same lesson the same surface taught twice.
                // A resync request is honest client traffic applied by
                // NetServer's own dispatch (№267 (A): apply_resync_request →
                // request_resync arms the next snapshot pass) — like the
                // LayerSync report above, the session level owes it no reply
                // and no per-request warn. The old catch-all produced a WARN
                // for every legitimate request: 5 per 3-wave stress run with
                // two sunk ships, more whenever layers actually drift.
                Vec::new()
            }
            Some(PacketType::Disconnect) => {
                // Bug №272 (canceled warnings registry): handled one level up, in
                // `NetServer::handle_received_packet`, which removes the
                // connection. It used to fall into `Some(_)` and log
                // "Unhandled packet type" for every client that left cleanly —
                // a warning that fires on the normal shutdown path trains the
                // reader to ignore the log.
                Vec::new()
            }
            Some(PacketType::Connect)
            | Some(PacketType::ConnectConfirm)
            | Some(PacketType::ConnectChallenge)
            | Some(PacketType::ConnectAccept) => {
                // Handled at NetServer level during connect handshake. A
                // duplicate/retried handshake packet on an already-connected
                // session is harmless and should not be logged as unhandled.
                Vec::new()
            }
            Some(other) => {
                warn!("Unhandled packet type in handle_packet: {other:?}");
                Vec::new()
            }
            None => {
                warn!("Invalid packet type: {:?}", header.packet_type);
                Vec::new()
            }
        };

        Ok(PacketOutcome {
            outgoing,
            reliable_arrival,
        })
    }

    /// Bug №215: feed the peer's (cumulative, SACK) ack state into the send
    /// ledgers. One truth rule: this is exactly the `(ack, bitfield)` pair
    /// `process_acks` uses for its own queue, and the bit layout is pinned
    /// by `bit_layout_agrees_with_the_receiver_across_the_whole_window`.
    fn note_send_ack(&self) {
        let ack = *self.remote_ack.lock();
        if ack == 0 {
            return; // "nothing ever acked" clears nothing; keep it cheap.
        }
        let ack_bitfield = *self.remote_ack_bitfield.lock();

        for channel in &self.channels {
            if matches!(
                channel.config().channel_type,
                ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
            ) {
                channel.handle_ack(ack, ack_bitfield);
            }
        }
    }

    pub(super) fn process_acks(&self) {
        let remote_ack = *self.remote_ack.lock();
        let remote_ack_bitfield = *self.remote_ack_bitfield.lock();

        // Bug №13: the old loop stopped at the first unacked entry, so one
        // lost packet pinned the whole queue (head-of-line blocking). SACK
        // bitfield entries clear individually now; the queue is also capped
        // (bug №14), so this scan stays cheap.
        //
        // The bitfield only describes 32 sequences past the cumulative mark.
        // Testing `(seq - ack) & 31` without the distance bound let bit 0
        // (which names ack+32) retire ack+64, ack+96, ... as if delivered.
        self.pending_acks.lock().retain(|seq| {
            if *seq == remote_ack || !seq_is_newer(*seq, remote_ack) {
                return false; // cumulatively acked
            }
            let distance = seq.wrapping_sub(remote_ack);
            !(distance <= MAX_RELIABLE_WINDOW
                && (remote_ack_bitfield & (1 << (distance & 31))) != 0)
        });
    }

    /// Record a reliable sequence number, keeping the queue within
    /// `reliable_window` (bug №14). The queue is a bounded mirror of the
    /// reliable send ledger (bug №215), so an aged-out entry is GC bookkeeping
    /// here, not a lost packet.
    ///
    /// Bug №786 (was cited as №272 under the canceled warnings registry):
    /// this used to `warn!` on every dropped entry. At 200 bots the
    /// tick loop emitted 20127 of those lines in a 30 s run, and the log
    /// writing was itself a measurable share of the tick budget. The count is
    /// now exact and cheap; `log_pending_ack_summary` reports it in bulk.
    pub(super) fn track_reliable(&self, seq: u32) {
        let mut pending = self.pending_acks.lock();
        pending.push_back(seq);
        let cap = self.config.reliable_window.max(1) as usize;
        while pending.len() > cap {
            if let Some(dropped) = pending.pop_front() {
                self.pending_ack_drops.fetch_add(1, Ordering::Relaxed);
                let mut first = self.first_pending_ack_drop.lock();
                if first.is_none() {
                    *first = Some(dropped);
                }
            }
        }
    }

    /// Bug №786 (was cited as №272 under the canceled warnings registry):
    /// drops recorded since `since`, for callers that keep their own
    /// high-water mark and do the reporting in bulk. Does not log — the
    /// per-occurrence log this replaced was itself costing more than the work
    /// it described (see `track_reliable`).
    pub fn pending_ack_drops_since(&self, since: u64) -> u64 {
        self.pending_ack_drops
            .load(Ordering::Relaxed)
            .saturating_sub(since)
    }

    /// Bug №786: the drops that happened since the last report, moving the
    /// report mark. `pending_ack_drops_since(0)` handed the cumulative total
    /// to a caller that re-read it every second, so after the first aged-out
    /// entry the same total was re-warned once a second for the rest of the
    /// session (228 lines for one acceptance client). This is the
    /// high-water-mark half that API was built for.
    pub fn pending_ack_drops_unreported(&self) -> u64 {
        let now = self.pending_ack_drops.load(Ordering::Relaxed);
        let mark = self.drop_report_mark.swap(now, Ordering::Relaxed);
        // Bug №966: read through the `since` accessor instead of subtracting
        // here, so the documented caller-shaped API is the one implementation.
        self.pending_ack_drops_since(mark)
    }

    /// Bug №272 (canceled warnings registry): the first sequence that aged out, for a summary that says
    /// which window overflowed rather than only how often.
    pub fn first_pending_ack_drop(&self) -> Option<u32> {
        *self.first_pending_ack_drop.lock()
    }

    /// Bug №167: build an outbound header that advertises OUR real receive
    /// state — the contiguous reliable mark plus the SACK bits — instead of
    /// echoing back whatever sequence the peer happened to send last.
    pub(super) fn ack_header(
        &self,
        packet_type: PacketType,
        channel: ChannelType,
        sequence: u32,
        payload_size: u16,
    ) -> PacketHeader {
        let (ack, ack_bitfield) = self.ack_info();
        PacketHeader::new(
            packet_type,
            channel,
            sequence,
            ack,
            ack_bitfield,
            payload_size,
        )
    }

    /// Bug №167: the whole channel layer was never wired in, so `ack_bitfield`
    /// stayed 0 forever and reliability degraded to a single cumulative ack
    /// built from the LAST sequence seen. One lost packet in the middle of the
    /// window therefore marked everything after it as delivered, and a
    /// reordered 5,6 looked acknowledged when 5 never arrived.
    ///
    /// This tracks received RELIABLE sequences properly: `reliable_hcr` is the
    /// highest contiguous one (so "≤ hcr" really means "delivered"), and
    /// out-of-order arrivals above it are remembered and reported as SACK bits.
    /// Unreliable traffic is deliberately ignored — it must not raise the
    /// cumulative mark, that was the original bug.
    ///
    /// Bug №215: the return value doubles as the duplicate-suppression gate.
    /// Once retransmits exist, a sequence the peer saw twice (our ack of the
    /// first copy was lost) would apply twice without this: the contiguous
    /// mark catches covered sequences, gap membership catches ones the mark
    /// has not advanced over yet.
    pub fn track_received_reliable(
        &self,
        sequence: u32,
        channel: ChannelType,
    ) -> Option<ReliableArrival> {
        if !matches!(
            channel,
            ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
        ) {
            return None;
        }

        let mut hcr = self.reliable_hcr.lock();
        if !seq_is_newer(sequence, *hcr) {
            // Already covered cumulatively, or a duplicate: nothing to add,
            // and the caller must not apply the payload again.
            return Some(ReliableArrival::Duplicate);
        }

        let mut gaps = self.reliable_gaps.lock();
        if !gaps.insert(sequence) {
            // Already queued in a gap: a retransmit of something the peer is
            // still waiting to see acknowledged contiguous. Same rule applies.
            return Some(ReliableArrival::Duplicate);
        }

        // Advance the contiguous mark while the next sequence is present.
        while gaps.remove(&hcr.wrapping_add(1)) {
            *hcr = hcr.wrapping_add(1);
        }

        // Bound the memory. Forget the gap furthest ahead of the contiguous
        // mark (largest ring distance from hcr), i.e. the newest outstanding
        // gap, to keep memory bounded under pathological loss/reordering.
        while gaps.len() > SACK_TRACKED_GAPS {
            let hcr_snapshot = *hcr;
            let oldest = gaps
                .iter()
                .copied()
                .max_by_key(|s| s.wrapping_sub(hcr_snapshot));
            match oldest {
                Some(seq) => {
                    gaps.remove(&seq);
                }
                None => break,
            }
        }

        Some(ReliableArrival::New)
    }

    /// The `(ack, ack_bitfield)` pair to advertise in outbound headers.
    ///
    /// Bit layout mirrors the receiver exactly (`process_acks` and
    /// `Channel::handle_ack` both test `1 << (seq.wrapping_sub(ack) & 31)`):
    /// bit `n` describes the sequence `ack + n`. `rel == 0` is already covered
    /// by the cumulative mark, so reporting starts at 1; `rel == 32` aliases
    /// onto bit 0, which is safe because the receiver only tests bit 0 for
    /// that very sequence.
    pub fn ack_info(&self) -> (u32, u32) {
        let hcr = *self.reliable_hcr.lock();
        let gaps = self.reliable_gaps.lock();

        let mut bitfield = 0u32;
        for &seq in gaps.iter() {
            let rel = seq.wrapping_sub(hcr);
            if (1..=32).contains(&rel) {
                bitfield |= 1 << (rel & 31);
            }
        }
        (hcr, bitfield)
    }

    /// Reset the SACK state — a fresh session must not inherit the old mark.
    /// Bug №215: the send ledgers belong to this session just as much, so a
    /// reused connection must not keep re-sending the previous session's
    /// queue against new sequence space.
    pub fn reset_reliable_tracking(&self) {
        *self.reliable_hcr.lock() = 0;
        self.reliable_gaps.lock().clear();
        for channel in &self.channels {
            channel.clear_send_queue();
        }
    }
}
