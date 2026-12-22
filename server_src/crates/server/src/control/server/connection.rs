use super::auth::AuthGate;
use super::dispatch::answer_command;
use super::env::{ControlEnv, ControlSettings};
use super::events::EventHub;
use super::rate::TokenBucket;
use super::wire::{read_line_capped, LineError};
use super::writer::{finish, prune_finished_watchers, send_line, writer_loop};
use crate::control::proto::{self, ParseError};
use parking_lot::RwLock;
use serde_json::json;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tracing::{info, warn};

/// One connection, from hello to close. The permit stays held for the whole
/// connection — the crate above counts *served* connections, not authed ones.
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_connection(
    stream: TcpStream,
    peer: SocketAddr,
    token: Arc<RwLock<String>>,
    settings: ControlSettings,
    gate: Arc<AuthGate>,
    permit: tokio::sync::OwnedSemaphorePermit,
    env: ControlEnv,
    hub: EventHub,
) {
    let _permit = permit; // lives for the connection
    let (mut reader, writer) = stream.into_split();
    let (line_tx, line_rx) = mpsc::channel::<String>(256);
    let write_timeout = Duration::from_millis(settings.write_timeout_ms);
    let idle_timeout = Duration::from_millis(settings.idle_timeout_ms);
    // Bumped by the writer on every completed line, so the idle deadline
    // below can tell "the peer is silent" from "the peer only has nothing to
    // say while a watch feed keeps flowing".
    let writer_activity = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let writer_task = tokio::spawn(writer_loop(
        writer,
        line_rx,
        write_timeout,
        writer_activity.clone(),
    ));

    macro_rules! refuse {
        ($code:expr, $text:expr) => {{
            let line = json!({ "error": { "code": $code, "text": $text } }).to_string();
            let _ = send_line(&line_tx, line + "\n", write_timeout).await;
        }};
    }

    // ---- the hello ----
    // CTRL-02: the permit must not be parked by a peer that connects and says
    // nothing. The deadline covers the whole first line — a client dribbling
    // bytes forever is held to the same clock as one sending nothing.
    let hello_deadline = Duration::from_millis(settings.hello_timeout_ms);
    // The connection's own read buffer: bytes a read took past a newline
    // stay here for the next call instead of being dropped.
    let mut pending: Vec<u8> = Vec::with_capacity(128);
    let first = match tokio::time::timeout(
        hello_deadline,
        read_line_capped(&mut reader, settings.max_line_bytes, &mut pending),
    )
    .await
    {
        Err(_elapsed) => {
            refuse!(
                "timeout",
                format!(
                    "no hello within {} s; the connection allowance was released",
                    settings.hello_timeout_ms as f64 / 1000.0
                )
            );
            warn!("control: {peer} held a connection without a hello; timed out");
            return finish(writer_task, line_tx).await;
        }
        Ok(Ok(Some(line))) => line,
        Ok(Ok(None)) => return finish(writer_task, line_tx).await,
        Ok(Err(LineError::TooLong)) => {
            refuse!(
                "bad_arguments",
                format!(
                    "the hello line exceeds {} bytes; nothing larger is read on this door",
                    settings.max_line_bytes
                )
            );
            return finish(writer_task, line_tx).await;
        }
        Ok(Err(LineError::Io)) => return finish(writer_task, line_tx).await,
    };
    match proto::parse_line(&first) {
        Ok(proto::Incoming::Hello(hello)) => {
            if gate.is_locked() {
                refuse!(
                    "unauthorized",
                    format!(
                        "authentication is paused after {max} wrong token(s); \
                         try again within {s} s",
                        max = settings.max_bad_tokens,
                        s = settings.bad_token_cooldown_s
                    )
                );
                return finish(writer_task, line_tx).await;
            }
            if hello.proto != proto::CONTROL_PROTO {
                // Version mismatch is its own refusal: an operator pointing a
                // v2 tool at a v1 door deserves the words, not a generic no.
                refuse!(
                    "unauthorized",
                    format!(
                        "the connection speaks control proto {}; this server speaks {}",
                        hello.proto,
                        proto::CONTROL_PROTO
                    )
                );
                gate.admitted(false);
                return finish(writer_task, line_tx).await;
            }
            // The compare itself: a straightforward `==` — the door is bound
            // to the loopback and rate-paused after repeats, so the timing
            // side channel the fancy compares defend against has no seat
            // here. If the plan ever opens the door past the loopback, this
            // is the line that has to change with it.
            // Read the live token at authentication time: after `rotate_token`
            // a new connection presenting the old value lands in the else arm.
            let authenticated = hello.token == *token.read();
            if authenticated {
                gate.admitted(true);
                info!("control: {peer} authenticated");
                // CTRL-06: the door's own authentication is an auditable
                // action too. Only the peer and the fact are recorded — never
                // the presented or expected token, which is exactly what the
                // journal's no-secret rule forbids.
                env.actions.record(
                    "door",
                    "hello",
                    &format!("authenticated {peer} (control proto {})", hello.proto),
                );
                let ack = json!({ "hello": "ok", "control_proto": proto::CONTROL_PROTO });
                if !send_line(&line_tx, ack.to_string() + "\n", write_timeout).await {
                    return finish(writer_task, line_tx).await;
                }
            } else {
                // The text names the door, never the attempted token.
                refuse!(
                    "unauthorized",
                    "invalid control token — the token lives in the file the \
                     server's log named at first start"
                );
                gate.admitted(false);
                return finish(writer_task, line_tx).await;
            }
        }
        Ok(proto::Incoming::Command(_)) => {
            refuse!(
                "unauthorized",
                "the connection must open with the hello before any command"
            );
            return finish(writer_task, line_tx).await;
        }
        Err(ParseError::Malformed(detail)) => {
            refuse!(
                "bad_arguments",
                format!("the hello is not a v1 hello: {detail}")
            );
            return finish(writer_task, line_tx).await;
        }
        Err(ParseError::NotJson) => {
            refuse!("bad_arguments", "the hello is not JSON");
            return finish(writer_task, line_tx).await;
        }
        Err(ParseError::Empty) => {
            refuse!("bad_arguments", "the hello is an empty line");
            return finish(writer_task, line_tx).await;
        }
    }

    // ---- the command loop ----
    let mut bucket = TokenBucket::new(settings.commands_per_second);
    let mut watchers: Vec<tokio::task::AbortHandle> = Vec::new();
    loop {
        // A finished watcher must stop counting against the per-connection
        // cap: without this the cap was a lifetime total, not a live one.
        prune_finished_watchers(&mut watchers);
        // Idle deadline: a peer that authenticated and then went silent must
        // give the permit back (max_connections is small). Traffic in either
        // direction resets it: a watch feed still forwarding events is not an
        // idle connection, it just has nothing to say on the command channel.
        let activity_before = writer_activity.load(std::sync::atomic::Ordering::Relaxed);
        let read = tokio::time::timeout(
            idle_timeout,
            read_line_capped(&mut reader, settings.max_line_bytes, &mut pending),
        )
        .await;
        let line = match read {
            Err(_elapsed) => {
                if writer_activity.load(std::sync::atomic::Ordering::Relaxed) != activity_before {
                    continue;
                }
                let _ = send_line(
                    &line_tx,
                    json!({
                        "error": {
                            "code": "timeout",
                            "text": "idle for too long; the connection is closed and its allowance released",
                        }
                    })
                    .to_string()
                        + "\n",
                    write_timeout,
                )
                .await;
                break;
            }
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) => break,
            Ok(Err(LineError::TooLong)) => {
                refuse!(
                    "bad_arguments",
                    format!(
                        "the line exceeds {} bytes; the connection is closed",
                        settings.max_line_bytes
                    )
                );
                break;
            }
            Ok(Err(LineError::Io)) => break,
        };
        // The rate limiter walks in front of every parsed command: a storm of
        // garbage lines is exactly the shape the cap must stop, and a storm
        // of valid ones should not get a cheaper ride through parsing.
        if !bucket.try_take() {
            let response = json!({
                "error": {
                    "code": "rate_limited",
                    "text": format!(
                        "past the {} command(s)/s allowance; slow down",
                        settings.commands_per_second
                    ),
                }
            });
            if !send_line(&line_tx, response.to_string() + "\n", write_timeout).await {
                break;
            }
            continue;
        }
        let response = match proto::parse_line(&line) {
            Err(ParseError::NotJson) => Some(json!({
                "error": { "code": "bad_arguments", "text": "the line is not JSON" }
            })),
            Err(ParseError::Malformed(detail)) => Some(json!({
                "error": { "code": "bad_arguments", "text": format!("the command is not a v1 command: {detail}") }
            })),
            Err(ParseError::Empty) => continue,
            Ok(proto::Incoming::Hello(_)) => Some(json!({
                "error": { "code": "bad_arguments", "text": "the connection is already authenticated; hello once per connection" }
            })),
            Ok(proto::Incoming::Command(command)) => {
                answer_command(
                    command,
                    &env,
                    &hub,
                    &mut watchers,
                    &line_tx,
                    settings.max_watchers_per_conn,
                    write_timeout,
                )
                .await
            }
        };
        // `None` means the arm already queued its own line: `watch` sends its
        // ack before it starts the feed, so no event can precede it.
        if let Some(response) = response {
            if !send_line(&line_tx, response.to_string() + "\n", write_timeout).await {
                break;
            }
        }
    }
    for watcher in watchers.drain(..) {
        watcher.abort();
    }
    finish(writer_task, line_tx).await;
}
