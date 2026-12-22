//! The connection takeover: progress, tips, status and the failure dialog's
//! metadata.

use super::{MenuScreen, Screen, TIPS, TIP_SECONDS};

impl MenuScreen {
    pub fn progress(&self) -> f32 {
        self.progress
    }

    pub fn loading_name(&self) -> &str {
        &self.loading_map
    }

    pub fn loading_mode(&self) -> &str {
        &self.loading_mode
    }

    pub fn loading_server(&self) -> &str {
        &self.loading_server
    }

    pub fn status_line(&self) -> &str {
        &self.status_line
    }

    pub fn failure_reason(&self) -> &str {
        &self.failure_reason
    }

    pub fn current_tip(&self) -> &'static str {
        TIPS[self.tip_index % TIPS.len()]
    }

    pub fn tip_index(&self) -> usize {
        self.tip_index
    }

    /// Open the loading takeover. `status` is the read-only line it shows
    /// (what the client is doing, or later why it failed). The focus starts
    /// on Cancel, so Escape — which is `Back` in every menu — abandons the
    /// attempt.
    pub fn open_connecting(&mut self, status: &str) {
        self.screen = Screen::Connecting;
        self.connect_return = Screen::ServerBrowser;
        self.status_line = status.to_string();
        self.progress = 0.0;
        self.failure_reason.clear();
        self.failure_lost = false;
        self.elapsed = 0.0;
        self.tip_index = 0;
        self.focus_name("cancel");
    }

    /// The attempt failed. The loading takeover is replaced by the failure
    /// dialog; Return goes back to the browser.
    pub fn connect_failed(&mut self, reason: &str) {
        self.screen = Screen::ConnectFailed;
        self.failure_reason = reason.to_string();
        self.failure_lost = false;
        self.status_line.clear();
        self.progress = 0.0;
        self.focus_name("return");
    }

    /// An established link died. The same dialog, but titled and worded for a
    /// lost session rather than a refused attempt.
    pub fn connection_lost(&mut self, reason: &str) {
        self.connect_failed(reason);
        self.failure_lost = true;
    }

    /// Move the loading screen's progress bar. Values clamp into
    /// `0.0..=1.0`.
    pub fn set_progress(&mut self, progress: f32) {
        self.progress = progress.clamp(0.0, 1.0);
    }

    /// The world arrived: hide the menu and hand control to the game. A
    /// no-op from any other screen — a snapshot that lands while the player
    /// is in pause or back at the menu must not yank them into play.
    pub fn connect_succeeded(&mut self) {
        if self.screen == Screen::Connecting {
            self.screen = Screen::Playing;
            self.status_line.clear();
            self.failure_reason.clear();
            self.progress = 1.0;
            self.focus = 0;
        }
    }

    /// Replace the loading screen's status line.
    pub fn set_status_line(&mut self, status: &str) {
        self.status_line = status.to_string();
    }

    /// Set the loading screen's big line. The map name is what the reference
    /// puts there; `set_loading_details` is the full form.
    pub fn set_loading_name(&mut self, name: &str) {
        self.loading_map = name.to_uppercase();
    }

    /// Set the map, game mode and server name shown on the loading screen.
    /// Called when the Join item starts an attempt, so the first frame of the
    /// takeover already names the destination.
    pub fn set_loading_details(&mut self, map: &str, mode: &str, server: &str) {
        self.loading_map = map.to_uppercase();
        self.loading_mode = mode.to_uppercase();
        self.loading_server = server.to_string();
    }

    /// Advance the loading screen's small animation clock. The owner calls
    /// this once per frame with the same clamped dt the rest of the loop uses.
    pub fn update(&mut self, delta_seconds: f32) {
        if !delta_seconds.is_finite() || delta_seconds <= 0.0 {
            return;
        }
        self.elapsed += delta_seconds;
        self.hover.update(delta_seconds);
        if self.screen == Screen::Connecting {
            let step = (self.elapsed / TIP_SECONDS) as usize;
            self.tip_index = step % TIPS.len();
        }
    }
}

/// The status line is one muted row; a long reason is cut with an ellipsis
/// rather than running under the screen edge.
pub(crate) fn truncate_status_line(status: &str) -> String {
    const LIMIT: usize = 96;
    if status.chars().count() <= LIMIT {
        return status.to_string();
    }
    let head: String = status.chars().take(LIMIT - 3).collect();
    format!("{head}...")
}
