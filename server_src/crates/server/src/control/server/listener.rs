use super::auth::AuthGate;
use super::connection::handle_connection;
use super::env::{ControlEnv, ControlSettings};
use super::events::{ControlDoor, EventHub};
use anyhow::{bail, Context, Result};
use serde_json::json;
use std::sync::Arc;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tracing::{info, warn};

/// The plan's first wall (section 5, item 1): the door exists on this
/// machine, nowhere else. Binding to this literal and asserting the bind's
/// loopback are the same wall said twice — a future parameter must defeat
/// the assertion, not silently replace it.
pub const LISTEN_ADDR: &str = "127.0.0.1";

/// Binds and serves the door. Runs for the process's lifetime — on exit the
/// runtime drops, which closes the listener. The event hub is built by the
/// caller and handed in: the main loop publishes connection events whether
/// or not the door was enabled (publishing to nobody is free), and the door
/// merely owns the subscribe end.
pub async fn spawn(
    settings: ControlSettings,
    env: ControlEnv,
    hub: EventHub,
) -> Result<ControlDoor> {
    let listener = TcpListener::bind((LISTEN_ADDR, settings.port))
        .await
        .with_context(|| {
            format!(
                "binding the control listener on {LISTEN_ADDR}:{}",
                settings.port
            )
        })?;
    let local_addr = listener
        .local_addr()
        .context("reading the control listener's address")?;
    if !local_addr.ip().is_loopback() {
        bail!(
            "the control listener bound {local_addr}, which is not the loopback — \
             the plan's first wall is the bind address and this run would be breaking it"
        );
    }
    info!(
        "control: listening on {local_addr} ({} connection(s) cap)",
        settings.max_connections
    );

    let door = ControlDoor {
        events: hub.clone(),
        local_addr,
    };
    let gate = Arc::new(AuthGate::new(
        settings.max_bad_tokens,
        settings.bad_token_cooldown_s,
    ));
    let permits = Arc::new(Semaphore::new(settings.max_connections));
    // One shared, live secret: the hello reads this lock at authentication
    // time, and `rotate_token` replaces it only after the new file is safely
    // on disk. Clone the Arc (not the token) into every connection task.
    let token = env.token.clone();

    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, peer)) => {
                    match permits.clone().try_acquire_owned() {
                        Ok(permit) => {
                            tokio::spawn(handle_connection(
                                stream,
                                peer,
                                token.clone(),
                                settings.clone(),
                                gate.clone(),
                                permit,
                                env.clone(),
                                hub.clone(),
                            ));
                        }
                        Err(_exhausted) => {
                            // The one line and the close: a fifth connection
                            // held open while three wait would let a client
                            // park on the door for nothing.
                            let text = json!({
                                "error": {
                                    "code": "rate_limited",
                                    "text": format!(
                                        "the connection allowance ({}) is exhausted; try again shortly",
                                        settings.max_connections
                                    ),
                                }
                            })
                            .to_string();
                            let answer = format!("{text}\n");
                            let mut stream = stream;
                            let _ = stream.write_all(answer.as_bytes()).await;
                            let _ = stream.shutdown().await;
                            warn!("control: refused a connection over the allowance from {peer}");
                        }
                    }
                }
                Err(error) => {
                    // An accept error is logged and survived: binding failed
                    // once, and the door that already bound should not quit
                    // because one accept call tripped.
                    warn!("control: accept failed: {error}");
                }
            }
        }
    });

    Ok(door)
}
