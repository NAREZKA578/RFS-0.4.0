use serde_json::Value;
use std::net::SocketAddr;
use tokio::sync::broadcast;

/// The non-log events (connections, state changes) the main loop publishes
/// and a `watch` subscription forwards. A published value carries its own
/// `"event"` field — that field is the topic the forwarder filters by, so
/// the wire and the subscription list speak the same names.
#[derive(Clone)]
pub struct EventHub {
    tx: broadcast::Sender<Value>,
}

impl EventHub {
    pub fn new() -> Self {
        Self {
            tx: broadcast::channel(256).0,
        }
    }

    /// Publishes to whoever is watching; nobody watching is free, not an
    /// error, and the caller's flow must not care.
    pub fn publish(&self, event: Value) {
        let _ = self.tx.send(event);
    }

    pub(super) fn subscribe(&self) -> broadcast::Receiver<Value> {
        self.tx.subscribe()
    }
}

impl Default for EventHub {
    fn default() -> Self {
        Self::new()
    }
}

/// What `spawn` leaves the process holding: the bound address (an OS-picked
/// port 0 resolves here) and the event hub the main loop pushes to.
pub struct ControlDoor {
    pub events: EventHub,
    pub local_addr: SocketAddr,
}
