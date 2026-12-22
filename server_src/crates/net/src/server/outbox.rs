//! The single ordered outbox: bounded channels per priority class, a bounded
//! overflow for the deferred packets, and the one writer task that drains it.

use super::config::OUTBOX_OVERFLOW_LIMIT;
use super::wire::is_critical_control_packet;
use super::NetServer;
use crate::connection::{Connection, OutgoingPacket};
use parking_lot::Mutex;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// One queued datagram awaiting the writer task.
pub(super) struct OutboxItem {
    conn: Arc<Connection>,
    packet: OutgoingPacket,
}

/// What happened to one packet offered to a bounded outbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutboxAdmission {
    Queued,
    Deferred,
    Dropped,
    Closed,
}

/// Stage I: a full outbox no longer means "forget the packet". The item moves
/// to a bounded overflow deque that the writer drains before it waits for new
/// channel traffic. Only when the overflow is ALSO full is the packet counted
/// as dropped — the same measured bound as before, with a recovery path.
pub(super) fn offer_outbox_item<T>(
    tx: &mpsc::Sender<T>,
    overflow: &Mutex<VecDeque<T>>,
    dropped: &AtomicU64,
    item: T,
) -> OutboxAdmission {
    match tx.try_send(item) {
        Ok(()) => OutboxAdmission::Queued,
        Err(mpsc::error::TrySendError::Full(item)) => {
            let mut queue = overflow.lock();
            if queue.len() >= OUTBOX_OVERFLOW_LIMIT {
                dropped.fetch_add(1, Ordering::Relaxed);
                return OutboxAdmission::Dropped;
            }
            queue.push_back(item);
            OutboxAdmission::Deferred
        }
        Err(mpsc::error::TrySendError::Closed(_)) => OutboxAdmission::Closed,
    }
}

/// Pick the next queued item without blocking, preserving each class's FIFO:
/// a class's channel drains before its overflow, because the overflow only
/// holds items deferred while that channel was full — i.e. strictly NEWER
/// ones. Critical traffic still wins over normal unless the fairness streak
/// forces one normal slot. Returns the item and whether it is critical.
pub(super) fn take_queued_outbox_item<T>(
    critical_rx: &mut mpsc::Receiver<T>,
    critical_overflow: &Mutex<VecDeque<T>>,
    normal_rx: &mut mpsc::Receiver<T>,
    normal_overflow: &Mutex<VecDeque<T>>,
    force_normal: bool,
) -> Option<(T, bool)> {
    if force_normal {
        if let Ok(item) = normal_rx.try_recv() {
            return Some((item, false));
        }
    } else if let Ok(item) = critical_rx.try_recv() {
        return Some((item, true));
    }
    if force_normal {
        if let Some(item) = normal_overflow.lock().pop_front() {
            return Some((item, false));
        }
        if let Ok(item) = critical_rx.try_recv() {
            return Some((item, true));
        }
        critical_overflow
            .lock()
            .pop_front()
            .map(|item| (item, true))
    } else {
        if let Some(item) = critical_overflow.lock().pop_front() {
            return Some((item, true));
        }
        if let Ok(item) = normal_rx.try_recv() {
            return Some((item, false));
        }
        normal_overflow.lock().pop_front().map(|item| (item, false))
    }
}

impl NetServer {
    /// Bug №172: the single writer for every queued datagram.
    ///
    /// A FIFO channel plus one draining task replaces one spawned task per
    /// ack/event/disconnect. The executor queue no longer grows with traffic,
    /// and datagrams leave in the order they were queued — which the old
    /// racing tasks did not guarantee.
    pub(super) fn start_outbox_writer(&self) {
        let Some(mut normal_rx) = self.outbox_rx.lock().take() else {
            return;
        };
        let Some(mut critical_rx) = self.outbox_critical_rx.lock().take() else {
            return;
        };
        let socket = self.socket.clone();
        let bandwidth = self.bandwidth_tracker.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        let auth = self.wire_auth.clone();
        let event_sender = self.event_sender.clone();
        let dropped_events = self.dropped_events.clone();
        let outbox_overflow = self.outbox_overflow.clone();
        let outbox_critical_overflow = self.outbox_critical_overflow.clone();

        let handle = tokio::spawn(async move {
            // Bug №901: critical-first drain prevents control latency, but a
            // constant critical flood must not starve normal traffic forever.
            // After a bounded critical streak, yield one normal slot if present.
            let mut critical_streak: u32 = 0;
            const CRITICAL_FAIRNESS_STREAK: u32 = 64;
            loop {
                let force_normal = critical_streak >= CRITICAL_FAIRNESS_STREAK;
                // Drain what is already queued before blocking. The overflow
                // is the tail of its channel (see `take_queued_outbox_item`),
                // so this order is the wire order.
                let picked = take_queued_outbox_item(
                    &mut critical_rx,
                    &outbox_critical_overflow,
                    &mut normal_rx,
                    &outbox_overflow,
                    force_normal,
                );
                let (item, critical) = match picked {
                    Some(picked) => picked,
                    None => {
                        // Nothing queued anywhere: block for the next datagram.
                        if force_normal {
                            tokio::select! {
                                biased;
                                maybe = normal_rx.recv() => match maybe {
                                    Some(item) => (item, false),
                                    None => match critical_rx.recv().await {
                                        Some(item) => (item, true),
                                        None => break,
                                    },
                                },
                                maybe = critical_rx.recv() => match maybe {
                                    Some(item) => (item, true),
                                    None => break,
                                },
                            }
                        } else {
                            tokio::select! {
                                biased;
                                maybe = critical_rx.recv() => match maybe {
                                    Some(item) => (item, true),
                                    None => match normal_rx.recv().await {
                                        Some(item) => (item, false),
                                        None => break,
                                    },
                                },
                                maybe = normal_rx.recv() => match maybe {
                                    Some(item) => (item, false),
                                    None => match critical_rx.recv().await {
                                        Some(item) => (item, true),
                                        None => break,
                                    },
                                },
                            }
                        }
                    }
                };
                if critical {
                    critical_streak = critical_streak.saturating_add(1);
                } else {
                    critical_streak = 0;
                }
                let OutboxItem { conn, packet } = item;
                if let Err(e) = Self::send_packet(
                    &socket,
                    &conn,
                    &packet,
                    &bandwidth,
                    limit_enabled,
                    &auth,
                    &event_sender,
                    &dropped_events,
                )
                .await
                {
                    // An oversize or unadmittable packet is a per-packet
                    // problem; the connection keeps running.
                    warn!("outbox send failed for connection {}: {e}", conn.id);
                }
            }
        });
        *self.outbox_handle.lock() = Some(handle);
    }

    /// Bug №172: queue instead of spawning. Returns false only if the server
    /// has been dropped, which is the one case where a send is truly lost.
    ///
    /// Bug №613: the channel is bounded now, so `send` can also fail because it
    /// is FULL — a consumer that fell behind. That is a dropped packet, and it
    /// is counted: a silently dropped farewell or ack is the kind of failure
    /// that looks like a network problem for an hour.
    pub(super) fn enqueue(&self, conn: Arc<Connection>, packets: Vec<OutgoingPacket>) {
        for packet in packets {
            let critical = is_critical_control_packet(packet.header.packet_type);
            let (queue, overflow) = if critical {
                (&self.outbox_critical, &self.outbox_critical_overflow)
            } else {
                (&self.outbox, &self.outbox_overflow)
            };
            match offer_outbox_item(
                queue,
                overflow,
                &self.dropped_outbox,
                OutboxItem {
                    conn: conn.clone(),
                    packet,
                },
            ) {
                OutboxAdmission::Queued => {}
                OutboxAdmission::Deferred => {
                    debug!(
                        "outbox {} full; deferring a packet for connection {}",
                        if critical { "critical" } else { "normal" },
                        conn.id
                    );
                }
                OutboxAdmission::Dropped => {
                    // Only the overflow itself being full is a drop now; the
                    // counter keeps its old meaning for operators.
                    warn!(
                        "outbox {} and its overflow are full; dropping a packet for connection {}",
                        if critical { "critical" } else { "normal" },
                        conn.id
                    );
                }
                OutboxAdmission::Closed => {
                    warn!("outbox closed; dropping packet for connection {}", conn.id);
                    return;
                }
            }
        }
    }
}
