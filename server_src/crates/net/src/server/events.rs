//! The server's event surface: the four bounded lanes, their producer sink
//! and the consumer-facing receiver, plus the one `emit_event` helper every
//! send path goes through.

use crate::bandwidth::BandwidthStats;
use parking_lot::Mutex;
use rfs_core::packet::*;
use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::mpsc;

use super::config::CRITICAL_EVENT_OVERFLOW_LIMIT;

/// Bug №613: the event queue is bounded, so "the channel is full" is a real
/// outcome and not a hypothetical. Every send therefore goes through here: a
/// full queue drops the event and says so, instead of `let _ = …send()` which
/// made a dropped event look exactly like a delivered one. A closed channel is
/// not counted — nothing is waiting to read it any more, so the number would
/// only ever grow for a server that is already going down.
pub(super) fn emit_event(tx: &EventSink, dropped: &AtomicU64, event: ServerEvent) {
    let lane = server_event_lane(&event);
    if lane == EventLane::Critical {
        // Stage I: a critical event gets one bounded second chance before it
        // is counted as lost. The overflow is the TAIL of the critical
        // stream: it only ever holds events deferred while the channel was
        // full, so everything in it is NEWER than everything in the channel.
        // While it is non-empty, a new event must join it instead of
        // overtaking it through a channel slot that just freed up.
        let mut overflow = tx.critical_overflow.lock();
        if overflow.is_empty() {
            match tx.critical.try_send(event) {
                Ok(()) => return,
                Err(mpsc::error::TrySendError::Full(event)) => {
                    if overflow.len() < CRITICAL_EVENT_OVERFLOW_LIMIT {
                        overflow.push_back(event);
                    } else {
                        dropped.fetch_add(1, Ordering::Relaxed);
                    }
                    return;
                }
                Err(mpsc::error::TrySendError::Closed(_)) => return,
            }
        }
        if overflow.len() < CRITICAL_EVENT_OVERFLOW_LIMIT {
            overflow.push_back(event);
        } else {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
        return;
    }
    // Telemetry keeps the old drop-on-full behaviour — it is replaceable by
    // definition.
    match tx.for_event(&event).try_send(event) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Full(_)) => {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
        Err(mpsc::error::TrySendError::Closed(_)) => {}
    }
}

#[derive(Debug, Clone)]
pub enum ServerEvent {
    ClientConnected {
        connection_id: u32,
        addr: SocketAddr,
        /// PLAYER-01: the name the client put in its `ConnectPacket`. The net
        /// layer only carries it; the game layer sanitizes and labels the
        /// crew member with it instead of the hardcoded "player".
        player_name: String,
    },
    ClientDisconnected {
        connection_id: u32,
        reason: DisconnectReason,
    },
    ClientTimeout {
        connection_id: u32,
    },
    ClientInput {
        connection_id: u32,
        input: InputPacket,
    },
    ClientCommand {
        connection_id: u32,
        command: CommandPacket,
    },
    PacketReceived {
        connection_id: u32,
        packet_type: PacketType,
    },
    PacketSent {
        connection_id: u32,
        packet_type: PacketType,
        bytes: usize,
    },
    BandwidthStats {
        connection_id: u32,
        stats: BandwidthStats,
    },
    Error {
        connection_id: Option<u32>,
        error: String,
    },
}

/// Stage I: four bounded event lanes behind one producer API.
///
/// Lifecycle and command events are authoritative: losing one changes what the
/// game layer believes. Replication traffic (inputs and packet reports) is
/// high volume but tied to the simulation; bandwidth statistics and diagnostic
/// errors are replaceable. They used to share one queue, so a flood of inputs
/// could evict `ClientDisconnected`. Each class now has its own bound and its
/// own priority at the consumer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventLane {
    Critical,
    Replication,
    Statistics,
    Diagnostics,
}

#[derive(Clone)]
pub struct EventSink {
    critical: mpsc::Sender<ServerEvent>,
    replication: mpsc::Sender<ServerEvent>,
    statistics: mpsc::Sender<ServerEvent>,
    diagnostics: mpsc::Sender<ServerEvent>,
    /// Stage I: a critical event that finds its channel momentarily full is
    /// deferred here rather than discarded. Bounded, so a consumer that never
    /// reads still cannot turn this into unbounded growth.
    critical_overflow: Arc<Mutex<VecDeque<ServerEvent>>>,
}

impl EventSink {
    /// Compatibility constructor: every telemetry lane gets the same bound.
    pub fn new(critical_capacity: usize, telemetry_capacity: usize) -> (Self, ServerEventReceiver) {
        Self::with_lane_capacities(
            critical_capacity,
            telemetry_capacity,
            telemetry_capacity,
            telemetry_capacity,
        )
    }

    pub fn with_lane_capacities(
        critical_capacity: usize,
        replication_capacity: usize,
        statistics_capacity: usize,
        diagnostics_capacity: usize,
    ) -> (Self, ServerEventReceiver) {
        let (critical, critical_rx) = mpsc::channel(critical_capacity);
        let (replication, replication_rx) = mpsc::channel(replication_capacity);
        let (statistics, statistics_rx) = mpsc::channel(statistics_capacity);
        let (diagnostics, diagnostics_rx) = mpsc::channel(diagnostics_capacity);
        let critical_overflow = Arc::new(Mutex::new(VecDeque::with_capacity(
            CRITICAL_EVENT_OVERFLOW_LIMIT,
        )));
        (
            Self {
                critical,
                replication,
                statistics,
                diagnostics,
                critical_overflow: critical_overflow.clone(),
            },
            ServerEventReceiver {
                critical: critical_rx,
                replication: replication_rx,
                statistics: statistics_rx,
                diagnostics: diagnostics_rx,
                critical_overflow,
                critical_closed: false,
                replication_closed: false,
                statistics_closed: false,
                diagnostics_closed: false,
            },
        )
    }

    fn for_event(&self, event: &ServerEvent) -> &mpsc::Sender<ServerEvent> {
        match server_event_lane(event) {
            EventLane::Critical => &self.critical,
            EventLane::Replication => &self.replication,
            EventLane::Statistics => &self.statistics,
            EventLane::Diagnostics => &self.diagnostics,
        }
    }
}

fn server_event_lane(event: &ServerEvent) -> EventLane {
    match event {
        ServerEvent::ClientConnected { .. }
        | ServerEvent::ClientDisconnected { .. }
        | ServerEvent::ClientTimeout { .. }
        | ServerEvent::ClientCommand { .. } => EventLane::Critical,
        ServerEvent::ClientInput { .. }
        | ServerEvent::PacketReceived { .. }
        | ServerEvent::PacketSent { .. } => EventLane::Replication,
        ServerEvent::BandwidthStats { .. } => EventLane::Statistics,
        ServerEvent::Error { .. } => EventLane::Diagnostics,
    }
}

/// The consumer-facing side of all four lanes. `recv`/`try_recv` keep the
/// priority rule at the read end too: even with work waiting everywhere, a
/// deferred or queued critical event is always handed over first.
pub struct ServerEventReceiver {
    critical: mpsc::Receiver<ServerEvent>,
    replication: mpsc::Receiver<ServerEvent>,
    statistics: mpsc::Receiver<ServerEvent>,
    diagnostics: mpsc::Receiver<ServerEvent>,
    critical_overflow: Arc<Mutex<VecDeque<ServerEvent>>>,
    critical_closed: bool,
    replication_closed: bool,
    statistics_closed: bool,
    diagnostics_closed: bool,
}

impl ServerEventReceiver {
    fn take_deferred_critical(&mut self) -> Option<ServerEvent> {
        self.critical_overflow.lock().pop_front()
    }

    fn all_closed(&self) -> bool {
        self.critical_closed
            && self.replication_closed
            && self.statistics_closed
            && self.diagnostics_closed
    }

    pub async fn recv(&mut self) -> Option<ServerEvent> {
        loop {
            // FIFO probe of the critical lane: everything still in the channel
            // predates anything in the overflow, so both must be checked
            // before any other lane gets a turn.
            if !self.critical_closed {
                match self.critical.try_recv() {
                    Ok(event) => return Some(event),
                    Err(mpsc::error::TryRecvError::Empty) => {
                        if let Some(event) = self.take_deferred_critical() {
                            return Some(event);
                        }
                    }
                    Err(mpsc::error::TryRecvError::Disconnected) => {
                        self.critical_closed = true;
                    }
                }
            }
            // Deferred events outlive a closed channel: the last sender may
            // have gone away while a burst was still waiting here.
            if let Some(event) = self.take_deferred_critical() {
                return Some(event);
            }
            tokio::select! {
                biased;
                maybe = self.critical.recv(), if !self.critical_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.critical_closed = true,
                    }
                }
                maybe = self.replication.recv(), if !self.replication_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.replication_closed = true,
                    }
                }
                maybe = self.statistics.recv(), if !self.statistics_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.statistics_closed = true,
                    }
                }
                maybe = self.diagnostics.recv(), if !self.diagnostics_closed => {
                    match maybe {
                        Some(event) => return Some(event),
                        None => self.diagnostics_closed = true,
                    }
                }
                else => return None,
            }
            if self.all_closed() {
                return None;
            }
        }
    }

    pub fn try_recv(&mut self) -> Result<ServerEvent, mpsc::error::TryRecvError> {
        use mpsc::error::TryRecvError;
        if !self.critical_closed {
            match self.critical.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.critical_closed = true,
            }
        }
        if let Some(event) = self.take_deferred_critical() {
            return Ok(event);
        }
        if !self.replication_closed {
            match self.replication.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.replication_closed = true,
            }
        }
        if !self.statistics_closed {
            match self.statistics.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.statistics_closed = true,
            }
        }
        if !self.diagnostics_closed {
            match self.diagnostics.try_recv() {
                Ok(event) => return Ok(event),
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.diagnostics_closed = true,
            }
        }
        if self.all_closed() {
            Err(TryRecvError::Disconnected)
        } else {
            Err(TryRecvError::Empty)
        }
    }
}
