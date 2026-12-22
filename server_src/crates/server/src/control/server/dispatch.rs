use super::env::ControlEnv;
use super::events::EventHub;
use super::mutation::mutating_answer;
use super::reply::refusal_body;
use super::watcher::spawn_watcher;
use super::writer::send_line;
use crate::control::commands::{self, Reply, Request};
use crate::control::proto;
use serde_json::{json, Value};
use std::time::Duration;
use tokio::sync::mpsc;

/// Wraps a command body's answer so the loop above stays flat. Mutating
/// nothing, it is the plan's read path; `watch` is the one reply that also
/// starts a feed. Its ack is queued HERE, before the feed task exists, and
/// the function returns `None` for the caller to skip: the writer channel is
/// FIFO, so an event can never be read before the ack of the subscription
/// that produced it. Spawning first left that order to the scheduler.
pub(super) async fn answer_command(
    command: proto::Command,
    env: &ControlEnv,
    hub: &EventHub,
    watchers: &mut Vec<tokio::task::AbortHandle>,
    line_tx: &mpsc::Sender<String>,
    max_watchers: usize,
    write_timeout: Duration,
) -> Option<Value> {
    let request = match commands::parse_request(&command.cmd, command.args.as_ref()) {
        Ok(request) => request,
        Err((code, text)) => return Some(refusal_body(command.id, code, &text)),
    };
    // Stage 3: the ban list is cloned out of the lock (parking_lot, no async
    // guard held across .await) and handed to the pure dispatch layer.
    let ban_list = (*env.ban_list.read()).clone();
    match request {
        // Stage 2's mutating half: gates against the door's snapshot, the
        // reload's whole-file read, then one order into the queue. The
        // answer names what the door did itself, not what the loop will do.
        Request::Say { .. }
        | Request::Kick { .. }
        | Request::Stop { .. }
        | Request::Reload
        | Request::Ban { .. }
        | Request::Unban { .. }
        | Request::RotateToken
        | Request::EndMatch
        | Request::StartMatch
        | Request::RestartMatch => Some(mutating_answer(command.id, request, env).await),
        _ => {
            // Bound before the dispatch: the watch arm awaits the ack send, and
            // a `parking_lot` read guard held across an await makes the whole
            // connection future non-Send.
            let config = env.config.read().clone();
            let status = env.status.snapshot();
            match commands::dispatch(
                &request,
                &status,
                &env.ring,
                &config,
                &env.actions,
                &ban_list,
            ) {
                Err((code, text)) => Some(refusal_body(command.id, code, &text)),
                Ok(Reply::Data(data)) => Some(json!({
                    "id": command.id,
                    "ok": true,
                    "data": data,
                })),
                Ok(Reply::Watch { topics }) => {
                    // CTRL-03: each watch feeds two broadcast channels into one
                    // writer. A cap per connection keeps a single authenticated
                    // client from multiplying the door's work without bound.
                    if watchers.len() >= max_watchers {
                        Some(refusal_body(
                        command.id,
                        "rate_limited",
                        &format!(
                            "this connection already has {max_watchers} watcher(s); close one feed before opening another"
                        ),
                    ))
                    } else {
                        // CTRL-06: a subscription opens a feed from the door;
                        // record it without any log payload, only the topic names
                        // the operator asked for.
                        env.actions.record(
                            "door",
                            &format!("watch {}", topics.join(" ")),
                            "subscribed",
                        );
                        // The ack goes into the FIFO writer channel BEFORE the
                        // feed task exists: whatever the feed forwards is behind
                        // it. A failed send means the connection is going away,
                        // so no feed is worth starting.
                        let ack = json!({
                            "id": command.id,
                            "ok": true,
                            "data": { "topics": &topics },
                        });
                        if !send_line(line_tx, ack.to_string() + "\n", write_timeout).await {
                            return None;
                        }
                        watchers.push(spawn_watcher(&topics, &env.ring, hub, line_tx.clone()));
                        None
                    }
                }
            }
        }
    }
}
