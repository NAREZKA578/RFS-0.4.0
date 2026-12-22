use super::events::EventHub;
use crate::control::ring::LogRing;
use serde_json::{json, Value};
use std::collections::HashSet;
use tokio::sync::{broadcast, mpsc};

/// The per-connection event forwarder: ring and hub receipts fall into one
/// selector, filtered by the subscribed topics. A lagged subscriber is told
/// how much it missed — the gap is a line of its own, never silence.
pub(super) fn spawn_watcher(
    topics: &[String],
    ring: &LogRing,
    hub: &EventHub,
    line_tx: mpsc::Sender<String>,
) -> tokio::task::AbortHandle {
    let topics: HashSet<String> = topics.iter().cloned().collect();
    let mut ring_rx = ring.subscribe();
    let mut hub_rx = hub.subscribe();
    tokio::spawn(async move {
        // A nested fn, not a closure: the send is awaited at the call site,
        // which keeps the future's borrows local and the loop's arms flat.
        async fn push(
            tx: &mpsc::Sender<String>,
            value: &Value,
        ) -> Result<(), mpsc::error::SendError<String>> {
            let text = value.to_string() + "\n";
            tx.send(text).await
        }
        loop {
            tokio::select! {
                log = ring_rx.recv() => {
                    match log {
                        Ok(event) => {
                            if !topics.contains("log") {
                                continue;
                            }
                            let wire = json!({
                                "event": "log",
                                "level": event.level,
                                "text": event.text,
                            });
                            if push(&line_tx, &wire).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            let wire = json!({ "event": "lagged", "missed": missed });
                            if push(&line_tx, &wire).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                event = hub_rx.recv() => {
                    match event {
                        Ok(value) => {
                            let topic = value.get("event").and_then(Value::as_str);
                            if topic.is_some_and(|t| topics.contains(t))
                                && push(&line_tx, &value).await.is_err()
                            {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(missed)) => {
                            let wire = json!({ "event": "lagged", "missed": missed });
                            if push(&line_tx, &wire).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
    .abort_handle()
}
