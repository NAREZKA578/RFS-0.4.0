//! The run's own numbers: the periodic status line, the reflection readback
//! and the resize self-check.

use rhi::validation_error_count;
use winit::event_loop::EventLoopWindowTarget;

use super::state::{rebuild_controller_camera, App};

/// How often the loop prints a one-line status (frames).
const STATS_EVERY: u32 = 120;
/// Warm-up frames before the resize self-check starts counting objects.
const SELFCHECK_WARMUP_FRAMES: u32 = 5;

/// The self-check's resize steps, run before the frame that draws them.
pub(super) fn resize_before_draw(app: &mut App) {
    let App {
        renderer,
        controller,
        resize_steps,
        baseline_objects,
        resize_step,
        frames_done,
        ..
    } = app;
    let Some(steps) = resize_steps else {
        return;
    };
    // The baseline is taken BEFORE the first resize, not
    // after it: sampling it later folded the first step's
    // replacement into the baseline, so a leak caused by
    // that first resize could never show.
    if baseline_objects.is_none()
        && *resize_step < *steps
        && *frames_done >= SELFCHECK_WARMUP_FRAMES
    {
        let objects = renderer.device().tracked_object_count();
        *baseline_objects = Some(objects);
        println!(
            "[main] baseline tracked objects (before any resize): {objects} [{}]",
            renderer.device().tracked_object_summary()
        );
    }
    if *resize_step < *steps && *frames_done >= SELFCHECK_WARMUP_FRAMES {
        let w = 640 + (*resize_step as u32) * 37;
        let h = 480 + (*resize_step as u32) * 23;
        rebuild_controller_camera(controller, w, h);
        renderer.resize(w, h);
        *resize_step += 1;
    }
}

/// The periodic status line, every `STATS_EVERY` frames.
pub(super) fn report(app: &mut App) {
    let App {
        renderer,
        menu_screen,
        controller,
        net_bridge,
        world_view,
        audio,
        mirror_state,
        particle_system,
        frames_done,
        world_taken_over,
        ..
    } = app;
    if !frames_done.is_multiple_of(STATS_EVERY) {
        return;
    }
    let extent = renderer.presentation_extent();
    let camera = controller.camera().position();
    // The link's vitals ride the same line, so a live
    // session is visible in the log without a debugger.
    let net_note = match net_bridge.as_ref() {
        Some(bridge) if bridge.is_connected() => format!(
            ", connected: {} fresh worlds, {} input acks, \
             {} events dropped, {} outbox dropped",
            bridge.snapshots_seen(),
            bridge.input_acks(),
            bridge.events_dropped(),
            bridge.dropped_outbox()
        ),
        Some(_) => ", connecting...".to_string(),
        None => String::new(),
    };
    // The drawn server world rides the same line: what
    // the takeover is showing right now.
    // The particle count is the system's own number, and
    // the graph's recorded counts are the pass's: a live
    // count next to `particles=0` is the wiring telling on
    // itself, which is exactly what a green build cannot do.
    let particle_note = particle_system
        .as_ref()
        .map(|system| {
            let count = system
                .lock()
                .map(|system| system.particle_count())
                .unwrap_or(0);
            let recorded = renderer
                .render_graph_mut()
                .recorded_counts()
                .into_iter()
                .filter(|(name, _)| name == "particles" || name == "particles_composite")
                .map(|(name, runs)| format!("{name}={runs}"))
                .collect::<Vec<_>>()
                .join(" ");
            format!(", particles {count} ({recorded})")
        })
        .unwrap_or_default();
    // RFS_REFLECTION_STATS: the mirror's own image, measured
    // instead of assumed. It is what the water samples, so a
    // dark sea with a bright white-reflection run means the
    // mirror, not the water.
    if std::env::var_os("RFS_REFLECTION_STATS").is_some() {
        if let Some(state) = mirror_state.as_ref() {
            if let Ok(state) = state.lock() {
                if let Some(texture) = state.reflection_texture.as_ref() {
                    match renderer.device().download_texture(texture, 0, 0) {
                        Ok(bytes) if !bytes.is_empty() => {
                            let mean = bytes.iter().map(|b| f64::from(*b)).sum::<f64>()
                                / bytes.len() as f64;
                            println!("[main] reflection: mean={mean:.1} bytes={}", bytes.len());
                        }
                        Ok(_) => println!("[main] reflection: empty readback"),
                        Err(e) => {
                            println!("[main] reflection download failed: {e}")
                        }
                    }
                }
            }
        }
    }
    let world_note = match world_view.as_ref() {
        Some(view) if *world_taken_over => {
            let drive = view
                .hull_drive()
                .map(|(throttle, speed)| {
                    format!(", our hull: throttle {throttle:.2} speed {speed:.2}")
                })
                .unwrap_or_default();
            let anchor = view
                .anchor()
                .map(|a| format!(", anchor ({:.1}, {:.1}, {:.1})", a.x, a.y, a.z))
                .unwrap_or_default();
            format!(
                ", world: {} ({} snapshots){anchor}{drive}",
                view.drawn_summary(),
                view.applied_snapshots()
            )
        }
        _ => String::new(),
    };
    // The device's own counters: a real output reports its
    // drops and starvations, a null one has nothing to say.
    let audio_note = match audio.output_stats() {
        Some(stats) => format!(
            ", audio: {} voice(s), dropped {}, starved {}",
            audio.voice_count(),
            stats.dropped_frames,
            stats.underrun_pulls
        ),
        None => String::new(),
    };
    println!(
        "[main] frame {}: camera {:?} yaw {:.2} pitch {:.2} extent {}x{} screen {:?}{net_note}{world_note}{particle_note}{audio_note}, validation_errors={}",
        frames_done,
        camera,
        controller.yaw,
        controller.pitch,
        extent.width,
        extent.height,
        menu_screen.screen(),
        validation_error_count()
    );
}

/// The self-check's verdict after the frame that used the new size.
pub(super) fn resize_after_frame(app: &mut App, control_flow: &EventLoopWindowTarget<()>) {
    let App {
        renderer,
        resize_steps,
        baseline_objects,
        resize_step,
        ..
    } = app;
    let Some(steps) = resize_steps else {
        return;
    };
    // Sampled after the frame that used the new size, so
    // the replacement has already happened.
    let objects = renderer.device().tracked_object_count();
    match *baseline_objects {
        // The baseline was taken before the first resize
        // (see above); before the warmup there is
        // nothing to compare yet.
        None => {}
        Some(baseline) => {
            // A real leak grows the tracked set. A count
            // BELOW the baseline is the opposite: objects
            // are still waiting for the backend's deferred
            // destruction, which the next frames drain (the
            // final check returns to baseline). Calling
            // that "LEAK" was a false alarm on every
            // intermediate resize step.
            let verdict = match objects.cmp(&baseline) {
                std::cmp::Ordering::Equal => "ok",
                std::cmp::Ordering::Greater => "LEAK",
                std::cmp::Ordering::Less => "pending release (below baseline)",
            };
            println!(
                "[main] resize step {}/{steps}: {objects} tracked objects \
                 (baseline {baseline}) -> {verdict} [{}]",
                resize_step,
                renderer.device().tracked_object_summary()
            );
        }
    }
    // Do not call the check done while the backend is
    // still draining: a count below the baseline is not a
    // verdict yet. A real leak (above the baseline) is
    // reported and ends the run; equality ends it cleanly.
    if *resize_step >= *steps
        && *resize_step > 0
        && (*baseline_objects).is_some_and(|baseline| objects >= baseline)
    {
        let baseline = baseline_objects.unwrap_or(0);
        let objects = renderer.device().tracked_object_count();
        println!("[main] resize self-check done: {objects} objects, baseline {baseline}");
        control_flow.exit();
    }
}
