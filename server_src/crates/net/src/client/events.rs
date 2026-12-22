use super::*;
use crate::bandwidth::BandwidthStats;
use crate::snapshot::Snapshot;
use std::sync::atomic::Ordering;
use tracing::warn;

#[derive(Debug, Clone)]
// The variants differ in size because some carry a snapshot inline. Boxing the
// large one would shrink the enum at the cost of an allocation on every state
// update, and would change a public enum that the UI and the harness both match
// on — a cost paid outside this crate to save bytes that are never allocated in
// bulk here, because these events are queued once and moved, not stored in
// dense arrays. The lint is real and deliberately not acted on.
#[allow(clippy::large_enum_variant)]
pub enum ClientEvent {
    Connected {
        connection_id: u32,
        server_tick: u64,
        match_id: Uuid,
    },
    Disconnected {
        reason: DisconnectReason,
    },
    ConnectionFailed {
        reason: ConnectRejectReason,
    },
    StateUpdate {
        // Bug №745: the coalescing slot shares the apply path's allocation
        // (`Arc`) instead of receiving a whole-world deep copy per applied
        // delta. Consumers read through the `Arc`; taking the snapshot out
        // (take_latest_state) moves the Arc handle, not the world.
        snapshot: Arc<Snapshot>,
    },
    EntityUpdate {
        entity_id: EntityId,
        snapshot: EntitySnapshot,
    },
    EntityRemoved {
        entity_id: EntityId,
    },
    ProjectileUpdate {
        projectile_id: EntityId,
        snapshot: ProjectileSnapshot,
    },
    ProjectileRemoved {
        projectile_id: EntityId,
    },
    GameEvent {
        event: GameEvent,
    },
    CommandAck {
        command_id: u64,
        success: bool,
        error: Option<String>,
    },
    InputAck {
        tick: u32,
        accepted: bool,
    },
    BandwidthStats {
        stats: BandwidthStats,
    },
    RttUpdate {
        rtt: Duration,
    },
    Error {
        error: String,
    },
}

/// Outcome of an event delivery attempt.
///
/// Replaces `mpsc::error::{SendError, TrySendError}<ClientEvent>` as the return
/// type. Those carry the 288-byte `ClientEvent` back to the caller, which makes
/// every `Result` in this file large enough to matter and gives the caller
/// nothing it can use. The two failure modes are genuinely different, though,
/// and callers are expected to react differently:
///
/// - [`Full`](Self::Full) — the consumer is behind. Transient; the newest
///   state supersedes the lost one.
/// - [`Closed`](Self::Closed) — the receiver is gone for good. Retrying is
///   pointless and the connection should be torn down.
///
/// `#[must_use]` on purpose. A discarded `Disposition` is exactly the mistake
/// that made this sink exist in the first place — the old call sites wrote
/// `let _ = send(..)` and threw away every failure, so a broken event path was
/// indistinguishable from a healthy one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[must_use = "the caller has to decide what a refused event means"]
pub(super) enum Disposition {
    Delivered,
    /// The bounded queue was full (non-blocking path only).
    Full,
    /// The receiver was dropped; no further delivery will ever succeed.
    Closed,
}

impl Disposition {
    /// Whether the event actually reached the consumer.
    fn delivered(self) -> bool {
        matches!(self, Self::Delivered)
    }
}

/// Bug №175: sender wrapper that records backpressure.
///
/// The event queue is bounded, so `send` can now legitimately fail. Swallowing
/// that with `let _ =` would hide a consumer that cannot keep up — exactly the
/// condition that used to OOM the process. Dropping is still the right
/// behaviour; it just has to be visible.
#[derive(Clone)]
pub(super) struct EventSink {
    tx: mpsc::Sender<ClientEvent>,
    dropped: Arc<AtomicU64>,
    /// Bug №175 follow-up: overflow and "the consumer is gone" are different
    /// faults. A closed channel is terminal and must not be counted as routine
    /// backpressure, or a shutdown looks like a slow client in the metrics.
    pub(super) closed: Arc<AtomicU64>,
}

impl EventSink {
    pub(super) fn new(tx: mpsc::Sender<ClientEvent>, dropped: Arc<AtomicU64>) -> Self {
        Self {
            tx,
            dropped,
            closed: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Delivers an event, waiting for room in the bounded channel.
    ///
    /// Only for the critical, low-rate lifecycle events (connect, disconnect,
    /// errors, acks) that must not be lost: the caller is an `async` context
    /// and blocking here is the intended backpressure.
    ///
    /// `Full` is impossible on this path — `mpsc::Sender::send` awaits for
    /// capacity — so only `Delivered` and `Closed` can come back.
    async fn send(&self, event: ClientEvent) -> Disposition {
        match self.tx.send(event).await {
            Ok(()) => Disposition::Delivered,
            Err(_) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.closed.fetch_add(1, Ordering::Relaxed);
                Disposition::Closed
            }
        }
    }

    /// Non-blocking deliver, for the high-rate per-entity deltas that are
    /// emitted from synchronous `process_state_packet` and where losing a
    /// frame is harmless — the next state packet supersedes it, and
    /// `latest_state` carries the coalesced snapshot.
    pub(super) fn try_send(&self, event: ClientEvent) -> Disposition {
        match self.tx.try_send(event) {
            Ok(()) => Disposition::Delivered,
            Err(mpsc::error::TrySendError::Full(_)) => {
                // Transient: the consumer is behind. The next state packet
                // supersedes this one, so dropping is correct.
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Disposition::Full
            }
            Err(mpsc::error::TrySendError::Closed(_)) => {
                // Terminal: the receiver is gone. Retrying is pointless.
                self.dropped.fetch_add(1, Ordering::Relaxed);
                self.closed.fetch_add(1, Ordering::Relaxed);
                Disposition::Closed
            }
        }
    }

    /// Fire-and-forget for the per-entity deltas.
    ///
    /// Both refusal modes are deliberately swallowed here, and this is the one
    /// place that decision is made: the next state packet supersedes a dropped
    /// `Full`, and a `Closed` receiver means there is nothing left to talk to
    /// — the receive loop notices via `event_channel_closed()`. Both are
    /// counted, so the discard is visible in the metrics rather than silent.
    #[allow(clippy::let_underscore_must_use)]
    pub(super) fn send_delta(&self, event: ClientEvent) {
        let _ = self.try_send(event);
    }

    /// Whether the event receiver has been dropped for good.
    ///
    /// Distinct from "the queue was full": a full queue means the consumer is
    /// behind and catching up, a closed one means there is no consumer at all.
    pub(super) fn channel_is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed) > 0
    }

    /// Send a critical lifecycle event; report whether the consumer is alive.
    ///
    /// `Closed` is the one result a caller must act on: the receiver is gone,
    /// so there is no point receiving more packets off the socket. It is
    /// logged here so all eight critical sites do not each have to remember.
    ///
    /// Returns `false` only on `Closed`. A plain `bool` rather than a
    /// `Disposition`, because the decision has already been made and logged at
    /// this point — callers only need the yes/no for control flow.
    pub(super) async fn send_critical(&self, event: ClientEvent) -> bool {
        let disposition = self.send(event).await;
        if !disposition.delivered() {
            warn!("event channel closed: the client is no longer consuming events");
        }
        disposition.delivered()
    }
}
