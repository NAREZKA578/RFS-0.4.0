//! Tests for the control door, grouped by what they hold down: the wire and
//! its refusals (door), the caps and their clocks (limits), the watch feed
//! (watch), the mutating commands and the ban transaction (commands), and the
//! pinned buffer budget (buffer). The shared fixtures live here.

use super::dispatch::answer_command;
use super::mutation::mutating_answer;
use super::wire::read_line_capped;
use super::writer::prune_finished_watchers;
use super::*;
use crate::config::{ControlConfig, VoteKickConfig};
use crate::control::banlist::BanList;
use crate::control::commands::RedactedConfig;
use crate::control::journal::ActionJournal;
use crate::control::proto;
use crate::control::ring::{LogRing, DEFAULT_RING_CAP};
use crate::control::status::StatusHandle;
use parking_lot::RwLock;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

mod buffer;
mod commands;
mod door;
mod limits;
mod watch;

/// The shared token the tests use: 64 hex chars, the length the
/// generator itself would have picked.
const TEST_TOKEN: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0";

fn env() -> (
    StatusHandle,
    LogRing,
    ControlEnv,
    tokio::sync::mpsc::Receiver<ControlOrder>,
) {
    let status = StatusHandle::new(fixture_status());
    let (layer, ring) = crate::control::ring::RingLayer::new(DEFAULT_RING_CAP);
    // The layer exists so ring.record's caller surface (the tracing path)
    // is wired the same way production wires it: the same handle the
    // layer pushes to is the one tests record through.
    let _ = layer;
    let config = RedactedConfig {
        auth_token_set: true,
        allow_unsigned: false,
        vote_kick: VoteKickConfig::default(),
        control: ControlConfig::default(),
        weather: crate::config::WeatherConfig::default(),
    };
    let actions_path = temp_journal_path();
    let actions = ActionJournal::open(&actions_path).expect("the journal opens");
    let (control_tx, control_rx) = tokio::sync::mpsc::channel(QUEUE_CAP);
    (
        status.clone(),
        ring.clone(),
        ControlEnv {
            status,
            ring,
            config: Arc::new(RwLock::new(config)),
            auth_token: Some("fixture-secret".into()),
            queue: control_tx,
            actions,
            config_path: fixture_config_path(),
            ban_list: Arc::new(RwLock::new(BanList::default())),
            ban_path: PathBuf::from("untested-ban-target.json"),
            token: Arc::new(RwLock::new(TEST_TOKEN.to_string())),
            token_path: fixture_token_path(),
            ban_transaction: Arc::new(tokio::sync::Mutex::new(())),
        },
        control_rx,
    )
}

/// A journal under this test run's own temp dir: every env() gets a
/// fresh file, and a ring leak between tests cannot pass for a rule.
fn temp_journal_path() -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "rfs_server_door_tests_journal_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock is before epoch")
            .as_nanos()
    ))
}

/// A reload target that does not exist: the reload tests that want a
/// missing/broken file point a fresh ControlEnv at a real path; the
/// default here only needs to be non-existent-tolerant.
fn fixture_config_path() -> PathBuf {
    PathBuf::from("untested-reload-target.json")
}

/// A private token file for rotation tests; each env() gets a fresh one
/// so a test never reads another test's secret.
fn fixture_token_path() -> PathBuf {
    std::env::temp_dir().join(format!(
        "rfs_server_door_tests_token_{}.json",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock is before epoch")
            .as_nanos()
    ))
}

fn fixture_status() -> crate::control::status::ServerStatus {
    let mut status = crate::control::status::ServerStatus::starting(
        "fixture-match".into(),
        "127.0.0.1:7777".into(),
        7777,
    );
    status.tick = 18450;
    status.uptime_s = 615;
    status.players = 2;
    status.ships = 4;
    status
}

async fn spawn_door(settings: ControlSettings) -> (ControlDoor, LogRing, StatusHandle) {
    let (status, ring, env, _control_rx) = env();
    let door = spawn(settings, env, EventHub::new())
        .await
        .expect("the door binds");
    (door, ring, status)
}

async fn connect(port: u16) -> TcpStream {
    TcpStream::connect((LISTEN_ADDR, port))
        .await
        .expect("the door accepts")
}

async fn send_line(stream: &mut TcpStream, line: &str) {
    stream
        .write_all(format!("{line}\n").as_bytes())
        .await
        .expect("the line is written");
    stream.flush().await.expect("the line is flushed");
}

async fn read_line(stream: &mut TcpStream) -> Option<String> {
    let mut buffer = Vec::with_capacity(256);
    let mut chunk = [0u8; 4096];
    loop {
        let read = stream.read(&mut chunk).await.expect("the read works");
        if read == 0 {
            return if buffer.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&buffer).into_owned())
            };
        }
        if let Some(newline) = chunk[..read].iter().position(|byte| *byte == b'\n') {
            buffer.extend_from_slice(&chunk[..newline]);
            return Some(String::from_utf8_lossy(&buffer).into_owned());
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

async fn send_command(stream: &mut TcpStream, body: Value) {
    let line = body.to_string();
    send_line(stream, &line).await;
}

/// Port 0 lets the OS pick a free ephemeral port. The real bound port is
/// read from `door.local_addr()` after `spawn_door`, avoiding the Windows
/// race where a port freed by `free_port` isn't yet reusable when
/// `spawn_door` re-binds it (error 10048).
fn free_port() -> u16 {
    0
}

fn hello_line_with(token: &str) -> String {
    format!(r#"{{"hello":{{"token":"{token}","proto":1}}}}"#)
}

fn hello_line() -> String {
    hello_line_with(TEST_TOKEN)
}

/// The rotation test needs to see the shared token and the file path the
/// door writes; normal door tests do not, so this helper stays separate.
async fn spawn_door_with_token(
    settings: ControlSettings,
    token_path: PathBuf,
) -> (ControlDoor, Arc<RwLock<String>>, PathBuf) {
    let (_status, _ring, mut env, _rx) = env();
    env.token = Arc::new(RwLock::new(TEST_TOKEN.to_string()));
    env.token_path = token_path.clone();
    let token = env.token.clone();
    let door = spawn(settings, env, EventHub::new())
        .await
        .expect("the door binds");
    (door, token, token_path)
}

async fn auth(port: u16) -> TcpStream {
    let mut stream = connect(port).await;
    send_line(&mut stream, &hello_line()).await;
    let ack = read_line(&mut stream).await.expect("the hello answers");
    let ack: Value = serde_json::from_str(&ack).expect("the hello ack is JSON");
    assert_eq!(ack["hello"], "ok", "the hello must ack: {ack}");
    assert_eq!(ack["control_proto"], proto::CONTROL_PROTO);
    stream
}

/// Polls the door with a correct hello until it answers `hello: ok` or the
/// deadline passes.
///
/// Bug №1040: a fixed sleep before this proves only that the test can
/// sleep. The marker with a deadline distinguishes "the pause lifted"
/// from "the pause was never enforced" and fails both ways instead of
/// passing on a timer. A correct hello while paused does not extend the
/// pause (the door refuses before comparing the token), so polling is
/// safe.
async fn hello_until_accepted(port: u16, deadline: Duration) -> TcpStream {
    let start = tokio::time::Instant::now();
    loop {
        let mut stream = connect(port).await;
        send_line(&mut stream, &hello_line()).await;
        if let Some(answer) = read_line(&mut stream).await {
            if answer.contains("\"hello\":\"ok\"") {
                return stream;
            }
        }
        assert!(
            start.elapsed() < deadline,
            "the door never accepted a correct hello within {deadline:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn default_test_settings(port: u16) -> ControlSettings {
    ControlSettings {
        port,
        max_connections: 3,
        max_line_bytes: 64 * 1024,
        commands_per_second: 20,
        max_bad_tokens: 5,
        bad_token_cooldown_s: 60,
        hello_timeout_ms: 5_000,
        idle_timeout_ms: 600_000,
        write_timeout_ms: 30_000,
        max_watchers_per_conn: 8,
    }
}

/// One line with a deadline: a lost pipelined line must fail the test,
/// not hang it.
async fn next_line(stream: &mut TcpStream) -> String {
    tokio::time::timeout(Duration::from_secs(3), read_line(stream))
        .await
        .expect("the door must answer within the deadline")
        .expect("the connection is still open")
}

fn temp_ban_path(name: &str) -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "rfs_server_door_tests_ban_{}_{}",
        name,
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock is before epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).expect("temp dir is creatable");
    base.join("bans.json")
}

/// A path whose parent is a regular file: `save` cannot create or write
/// under it, so persistence fails without touching any real ban list.
fn unwritable_ban_path() -> PathBuf {
    let base = std::env::temp_dir().join(format!(
        "rfs_server_door_tests_ban_blocked_{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock is before epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).expect("temp dir is creatable");
    let blocker = base.join("blocker");
    std::fs::write(&blocker, b"not a directory").expect("the blocker file is writable");
    blocker.join("bans.json")
}

/// A door env whose state gate accepts mutations, pointed at `ban_path`.
fn running_env(ban_path: PathBuf) -> (ControlEnv, mpsc::Receiver<ControlOrder>) {
    let (status, _ring, mut env, control_rx) = env();
    status.set_state("running");
    env.ban_path = ban_path;
    (env, control_rx)
}
