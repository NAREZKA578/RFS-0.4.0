//! The RFS client's main game loop.
//!
//! **CLIENT-SIDE, CONNECTED TO THE SERVER THROUGH THE MENU**
//!
//! The owner's order: "make the main game loop so everything can be tested
//! and initialized", then "make the client connect to the server, with a
//! start menu". This binary is that loop, assembled from the pieces the
//! examples proved end to end:
//!
//! ```text
//! window (winit) -> RHI init -> attach_presentation -> scene assembly
//!   -> GeometryPass (items_for_scene) -> RenderGraph -> initialize
//!   -> every frame: dt -> controller -> scene mirror -> update_models
//!   -> update_uniforms -> render_frame (acquire -> draw -> present)
//!   -> net poll: bridge events -> menu screen; one input packet
//!                per observed server tick while Playing
//!   -> snapshot poll: take_latest_state -> ServerWorldView::apply + sync
//!                (the server's ships/players/shells become the drawn
//!                scene; the showcase ship stands down until the link ends)
//! ```
//!
//! The menu's Play opens the server browser (rows come from `RFS_SERVER`);
//! Join starts a `NetBridge` (its own "rfs-net" thread; the loop never
//! awaits) and the full-screen loading takeover. A Connected event moves the
//! progress bar; the first snapshot turns the takeover into the game. A
//! failure or a lost link opens the failure dialog, whose return goes back to
//! the browser, and Cancel stops the attempt. The server address comes from
//! `RFS_SERVER` (default 127.0.0.1:7777), the player name from `RFS_PLAYER`,
//! an optional token from `RFS_TOKEN`; `RFS_SERVER_NAME`, `RFS_MAP`,
//! `RFS_GAMEMODE` and the player-count/ping variables fill the browser row.
//!
//! Input: the main menu is up first. Up/Down (or the pointer) select, Enter
//! activates, Escape backs out; in play the pointer is captured and hidden so
//! moving the mouse looks around, WASD/QE walk, the arrows rotate, and Escape
//! pauses. Left-button drag is the fallback when the platform refuses the grab.
//! The model comes from `RFS_MODEL`
//! (default `Model/TestModel/EXPLOSIVE.glb`), with a cube fallback when the
//! asset will not load, so a broken asset shows up as a note in the run log
//! instead of a crash.
//!
//! The sea is a CPU Gerstner grid drawn by the geometry pass; the same wave
//! field lifts and tilts the ship, so the hull follows the water that is
//! actually on screen.
//!
//! Diagnostics, same contract as the examples:
//! * `RFS_FRAME_LIMIT=n` renders n frames and exits;
//! * `RFS_RESIZE_SELFCHECK=n` resizes n times, printing the tracked object
//!   count per step — it must return to its baseline or the resize path leaks.
//!
//! The implementation lives in `app/`: this file is the entry point (the
//! event loop, the [`app::App`] it drives) and nothing else.

mod app;

use rhi::{RhiError, RhiResult};

fn main() {
    if let Err(e) = run() {
        eprintln!("main loop failed: {e}");
        std::process::exit(1);
    }
}

fn run() -> RhiResult<()> {
    let boot = std::time::Instant::now();
    let event_loop = winit::event_loop::EventLoop::new()
        .map_err(|e| RhiError::BackendError(format!("event loop: {e}")))?;
    let mut app = app::App::build(&event_loop, boot)?;
    event_loop
        .run(move |event, control_flow| {
            control_flow.set_control_flow(winit::event_loop::ControlFlow::Poll);
            app.handle_event(event, control_flow);
        })
        .map_err(|e| RhiError::BackendError(format!("event loop: {e}")))?;
    Ok(())
}
