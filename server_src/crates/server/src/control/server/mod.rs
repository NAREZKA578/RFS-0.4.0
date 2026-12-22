//! The control door itself: a tokio TCP listener bound to the loopback,
//! opened by a one-line token hello and kept under four caps the plan fixes
//! (section 5): simultaneous connections, one line's bytes, commands per
//! second per connection, and consecutive wrong tokens before authentication
//! pauses.
//!
//! Stage boundary: this module never mutates the match. Every command it
//! serves is a read from the snapshot the loop published (commands.rs) — the
//! mutating commands are stage 2 and come with an action journal of their
//! own.

mod auth;
mod connection;
mod dispatch;
mod env;
mod events;
mod listener;
mod mutation;
mod order;
mod rate;
mod reply;
mod watcher;
mod wire;
mod writer;

#[cfg(test)]
mod tests;

pub use auth::AuthGate;
pub use env::{ControlEnv, ControlSettings, DEFAULT_IDLE_TIMEOUT_MS, DEFAULT_WRITE_TIMEOUT_MS};
pub use events::{ControlDoor, EventHub};
pub use listener::{spawn, LISTEN_ADDR};
pub use order::{ControlOrder, QUEUE_CAP};
pub use rate::TokenBucket;
