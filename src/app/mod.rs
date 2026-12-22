//! The client binary's application layer.
//!
//! `main.rs` is only the entry point: it creates the event loop, builds the
//! [`App`] and hands every event to it. Everything that used to live in one
//! three-thousand-line `run` lives here, split by what it does: the window and
//! scene setup, the render-graph wiring, the input translation, the server
//! session, the per-frame update and the run statistics.

mod commands;
mod frame;
mod graph;
mod input;
mod menu;
mod particles;
mod scene;
mod session;
mod setup;
mod state;
mod stats;

pub(crate) use state::App;
