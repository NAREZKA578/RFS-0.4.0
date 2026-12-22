use super::order::ControlOrder;
use crate::control::banlist::BanList;
use crate::control::commands::RedactedConfig;
use crate::control::journal::ActionJournal;
use crate::control::ring::LogRing;
use crate::control::status::StatusHandle;
use parking_lot::RwLock;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::mpsc;

/// The wiring the port serves. The command layer (commands.rs) consumes
/// exactly these; a future stage adds its own handle without touching this
/// struct's existing fields.
#[derive(Clone)]
pub struct ControlEnv {
    pub status: StatusHandle,
    pub ring: LogRing,
    /// Behind the lock so the loop can fold a queued reload in: a `config`
    /// answer then reads what RUNS, not what the file said at start. The
    /// wrap is one `Arc<RwLock>` — reads copy at dispatch, the rare write
    /// is one scoped `write()`.
    pub config: Arc<RwLock<RedactedConfig>>,
    /// The №700 running key, for the reload diff only: compared, never
    /// echoed, never serialized by any answer (same exposure class the
    /// hello token already carries inside every door task).
    pub auth_token: Option<String>,
    /// The queue to the tick loop. A full queue and a closed one both land
    /// in the command's answer — a control port that pretends to have
    /// queued nothing is what journal entries are for.
    pub queue: mpsc::Sender<ControlOrder>,
    /// The action journal (А.2 item 6): the door records what it decides,
    /// the loop records what it executes, `audit` reads the tail.
    pub actions: ActionJournal,
    /// The config file path, for `reload`'s whole-file re-read. The reload
    /// decision happens here — synchronously — so the answer can name
    /// field-level truth before anything is queued.
    pub config_path: PathBuf,
    /// The ban list (stage 3): loaded from a file next to the config, survives
    /// restarts, checked when each player connects. The door mutates it on
    /// `ban`/`unban`, the tick loop reads it when a connection arrives.
    pub ban_list: Arc<RwLock<BanList>>,
    /// The ban list file's path, resolved next to the config file like
    /// `token_file` and `action_log_file`.
    pub ban_path: PathBuf,
    /// SEC-04: the LIVE control token, shared by the accept loop and every
    /// connection task. `rotate_token` writes the new value to disk first and
    /// swaps this lock afterwards, so a hello after rotation cannot succeed
    /// with the old secret. Never serialize or log this value.
    pub token: Arc<RwLock<String>>,
    /// The token file's path, needed by `rotate_token` to write the file the
    /// operator and `ctl` read.
    pub token_path: PathBuf,
    /// Serializes ban-list mutations. Each transaction stages a copy, saves
    /// it, queues the order and only then publishes to the live list; two
    /// concurrent door commands interleaving those steps can lose one change
    /// on disk while both appear in memory. The lock makes the sequence one
    /// unit without holding a parking_lot guard across an await.
    pub ban_transaction: Arc<tokio::sync::Mutex<()>>,
}

/// The door's settings, split from the config file's `ControlConfig` so tests
/// can name their own caps (and port 0, an OS-picked port on the wire the
/// config's validator refuses for `ctl`-discovery reasons).
#[derive(Debug, Clone)]
pub struct ControlSettings {
    pub port: u16,
    pub max_connections: usize,
    pub max_line_bytes: usize,
    pub commands_per_second: u32,
    pub max_bad_tokens: u32,
    pub bad_token_cooldown_s: u64,
    /// CTRL-02: hello deadline; a connection that does not authenticate in
    /// time loses its permit and is closed.
    pub hello_timeout_ms: u64,
    /// An authenticated connection with no traffic for this long gives its
    /// permit back. `max_connections` is small (4 by default) and the permit
    /// lives for the whole connection, so a parked socket would otherwise own
    /// a slot forever. Traffic in either direction resets it: a `watch` feed
    /// that keeps forwarding events is not idle.
    pub idle_timeout_ms: u64,
    /// One response line the socket cannot take in this long means the peer
    /// stopped reading; the connection closes instead of wedging the writer.
    pub write_timeout_ms: u64,
    /// CTRL-03: `watch` feeds one connection may keep alive.
    pub max_watchers_per_conn: usize,
}

/// Ten minutes of complete silence closes an authenticated door connection.
/// Long enough that an operator's open `ctl` is not reaped mid-thought,
/// short enough that an abandoned one stops owning a permit.
pub const DEFAULT_IDLE_TIMEOUT_MS: u64 = 600_000;
/// A peer that has not taken one response line for 30 s is gone (or is
/// deliberately not reading); the writer must not wait on it forever.
pub const DEFAULT_WRITE_TIMEOUT_MS: u64 = 30_000;

impl From<&crate::config::ControlConfig> for ControlSettings {
    fn from(c: &crate::config::ControlConfig) -> Self {
        Self {
            port: c.port,
            max_connections: c.max_connections,
            max_line_bytes: c.max_line_bytes,
            commands_per_second: c.commands_per_second,
            max_bad_tokens: c.max_bad_tokens,
            bad_token_cooldown_s: c.bad_token_cooldown_s,
            // The config validator caps the knob; saturating here keeps a
            // directly-built settings value (tests, future callers) from
            // overflowing the millisecond conversion.
            hello_timeout_ms: c.hello_timeout_s.saturating_mul(1000),
            idle_timeout_ms: DEFAULT_IDLE_TIMEOUT_MS,
            write_timeout_ms: DEFAULT_WRITE_TIMEOUT_MS,
            max_watchers_per_conn: c.max_watchers,
        }
    }
}
