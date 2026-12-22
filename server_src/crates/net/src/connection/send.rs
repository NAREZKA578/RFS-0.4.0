//! Outbound builders: heartbeat, handshake accept, snapshots, events and the
//! fragmentation path.

use super::{max_payload_len, Connection, ConnectionError, OutgoingPacket};
use crate::fragment::{make_fragments, FRAGMENT_HEADER_SIZE};
use rfs_core::packet::*;
use rfs_core::time::TICK_RATE;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

impl Connection {
    pub fn send_heartbeat(&self) -> Option<OutgoingPacket> {
        let channel = ChannelType::ReliableOrdered;
        let seq = self.next_sequence(channel);
        *self.last_heartbeat.lock() = Instant::now();
        let packet = HeartbeatPacket {
            client_time: self.heartbeat_tracker.stamp(),
            server_time: 0.0,
            session: self.session(),
        };
        let header = self.ack_header(PacketType::Heartbeat, channel, seq, 0);
        // OutgoingPacket::new refuses on serialize failure, so nothing but a
        // real datagram enters either bookkeeping.
        let outgoing = OutgoingPacket::new(header, packet)?;
        self.track_reliable(seq);
        // Bug №215: a dropped heartbeat never came back before; now the
        // ledger re-sends it until the ack (or the budget) decides.
        self.register_reliable_send(&outgoing.header, &outgoing.payload);
        Some(outgoing)
    }

    pub fn send_heartbeat_ack(
        &self,
        echo_client_time: f64,
    ) -> Result<Vec<OutgoingPacket>, ConnectionError> {
        let channel = ChannelType::UnreliableSequenced;
        let seq = self.next_sequence(channel);
        let packet = HeartbeatPacket {
            // Echo the peer's token so its round-trip sample names the send
            // this answers, not just its latest one.
            client_time: echo_client_time,
            server_time: 0.0,
            session: self.session(),
        };
        // Bug №982: the `ack` field used to echo the heartbeat's sequence while
        // `ack_bitfield` described the real SACK state relative to `hcr`. The
        // peer reads both halves against the same base, so the pair lied about
        // which sequences it covered and could corrupt its reliable GC.
        //
        // Bug №992: the answer also went out as `ReliableOrdered` without
        // entering the retransmit ledger, so the receiver tracked a reliable
        // sequence this side would never resend. A heartbeat ack is liveness,
        // not state — like `InputAck` it goes unreliable, and the real receive
        // state (`ack_header`) is what it advertises. RTT is measured against
        // `last_heartbeat` on receipt, never against this echoed field.
        let header = self.ack_header(PacketType::HeartbeatAck, channel, seq, 0);
        Ok(OutgoingPacket::new(header, packet).into_iter().collect())
    }

    pub fn send_connect_accept(
        &self,
        server_tick: u64,
        server_time: f64,
        match_id: Uuid,
    ) -> Option<OutgoingPacket> {
        let channel = ChannelType::ReliableOrdered;
        let seq = self.next_sequence(channel);
        let packet = ConnectAcceptPacket {
            server_tick,
            server_time,
            assigned_client_id: self.id,
            match_id,
            tick_rate: TICK_RATE,
            // Bug №216: this is where the client first learns the session it
            // must echo from now on.
            session: self.session(),
        };
        let header = self.ack_header(PacketType::ConnectAccept, channel, seq, 0);
        let outgoing = OutgoingPacket::new(header, packet)?;
        self.track_reliable(seq);
        // Bug №215: a lost ConnectAccept used to hang the client until it
        // reconnected from scratch; the ledger restores the accept itself.
        self.register_reliable_send(&outgoing.header, &outgoing.payload);
        Some(outgoing)
    }

    pub fn send_state(&self, state: StatePacket) -> Vec<OutgoingPacket> {
        let mut packets = Vec::new();
        // Bug №8: a masked serialize error used to go out as an empty
        // State that the peer drops in deserialize. Skip loudly instead.
        // Bug №732: postcard; the error stays a bincode::Error (Custom).
        let serialized = match rfs_core::packet::encode(&state) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("send_state serialize failed, skipping: {e}");
                return packets;
            }
        };

        if serialized.len() <= max_payload_len(&self.config) {
            let channel = ChannelType::UnreliableSequenced;
            let seq = self.next_sequence(channel);
            let header = self.ack_header(PacketType::State, channel, seq, 0);
            // Reuse already-serialized bytes (no second serialize + clone).
            packets.extend(OutgoingPacket::raw(header, serialized));
        } else {
            packets.extend(self.fragment_large_packet(PacketType::State, serialized));
        }
        packets
    }

    pub fn serialize_state_delta(&self, delta: StateDeltaPacket) -> Option<Vec<u8>> {
        match rfs_core::packet::encode(&delta) {
            Ok(bytes) => Some(bytes),
            Err(e) => {
                warn!("send_state_delta serialize failed, skipping: {e}");
                None
            }
        }
    }

    /// Like `send_state_delta` but takes already-serialized payload bytes. The
    /// payload is the expensive part; at 100-200 clients the same layer delta
    /// is byte-identical for every client that shares a base tick, so the
    /// server serializes it once per round and reuses the bytes (the per-client
    /// sequence header is still fresh here, which is why the cache lives at the
    /// payload level and never below).
    ///
    /// Bug #818: accepts shared bytes so cache hits avoid cloning payload content.
    pub fn send_state_delta_bytes(&self, serialized: Arc<Vec<u8>>) -> Vec<OutgoingPacket> {
        let mut packets = Vec::new();

        if serialized.len() <= max_payload_len(&self.config) {
            let channel = ChannelType::UnreliableSequenced;
            let seq = self.next_sequence(channel);
            let header = self.ack_header(PacketType::StateDelta, channel, seq, 0);
            packets.extend(OutgoingPacket::raw(header, serialized));
        } else {
            packets
                .extend(self.fragment_large_packet(PacketType::StateDelta, (*serialized).clone()));
        }
        packets
    }

    pub fn send_event(&self, event: EventPacket) -> Vec<OutgoingPacket> {
        // Bug №28: large events are fragmentable just like State/Delta —
        // previously they overflowed the MTU guard and were dropped by the
        // `let _` at the call site.
        let serialized = match rfs_core::packet::encode(&event) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("send_event serialize failed, skipping: {e}");
                return Vec::new();
            }
        };

        if serialized.len() <= max_payload_len(&self.config) {
            let channel = ChannelType::UnreliableSequenced;
            let seq = self.next_sequence(channel);
            // Bug №272 (canceled warnings registry): events go out UNRELIABLE, and enter no ledger.
            //
            // Making them reliable was possible once №215 wired the
            // retransmit layer — it would have bought nothing: events are
            // notifications, not state. The client puts them on an event
            // queue and keeps its world state in the layer deltas
            // (`entity_states`), where every event's content also arrives;
            // re-deliveries would just fire the notification twice. At 200
            // bots `broadcast_event` fans every event out to every client, so
            // a ledger entry per event would have churned continuously.
            //
            // The one field that was NOT covered by any layer — the hit
            // normal and compartment — is now carried in layer 0, so nothing
            // gameplay-relevant is lost.
            //
            // Per plan §3.4, guaranteed delivery is required for COMMANDS
            // ("seal the bulkhead"), not for events. `CommandAck` and
            // `Connect` keep `ReliableOrdered` and keep tracking.
            let header = self.ack_header(PacketType::Event, channel, seq, serialized.len() as u16);
            OutgoingPacket::raw(header, serialized)
                .into_iter()
                .collect()
        } else {
            self.fragment_large_packet(PacketType::Event, serialized)
        }
    }

    /// Bug №698: the world's static description, sent once when the client
    /// connects.
    ///
    /// It rides the reliable ledger, exactly like the accept: the client
    /// cannot recover a lost copy on its own (it stops retransmitting the
    /// Connect once it sees the accept), and a world the client never heard of
    /// is a session it cannot draw. The ledger re-sends until the client's ack
    /// covers it.
    pub fn send_map_description(
        &self,
        description: &rfs_core::world::MapDescription,
    ) -> Vec<OutgoingPacket> {
        let packet = MapDescriptionPacket {
            name: description.name.clone(),
            bounds_min: description.bounds_min,
            bounds_max: description.bounds_max,
            obstacles: description.obstacles.clone(),
        };
        let serialized = match rfs_core::packet::encode(&packet) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("send_map_description serialize failed, skipping: {e}");
                return Vec::new();
            }
        };
        if serialized.len() <= max_payload_len(&self.config) {
            let channel = ChannelType::ReliableOrdered;
            let seq = self.next_sequence(channel);
            let header = self.ack_header(
                PacketType::MapDescription,
                channel,
                seq,
                serialized.len() as u16,
            );
            let Some(outgoing) = OutgoingPacket::raw(header, serialized) else {
                return Vec::new();
            };
            self.track_reliable(seq);
            self.register_reliable_send(&outgoing.header, &outgoing.payload);
            vec![outgoing]
        } else {
            // A map with thousands of structures does not fit a datagram; the
            // fragmentation path carries it, exactly as it carries a full
            // state.
            self.fragment_large_packet(PacketType::MapDescription, serialized)
        }
    }

    /// Stage III / 6.4: the match weather, sent beside the map on every
    /// accept (and every retry of one). It is a handful of bytes, so unlike
    /// the map it never needs fragmentation. It rides the reliable ledger:
    /// a lost copy is otherwise permanent, because the client stops
    /// retransmitting the Connect once it sees the accept.
    pub fn send_weather(&self, weather: &rfs_core::weather::WeatherState) -> Vec<OutgoingPacket> {
        let packet = WeatherPacket { weather: *weather };
        let serialized = match rfs_core::packet::encode(&packet) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("send_weather serialize failed, skipping: {e}");
                return Vec::new();
            }
        };
        if serialized.len() > max_payload_len(&self.config) {
            warn!(
                "send_weather payload {} exceeds {}, skipping",
                serialized.len(),
                max_payload_len(&self.config)
            );
            return Vec::new();
        }
        let channel = ChannelType::ReliableOrdered;
        let seq = self.next_sequence(channel);
        let header = self.ack_header(PacketType::Weather, channel, seq, serialized.len() as u16);
        let Some(outgoing) = OutgoingPacket::raw(header, serialized) else {
            return Vec::new();
        };
        self.track_reliable(seq);
        self.register_reliable_send(&outgoing.header, &outgoing.payload);
        vec![outgoing]
    }

    pub fn send_command_ack(
        &self,
        command_id: u64,
        success: bool,
        error: Option<String>,
    ) -> Vec<OutgoingPacket> {
        let packet = CommandAckPacket {
            command_id,
            success,
            error,
        };
        let serialized = match rfs_core::packet::encode(&packet) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("send_command_ack serialize failed, skipping: {e}");
                return Vec::new();
            }
        };

        if serialized.len() <= max_payload_len(&self.config) {
            let channel = ChannelType::ReliableOrdered;
            let seq = self.next_sequence(channel);
            let header = self.ack_header(
                PacketType::CommandAck,
                channel,
                seq,
                serialized.len() as u16,
            );
            let packet = match OutgoingPacket::raw(header, serialized) {
                Some(packet) => packet,
                None => return Vec::new(),
            };
            self.track_reliable(seq);
            // Bug №215: the command result is the "seal the bulkhead"
            // guarantee from plan §3.4 — the client may re-fire the command if
            // it never learns the outcome, which is exactly why a lost ack
            // goes back through the ledger instead of vanishing.
            self.register_reliable_send(&packet.header, &packet.payload);
            vec![packet]
        } else {
            self.fragment_large_packet(PacketType::CommandAck, serialized)
        }
    }

    pub fn send_input_ack(&self, ack: InputAckPacket) -> Vec<OutgoingPacket> {
        let serialized = match rfs_core::packet::encode(&ack) {
            Ok(bytes) => bytes,
            Err(e) => {
                warn!("send_input_ack serialize failed, skipping: {e}");
                return Vec::new();
            }
        };

        if serialized.len() <= max_payload_len(&self.config) {
            let channel = ChannelType::UnreliableSequenced;
            let seq = self.next_sequence(channel);
            // Bug №272 (canceled warnings registry): unreliable, and NOT tracked — it was the one send path
            // that declared `ReliableOrdered` without calling
            // `track_reliable`, so the channel promised a guarantee the
            // bookkeeping never recorded. That is the worst of both: no
            // delivery guarantee AND a sequence that can never be reclaimed.
            //
            // Losing one ack is harmless by construction, which is what keeps
            // it unreliable even now that retransmit exists (№215): the
            // client's `pending_inputs` is capped (bug №171) and evicts the
            // oldest, so a lost ack delays one slot's release for up to the
            // cap rather than leaking. `last_acknowledged_tick` is only ever
            // moved forward, so a lost ack also delays nothing — the next one
            // carries the same information. Mirroring it into the ledger
            // would instead resend ~6000 packets/s of pure staleness at
            // 30 acks/s and 200 clients.
            let header =
                self.ack_header(PacketType::InputAck, channel, seq, serialized.len() as u16);
            OutgoingPacket::raw(header, serialized)
                .into_iter()
                .collect()
        } else {
            self.fragment_large_packet(PacketType::InputAck, serialized)
        }
    }

    /// The next Fragment msg_id for one original packet type. Each type owns
    /// its own counter (see `fragment_ids`): the receiver's forward-jump guard
    /// is per type, so the numbering that feeds it must be per type too.
    /// Wrap skips zero, which is the "never stamped" value.
    pub(crate) fn next_fragment_id_for(&self, packet_type: PacketType) -> u32 {
        let mut ids = self.fragment_ids.lock();
        let id = ids.entry(packet_type as u8).or_insert(0);
        *id = id.wrapping_add(1);
        if *id == 0 {
            *id = 1;
        }
        *id
    }

    fn fragment_large_packet(&self, packet_type: PacketType, data: Vec<u8>) -> Vec<OutgoingPacket> {
        let mut packets = Vec::new();
        let max_payload = max_payload_len(&self.config).saturating_sub(FRAGMENT_HEADER_SIZE);
        if max_payload == 0 {
            warn!("max_packet_size leaves no room for fragments, dropping");
            return packets;
        }
        let msg_id = self.next_fragment_id_for(packet_type);

        for payload in make_fragments(
            packet_type,
            &data,
            msg_id,
            max_payload + FRAGMENT_HEADER_SIZE,
        ) {
            // Bug №163: fragments used to always ride UnreliableSequenced, so a
            // reliable message above the MTU (a CommandAck) lost its channel
            // semantics the moment it needed fragmenting. Keep the reliable
            // packet's channel, and register the reliable sequences so the
            // peer's queue can be garbage-collected.
            //
            // Bug №215: `Event` and `InputAck` left this list — №272 (canceled warnings registry) made
            // them unreliable on the small-packet path, and this mapping
            // quietly resurrected the oversized ones into the reliable
            // bucket. With the retransmit ledger live that is no longer a
            // bookkeeping nicety: every dropped chunk of every event would
            // be re-sent, exactly the churn №272 (canceled warnings registry) removed.
            let channel = match packet_type {
                PacketType::Command
                | PacketType::CommandAck
                | PacketType::Connect
                | PacketType::ConnectAccept
                | PacketType::MapDescription => ChannelType::ReliableOrdered,
                _ => ChannelType::UnreliableSequenced,
            };
            // Bug №1059: the fragment's sequence comes from the space of the
            // channel it actually rides, not from a shared counter.
            let seq = self.next_sequence(channel);
            let header = self.ack_header(PacketType::Fragment, channel, seq, payload.len() as u16);
            let outgoing = match OutgoingPacket::raw(header, payload) {
                Some(packet) => packet,
                None => continue,
            };
            if matches!(
                channel,
                ChannelType::ReliableOrdered | ChannelType::ReliableUnordered
            ) {
                self.track_reliable(seq);
                // Bug №215: №167(3) said fragment reordering "relies on the
                // resend" — now there is one. The ledger holds the fragment
                // payload; the assembler's msg_id dedup (fragment.rs) swallows
                // the repeats.
                self.register_reliable_send(&outgoing.header, &outgoing.payload);
            }
            packets.push(outgoing);
        }
        packets
    }

    /// Feed one `Fragment` payload into this connection's reassembler.
    /// Returns the original packet type plus the full message bytes once complete.
    pub fn reassemble_fragment(&self, payload: &[u8]) -> Option<(PacketType, Vec<u8>)> {
        self.fragment_assembler.lock().push(payload)
    }

    /// Stage I: refuse a completed message whose nested session echo was
    /// wrong and give its reserved bytes back to the shared budget.
    pub fn discard_fragment_group(&self, orig_type: PacketType, msg_id: u32) {
        self.fragment_assembler
            .lock()
            .discard_group(orig_type, msg_id);
    }

    /// Stage I: TTL maintenance does not depend on new traffic.
    pub fn sweep_fragments(&self) {
        self.fragment_assembler.lock().sweep();
    }

    pub fn should_send_heartbeat(&self) -> bool {
        self.last_heartbeat.lock().elapsed() >= self.config.heartbeat_interval
    }

    pub fn update_heartbeat(&self) {
        *self.last_heartbeat.lock() = Instant::now();
    }

    /// The wire token for one heartbeat send (see [`super::HeartbeatTracker`]).
    pub fn heartbeat_token(&self) -> f64 {
        self.heartbeat_tracker.stamp()
    }

    /// Resolve an echoed heartbeat token into a round-trip sample.
    pub fn resolve_heartbeat(&self, echoed: f64) -> Option<Duration> {
        self.heartbeat_tracker.resolve(echoed)
    }
}
