use super::*;
use crate::connection::{OutgoingPacket, SESSION_UNSET};
use crate::fragment::{make_fragments, FRAGMENT_HEADER_SIZE};
use std::sync::atomic::Ordering;
use tracing::{debug, warn};

/// One queued client datagram awaiting the writer task.
pub(super) struct OutboxItem {
    header: PacketHeader,
    payload: Vec<u8>,
}

impl NetClient {
    /// Bug №172: the single writer for queued client datagrams.
    ///
    /// `send_input` and `send_command` are synchronous, so they cannot await a
    /// socket write. They used to spawn a task each; now they serialise into
    /// this FIFO and one task does the writing, in order.
    pub(super) fn start_outbox_writer(&self) {
        let mut rx_slot = self.outbox_rx.lock();
        if rx_slot.is_none() {
            // Bug №1064: a reconnect needs a fresh queue. `disconnect()`
            // aborted the previous writer, and the receiver died with it, so
            // without this the sender slot stayed empty and every
            // `send_input`/`send_command` after the reconnect was dropped as
            // "outbox closed" while the connection looked healthy.
            let (sender, receiver) = mpsc::channel(CLIENT_OUTBOX_QUEUE_LIMIT);
            *rx_slot = Some(receiver);
            *self.outbox.lock() = Some(sender);
        }
        let Some(mut rx) = rx_slot.take() else {
            return;
        };
        drop(rx_slot);
        let socket = self.socket.clone();
        let bandwidth = self.bandwidth_tracker.clone();
        let limiter = self.bandwidth_limiter.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        // Bug №700: the seal travels with the writer, together with the
        // sequence counter it drives. Bug №1057: the key state, not one key.
        let wire_keys = self.wire_keys.clone();
        let wire_seq = self.wire_seq.clone();
        let flush_send_failures = self.flush_send_failures.clone();

        let handle = tokio::spawn(async move {
            while let Some(OutboxItem { header, payload }) = rx.recv().await {
                let out = OutgoingPacket {
                    header,
                    payload: std::sync::Arc::new(payload),
                };
                match Self::send_raw(
                    &socket,
                    &bandwidth,
                    &limiter,
                    limit_enabled,
                    &out,
                    &wire_keys,
                    &wire_seq,
                )
                .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        debug!("client outbox send not admitted");
                    }
                    Err(e) => {
                        flush_send_failures.fetch_add(1, Ordering::Relaxed);
                        warn!("client outbox send failed: {e}");
                    }
                }
            }
        });
        *self.outbox_handle.lock() = Some(handle);
    }

    /// Bug №172: serialise instead of spawning. `payload` must already be the
    /// postcard body; the writer frames it with the header. Returns whether
    /// the item was accepted: the disconnect path must know if the farewell
    /// now lives in the writer's queue (bug №1057).
    pub(super) fn enqueue(&self, mut header: PacketHeader, payload: Vec<u8>) -> bool {
        let Ok(len) = u16::try_from(payload.len()) else {
            warn!(
                "outbox: payload {} exceeds the u16 header size",
                payload.len()
            );
            return false;
        };
        header.payload_size = len;
        // Bug №1064: the queue may be gone between a disconnect and the next
        // connect. Clone the sender out so the slot lock is not held across
        // the send decision (try_send never blocks either way).
        let sender = self.outbox.lock().clone();
        let Some(sender) = sender else {
            warn!("client outbox closed; dropping a queued packet");
            return false;
        };
        // Bug №613: the queue is bounded, so a send can now fail because it is
        // FULL — the writer fell behind. That is a dropped packet and it is
        // counted; bounding a queue must not become a new silent loss.
        match sender.try_send(OutboxItem { header, payload }) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped_outbox.fetch_add(1, Ordering::Relaxed);
                warn!("client outbox full; dropping a queued packet");
                false
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                warn!("client outbox closed; dropping a queued packet");
                false
            }
        }
    }

    pub fn send_input(&self, mut input: InputPacket) {
        // Bug №216: the session echo overwrites whatever the caller
        // filled — the session belongs to the connection, not to callers,
        // so a caller that never negotiated cannot poison the field.
        input.session = self
            .connection
            .lock()
            .as_ref()
            .map(|conn| conn.session())
            .unwrap_or(SESSION_UNSET);

        let seq = {
            let mut iseq = self.input_sequence.lock();
            *iseq = iseq.wrapping_add(1);
            *iseq
        };

        // Bug №82: keyed by input.tick, the value the server ack echoes.
        // Bug №171: bounded — see track_pending_input.
        Self::track_pending_input(&self.pending_inputs, &input);

        // Bug №77: fill real acks so the server can GC its reliable queue.
        // Bug №167: real SACK state (contiguous mark + gap bits).
        let (ack, ack_bitfield) = self
            .connection
            .lock()
            .as_ref()
            .map(|c| c.ack_info())
            .unwrap_or((0, 0));

        let header = PacketHeader::new(
            PacketType::Input,
            ChannelType::UnreliableSequenced,
            seq,
            ack,
            ack_bitfield,
            0,
        );

        // Bug №172: queue instead of spawning a task per input.
        // Bug №783: record explicit input activity so the send loop can
        // suppress its synthetic pump input while the app is active.
        match rfs_core::packet::encode(&input) {
            Ok(payload) => {
                self.enqueue(header, payload);
                *self.last_explicit_input_at.lock() = Some(Instant::now());
            }
            Err(e) => warn!("send_input: serialize failed: {e}"),
        }
    }

    pub fn send_command(&self, command: ServerCommand) {
        if let Some(conn) = self.connection.lock().as_mut() {
            // Single transport sequence per datagram: command_id is derived
            // from the same header sequence (no SACK hole, no correlation drift).
            // For a fragmented command this is the FIRST fragment's sequence,
            // which is really sent, so the reliable stream has no hole.
            let seq = conn.next_sequence(ChannelType::ReliableOrdered);
            let command_id = seq as u64;

            let packet = CommandPacket {
                command_id,
                command,
                // Bug №216: the session echo rides every command.
                session: conn.session(),
            };
            // Bug №77: ack the server's sequence high-water mark too.
            // Bug №167: real SACK state.
            let (ack, ack_bitfield) = conn.ack_info();

            // Bug №172: queue instead of spawning a task per command.
            match rfs_core::packet::encode(&packet) {
                Ok(payload) => {
                    let fits =
                        crate::auth::AUTH_WIRE_LEN + HEADER_SIZE + payload.len() <= MAX_PACKET_SIZE;
                    if fits {
                        let mut header = PacketHeader::new(
                            PacketType::Command,
                            ChannelType::ReliableOrdered,
                            seq,
                            ack,
                            ack_bitfield,
                            0,
                        );
                        header.payload_size = payload.len() as u16;
                        // Bug №215: the command rides ReliableOrdered — mirror it
                        // into the ledger BEFORE the queue serializes the send, so
                        // a burst cannot strand an un-mirrored command.
                        conn.register_reliable_send(&header, &payload);
                        self.enqueue(header, payload);
                    } else {
                        // A command above the MTU (a long chat message) used
                        // to be registered in the ledger and then refused by
                        // the wire guard forever: nothing was delivered and
                        // the entry kept retransmitting. Fragment it instead,
                        // like the server does for its own oversized messages.
                        Self::queue_fragmented_command(
                            conn,
                            seq,
                            ack,
                            ack_bitfield,
                            payload,
                            &|header, payload| {
                                self.enqueue(header, payload);
                            },
                        );
                    }
                }
                Err(e) => warn!("send_command: serialize failed: {e}"),
            }
        }
    }

    /// Split an oversized Command into reliable Fragment datagrams. The first
    /// fragment keeps `first_seq` (already allocated for the command id), the
    /// rest take fresh sequences; every fragment is mirrored into the ledger
    /// so a lost one is retransmitted like any other reliable datagram.
    fn queue_fragmented_command(
        conn: &Connection,
        first_seq: u32,
        ack: u32,
        ack_bitfield: u32,
        payload: Vec<u8>,
        enqueue: &dyn Fn(PacketHeader, Vec<u8>),
    ) {
        let chunk_budget = MAX_PACKET_SIZE
            .saturating_sub(crate::auth::AUTH_WIRE_LEN)
            .saturating_sub(HEADER_SIZE)
            .saturating_sub(FRAGMENT_HEADER_SIZE);
        if chunk_budget == 0 {
            warn!("send_command: no room for fragments after the wire framing");
            return;
        }
        let msg_id = conn.next_fragment_id_for(PacketType::Command);
        let pieces = make_fragments(
            PacketType::Command,
            &payload,
            msg_id,
            chunk_budget + FRAGMENT_HEADER_SIZE,
        );
        if pieces.is_empty() {
            warn!("send_command: the command could not be fragmented");
            return;
        }
        let mut seq = first_seq;
        for (index, piece) in pieces.into_iter().enumerate() {
            if index > 0 {
                seq = conn.next_sequence(ChannelType::ReliableOrdered);
            }
            let mut header = PacketHeader::new(
                PacketType::Fragment,
                ChannelType::ReliableOrdered,
                seq,
                ack,
                ack_bitfield,
                0,
            );
            header.payload_size = piece.len() as u16;
            conn.register_reliable_send(&header, &piece);
            enqueue(header, piece);
        }
    }
}
