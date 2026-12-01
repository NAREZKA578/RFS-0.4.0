//! Menu screens: the state machine between the main menu, the server browser,
//! settings, pause, the loading takeover and play.
//!
//! **CLIENT-SIDE; THE ENTRY FLOW IS THE CONNECTION'S UX**
//!
//! The wire itself lives in `crate::net`; this module owns what the player
//! sees from the first frame to the first world snapshot: the full-screen
//! main menu with its vertical nav, the server browser with the selected
//! server's details, the loading takeover (map, mode, server, progress and a
//! rotating tip), the failure dialog, and the pause screen.
//!
//! The layout deliberately follows the reference game's entry flow rather
//! than a floating panel: a live scene behind a dark wash, type-led controls,
//! one accent colour, and the map/mode/progress block pinned to the bottom
//! edge. The assets are the project's own; the composition is what is copied.
//!
//! `Menu` owns how a menu *looks*; this module owns *which* menu is open and
//! what activating an item means. The split matters: `Menu::to_commands` is
//! shared with tests and with the HUD-era code, while the state machine is the
//! only thing that ever drives a menu from input.
//!
//! Layout is in physical pixels, matching `UIPass`: the owner publishes the
//! presentation extent every frame through [`MenuScreen::set_screen_size`],
//! and every screen is rebuilt from that extent.

use glam::{Vec2, Vec4};

use super::fonts::{FONT_HEADING, FONT_REGULAR};
use super::menu::{text_width, Menu, MenuItem, MenuItemType, MenuTextAlign, MenuType};
use super::model::UiModel;

/// Horizontal/vertical margin from every screen edge.
const EDGE: f32 = 64.0;
/// Height of a nav row and the distance between stacked nav rows.
const NAV_HEIGHT: f32 = 44.0;
const NAV_PITCH: f32 = 56.0;
/// Nav label size. The reference's menu is type-led; this is the largest
/// body of text on the screen after the logo.
const NAV_TEXT_SIZE: f32 = 28.0;
/// Width of the server list's selected-row accent.
const ROW_ACCENT: f32 = 3.0;
/// Server rows are this tall, with a small gap between them.
const SERVER_ROW_HEIGHT: f32 = 52.0;
const SERVER_ROW_GAP: f32 = 4.0;
/// The details panel's floor: preview, name, address line, the four detail
/// rows and the join button with its padding. Shorter windows get the floor
/// — squeezing further would put Join on top of the rows.
const DETAILS_PANEL_HEIGHT: f32 = 424.0;
/// The loading screen's progress bar.
const LOADING_BAR_HEIGHT: f32 = 6.0;
/// How long each loading tip stays up.
const TIP_SECONDS: f32 = 7.0;
/// One arrow-key or click step on the wave-height slider.
pub const WAVE_STEP: f32 = 0.05;

// --------------------------------------------------------------- palette
const ACCENT: Vec4 = Vec4::new(0.92, 0.60, 0.18, 1.0);
const ACCENT_DIM: Vec4 = Vec4::new(0.92, 0.60, 0.18, 0.45);
const ACCENT_HOVER: Vec4 = Vec4::new(1.0, 0.70, 0.28, 1.0);
const TEXT: Vec4 = Vec4::new(0.96, 0.97, 0.98, 1.0);
/// Label colour on a filled accent control. The accent is light enough that
/// white text loses contrast, so filled buttons use the dark ink instead.
const TEXT_ON_ACCENT: Vec4 = Vec4::new(0.055, 0.065, 0.080, 1.0);
const TEXT_MUTED: Vec4 = Vec4::new(0.64, 0.68, 0.73, 1.0);
const TEXT_DIM: Vec4 = Vec4::new(0.40, 0.44, 0.49, 1.0);
const MAIN_BG: Vec4 = Vec4::new(0.018, 0.024, 0.032, 0.55);
const SCREEN_BG: Vec4 = Vec4::new(0.018, 0.024, 0.032, 0.96);
const PAUSE_BG: Vec4 = Vec4::new(0.018, 0.024, 0.032, 0.66);
const LOADING_BG: Vec4 = Vec4::new(0.016, 0.021, 0.028, 0.985);
const FAILED_BG: Vec4 = Vec4::new(0.012, 0.016, 0.022, 0.90);
const PANEL: Vec4 = Vec4::new(0.052, 0.063, 0.078, 0.96);
const PANEL_DEEP: Vec4 = Vec4::new(0.030, 0.039, 0.050, 0.98);
const ROW_BG: Vec4 = Vec4::new(0.030, 0.039, 0.050, 0.86);
const ROW_SELECTED: Vec4 = Vec4::new(0.075, 0.098, 0.120, 1.0);
const ROW_FOCUS: Vec4 = Vec4::new(0.115, 0.150, 0.180, 1.0);
const LINE: Vec4 = Vec4::new(0.20, 0.23, 0.27, 0.75);
const BUTTON_DARK: Vec4 = Vec4::new(0.080, 0.095, 0.115, 1.0);
const BUTTON_DARK_HOVER: Vec4 = Vec4::new(0.135, 0.160, 0.190, 1.0);
const BUTTON_DISABLED: Vec4 = Vec4::new(0.050, 0.058, 0.068, 0.75);

/// Original loading tips, in the reference's one-line idiom.
const TIPS: [&str; 8] = [
    "Keep an eye on the wind: it changes how your shells fall.",
    "A damaged hull turns slower. Protect your engines.",
    "Press Escape in battle to open the pause menu.",
    "Check your target before you fire. Friendly hulls burn the same.",
    "The sea state affects both aim and speed.",
    "Watch the horizon: low targets can vanish behind the swell.",
    "Ships flooded at the bow lose speed first.",
    "Reloading while turning keeps you in the fight.",
];

/// Which screen the player is looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Screen {
    /// The first screen after start-up.
    MainMenu,
    /// The Play item was activated: the server list.
    ServerBrowser,
    /// Opened from the main menu or from pause.
    Settings,
    /// The game is running but input belongs to the pause menu.
    Paused,
    /// The Join item was activated: the client is trying to reach the
    /// server. On success this becomes `Playing`; on failure it becomes
    /// `ConnectFailed`.
    Connecting,
    /// The attempt failed or a live link died. One return control, back to
    /// the server browser.
    ConnectFailed,
    /// No menu: the camera and game input are live.
    Playing,
}

/// Which list the server browser's table shows. Only the Internet list has
/// a configured source; Favorites and History are filtered views over the
/// same rows, so they show exactly the servers that are both configured and
/// marked, never a stale entry of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BrowserTab {
    Internet,
    Favorites,
    History,
}

/// One input event, already translated out of winit's vocabulary.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MenuInput {
    Up,
    Down,
    Left,
    Right,
    Activate,
    Back,
    PointerMoved(Vec2),
    PointerPressed(Vec2),
    /// Scroll one or more lines with the mouse wheel. Positive runs toward
    /// the end of a list (winit's wheel-down sign flipped by the owner);
    /// sub-line amounts are accumulated by the screen rather than dropped.
    Wheel(f32),
}

/// What the owner has to do after the screen machine handled an input.
///
/// Screen transitions happen inside [`MenuScreen`]; commands are the effects
/// outside it (quit the loop, move the camera, change the water, start or
/// stop the server link). Keeping the two apart means the state machine stays
/// testable without a window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MenuCommand {
    /// Join the selected server. The address and map/mode details are read
    /// from the screen after the command is returned.
    StartGame,
    /// Re-read the configured server list. The owner owns the environment;
    /// the screen only displays what it is handed.
    RefreshServers,
    Resume,
    OpenSettings,
    Back,
    QuitToMenu,
    Quit,
    /// The slider moved; the value is in `0.0..=1.0`.
    WaveHeightChanged(f32),
    /// The player walked out of a connection attempt (Cancel on the loading
    /// screen, or Back on the failure dialog). The owner stops the link.
    CancelConnect,
}

/// One row in the server browser. The project has no master-server query, so
/// the owner builds these from `RFS_SERVER` and the optional display
/// variables; the screen never invents a server it was not given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEntry {
    pub name: String,
    pub map: String,
    pub mode: String,
    pub address: String,
    pub players: u32,
    pub max_players: u32,
    pub ping: Option<u32>,
    pub password: bool,
}

impl ServerEntry {
    pub fn new(address: &str) -> Self {
        Self {
            name: "RFS DEDICATED SERVER".to_string(),
            map: "OPEN SEA".to_string(),
            mode: "NAVAL DOMINATION".to_string(),
            address: address.to_string(),
            players: 0,
            max_players: 64,
            ping: None,
            password: false,
        }
    }

    pub fn with_name(mut self, name: impl Into<String>) -> Self {
        self.name = name.into();
        self
    }

    pub fn with_map(mut self, map: impl Into<String>) -> Self {
        self.map = map.into();
        self
    }

    pub fn with_mode(mut self, mode: impl Into<String>) -> Self {
        self.mode = mode.into();
        self
    }

    pub fn with_players(mut self, players: u32, max_players: u32) -> Self {
        self.players = players;
        self.max_players = max_players.max(1);
        self
    }

    pub fn with_ping(mut self, ping: Option<u32>) -> Self {
        self.ping = ping;
        self
    }

    pub fn with_password(mut self, password: bool) -> Self {
        self.password = password;
        self
    }

    pub fn is_local(&self) -> bool {
        self.address.starts_with("127.")
            || self.address.starts_with("localhost")
            || self.address.starts_with("0.0.0.0")
            || self.address.starts_with("[::1]")
    }

    pub fn player_label(&self) -> String {
        format!("{}/{}", self.players, self.max_players)
    }

    pub fn ping_label(&self) -> String {
        if self.is_local() {
            "LOCAL".to_string()
        } else {
            self.ping
                .map(|ping| format!("{ping} MS"))
                .unwrap_or_else(|| "—".to_string())
        }
    }
}

/// The menu state machine.
pub struct MenuScreen {
    screen: Screen,
    /// Where Settings returns to: the main menu or the pause menu.
    settings_return: Screen,
    /// Where a cancelled/failed connection returns to: the server browser.
    connect_return: Screen,
    screen_size: Vec2,
    wave_height: f32,
    /// The item index the highlight sits on. Static panels and labels are
    /// skipped by the focus walk, so this is not a position in the
    /// focusable-only list.
    focus: usize,
    /// The loading screen's read-only line: what the client is doing or why
    /// it stopped.
    status_line: String,
    /// The loading screen's progress, `0.0..=1.0`.
    progress: f32,
    /// The loading screen's big line. The reference puts the map name there;
    /// that is exactly what this is.
    loading_map: String,
    loading_mode: String,
    loading_server: String,
    /// The server browser's rows, and which one the details panel describes.
    servers: Vec<ServerEntry>,
    /// Index into `servers` (not into the visible tab list: a row the player
    /// picked stays picked when they tab away and back).
    selected_server: usize,
    /// The table's current view.
    browser_tab: BrowserTab,
    /// Addresses pinned with the details panel's button, in marking order.
    /// Addresses rather than names: renaming a server keeps its pin.
    favorites: Vec<String>,
    /// Addresses joined this session, most recent first. This is what the
    /// History tab filters by; capped so a long session cannot grow it.
    history: Vec<String>,
    /// First drawn row of the visible list, counted inside the current tab.
    /// The table scrolls by whole rows when the list outruns the space.
    server_scroll: usize,
    /// Wheel lines waiting for a full row: a tick the operating system split
    /// across two events still scrolls once instead of never.
    wheel_accum: f32,
    /// The failure dialog's reason.
    failure_reason: String,
    /// Whether the dialog is about an established link that died (`true`)
    /// rather than an attempt that never connected (`false`). The title and
    /// hint differ, because "check that the server is running" is the wrong
    /// advice after a session was already up.
    failure_lost: bool,
    /// Animation clock for the loading tip.
    elapsed: f32,
    tip_index: usize,
}

impl MenuScreen {
    pub fn new() -> Self {
        let mut screen = Self {
            screen: Screen::MainMenu,
            settings_return: Screen::MainMenu,
            connect_return: Screen::ServerBrowser,
            // Replaced by the presentation extent before the first frame.
            screen_size: Vec2::new(1280.0, 720.0),
            wave_height: 0.5,
            focus: 0,
            status_line: String::new(),
            progress: 0.0,
            loading_map: "OPEN SEA".to_string(),
            loading_mode: "NAVAL DOMINATION".to_string(),
            loading_server: "RFS DEDICATED SERVER".to_string(),
            servers: Vec::new(),
            selected_server: 0,
            browser_tab: BrowserTab::Internet,
            favorites: Vec::new(),
            history: Vec::new(),
            server_scroll: 0,
            wheel_accum: 0.0,
            failure_reason: String::new(),
            failure_lost: false,
            elapsed: 0.0,
            tip_index: 0,
        };
        screen.focus = screen.first_focusable_index();
        screen
    }

    // ------------------------------------------------------------ accessors

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn wave_height(&self) -> f32 {
        self.wave_height
    }

    /// The focused item's index in the current screen's item list.
    pub fn focus(&self) -> usize {
        self.focus
    }

    pub fn set_screen_size(&mut self, width: f32, height: f32) {
        let focused = self.focused_item_name();
        self.screen_size = Vec2::new(width.max(1.0), height.max(1.0));
        // A resize can change which rows exist (the browser's visible row
        // count depends on height), so keep the highlight on the same named
        // control instead of the same numeric index.
        if let Some(name) = focused {
            self.focus_name(&name);
        } else {
            self.ensure_focus();
        }
    }

    pub fn screen_size(&self) -> Vec2 {
        self.screen_size
    }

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

    pub fn servers(&self) -> &[ServerEntry] {
        &self.servers
    }

    pub fn selected_server_index(&self) -> usize {
        self.selected_server
    }

    pub fn selected_server(&self) -> Option<&ServerEntry> {
        self.servers.get(self.selected_server)
    }

    pub fn selected_address(&self) -> Option<&str> {
        self.selected_server().map(|server| server.address.as_str())
    }

    pub fn current_tip(&self) -> &'static str {
        TIPS[self.tip_index % TIPS.len()]
    }

    pub fn tip_index(&self) -> usize {
        self.tip_index
    }

    /// The address of the server the details panel describes, if this tab
    /// has one: the selected row when it belongs to this tab, the tab's
    /// first row otherwise.
    fn tab_shown_index(&self) -> Option<usize> {
        let visible = self.tab_entries();
        if visible.contains(&self.selected_server) {
            Some(self.selected_server)
        } else {
            visible.first().copied()
        }
    }

    /// Server indexes, in table order, that the current tab shows.
    fn tab_entries(&self) -> Vec<usize> {
        match self.browser_tab {
            BrowserTab::Internet => (0..self.servers.len()).collect(),
            BrowserTab::Favorites => (0..self.servers.len())
                .filter(|&index| self.favorites.contains(&self.servers[index].address))
                .collect(),
            BrowserTab::History => self
                .history
                .iter()
                .filter_map(|address| {
                    self.servers
                        .iter()
                        .position(|server| server.address == *address)
                })
                .collect(),
        }
    }

    /// How many rows the current tab has.
    fn tab_len(&self) -> usize {
        self.tab_entries().len()
    }

    /// Translate a position inside the visible list to a `servers` index.
    fn tab_index_at(&self, position: usize) -> Option<usize> {
        self.tab_entries().get(position).copied()
    }

    /// Translate a `servers` index to a position inside the visible list.
    fn tab_position_of(&self, server_index: usize) -> Option<usize> {
        self.tab_entries()
            .iter()
            .position(|&index| index == server_index)
    }

    /// Switch the table's view. The selection follows into the new list —
    /// the first row when the picked server is not part of it — so the
    /// details panel always describes a row the player can see.
    fn set_browser_tab(&mut self, tab: BrowserTab) {
        if self.browser_tab == tab {
            return;
        }
        self.browser_tab = tab;
        self.server_scroll = 0;
        self.wheel_accum = 0.0;
        if let Some(shown) = self.tab_shown_index() {
            self.selected_server = shown;
        }
    }

    /// Pin or unpin the server the details panel shows. The panel's own
    /// button calls this: a mouse action, deliberately, so the Favorites tab
    /// works without a key binding behind it.
    fn toggle_favorite(&mut self) {
        let Some(address) = self
            .tab_shown_index()
            .map(|index| self.servers[index].address.clone())
        else {
            return;
        };
        match self.favorites.iter().position(|known| *known == address) {
            Some(at) => {
                self.favorites.remove(at);
            }
            None => self.favorites.push(address),
        }
    }

    /// Whether the server the details panel shows is pinned.
    fn shown_is_favorite(&self) -> bool {
        self.tab_shown_index()
            .map(|index| self.favorites.contains(&self.servers[index].address))
            .unwrap_or(false)
    }

    /// How many rows fit between the table header and the bottom bar.
    fn server_rows_visible(&self) -> usize {
        const TABLE_TOP: f32 = 212.0;
        let h = self.screen_size.y;
        (((h - 120.0 - TABLE_TOP) / (SERVER_ROW_HEIGHT + SERVER_ROW_GAP))
            .floor()
            .max(1.0)) as usize
    }

    /// The scroll position, clamped so the window can never run past the
    /// end of the visible list.
    fn clamped_server_scroll(&self) -> usize {
        self.server_scroll
            .min(self.tab_len().saturating_sub(self.server_rows_visible()))
    }

    /// Scroll the drawn window to include the selected row. Called whenever
    /// the selection moves, so the highlighted row and the details panel
    /// always name the same server.
    fn ensure_server_visible(&mut self) {
        let Some(shown) = self.tab_shown_index() else {
            self.server_scroll = 0;
            return;
        };
        let Some(position) = self.tab_position_of(shown) else {
            self.server_scroll = 0;
            return;
        };
        let max_rows = self.server_rows_visible();
        self.server_scroll = if position < self.server_scroll {
            position
        } else if position >= self.server_scroll + max_rows {
            position + 1 - max_rows
        } else {
            self.server_scroll
        };
        self.server_scroll = self.clamped_server_scroll();
    }

    /// Replace the browser's rows. The owner calls this at start-up and when
    /// the Refresh command is applied.
    pub fn set_servers(&mut self, servers: Vec<ServerEntry>) {
        let focused = self.focused_item_name();
        let focused_row = focused
            .as_deref()
            .is_some_and(|name| name.starts_with("server_row_"));
        self.servers = servers;
        if self.selected_server >= self.servers.len() {
            self.selected_server = self.servers.len().saturating_sub(1);
        }
        let kept = focused.as_deref().is_some_and(|name| {
            self.build_items()
                .iter()
                .any(|item| item.name == name && item.focusable && item.enabled)
        });
        if focused_row && !kept {
            // The row the player was on vanished (a refresh with fewer
            // servers): land on the nearest surviving row, not row zero.
            self.focus_selected_server();
        } else if let Some(name) = focused {
            self.focus_name(&name);
        } else {
            self.ensure_focus();
        }
        // The tab's list may have changed behind us; the drawn window has to
        // follow the selection instead of keeping an out-of-range offset.
        self.ensure_server_visible();
    }

    pub fn select_server(&mut self, index: usize) {
        if index < self.servers.len() {
            self.selected_server = index;
        }
    }

    // ----------------------------------------------------------- transitions

    /// Enter the pause screen from play. A no-op on any other screen, so a
    /// stray Escape cannot reopen a closed menu.
    pub fn open_pause(&mut self) {
        if self.screen == Screen::Playing {
            self.screen = Screen::Paused;
            self.settings_return = Screen::Paused;
            self.focus_name("resume");
        }
    }

    /// Play: open the server list. The list is already populated by the
    /// owner; an empty list still opens, with Join disabled and Refresh as
    /// the first action.
    pub fn open_server_browser(&mut self) {
        self.screen = Screen::ServerBrowser;
        self.focus_selected_server();
    }

    /// Put the highlight on the row the details panel is showing. Returning
    /// from a cancelled or failed attempt keeps the server the player picked,
    /// so a retry is one Enter away instead of a walk back down the list.
    fn focus_selected_server(&mut self) {
        if self.tab_len() == 0 {
            self.focus_name("refresh");
        } else {
            // `server_row_N` is a position in the tab's list, not in
            // `servers`; the two differ on Favorites and History.
            let position = self
                .tab_shown_index()
                .and_then(|index| self.tab_position_of(index))
                .unwrap_or(0);
            self.focus_name(&format!("server_row_{position}"));
        }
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
        if self.screen == Screen::Connecting {
            let step = (self.elapsed / TIP_SECONDS) as usize;
            self.tip_index = step % TIPS.len();
        }
    }

    /// Publish this screen's menu into the UI model.
    ///
    /// The menu is rebuilt rather than mutated: item positions depend on the
    /// current extent, and the model is the batch the pass compiles. On
    /// `Playing` the menu is removed entirely.
    pub fn sync(&self, model: &mut UiModel) {
        if self.screen == Screen::Playing {
            model.menu = None;
            return;
        }

        let items = self.build_items();
        let mut menu = Menu::new(self.menu_type());
        menu.title.clear();
        menu.position = Vec2::ZERO;
        menu.size = self.screen_size;
        menu.background_color = self.background_color();
        menu.set_scrim(None);
        menu.selected_index = self.effective_focus(&items);
        menu.items = items;
        model.menu = Some(menu);
    }

    // --------------------------------------------------------------- input

    /// Handle one input. Returns the effect the owner must apply, if any.
    pub fn handle(&mut self, input: MenuInput) -> Option<MenuCommand> {
        if self.screen == Screen::Playing {
            return None;
        }

        match input {
            MenuInput::Up => {
                self.move_focus(-1);
                None
            }
            MenuInput::Down => {
                self.move_focus(1);
                None
            }
            MenuInput::Left => self.adjust_wave(-WAVE_STEP),
            MenuInput::Right => self.adjust_wave(WAVE_STEP),
            MenuInput::Activate => {
                // The displayed highlight is `effective_focus`; make sure the
                // raw index agrees before Enter acts on it.
                self.ensure_focus();
                self.activate(self.focus)
            }
            MenuInput::Back => self.back(),
            MenuInput::PointerMoved(point) => {
                if let Some(index) = self.item_at(point) {
                    self.focus = index;
                    self.sync_selection_from_focus();
                }
                None
            }
            MenuInput::PointerPressed(point) => {
                let index = self.item_at(point)?;
                self.focus = index;
                self.sync_selection_from_focus();

                if self.is_wave_slider(index) {
                    let items = self.build_items();
                    let item = &items[index];
                    let ratio =
                        ((point.x - item.position.x) / item.size.x.max(1.0)).clamp(0.0, 1.0);
                    self.wave_height = ratio;
                    Some(MenuCommand::WaveHeightChanged(ratio))
                } else {
                    self.activate(index)
                }
            }
            MenuInput::Wheel(lines) => {
                self.wheel_scroll(lines);
                None
            }
        }
    }

    /// Scroll a list with the mouse wheel, `lines` positive toward its end.
    /// Fractional ticks (trackpad pixel deltas) accumulate instead of being
    /// rounded away; the cap keeps one huge flick from walking off the list.
    fn wheel_scroll(&mut self, lines: f32) {
        if self.screen != Screen::ServerBrowser || !lines.is_finite() {
            return;
        }
        self.wheel_accum = (self.wheel_accum + lines).clamp(-12.0, 12.0);
        while self.wheel_accum >= 1.0 {
            self.wheel_accum -= 1.0;
            self.wheel_tick(1);
        }
        while self.wheel_accum <= -1.0 {
            self.wheel_accum += 1.0;
            self.wheel_tick(-1);
        }
    }

    /// One wheel line over the server table. With a row highlighted the
    /// wheel walks the selection the way the arrow keys do — but without
    /// wrapping or escaping to the buttons below: a wheel flick stays inside
    /// the list. With a button focused (Join stays armed while the player
    /// browses) the wheel moves only the selected server; the window follows
    /// it and the focus stays on the button, so Enter still joins the row
    /// the player just wheeled to.
    fn wheel_tick(&mut self, direction: isize) {
        let items = self.build_items();
        let Some(name) = items.get(self.focus).map(|item| item.name.clone()) else {
            return;
        };
        let length = self.tab_len();
        if length == 0 {
            return;
        }
        if let Some(rest) = name.strip_prefix("server_row_") {
            let Ok(position) = rest.parse::<usize>() else {
                return;
            };
            let next = (position as isize + direction).clamp(0, length as isize - 1) as usize;
            if next != position {
                self.focus_name(&format!("server_row_{next}"));
            }
            return;
        }
        let shown = self
            .tab_shown_index()
            .and_then(|index| self.tab_position_of(index))
            .unwrap_or(0);
        let next = (shown as isize + direction).clamp(0, length as isize - 1) as usize;
        if let Some(index) = self.tab_index_at(next) {
            self.selected_server = index;
        }
        // Re-lands on the same control: the rebuild also slides the drawn
        // window to the server the wheel just picked.
        self.focus_name(&name);
    }

    // -------------------------------------------------------------- layout

    fn menu_type(&self) -> MenuType {
        match self.screen {
            Screen::MainMenu => MenuType::Main,
            Screen::ServerBrowser => MenuType::ServerBrowser,
            Screen::Settings => MenuType::Settings,
            Screen::Paused => MenuType::Pause,
            Screen::Connecting => MenuType::Loading,
            Screen::ConnectFailed => MenuType::ConnectionFailed,
            Screen::Playing => MenuType::InGame,
        }
    }

    fn background_color(&self) -> Vec4 {
        match self.screen {
            Screen::MainMenu => MAIN_BG,
            Screen::ServerBrowser | Screen::Settings => SCREEN_BG,
            Screen::Paused => PAUSE_BG,
            Screen::Connecting => LOADING_BG,
            Screen::ConnectFailed => FAILED_BG,
            Screen::Playing => Vec4::ZERO,
        }
    }

    fn effective_focus(&self, items: &[MenuItem]) -> usize {
        if items
            .get(self.focus)
            .map(|item| item.focusable && item.enabled)
            .unwrap_or(false)
        {
            self.focus
        } else {
            first_focusable_in(items)
        }
    }

    fn first_focusable_index(&self) -> usize {
        first_focusable_in(&self.build_items())
    }

    fn focus_name(&mut self, name: &str) {
        if self.screen == Screen::ServerBrowser {
            // `server_row_N` is a position inside the tab's list; landing on
            // one selects the server behind it, and the drawn window slides
            // to include it before the items are built.
            if let Some(rest) = name.strip_prefix("server_row_") {
                if let Ok(position) = rest.parse::<usize>() {
                    if let Some(index) = self.tab_index_at(position) {
                        self.selected_server = index;
                    }
                }
            }
            self.ensure_server_visible();
        }
        let items = self.build_items();
        self.focus = if let Some(index) = items
            .iter()
            .position(|item| item.name == name && item.focusable && item.enabled)
        {
            index
        } else {
            first_focusable_in(&items)
        };
        // Landing on a server row makes it the selected server too; otherwise
        // the details panel and the row Enter would join could disagree.
        self.sync_selection_from_focus();
    }

    fn focused_item_name(&self) -> Option<String> {
        self.build_items()
            .get(self.focus)
            .map(|item| item.name.clone())
    }

    fn ensure_focus(&mut self) {
        let items = self.build_items();
        if !items
            .get(self.focus)
            .map(|item| item.focusable && item.enabled)
            .unwrap_or(false)
        {
            self.focus = first_focusable_in(&items);
        }
        self.sync_selection_from_focus();
    }

    fn item_at(&self, point: Vec2) -> Option<usize> {
        let items = self.build_items();
        items
            .iter()
            .enumerate()
            .rev()
            .find(|(_, item)| {
                item.focusable
                    && item.enabled
                    && point.x >= item.position.x
                    && point.x <= item.position.x + item.size.x
                    && point.y >= item.position.y
                    && point.y <= item.position.y + item.size.y
            })
            .map(|(index, _)| index)
    }

    fn is_wave_slider(&self, index: usize) -> bool {
        self.build_items()
            .get(index)
            .map(|item| item.name == "wave_height")
            .unwrap_or(false)
    }

    fn sync_selection_from_focus(&mut self) {
        let items = self.build_items();
        let Some(item) = items.get(self.focus) else {
            return;
        };
        if let Some(rest) = item.name.strip_prefix("server_row_") {
            if let Ok(position) = rest.parse::<usize>() {
                if let Some(index) = self.tab_index_at(position) {
                    self.selected_server = index;
                }
            }
        }
    }

    // ------------------------------------------------------- build helpers

    fn panel(&self, name: &str, position: Vec2, size: Vec2, color: Vec4) -> MenuItem {
        MenuItem::new(name, MenuItemType::Panel)
            .with_text("")
            .with_position(position)
            .with_size(size)
            .with_colors(color, color, color)
            .with_focusable(false)
    }

    fn label(
        &self,
        name: &str,
        text: &str,
        position: Vec2,
        size: Vec2,
        text_size: f32,
        color: Vec4,
        font: &str,
        align: MenuTextAlign,
    ) -> MenuItem {
        MenuItem::new(name, MenuItemType::Label)
            .with_text(text)
            .with_position(position)
            .with_size(size)
            .with_text_size(text_size)
            .with_text_color(color)
            .with_font(font)
            .with_text_align(align)
            .with_colors(color, color, color)
            .with_focusable(false)
    }

    fn nav(&self, name: &str, text: &str, position: Vec2, width: f32) -> MenuItem {
        MenuItem::new(name, MenuItemType::Nav)
            .with_text(text)
            .with_position(position)
            .with_size(Vec2::new(width, NAV_HEIGHT))
            .with_text_size(NAV_TEXT_SIZE)
            .with_text_color(TEXT_MUTED)
            .with_selected_text_color(TEXT)
            .with_font(FONT_HEADING)
            .with_text_pad(24.0)
            .with_colors(ACCENT, ACCENT, ACCENT_DIM)
    }

    fn button(
        &self,
        name: &str,
        text: &str,
        position: Vec2,
        size: Vec2,
        normal: Vec4,
        selected: Vec4,
        text_size: f32,
    ) -> MenuItem {
        MenuItem::new(name, MenuItemType::Button)
            .with_text(text)
            .with_position(position)
            .with_size(size)
            .with_text_size(text_size)
            .with_text_color(TEXT)
            .with_font(FONT_HEADING)
            .with_text_align(MenuTextAlign::Center)
            .with_colors(normal, selected, BUTTON_DISABLED)
    }

    fn dark_button(&self, name: &str, text: &str, position: Vec2, size: Vec2) -> MenuItem {
        self.button(
            name,
            text,
            position,
            size,
            BUTTON_DARK,
            BUTTON_DARK_HOVER,
            13.0,
        )
    }

    fn slider(
        &self,
        name: &str,
        text: &str,
        position: Vec2,
        size: Vec2,
        value: f32,
        fill: Vec4,
    ) -> MenuItem {
        MenuItem::new(name, MenuItemType::Slider)
            .with_text(text)
            .with_position(position)
            .with_size(size)
            .with_value_range(value, 0.0, 1.0)
            .with_text_size(14.0)
            .with_text_color(TEXT)
            .with_font(FONT_REGULAR)
            .with_text_align(MenuTextAlign::Right)
            .with_text_pad(12.0)
            // The selected (focused) slider brightens its fill. Without this
            // the track looks identical whether arrows will adjust it or the
            // Back button has focus.
            .with_colors(fill, ACCENT_HOVER, fill)
    }

    fn build_items(&self) -> Vec<MenuItem> {
        match self.screen {
            Screen::MainMenu => self.main_menu_items(),
            Screen::ServerBrowser => self.server_browser_items(),
            Screen::Settings => self.settings_items(),
            Screen::Paused => self.pause_items(),
            Screen::Connecting => self.loading_items(),
            Screen::ConnectFailed => self.failed_items(),
            Screen::Playing => Vec::new(),
        }
    }

    // ------------------------------------------------------------ main menu

    fn main_menu_items(&self) -> Vec<MenuItem> {
        let (w, h) = (self.screen_size.x, self.screen_size.y);
        let nav_width = (w * 0.30).clamp(280.0, 420.0);
        let nav_bottom = h - 112.0;
        // The nav sits under the tagline, and on a short window above the
        // footer rather than under it: the three buttons are what must fit,
        // so the floor is the smallest clear gap and the ceiling keeps the
        // last row out of the footer line.
        let nav_min = 164.0;
        let nav_max = (h - EDGE - 16.0 - 2.0 * NAV_PITCH - NAV_HEIGHT).max(nav_min);
        let nav_y = (nav_bottom - NAV_HEIGHT - 2.0 * NAV_PITCH).clamp(nav_min, nav_max);

        vec![
            // The live scene stays visible; two translucent bands give the
            // left column the reference's darker footing without hiding it.
            self.panel(
                "left_shade",
                Vec2::ZERO,
                Vec2::new((w * 0.46).min(640.0), h),
                Vec4::new(0.008, 0.012, 0.018, 0.44),
            ),
            self.panel(
                "left_shade_deep",
                Vec2::ZERO,
                Vec2::new((w * 0.27).min(380.0), h),
                Vec4::new(0.0, 0.0, 0.0, 0.22),
            ),
            self.panel(
                "top_rule",
                Vec2::ZERO,
                Vec2::new(w, 1.0),
                Vec4::new(1.0, 1.0, 1.0, 0.06),
            ),
            self.label(
                "logo",
                "RFS",
                Vec2::new(EDGE, 48.0),
                Vec2::new(300.0, 64.0),
                64.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.panel(
                "logo_bar",
                Vec2::new(EDGE, 120.0),
                Vec2::new(64.0, 4.0),
                ACCENT,
            ),
            self.label(
                "tagline",
                "NAVAL COMBAT",
                Vec2::new(EDGE, 136.0),
                Vec2::new(300.0, 20.0),
                13.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "version",
                &format!("v{}", env!("CARGO_PKG_VERSION")),
                Vec2::new(w - EDGE - 140.0, 56.0),
                Vec2::new(140.0, 20.0),
                12.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
            self.label(
                "build",
                "RFS CLIENT",
                Vec2::new(EDGE, h - EDGE),
                Vec2::new(240.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "hint",
                "[↑↓] NAVIGATE    [ENTER] SELECT    [ESC] BACK",
                Vec2::new(w - EDGE - 460.0, h - EDGE),
                Vec2::new(460.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
            self.nav("play", "PLAY", Vec2::new(EDGE, nav_y), nav_width),
            self.nav(
                "settings",
                "SETTINGS",
                Vec2::new(EDGE, nav_y + NAV_PITCH),
                nav_width,
            ),
            self.nav(
                "quit",
                "QUIT",
                Vec2::new(EDGE, nav_y + 2.0 * NAV_PITCH),
                nav_width,
            ),
        ]
    }

    // -------------------------------------------------------- server browser

    fn server_browser_items(&self) -> Vec<MenuItem> {
        let (w, h) = (self.screen_size.x, self.screen_size.y);
        let panel_width = (w * 0.30).clamp(300.0, 430.0);
        let panel_x = w - EDGE - panel_width;
        let table_right = (panel_x - 24.0).max(EDGE + 240.0);
        let table_width = (table_right - EDGE).max(200.0);
        let panel_y = 160.0;
        // The panel holds its own content down to the join button; shorter
        // windows get the floor rather than a squeezed layout, and the floor
        // still fits inside the minimum window size.
        let panel_height = (h - panel_y - 110.0).max(DETAILS_PANEL_HEIGHT);
        let table_top = 212.0;
        let max_rows = self.server_rows_visible();
        // The drawn window: a slice of the current tab's list.
        let visible = self.tab_entries();
        let scroll = self.clamped_server_scroll();
        let rows_end = (scroll + max_rows).min(visible.len());
        let rows = rows_end.saturating_sub(scroll);

        let name_w = table_width * 0.42;
        let map_w = table_width * 0.22;
        let mode_w = table_width * 0.18;
        let players_w = table_width * 0.11;
        let ping_w = table_width * 0.07;
        let map_x = EDGE + name_w;
        let mode_x = map_x + map_w;
        let players_x = mode_x + mode_w;
        let ping_x = players_x + players_w;

        let mut items = vec![
            self.panel(
                "top_rule",
                Vec2::ZERO,
                Vec2::new(w, 1.0),
                Vec4::new(1.0, 1.0, 1.0, 0.06),
            ),
            self.label(
                "title",
                "SERVER BROWSER",
                Vec2::new(EDGE, 48.0),
                Vec2::new(520.0, 48.0),
                40.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.panel(
                "title_bar",
                Vec2::new(EDGE, 100.0),
                Vec2::new(72.0, 4.0),
                ACCENT,
            ),
            self.label(
                "logo",
                "RFS",
                Vec2::new(w - EDGE - 120.0, 52.0),
                Vec2::new(120.0, 24.0),
                20.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Right,
            ),
            // The table header band and columns. The tabs are appended just
            // below this block: they are focusable, and a loop builds them.
            self.panel(
                "table_header_bg",
                Vec2::new(EDGE, 176.0),
                Vec2::new(table_width, 28.0),
                Vec4::new(0.028, 0.035, 0.045, 0.86),
            ),
            self.label(
                "col_name",
                "SERVER NAME",
                Vec2::new(EDGE + 12.0, 180.0),
                Vec2::new(name_w - 20.0, 20.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "col_map",
                "MAP",
                Vec2::new(map_x, 180.0),
                Vec2::new(map_w - 8.0, 20.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "col_mode",
                "MODE",
                Vec2::new(mode_x, 180.0),
                Vec2::new(mode_w - 8.0, 20.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "col_players",
                "PLAYERS",
                Vec2::new(players_x, 180.0),
                Vec2::new(players_w - 8.0, 20.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
            self.label(
                "col_ping",
                "PING",
                Vec2::new(ping_x, 180.0),
                Vec2::new(ping_w - 8.0, 20.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
        ];

        // Tabs: three views over the same table. Each is focusable — a click
        // switches the list and the underline marks the active view. The x
        // positions are thirds of the table, so on a narrow window the row
        // cannot slide under the details panel.
        let tab_step = table_width / 3.0;
        for (index, (tab, name, text)) in [
            (BrowserTab::Internet, "tab_internet", "INTERNET"),
            (BrowserTab::Favorites, "tab_favorites", "FAVORITES"),
            (BrowserTab::History, "tab_history", "HISTORY"),
        ]
        .into_iter()
        .enumerate()
        {
            items.push(
                MenuItem::new(name, MenuItemType::Label)
                    .with_text(text)
                    .with_position(Vec2::new(EDGE + index as f32 * tab_step, 124.0))
                    .with_size(Vec2::new((tab_step - 16.0).max(40.0), 28.0))
                    .with_text_size(14.0)
                    .with_text_color(if self.browser_tab == tab {
                        TEXT
                    } else {
                        TEXT_DIM
                    })
                    .with_selected_text_color(ACCENT_HOVER)
                    .with_font(FONT_HEADING)
                    .with_text_align(MenuTextAlign::Left)
                    .with_colors(Vec4::ZERO, Vec4::ZERO, Vec4::ZERO)
                    .with_focusable(true),
            );
        }
        let active_tab = match self.browser_tab {
            BrowserTab::Internet => 0,
            BrowserTab::Favorites => 1,
            BrowserTab::History => 2,
        };
        items.push(self.panel(
            "tab_underline",
            Vec2::new(EDGE + active_tab as f32 * tab_step, 154.0),
            Vec2::new(96.0, 3.0),
            ACCENT,
        ));

        if visible.is_empty() {
            // Each tab names its own emptiness: "no servers" is only the
            // Internet list's complaint, and the other two must not read
            // like a failed refresh.
            let (line, hint) = match self.browser_tab {
                BrowserTab::Internet => (
                    "NO SERVERS CONFIGURED",
                    "SET RFS_SERVER OR START THE LOCAL SERVER, THEN REFRESH.",
                ),
                BrowserTab::Favorites => (
                    "NO FAVORITE SERVERS",
                    "PIN A SERVER WITH THE BUTTON IN ITS DETAILS PANEL.",
                ),
                BrowserTab::History => (
                    "NO RECENT SESSIONS",
                    "JOIN A SERVER AND IT WILL SHOW UP HERE.",
                ),
            };
            items.push(self.label(
                "empty",
                line,
                Vec2::new(EDGE + 12.0, table_top + 12.0),
                Vec2::new(table_width - 24.0, 24.0),
                16.0,
                TEXT_MUTED,
                FONT_HEADING,
                MenuTextAlign::Left,
            ));
            items.push(self.label(
                "empty_hint",
                hint,
                Vec2::new(EDGE + 12.0, table_top + 40.0),
                Vec2::new(table_width - 24.0, 18.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
        } else {
            for (position, &index) in visible.iter().enumerate().skip(scroll).take(rows) {
                // The position names the row (`server_row_N` lives in the
                // tab's list); the index is where that row sits in `servers`.
                let server = &self.servers[index];
                let selected = index == self.selected_server;
                let y = table_top + position as f32 * (SERVER_ROW_HEIGHT + SERVER_ROW_GAP);
                let normal = if selected { ROW_SELECTED } else { ROW_BG };
                items.push(
                    MenuItem::new(&format!("server_row_{position}"), MenuItemType::Panel)
                        .with_text("")
                        .with_position(Vec2::new(EDGE, y))
                        .with_size(Vec2::new(table_width, SERVER_ROW_HEIGHT))
                        .with_colors(normal, ROW_FOCUS, normal)
                        .with_focusable(true),
                );
                if selected {
                    items.push(self.panel(
                        "row_accent",
                        Vec2::new(EDGE, y),
                        Vec2::new(ROW_ACCENT, SERVER_ROW_HEIGHT),
                        ACCENT,
                    ));
                } else {
                    // Keep one accent item per row even when it is invisible:
                    // a conditional item shifts every later index, and the
                    // focus index must stay valid across a selection change.
                    items.push(self.panel(
                        "row_accent",
                        Vec2::new(EDGE, y),
                        Vec2::new(ROW_ACCENT, SERVER_ROW_HEIGHT),
                        Vec4::ZERO,
                    ));
                }
                let text_color = if selected { TEXT } else { TEXT_MUTED };
                let name = fit_text(&server.name, 15.0, (name_w - 28.0).max(40.0));
                items.push(self.label(
                    "row_name",
                    &name,
                    Vec2::new(EDGE + 14.0, y),
                    Vec2::new((name_w - 20.0).max(40.0), SERVER_ROW_HEIGHT),
                    15.0,
                    text_color,
                    FONT_HEADING,
                    MenuTextAlign::Left,
                ));
                items.push(self.label(
                    "row_map",
                    &fit_text(&server.map, 12.0, (map_w - 12.0).max(30.0)),
                    Vec2::new(map_x, y),
                    Vec2::new((map_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                    12.0,
                    text_color,
                    FONT_REGULAR,
                    MenuTextAlign::Left,
                ));
                items.push(self.label(
                    "row_mode",
                    &fit_text(&server.mode, 12.0, (mode_w - 12.0).max(30.0)),
                    Vec2::new(mode_x, y),
                    Vec2::new((mode_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                    12.0,
                    text_color,
                    FONT_REGULAR,
                    MenuTextAlign::Left,
                ));
                items.push(self.label(
                    "row_players",
                    &server.player_label(),
                    Vec2::new(players_x, y),
                    Vec2::new((players_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                    12.0,
                    text_color,
                    FONT_REGULAR,
                    MenuTextAlign::Right,
                ));
                items.push(self.label(
                    "row_ping",
                    &server.ping_label(),
                    Vec2::new(ping_x, y),
                    Vec2::new((ping_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                    12.0,
                    text_color,
                    FONT_REGULAR,
                    MenuTextAlign::Right,
                ));
            }
            if visible.len() > rows {
                items.push(self.label(
                    "more",
                    &format!("ROWS {}-{} OF {}", scroll + 1, rows_end, visible.len()),
                    Vec2::new(EDGE + 12.0, table_top + rows as f32 * 56.0),
                    Vec2::new(table_width - 24.0, 18.0),
                    11.0,
                    TEXT_DIM,
                    FONT_REGULAR,
                    MenuTextAlign::Left,
                ));
            }
        }

        // Scrollbar: a slim thumb in the 24px gutter between the table and
        // the details panel, so the window's place in the list is readable
        // without the "ROWS" line. Both pieces are always pushed — coloured
        // to nothing when the list fits — because a conditional item would
        // shift every focus index below it.
        let track_x = table_right + 8.0;
        let track_top = table_top;
        let track_h = (rows as f32) * (SERVER_ROW_HEIGHT + SERVER_ROW_GAP) - SERVER_ROW_GAP;
        let total = visible.len().max(1);
        let scrollable = visible.len() > rows;
        items.push(self.panel(
            "scroll_track",
            Vec2::new(track_x, track_top),
            Vec2::new(3.0, track_h.max(1.0)),
            if scrollable {
                Vec4::new(1.0, 1.0, 1.0, 0.06)
            } else {
                Vec4::ZERO
            },
        ));
        let thumb_h = if scrollable {
            track_h * rows as f32 / total as f32
        } else {
            track_h
        };
        // Linear against the scroll: at the start the thumb sits on the
        // track's first pixel, at the end on its last.
        let offset = if scrollable && total > rows {
            (scroll as f32 / (total - rows) as f32) * (track_h - thumb_h)
        } else {
            0.0
        };
        items.push(self.panel(
            "scroll_thumb",
            Vec2::new(track_x, track_top + offset.max(0.0)),
            Vec2::new(3.0, thumb_h.max(1.0)),
            if scrollable { ACCENT_DIM } else { Vec4::ZERO },
        ));

        // Details panel: the selected row, enlarged. Everything below the
        // preview is driven by the same `ServerEntry`.
        items.push(self.panel(
            "details",
            Vec2::new(panel_x, panel_y),
            Vec2::new(panel_width, panel_height),
            PANEL,
        ));
        items.push(self.panel(
            "preview",
            Vec2::new(panel_x + 1.0, panel_y + 1.0),
            Vec2::new(panel_width - 2.0, 158.0),
            PANEL_DEEP,
        ));
        items.push(self.panel(
            "preview_band",
            Vec2::new(panel_x + 1.0, panel_y + 1.0),
            Vec2::new(panel_width - 2.0, 3.0),
            ACCENT_DIM,
        ));

        // The panel describes the row the player can act on: the selected one
        // when this tab shows it, the tab's first row otherwise.
        let selected = self
            .tab_shown_index()
            .and_then(|index| self.servers.get(index))
            .cloned();
        let map_name = selected
            .as_ref()
            .map(|server| server.map.to_uppercase())
            .unwrap_or_else(|| "NO SERVER SELECTED".to_string());
        let mode_name = selected
            .as_ref()
            .map(|server| server.mode.to_uppercase())
            .unwrap_or_else(|| "—".to_string());
        let server_name = selected
            .as_ref()
            .map(|server| server.name.clone())
            .unwrap_or_else(|| "NO SERVER SELECTED".to_string());
        let address = selected
            .as_ref()
            .map(|server| server.address.clone())
            .unwrap_or_else(|| "—".to_string());

        items.push(self.label(
            "preview_map",
            &fit_text(&map_name, 30.0, panel_width - 40.0),
            Vec2::new(panel_x + 20.0, panel_y + 40.0),
            Vec2::new(panel_width - 40.0, 40.0),
            30.0,
            TEXT,
            FONT_HEADING,
            MenuTextAlign::Center,
        ));
        items.push(self.label(
            "preview_mode",
            &fit_text(&mode_name, 13.0, panel_width - 40.0),
            Vec2::new(panel_x + 20.0, panel_y + 88.0),
            Vec2::new(panel_width - 40.0, 20.0),
            13.0,
            ACCENT,
            FONT_HEADING,
            MenuTextAlign::Center,
        ));
        items.push(self.label(
            "details_name",
            &fit_text(&server_name, 18.0, panel_width - 48.0),
            Vec2::new(panel_x + 24.0, panel_y + 176.0),
            Vec2::new(panel_width - 48.0, 26.0),
            18.0,
            TEXT,
            FONT_HEADING,
            MenuTextAlign::Left,
        ));
        // The pin button shares the address's line, so the panel keeps its
        // height and the join button keeps its place. It is mouse-first: the
        // Favorites tab needs a pointer action, not a key binding.
        let pin_width = 150.0;
        let address_w = (panel_width - 48.0 - pin_width - 12.0).max(70.0);
        items.push(self.label(
            "details_address",
            &fit_text(&address, 12.0, address_w),
            Vec2::new(panel_x + 24.0, panel_y + 204.0),
            Vec2::new(address_w, 18.0),
            12.0,
            TEXT_MUTED,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ));
        items.push(
            self.dark_button(
                "favorite",
                if self.shown_is_favorite() {
                    "UNPIN FAVORITE"
                } else {
                    "PIN FAVORITE"
                },
                Vec2::new(panel_x + panel_width - 24.0 - pin_width, panel_y + 204.0),
                Vec2::new(pin_width, 26.0),
            )
            .with_text_size(12.0)
            .with_enabled(selected.is_some()),
        );
        items.push(self.panel(
            "details_rule",
            Vec2::new(panel_x + 24.0, panel_y + 232.0),
            Vec2::new(panel_width - 48.0, 1.0),
            LINE,
        ));

        let row_y = panel_y + 248.0;
        let row_step = 24.0;
        for (index, (label, value)) in [
            ("MAP", map_name.clone()),
            ("MODE", mode_name.clone()),
            (
                "PLAYERS",
                selected
                    .as_ref()
                    .map(ServerEntry::player_label)
                    .unwrap_or_else(|| "—".to_string()),
            ),
            (
                "PING",
                selected
                    .as_ref()
                    .map(ServerEntry::ping_label)
                    .unwrap_or_else(|| "—".to_string()),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let y = row_y + index as f32 * row_step;
            items.push(self.label(
                "details_key",
                label,
                Vec2::new(panel_x + 24.0, y),
                Vec2::new(120.0, 18.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
            items.push(self.label(
                "details_value",
                &fit_text(&value, 12.0, panel_width - 48.0 - 130.0),
                Vec2::new(panel_x + 154.0, y),
                Vec2::new(panel_width - 48.0 - 130.0, 18.0),
                12.0,
                TEXT,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ));
        }

        let join_y = panel_y + panel_height - 24.0 - 46.0;
        // Dark ink reads on the accent fill; the disabled join keeps the
        // normal light label because its background falls back to the dark
        // disabled colour. "Nothing to join" is this tab's list being empty,
        // not the configuration: a pin-less Favorites tab joins nothing too.
        let joinable = selected.is_some();
        let join_ink = if joinable { TEXT_ON_ACCENT } else { TEXT };
        items.push(
            self.button(
                "join",
                "JOIN SERVER",
                Vec2::new(panel_x + 24.0, join_y),
                Vec2::new(panel_width - 48.0, 46.0),
                ACCENT,
                ACCENT_HOVER,
                15.0,
            )
            .with_text_color(join_ink)
            .with_selected_text_color(join_ink)
            .with_enabled(joinable),
        );

        // Bottom bar: the browser's secondary actions live at the left edge,
        // the way the reference keeps Back out of the detail panel.
        let bottom_y = h - EDGE - 40.0;
        items.push(self.dark_button(
            "back",
            "BACK",
            Vec2::new(EDGE, bottom_y),
            Vec2::new(150.0, 40.0),
        ));
        items.push(self.dark_button(
            "refresh",
            "REFRESH",
            Vec2::new(EDGE + 166.0, bottom_y),
            Vec2::new(150.0, 40.0),
        ));
        items.push(self.label(
            "server_count",
            &format!(
                "{} SERVER{}",
                visible.len(),
                if visible.len() == 1 { "" } else { "S" }
            ),
            Vec2::new(EDGE + 332.0, bottom_y + 12.0),
            Vec2::new(200.0, 16.0),
            11.0,
            TEXT_DIM,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ));
        // The key hint only has room when the details panel stops short of
        // the bottom bar; on a short window the panel wins over a hint line.
        if panel_y + panel_height < h - EDGE - 24.0 {
            items.push(self.label(
                "browser_hint",
                "[↑↓/WHEEL] SELECT    [ENTER] JOIN    [ESC] BACK",
                Vec2::new(w - EDGE - 420.0, bottom_y + 12.0),
                Vec2::new(420.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ));
        }

        items
    }

    // -------------------------------------------------------------- settings

    fn settings_items(&self) -> Vec<MenuItem> {
        let (w, h) = (self.screen_size.x, self.screen_size.y);
        let content_x = EDGE + 280.0;
        let content_y = 160.0;
        let content_w = (w - content_x - EDGE).max(360.0);
        // The panel stops short of the Back button instead of sliding under
        // it: the ceiling is the room above the button, the floor is the
        // height the panel's own controls need.
        let content_room = (h - content_y - EDGE - 44.0 - 16.0).max(0.0);
        let content_h = (h - content_y - 120.0).max(260.0).min(content_room);
        let percent = (self.wave_height * 100.0).round() as i32;
        // The value sits beside the track, not on top of it: the fill is light
        // enough that a label over it would lose contrast at high values.
        let value_w = 64.0;
        let value_gap = 16.0;
        let slider_w = (content_w - 56.0 - value_w - value_gap).max(120.0);
        let value_x = content_x + content_w - 28.0 - value_w;

        vec![
            self.panel(
                "top_rule",
                Vec2::ZERO,
                Vec2::new(w, 1.0),
                Vec4::new(1.0, 1.0, 1.0, 0.06),
            ),
            self.label(
                "title",
                "SETTINGS",
                Vec2::new(EDGE, 48.0),
                Vec2::new(420.0, 48.0),
                40.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.panel(
                "title_bar",
                Vec2::new(EDGE, 100.0),
                Vec2::new(72.0, 4.0),
                ACCENT,
            ),
            self.label(
                "logo",
                "RFS",
                Vec2::new(w - EDGE - 120.0, 52.0),
                Vec2::new(120.0, 24.0),
                20.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Right,
            ),
            // Left category rail. Only GAMEPLAY has a setting today; the
            // other entries read muted rather than opening empty panels.
            self.panel(
                "category_bar",
                Vec2::new(EDGE, 160.0),
                Vec2::new(3.0, 32.0),
                ACCENT,
            ),
            self.label(
                "category_gameplay",
                "GAMEPLAY",
                Vec2::new(EDGE + 20.0, 160.0),
                Vec2::new(220.0, 32.0),
                18.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "category_audio",
                "AUDIO",
                Vec2::new(EDGE + 20.0, 208.0),
                Vec2::new(220.0, 28.0),
                16.0,
                TEXT_DIM,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "category_controls",
                "CONTROLS",
                Vec2::new(EDGE + 20.0, 248.0),
                Vec2::new(220.0, 28.0),
                16.0,
                TEXT_DIM,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "category_video",
                "VIDEO",
                Vec2::new(EDGE + 20.0, 288.0),
                Vec2::new(220.0, 28.0),
                16.0,
                TEXT_DIM,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.panel(
                "content",
                Vec2::new(content_x, content_y),
                Vec2::new(content_w, content_h),
                PANEL,
            ),
            self.label(
                "section",
                "ENVIRONMENT",
                Vec2::new(content_x + 28.0, content_y + 24.0),
                Vec2::new(content_w - 56.0, 18.0),
                12.0,
                ACCENT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "wave_title",
                "WAVE HEIGHT",
                Vec2::new(content_x + 28.0, content_y + 56.0),
                Vec2::new(content_w - 56.0, 30.0),
                22.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "wave_hint",
                "SEA STATE",
                Vec2::new(content_x + 28.0, content_y + 88.0),
                Vec2::new(content_w - 56.0, 18.0),
                12.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.slider(
                "wave_height",
                "",
                Vec2::new(content_x + 28.0, content_y + 120.0),
                Vec2::new(slider_w, 44.0),
                self.wave_height,
                ACCENT,
            ),
            self.label(
                "wave_value",
                &format!("{percent}%"),
                Vec2::new(value_x, content_y + 120.0 + 13.0),
                Vec2::new(value_w, 18.0),
                14.0,
                TEXT,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
            self.panel(
                "content_rule",
                Vec2::new(content_x + 28.0, content_y + 190.0),
                Vec2::new(content_w - 56.0, 1.0),
                LINE,
            ),
            self.label(
                "content_note",
                "MORE ENVIRONMENT SETTINGS WILL LAND HERE.",
                Vec2::new(content_x + 28.0, content_y + 210.0),
                Vec2::new(content_w - 56.0, 18.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.dark_button(
                "back",
                "BACK",
                Vec2::new(EDGE, h - EDGE - 44.0),
                Vec2::new(180.0, 44.0),
            ),
            self.label(
                "settings_hint",
                "[←→] ADJUST    [ESC] BACK",
                Vec2::new(w - EDGE - 360.0, h - EDGE - 32.0),
                Vec2::new(360.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
        ]
    }

    // ---------------------------------------------------------------- pause

    fn pause_items(&self) -> Vec<MenuItem> {
        let (w, h) = (self.screen_size.x, self.screen_size.y);
        let nav_width = (w * 0.34).clamp(320.0, 460.0);
        // Same bargain as the main menu: four rows that fit under the title
        // and stay above the footer. The sub-line is the part that gives way
        // when the window is short.
        let nav_min = 104.0;
        let nav_max = (h - EDGE - 16.0 - 3.0 * NAV_PITCH - NAV_HEIGHT).max(nav_min);
        let nav_y = (h - 120.0 - 3.0 * NAV_PITCH - NAV_HEIGHT).clamp(nav_min, nav_max);

        let mut items = vec![
            self.panel(
                "left_shade",
                Vec2::ZERO,
                Vec2::new((w * 0.44).min(620.0), h),
                Vec4::new(0.006, 0.010, 0.015, 0.56),
            ),
            self.panel(
                "top_rule",
                Vec2::ZERO,
                Vec2::new(w, 1.0),
                Vec4::new(1.0, 1.0, 1.0, 0.06),
            ),
            self.label(
                "title",
                "PAUSED",
                Vec2::new(EDGE, 48.0),
                Vec2::new(420.0, 48.0),
                40.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.panel(
                "title_bar",
                Vec2::new(EDGE, 100.0),
                Vec2::new(72.0, 4.0),
                ACCENT,
            ),
            self.nav("resume", "RESUME", Vec2::new(EDGE, nav_y), nav_width),
            self.nav(
                "settings",
                "SETTINGS",
                Vec2::new(EDGE, nav_y + NAV_PITCH),
                nav_width,
            ),
            self.nav(
                "disconnect",
                "DISCONNECT",
                Vec2::new(EDGE, nav_y + 2.0 * NAV_PITCH),
                nav_width,
            ),
            self.nav(
                "exit",
                "EXIT TO DESKTOP",
                Vec2::new(EDGE, nav_y + 3.0 * NAV_PITCH),
                nav_width,
            ),
            self.label(
                "hint",
                "[ESC] RESUME",
                Vec2::new(EDGE, h - EDGE),
                Vec2::new(240.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
        ];

        // The sub-line only earns its place when the nav starts well below
        // the title rule; on a short window the four buttons take the room.
        if nav_y >= 164.0 {
            items.push(self.label(
                "subtitle",
                "SESSION PAUSED",
                Vec2::new(EDGE, 120.0),
                Vec2::new(320.0, 20.0),
                13.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
        }
        items
    }

    // -------------------------------------------------------------- loading

    fn loading_items(&self) -> Vec<MenuItem> {
        let (w, h) = (self.screen_size.x, self.screen_size.y);
        let bar_y = (h - EDGE - LOADING_BAR_HEIGHT).max(0.0);
        let inner_width = (w - EDGE * 2.0).max(1.0);
        let map_y = (bar_y - 128.0).max(0.0);
        let mode_y = (bar_y - 82.0).max(0.0);
        let server_y = (bar_y - 54.0).max(0.0);
        let status_y = (bar_y - 30.0).max(0.0);
        let percent = (self.progress * 100.0).round() as i32;
        let tip_y = (h * 0.56).max(EDGE + 120.0);

        vec![
            self.panel(
                "bottom_shade",
                Vec2::new(0.0, h * 0.50),
                Vec2::new(w, h * 0.50),
                Vec4::new(0.0, 0.0, 0.0, 0.30),
            ),
            self.panel(
                "top_rule",
                Vec2::ZERO,
                Vec2::new(w, 1.0),
                Vec4::new(1.0, 1.0, 1.0, 0.06),
            ),
            self.label(
                "logo",
                "RFS",
                Vec2::new(EDGE, 48.0),
                Vec2::new(300.0, 56.0),
                48.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.panel(
                "logo_bar",
                Vec2::new(EDGE, 110.0),
                Vec2::new(56.0, 4.0),
                ACCENT,
            ),
            self.label(
                "logo_tag",
                "CONNECTING",
                Vec2::new(EDGE, 124.0),
                Vec2::new(300.0, 18.0),
                12.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.button(
                "cancel",
                "CANCEL   [ESC]",
                Vec2::new(w - EDGE - 180.0, 48.0),
                Vec2::new(180.0, 40.0),
                BUTTON_DARK,
                BUTTON_DARK_HOVER,
                12.0,
            ),
            self.label(
                "map",
                &fit_text(&self.loading_map, 44.0, inner_width),
                Vec2::new(EDGE, map_y),
                Vec2::new(inner_width, 52.0),
                44.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "mode",
                &fit_text(&self.loading_mode, 15.0, inner_width),
                Vec2::new(EDGE, mode_y),
                Vec2::new(inner_width, 22.0),
                15.0,
                ACCENT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "server",
                &fit_text(&self.loading_server, 13.0, inner_width),
                Vec2::new(EDGE, server_y),
                Vec2::new(inner_width, 18.0),
                13.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "status",
                &fit_text(
                    &truncate_status_line(&self.status_line),
                    13.0,
                    inner_width - 120.0,
                ),
                Vec2::new(EDGE, status_y),
                Vec2::new((inner_width - 120.0).max(80.0), 18.0),
                13.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "percent",
                &format!("{percent}%"),
                Vec2::new(w - EDGE - 100.0, status_y),
                Vec2::new(100.0, 18.0),
                13.0,
                TEXT,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
            self.slider(
                "progress",
                "",
                Vec2::new(EDGE, bar_y),
                Vec2::new(inner_width, LOADING_BAR_HEIGHT),
                self.progress,
                ACCENT,
            )
            .with_focusable(false),
            self.panel(
                "tip_rule",
                Vec2::new(w * 0.5 - 20.0, tip_y - 18.0),
                Vec2::new(40.0, 2.0),
                ACCENT_DIM,
            ),
            self.label(
                "tip",
                &format!("TIP   {}", self.current_tip()),
                Vec2::new(EDGE, tip_y),
                Vec2::new(inner_width, 22.0),
                15.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Center,
            ),
            self.label(
                "build",
                "RFS CLIENT",
                Vec2::new(EDGE, h - EDGE),
                Vec2::new(240.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "version",
                &format!("v{}", env!("CARGO_PKG_VERSION")),
                Vec2::new(w - EDGE - 160.0, h - EDGE),
                Vec2::new(160.0, 16.0),
                11.0,
                TEXT_DIM,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ),
        ]
    }

    // ------------------------------------------------------------- failure

    fn failed_items(&self) -> Vec<MenuItem> {
        let (w, h) = (self.screen_size.x, self.screen_size.y);
        let modal_w = (w * 0.48).clamp(440.0, 640.0);
        let modal_h = 264.0;
        let modal_x = ((w - modal_w) * 0.5).max(0.0);
        let modal_y = ((h - modal_h) * 0.5).max(0.0);
        let inner_w = (modal_w - 64.0).max(120.0);
        let title = if self.failure_lost {
            "CONNECTION LOST"
        } else {
            "CONNECTION FAILED"
        };
        let hint = if self.failure_lost {
            "THE LINK TO THE SERVER WAS LOST. RETURN TO THE BROWSER TO RECONNECT."
        } else {
            "CHECK THAT THE SERVER IS RUNNING AND TRY AGAIN."
        };

        vec![
            self.panel(
                "modal",
                Vec2::new(modal_x, modal_y),
                Vec2::new(modal_w, modal_h),
                PANEL,
            ),
            self.panel(
                "modal_bar",
                Vec2::new(modal_x, modal_y),
                Vec2::new(modal_w, 4.0),
                ACCENT,
            ),
            self.label(
                "title",
                title,
                Vec2::new(modal_x + 32.0, modal_y + 32.0),
                Vec2::new(inner_w, 34.0),
                28.0,
                TEXT,
                FONT_HEADING,
                MenuTextAlign::Left,
            ),
            self.label(
                "reason",
                &fit_text(&self.failure_reason, 14.0, inner_w),
                Vec2::new(modal_x + 32.0, modal_y + 88.0),
                Vec2::new(inner_w, 24.0),
                14.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.label(
                "hint",
                &fit_text(hint, 11.0, inner_w),
                Vec2::new(modal_x + 32.0, modal_y + 140.0),
                Vec2::new(inner_w, 20.0),
                11.0,
                TEXT_MUTED,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ),
            self.button(
                "return",
                "RETURN TO SERVER BROWSER",
                Vec2::new(modal_x + 32.0, modal_y + modal_h - 32.0 - 46.0),
                Vec2::new(inner_w, 46.0),
                ACCENT,
                ACCENT_HOVER,
                14.0,
            )
            .with_text_color(TEXT_ON_ACCENT)
            .with_selected_text_color(TEXT_ON_ACCENT),
        ]
    }

    // ----------------------------------------------------------- behaviour

    fn move_focus(&mut self, delta: isize) {
        if self.screen == Screen::ServerBrowser && self.slide_server_list(delta) {
            return;
        }
        let items = self.build_items();
        let focusable: Vec<usize> = items
            .iter()
            .enumerate()
            .filter(|(_, item)| item.focusable && item.enabled)
            .map(|(index, _)| index)
            .collect();
        if focusable.is_empty() {
            return;
        }
        let position = focusable.iter().position(|&index| index == self.focus);
        let next = match position {
            Some(position) => {
                (position as isize + delta).rem_euclid(focusable.len() as isize) as usize
            }
            None => {
                if delta >= 0 {
                    0
                } else {
                    focusable.len() - 1
                }
            }
        };
        self.focus = focusable[next];
        self.sync_selection_from_focus();
    }

    /// Arrow movement across the table's own rows. The drawn window is only
    /// as tall as the space allows, so moving past its last row scrolls the
    /// list instead of letting the highlight jump down to Join: every server
    /// on the tab stays reachable. Returns `false` when the movement belongs
    /// to the normal walk — leaving the first row upwards, or falling off
    /// the last row onto the buttons below the table.
    fn slide_server_list(&mut self, delta: isize) -> bool {
        let items = self.build_items();
        let Some(name) = items.get(self.focus).map(|item| item.name.clone()) else {
            return false;
        };
        let Some(rest) = name.strip_prefix("server_row_") else {
            return false;
        };
        let Ok(position) = rest.parse::<usize>() else {
            return false;
        };
        if delta > 0 {
            if position + 1 < self.tab_len() {
                self.focus_name(&format!("server_row_{}", position + 1));
                return true;
            }
        } else if position > 0 {
            self.focus_name(&format!("server_row_{}", position - 1));
            return true;
        }
        false
    }

    fn adjust_wave(&mut self, delta: f32) -> Option<MenuCommand> {
        if self.screen != Screen::Settings {
            return None;
        }
        self.ensure_focus();
        if !self.is_wave_slider(self.focus) {
            return None;
        }
        self.wave_height = (self.wave_height + delta).clamp(0.0, 1.0);
        Some(MenuCommand::WaveHeightChanged(self.wave_height))
    }

    fn join_selected(&mut self) -> Option<MenuCommand> {
        let server = self
            .tab_shown_index()
            .map(|index| self.servers[index].clone())?;
        // History: most recent first, de-duplicated, capped. The tab reads it
        // back through the configured rows, so the address is what has to
        // survive — and a join from any tab lands here equally.
        self.history.retain(|address| *address != server.address);
        self.history.insert(0, server.address.clone());
        self.history.truncate(16);
        self.set_loading_details(&server.map, &server.mode, &server.name);
        self.open_connecting("CONTACTING SERVER...");
        Some(MenuCommand::StartGame)
    }

    fn return_from_failure(&mut self) -> Option<MenuCommand> {
        self.screen = self.connect_return;
        self.failure_reason.clear();
        self.failure_lost = false;
        self.status_line.clear();
        self.progress = 0.0;
        if self.screen == Screen::ServerBrowser {
            self.focus_selected_server();
        } else {
            self.focus_name("play");
        }
        Some(MenuCommand::Back)
    }

    fn activate(&mut self, index: usize) -> Option<MenuCommand> {
        let items = self.build_items();
        let item = items.get(index)?;
        if !item.enabled {
            return None;
        }
        if !item.focusable {
            return None;
        }
        let name = item.name.clone();

        match self.screen {
            Screen::MainMenu => match name.as_str() {
                "play" => {
                    self.open_server_browser();
                    None
                }
                "settings" => {
                    self.screen = Screen::Settings;
                    self.settings_return = Screen::MainMenu;
                    self.focus_name("wave_height");
                    Some(MenuCommand::OpenSettings)
                }
                "quit" => Some(MenuCommand::Quit),
                _ => None,
            },
            Screen::ServerBrowser => match name.as_str() {
                "join" => self.join_selected(),
                "refresh" => Some(MenuCommand::RefreshServers),
                "back" => {
                    self.screen = Screen::MainMenu;
                    self.focus_name("play");
                    Some(MenuCommand::Back)
                }
                "favorite" => {
                    self.toggle_favorite();
                    None
                }
                "tab_internet" => {
                    self.set_browser_tab(BrowserTab::Internet);
                    None
                }
                "tab_favorites" => {
                    self.set_browser_tab(BrowserTab::Favorites);
                    None
                }
                "tab_history" => {
                    self.set_browser_tab(BrowserTab::History);
                    None
                }
                _ if name.starts_with("server_row_") => self.join_selected(),
                _ => None,
            },
            Screen::Settings => match name.as_str() {
                "back" => self.back(),
                _ => None,
            },
            Screen::Paused => match name.as_str() {
                "resume" => {
                    self.screen = Screen::Playing;
                    Some(MenuCommand::Resume)
                }
                "settings" => {
                    self.screen = Screen::Settings;
                    self.settings_return = Screen::Paused;
                    self.focus_name("wave_height");
                    Some(MenuCommand::OpenSettings)
                }
                "disconnect" => {
                    self.screen = Screen::MainMenu;
                    self.settings_return = Screen::MainMenu;
                    self.focus_name("play");
                    Some(MenuCommand::QuitToMenu)
                }
                "exit" => Some(MenuCommand::Quit),
                _ => None,
            },
            Screen::Connecting => match name.as_str() {
                "cancel" => self.back(),
                _ => None,
            },
            Screen::ConnectFailed => match name.as_str() {
                "return" => self.return_from_failure(),
                _ => None,
            },
            Screen::Playing => None,
        }
    }

    fn back(&mut self) -> Option<MenuCommand> {
        match self.screen {
            Screen::Settings => {
                self.screen = self.settings_return;
                if self.screen == Screen::Paused {
                    self.focus_name("resume");
                } else {
                    self.focus_name("play");
                }
                Some(MenuCommand::Back)
            }
            Screen::Paused => {
                self.screen = Screen::Playing;
                Some(MenuCommand::Resume)
            }
            Screen::Connecting => {
                self.screen = self.connect_return;
                self.status_line.clear();
                self.progress = 0.0;
                if self.screen == Screen::ServerBrowser {
                    self.focus_selected_server();
                } else {
                    self.focus_name("play");
                }
                Some(MenuCommand::CancelConnect)
            }
            Screen::ConnectFailed => self.return_from_failure(),
            Screen::ServerBrowser => {
                self.screen = Screen::MainMenu;
                self.focus_name("play");
                Some(MenuCommand::Back)
            }
            Screen::MainMenu => Some(MenuCommand::Quit),
            Screen::Playing => None,
        }
    }
}

/// The status line is one muted row; a long reason is cut with an ellipsis
/// rather than running under the screen edge.
fn truncate_status_line(status: &str) -> String {
    const LIMIT: usize = 96;
    if status.chars().count() <= LIMIT {
        return status.to_string();
    }
    let head: String = status.chars().take(LIMIT - 3).collect();
    format!("{head}...")
}

/// Cut `text` to the widest prefix that still fits `max_width` once an
/// ellipsis is added. The menu text command has no clipping, so the model has
/// to keep server names and failure reasons inside their panels.
fn fit_text(text: &str, size: f32, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    if text_width(text, size) <= max_width {
        return text.to_string();
    }
    let ellipsis = "...";
    let ellipsis_width = text_width(ellipsis, size);
    if ellipsis_width >= max_width {
        return String::new();
    }
    let mut out = String::new();
    for ch in text.chars() {
        let mut candidate = out.clone();
        candidate.push(ch);
        if text_width(&candidate, size) + ellipsis_width > max_width {
            break;
        }
        out.push(ch);
    }
    out.push_str(ellipsis);
    out
}

fn first_focusable_in(items: &[MenuItem]) -> usize {
    items
        .iter()
        .position(|item| item.focusable && item.enabled)
        .unwrap_or(0)
}

impl Default for MenuScreen {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rhi::ui::UiCommand;

    fn compiled(screen: &MenuScreen) -> (Menu, Vec<UiCommand>) {
        let mut model = UiModel::new();
        screen.sync(&mut model);
        let menu = model.menu.expect("the screen must publish a menu");
        let mut batch = crate::render::ui::UiBatch::default();
        menu.to_commands(&mut batch);
        (menu, batch.commands)
    }

    fn item<'a>(menu: &'a Menu, name: &str) -> &'a MenuItem {
        menu.items
            .iter()
            .find(|item| item.name == name)
            .unwrap_or_else(|| {
                panic!(
                    "no item named {name}: {:?}",
                    menu.items.iter().map(|i| &i.name).collect::<Vec<_>>()
                )
            })
    }

    fn index_of(screen: &MenuScreen, name: &str) -> usize {
        let (menu, _) = compiled(screen);
        menu.items
            .iter()
            .position(|item| item.name == name)
            .unwrap_or_else(|| panic!("no item named {name}"))
    }

    fn enter_server_browser() -> MenuScreen {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![ServerEntry::new("127.0.0.1:7777")]);
        assert_eq!(screen.handle(MenuInput::Activate), None);
        assert_eq!(screen.screen(), Screen::ServerBrowser);
        screen
    }

    fn enter_loading() -> MenuScreen {
        let mut screen = enter_server_browser();
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::StartGame)
        );
        assert_eq!(screen.screen(), Screen::Connecting);
        screen
    }

    fn playing() -> MenuScreen {
        let mut screen = enter_loading();
        screen.connect_succeeded();
        assert_eq!(screen.screen(), Screen::Playing);
        screen
    }

    fn click(screen: &mut MenuScreen, name: &str) -> Option<MenuCommand> {
        let (menu, _) = compiled(screen);
        let target = item(&menu, name);
        let point = target.position + target.size * 0.5;
        screen.handle(MenuInput::PointerPressed(point))
    }

    fn named_server(name: &str) -> ServerEntry {
        ServerEntry::new("127.0.0.1:7777").with_name(name)
    }

    fn reachable_names(screen: &mut MenuScreen) -> Vec<String> {
        let (menu, _) = compiled(screen);
        let count = menu
            .items
            .iter()
            .filter(|item| item.focusable && item.enabled)
            .count();
        let mut names = Vec::new();
        for step in 0..count {
            let (menu, _) = compiled(screen);
            names.push(menu.items[menu.selected_index].name.clone());
            if step + 1 < count {
                screen.handle(MenuInput::Down);
            }
        }
        names
    }

    #[test]
    fn the_main_menu_is_a_full_screen_nav_over_the_live_scene() {
        let screen = MenuScreen::new();
        let (menu, commands) = compiled(&screen);

        assert!(menu.position.abs_diff_eq(Vec2::ZERO, 1e-4));
        assert!(menu.size.abs_diff_eq(Vec2::new(1280.0, 720.0), 1e-4));
        assert!(menu.scrim.is_none(), "the background is the wash");
        assert!(menu.title.is_empty(), "the logo item is the title");
        assert!(menu.background_color.w < 1.0, "the scene must show through");

        let play = item(&menu, "play");
        assert_eq!(play.text, "PLAY");
        assert_eq!(play.item_type, MenuItemType::Nav);
        assert_eq!(play.font.as_deref(), Some(FONT_HEADING));
        assert_eq!(play.text_size, Some(NAV_TEXT_SIZE));
        assert_eq!(item(&menu, "settings").text, "SETTINGS");
        assert_eq!(item(&menu, "quit").text, "QUIT");
        assert_eq!(menu.selected_index, index_of(&screen, "play"));

        // The nav sits in the lower-left, one pitch apart.
        assert_eq!(play.position.x, EDGE);
        let settings = item(&menu, "settings");
        assert!((settings.position.y - play.position.y - NAV_PITCH).abs() < 1e-4);

        // First command is the full-screen wash.
        match &commands[0] {
            UiCommand::Rectangle {
                x,
                y,
                width,
                height,
                ..
            } => assert_eq!((*x, *y, *width, *height), (0.0, 0.0, 1280.0, 720.0)),
            other => panic!("expected the background, got {other:?}"),
        }
    }

    #[test]
    fn play_opens_the_server_browser_not_the_connection() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![ServerEntry::new("127.0.0.1:7777")]);

        assert_eq!(screen.handle(MenuInput::Activate), None);
        assert_eq!(screen.screen(), Screen::ServerBrowser);

        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "server_row_0").text, "");
        assert!(item(&menu, "server_row_0").focusable);
        assert_eq!(menu.selected_index, index_of(&screen, "server_row_0"));
        assert_eq!(item(&menu, "join").text, "JOIN SERVER");
        assert_eq!(item(&menu, "join").text_color, Some(TEXT_ON_ACCENT));
        assert_eq!(
            item(&menu, "join").selected_text_color,
            Some(TEXT_ON_ACCENT)
        );
    }

    #[test]
    fn joining_the_selected_server_starts_the_loading_screen() {
        let mut screen = enter_server_browser();
        screen.select_server(0);

        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::StartGame)
        );
        assert_eq!(screen.screen(), Screen::Connecting);
        assert_eq!(screen.loading_name(), "OPEN SEA");
        assert_eq!(screen.loading_mode(), "NAVAL DOMINATION");
        assert_eq!(screen.loading_server(), "RFS DEDICATED SERVER");
    }

    #[test]
    fn the_server_browser_lists_every_configured_server_and_selects_with_focus() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![
            ServerEntry::new("127.0.0.1:7777")
                .with_name("HOME WATERS")
                .with_map("NORTH SEA")
                .with_mode("CONQUEST"),
            ServerEntry::new("10.0.0.5:7777")
                .with_name("FAR FLEET")
                .with_map("CORAL PASS")
                .with_mode("DOMINATION")
                .with_ping(Some(42)),
        ]);
        screen.handle(MenuInput::Activate); // Play -> browser

        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "server_row_0").item_type, MenuItemType::Panel);
        assert_eq!(item(&menu, "server_row_1").item_type, MenuItemType::Panel);
        assert_eq!(item(&menu, "details_name").text, "HOME WATERS");
        assert_eq!(item(&menu, "preview_map").text, "NORTH SEA");

        // Down moves to the second row and the details panel follows it.
        screen.handle(MenuInput::Down);
        assert_eq!(screen.selected_server_index(), 1);
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "details_name").text, "FAR FLEET");
        assert_eq!(item(&menu, "preview_map").text, "CORAL PASS");
        assert!(
            menu.items.iter().any(|item| item.text == "42 MS"),
            "the ping row must show the configured ping"
        );
    }

    #[test]
    fn clicking_a_server_row_selects_and_joins_it() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![
            ServerEntry::new("127.0.0.1:7777")
                .with_name("HOME WATERS")
                .with_map("NORTH SEA")
                .with_mode("CONQUEST"),
            ServerEntry::new("10.0.0.5:7777")
                .with_name("FAR FLEET")
                .with_map("CORAL PASS")
                .with_mode("DOMINATION"),
        ]);
        screen.handle(MenuInput::Activate); // Play -> browser
        let (menu, _) = compiled(&screen);
        let row = item(&menu, "server_row_1");
        let point = row.position + row.size * 0.5;

        assert_eq!(
            screen.handle(MenuInput::PointerPressed(point)),
            Some(MenuCommand::StartGame),
            "the row under the pointer is the row that joins"
        );
        assert_eq!(screen.selected_server_index(), 1);
        assert_eq!(screen.loading_name(), "CORAL PASS");
        assert_eq!(screen.loading_mode(), "DOMINATION");
        assert_eq!(screen.loading_server(), "FAR FLEET");
    }

    #[test]
    fn returning_to_the_browser_focus_and_selection_agree() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![
            ServerEntry::new("127.0.0.1:7777")
                .with_name("HOME WATERS")
                .with_map("NORTH SEA")
                .with_mode("CONQUEST"),
            ServerEntry::new("10.0.0.5:7777")
                .with_name("FAR FLEET")
                .with_map("CORAL PASS")
                .with_mode("DOMINATION"),
        ]);
        screen.handle(MenuInput::Activate); // Play -> browser
        screen.handle(MenuInput::Down); // select FAR FLEET
        assert_eq!(screen.selected_server_index(), 1);
        assert_eq!(
            screen.handle(MenuInput::Activate), // Join FAR FLEET
            Some(MenuCommand::StartGame)
        );

        screen.connect_failed("Could not connect: timed out");
        screen.handle(MenuInput::Activate); // Return to browser

        assert_eq!(screen.screen(), Screen::ServerBrowser);
        assert_eq!(
            screen.selected_server_index(),
            1,
            "the selected server must survive the failed attempt"
        );
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "details_name").text, "FAR FLEET");
        assert_eq!(
            menu.items[menu.selected_index].name, "server_row_1",
            "focus and the details panel must point at the same row"
        );
    }

    #[test]
    fn refresh_is_reachable_and_returns_its_command() {
        let mut screen = enter_server_browser();
        let index = index_of(&screen, "refresh");
        let (menu, _) = compiled(&screen);
        let item = &menu.items[index];
        let point = item.position + item.size * 0.5;
        assert_eq!(
            screen.handle(MenuInput::PointerPressed(point)),
            Some(MenuCommand::RefreshServers)
        );
        assert_eq!(screen.screen(), Screen::ServerBrowser);
    }

    #[test]
    fn an_empty_browser_disables_join_and_focuses_refresh() {
        let mut screen = MenuScreen::new();
        screen.handle(MenuInput::Activate); // Play -> empty browser

        let (menu, _) = compiled(&screen);
        assert!(!item(&menu, "join").enabled, "nothing to join");
        assert_eq!(
            item(&menu, "join").text_color,
            Some(TEXT),
            "the disabled join needs the light label on its dark fill"
        );
        assert_eq!(item(&menu, "empty").text, "NO SERVERS CONFIGURED");
        assert_eq!(
            menu.items[menu.selected_index].name, "refresh",
            "the first action must be usable"
        );
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::RefreshServers)
        );
    }

    #[test]
    fn back_from_the_browser_returns_to_the_main_menu() {
        let mut screen = enter_server_browser();
        assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::MainMenu);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "play");
    }

    #[test]
    fn the_loading_screen_lays_out_like_the_reference() {
        let mut screen = enter_loading();
        screen.set_loading_details("Open Sea", "Naval Domination", "Home Waters");
        screen.set_status_line("SERVER ACCEPTED — LOADING WORLD...");
        screen.set_progress(0.25);

        let (menu, commands) = compiled(&screen);
        assert_eq!(item(&menu, "map").text, "OPEN SEA");
        assert_eq!(item(&menu, "mode").text, "NAVAL DOMINATION");
        assert_eq!(item(&menu, "server").text, "Home Waters");
        assert_eq!(item(&menu, "percent").text, "25%");
        assert_eq!(item(&menu, "cancel").text, "CANCEL   [ESC]");
        assert_eq!(item(&menu, "map").text_size, Some(44.0));
        assert_eq!(item(&menu, "logo").font.as_deref(), Some(FONT_HEADING));
        assert_eq!(item(&menu, "status").font.as_deref(), Some(FONT_REGULAR));

        let bar = item(&menu, "progress");
        assert_eq!(bar.position.x, EDGE);
        assert!(
            (bar.size.x - (1280.0 - EDGE * 2.0)).abs() < 1e-4,
            "the bar spans the inner width"
        );
        assert!(
            (bar.position.y + bar.size.y - (720.0 - EDGE)).abs() < 1e-4,
            "the bar's bottom edge sits on the margin line"
        );
        let progress = commands.iter().find_map(|command| match command {
            UiCommand::ProgressBar { progress, .. } => Some(*progress),
            _ => None,
        });
        assert_eq!(progress, Some(0.25));
    }

    #[test]
    fn the_loading_screen_is_a_full_screen_takeover() {
        let screen = enter_loading();
        let (menu, commands) = compiled(&screen);

        assert!(menu.position.abs_diff_eq(Vec2::ZERO, 1e-4));
        assert!(menu.size.abs_diff_eq(Vec2::new(1280.0, 720.0), 1e-4));
        assert!(menu.scrim.is_none());
        assert!(menu.title.is_empty());
        assert!(menu.background_color.w > 0.95);
        match &commands[0] {
            UiCommand::Rectangle {
                x,
                y,
                width,
                height,
                ..
            } => assert_eq!((*x, *y, *width, *height), (0.0, 0.0, 1280.0, 720.0)),
            other => panic!("the first command must be the takeover, got {other:?}"),
        }
    }

    #[test]
    fn no_loading_tip_advertises_a_feature_that_is_not_shipped() {
        fn references_minimap(tip: &str) -> bool {
            let lower = tip.to_ascii_lowercase();
            lower.contains("minimap") || lower.contains("mini-map")
        }

        // Negative control: the guard has to reject the old tip, otherwise a
        // future reintroduction would pass simply because the check is broken.
        assert!(
            references_minimap("Use the minimap to keep track of your squadron."),
            "the negative control must be recognised as a missing-feature tip"
        );
        for tip in TIPS {
            assert!(
                !references_minimap(tip),
                "a loading tip advertises a minimap that production does not publish: {tip}"
            );
        }
    }

    #[test]
    fn the_loading_tip_rotates_over_time() {
        let mut screen = enter_loading();
        let first = screen.current_tip();
        assert_eq!(screen.tip_index(), 0);
        screen.update(TIP_SECONDS - 0.1);
        assert_eq!(screen.current_tip(), first);
        screen.update(0.2);
        assert_ne!(screen.current_tip(), first);
        assert_eq!(screen.tip_index(), 1);
    }

    #[test]
    fn the_progress_bar_follows_the_stages_and_clamps() {
        let mut screen = enter_loading();
        screen.set_progress(0.10);
        assert!((screen.progress() - 0.10).abs() < 1e-6);
        screen.set_progress(0.55);
        assert!((screen.progress() - 0.55).abs() < 1e-6);
        screen.set_progress(2.0);
        assert!((screen.progress() - 1.0).abs() < 1e-6);
        screen.set_progress(-1.0);
        assert!((screen.progress() - 0.0).abs() < 1e-6);
    }

    #[test]
    fn a_successful_connection_enters_the_game_and_hides_the_menu() {
        let mut screen = enter_loading();
        screen.connect_succeeded();

        assert_eq!(screen.screen(), Screen::Playing);
        assert!(screen.status_line().is_empty());
        assert!((screen.progress() - 1.0).abs() < 1e-6);

        let mut model = UiModel::new();
        screen.sync(&mut model);
        assert!(model.menu.is_none(), "the HUD has no menu in play");
    }

    #[test]
    fn a_world_snapshot_outside_the_attempt_does_not_start_the_game() {
        let mut screen = MenuScreen::new();
        screen.connect_succeeded();
        assert_eq!(screen.screen(), Screen::MainMenu);
    }

    #[test]
    fn cancel_on_the_loading_screen_returns_to_the_browser() {
        let mut screen = enter_loading();
        assert_eq!(
            screen.handle(MenuInput::Back),
            Some(MenuCommand::CancelConnect)
        );
        assert_eq!(screen.screen(), Screen::ServerBrowser);
        assert!(screen.status_line().is_empty());
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_0");
    }

    #[test]
    fn a_failed_attempt_opens_the_failure_dialog_and_returns_to_the_browser() {
        let mut screen = enter_loading();
        screen.connect_failed("Could not connect: no answer");

        assert_eq!(screen.screen(), Screen::ConnectFailed);
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "title").text, "CONNECTION FAILED");
        assert_eq!(item(&menu, "reason").text, "Could not connect: no answer");
        assert_eq!(
            item(&menu, "hint").text,
            "CHECK THAT THE SERVER IS RUNNING AND TRY AGAIN."
        );
        assert_eq!(menu.items[menu.selected_index].name, "return");
        assert_eq!(item(&menu, "return").text_color, Some(TEXT_ON_ACCENT));
        assert_eq!(
            item(&menu, "return").selected_text_color,
            Some(TEXT_ON_ACCENT)
        );

        assert_eq!(screen.handle(MenuInput::Activate), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::ServerBrowser);
        assert!(screen.failure_reason().is_empty());
    }

    #[test]
    fn a_lost_link_reuses_the_failure_dialog() {
        let mut screen = enter_loading();
        screen.connect_succeeded();
        screen.open_pause();
        assert_eq!(screen.screen(), Screen::Paused);

        screen.connection_lost("Connection lost: timed out");
        assert_eq!(screen.screen(), Screen::ConnectFailed);
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "title").text, "CONNECTION LOST");
        assert_eq!(
            item(&menu, "hint").text,
            "THE LINK TO THE SERVER WAS LOST. RETURN TO THE BROWSER TO RECONNECT."
        );
        assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::ServerBrowser);
    }

    #[test]
    fn the_failure_reason_is_cut_to_fit_the_modal() {
        let long = "x".repeat(200);
        let fitted = fit_text(&long, 14.0, 300.0);
        assert!(fitted.ends_with("..."));
        assert!(text_width(&fitted, 14.0) <= 300.0 + 1.0);
        assert_eq!(fit_text("short", 14.0, 300.0), "short");
    }

    #[test]
    fn escape_pauses_and_resumes() {
        let mut screen = enter_loading();
        screen.connect_succeeded();

        screen.open_pause();
        assert_eq!(screen.screen(), Screen::Paused);
        assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Resume));
        assert_eq!(screen.screen(), Screen::Playing);
    }

    #[test]
    fn settings_returns_to_the_screen_it_came_from() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![ServerEntry::new("127.0.0.1:7777")]);
        screen.handle(MenuInput::Down); // SETTINGS
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::OpenSettings)
        );
        assert_eq!(screen.screen(), Screen::Settings);
        assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::MainMenu);

        // The same Settings item is reachable from pause, and Back must go
        // back there rather than to the main menu.
        screen.handle(MenuInput::Activate); // Play -> browser
        screen.handle(MenuInput::Activate); // Join -> connecting
        screen.connect_succeeded();
        screen.open_pause();
        screen.handle(MenuInput::Down); // SETTINGS
        screen.handle(MenuInput::Activate);
        assert_eq!(screen.screen(), Screen::Settings);
        screen.handle(MenuInput::Back);
        assert_eq!(screen.screen(), Screen::Paused);
    }

    #[test]
    fn the_wave_slider_moves_in_steps_and_clamps() {
        let mut screen = MenuScreen::new();
        screen.handle(MenuInput::Down);
        screen.handle(MenuInput::Activate); // Settings
        assert_eq!(screen.focus(), index_of(&screen, "wave_height"));

        let changed = screen.handle(MenuInput::Right).expect("slider moved");
        match changed {
            MenuCommand::WaveHeightChanged(value) => {
                assert!((value - 0.55).abs() < 1e-6, "got {value}");
            }
            other => panic!("expected a wave-height command, got {other:?}"),
        }

        for _ in 0..40 {
            screen.handle(MenuInput::Right);
        }
        assert!((screen.wave_height() - 1.0).abs() < 1e-6);

        for _ in 0..40 {
            screen.handle(MenuInput::Left);
        }
        assert!(screen.wave_height().abs() < 1e-6);
    }

    #[test]
    fn the_wave_value_sits_beside_the_track() {
        let mut screen = MenuScreen::new();
        screen.handle(MenuInput::Down);
        screen.handle(MenuInput::Activate); // Settings

        let (menu, _) = compiled(&screen);
        let slider = item(&menu, "wave_height");
        let value = item(&menu, "wave_value");
        assert_eq!(value.text, "50%");
        assert!(
            slider.position.x + slider.size.x <= value.position.x,
            "the value must not sit on the fill"
        );
        assert!(
            value.position.x + value.size.x <= 1280.0 - EDGE + 1e-4,
            "the value must stay inside the content panel"
        );
        assert!(
            (value.position.y + value.size.y * 0.5 - (slider.position.y + slider.size.y * 0.5))
                .abs()
                < 1e-4,
            "the value must be vertically centred on the track"
        );
    }

    #[test]
    fn left_and_right_do_nothing_on_a_button() {
        let mut screen = MenuScreen::new();
        screen.handle(MenuInput::Down);
        screen.handle(MenuInput::Activate); // Settings
        screen.handle(MenuInput::Down); // Back
        assert_eq!(screen.handle(MenuInput::Right), None);
    }

    #[test]
    fn a_click_selects_the_button_under_the_pointer() {
        let mut screen = MenuScreen::new();
        let index = index_of(&screen, "settings");
        let (menu, _) = compiled(&screen);
        let target = &menu.items[index];
        let point = target.position + target.size * 0.5;

        assert_eq!(
            screen.handle(MenuInput::PointerPressed(point)),
            Some(MenuCommand::OpenSettings)
        );
        assert_eq!(screen.screen(), Screen::Settings);
    }

    #[test]
    fn a_click_outside_every_item_changes_nothing() {
        let mut screen = MenuScreen::new();
        assert_eq!(
            screen.handle(MenuInput::PointerPressed(Vec2::new(2.0, 2.0))),
            None
        );
        assert_eq!(screen.screen(), Screen::MainMenu);
    }

    #[test]
    fn the_full_screen_menu_rebuilds_on_resize() {
        let mut screen = MenuScreen::new();
        screen.set_screen_size(1920.0, 1080.0);
        let mut model = UiModel::new();
        screen.sync(&mut model);
        let menu = model.menu.unwrap();
        assert!(menu.size.abs_diff_eq(Vec2::new(1920.0, 1080.0), 1e-4));
        let play = menu.items.iter().find(|item| item.name == "play").unwrap();
        assert_eq!(play.position.x, EDGE, "the nav stays on the left margin");
        assert!(play.position.y > 500.0, "the nav stays near the bottom");
    }

    #[test]
    fn the_pause_menu_uses_nav_rows_and_returns_commands() {
        let mut screen = enter_loading();
        screen.connect_succeeded();
        screen.open_pause();

        let (menu, _) = compiled(&screen);
        let resume = item(&menu, "resume");
        assert_eq!(resume.item_type, MenuItemType::Nav);
        assert_eq!(resume.text, "RESUME");
        assert_eq!(menu.items[menu.selected_index].name, "resume");

        // Disconnect leaves the session; the state machine goes to the main
        // menu and asks the owner to stop the link.
        let disconnect = index_of(&screen, "disconnect");
        screen.focus = disconnect;
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::QuitToMenu)
        );
        assert_eq!(screen.screen(), Screen::MainMenu);
    }

    #[test]
    fn every_main_menu_and_settings_button_works() {
        let mut screen = MenuScreen::new();
        assert_eq!(
            click(&mut screen, "settings"),
            Some(MenuCommand::OpenSettings)
        );
        assert_eq!(screen.screen(), Screen::Settings);
        assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::MainMenu);

        assert_eq!(click(&mut screen, "play"), None);
        assert_eq!(screen.screen(), Screen::ServerBrowser);
        assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::MainMenu);

        assert_eq!(click(&mut screen, "quit"), Some(MenuCommand::Quit));
        assert_eq!(screen.screen(), Screen::MainMenu);
        assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Quit));
    }

    #[test]
    fn every_server_browser_button_works() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![named_server("HOME WATERS"), named_server("FAR FLEET")]);
        screen.handle(MenuInput::Activate); // Play -> browser

        // Hovering a row selects it without joining; the Join button then
        // uses that row, not the first one.
        let (menu, _) = compiled(&screen);
        let row = item(&menu, "server_row_1");
        let point = row.position + row.size * 0.5;
        assert_eq!(screen.handle(MenuInput::PointerMoved(point)), None);
        assert_eq!(screen.selected_server_index(), 1);
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "details_name").text, "FAR FLEET");

        assert_eq!(click(&mut screen, "join"), Some(MenuCommand::StartGame));
        assert_eq!(screen.screen(), Screen::Connecting);
        assert_eq!(screen.loading_server(), "FAR FLEET");
        assert_eq!(
            click(&mut screen, "cancel"),
            Some(MenuCommand::CancelConnect)
        );
        assert_eq!(screen.screen(), Screen::ServerBrowser);

        assert_eq!(
            click(&mut screen, "refresh"),
            Some(MenuCommand::RefreshServers)
        );
        assert_eq!(screen.screen(), Screen::ServerBrowser);
        assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::MainMenu);

        // With no configured server Join is disabled and a click on it must
        // not do anything; Refresh is the usable first action.
        let mut empty = MenuScreen::new();
        empty.handle(MenuInput::Activate); // Play -> empty browser
        assert_eq!(click(&mut empty, "join"), None);
        assert_eq!(empty.screen(), Screen::ServerBrowser);
        assert_eq!(
            empty.handle(MenuInput::Activate),
            Some(MenuCommand::RefreshServers)
        );
    }

    #[test]
    fn every_pause_button_works() {
        let mut screen = playing();
        screen.open_pause();
        assert_eq!(click(&mut screen, "resume"), Some(MenuCommand::Resume));
        assert_eq!(screen.screen(), Screen::Playing);

        screen.open_pause();
        assert_eq!(
            click(&mut screen, "settings"),
            Some(MenuCommand::OpenSettings)
        );
        assert_eq!(screen.screen(), Screen::Settings);
        assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::Paused);

        assert_eq!(
            click(&mut screen, "disconnect"),
            Some(MenuCommand::QuitToMenu)
        );
        assert_eq!(screen.screen(), Screen::MainMenu);

        let mut screen = playing();
        screen.open_pause();
        assert_eq!(click(&mut screen, "exit"), Some(MenuCommand::Quit));
    }

    #[test]
    fn every_loading_and_failure_button_works() {
        let mut screen = enter_loading();
        assert_eq!(
            click(&mut screen, "cancel"),
            Some(MenuCommand::CancelConnect)
        );
        assert_eq!(screen.screen(), Screen::ServerBrowser);

        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::StartGame)
        );
        screen.connect_failed("Could not connect: no answer");
        assert_eq!(screen.screen(), Screen::ConnectFailed);
        assert_eq!(click(&mut screen, "return"), Some(MenuCommand::Back));
        assert_eq!(screen.screen(), Screen::ServerBrowser);
    }

    #[test]
    fn clicking_the_wave_slider_sets_the_value_under_the_pointer() {
        let mut screen = MenuScreen::new();
        assert_eq!(
            click(&mut screen, "settings"),
            Some(MenuCommand::OpenSettings)
        );

        let (menu, _) = compiled(&screen);
        let slider = item(&menu, "wave_height");
        let point = Vec2::new(
            slider.position.x + slider.size.x * 0.25,
            slider.position.y + slider.size.y * 0.5,
        );
        match screen.handle(MenuInput::PointerPressed(point)) {
            Some(MenuCommand::WaveHeightChanged(value)) => {
                assert!((value - 0.25).abs() < 1e-4, "got {value}");
            }
            other => panic!("expected the slider command, got {other:?}"),
        }
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "wave_value").text, "25%");
        assert_eq!(menu.items[menu.selected_index].name, "wave_height");
        assert_eq!(
            item(&menu, "wave_height").selected_color,
            ACCENT_HOVER,
            "the focused slider must be visibly brighter"
        );

        let slider = item(&menu, "wave_height");
        let point = Vec2::new(
            slider.position.x + slider.size.x * 0.75,
            slider.position.y + slider.size.y * 0.5,
        );
        match screen.handle(MenuInput::PointerPressed(point)) {
            Some(MenuCommand::WaveHeightChanged(value)) => {
                assert!((value - 0.75).abs() < 1e-4, "got {value}");
            }
            other => panic!("expected the slider command, got {other:?}"),
        }
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "wave_value").text, "75%");
    }

    #[test]
    fn every_control_is_reachable_with_arrow_keys() {
        let mut main = MenuScreen::new();
        assert_eq!(reachable_names(&mut main), vec!["play", "settings", "quit"]);

        let mut browser = MenuScreen::new();
        browser.set_servers(vec![named_server("HOME WATERS"), named_server("FAR FLEET")]);
        browser.handle(MenuInput::Activate);
        assert_eq!(
            reachable_names(&mut browser),
            vec![
                "server_row_0",
                "server_row_1",
                "favorite",
                "join",
                "back",
                "refresh",
                "tab_internet",
                "tab_favorites",
                "tab_history",
            ]
        );

        let mut settings = MenuScreen::new();
        settings.handle(MenuInput::Down);
        settings.handle(MenuInput::Activate);
        assert_eq!(reachable_names(&mut settings), vec!["wave_height", "back"]);

        let mut paused = playing();
        paused.open_pause();
        assert_eq!(
            reachable_names(&mut paused),
            vec!["resume", "settings", "disconnect", "exit"]
        );

        let mut loading = enter_loading();
        assert_eq!(reachable_names(&mut loading), vec!["cancel"]);

        let mut failed = enter_loading();
        failed.connect_failed("no answer");
        assert_eq!(reachable_names(&mut failed), vec!["return"]);

        let mut empty = MenuScreen::new();
        empty.handle(MenuInput::Activate);
        // With no rows the walk starts on Refresh and wraps forward through
        // the tabs — they sit above the table in the item order — before it
        // reaches Back at the bottom bar.
        assert_eq!(
            reachable_names(&mut empty),
            vec![
                "refresh",
                "tab_internet",
                "tab_favorites",
                "tab_history",
                "back",
            ]
        );
    }

    #[test]
    fn a_refresh_that_drops_the_selected_row_keeps_the_nearest_server() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![
            named_server("FIRST"),
            named_server("SECOND"),
            named_server("THIRD"),
        ]);
        screen.handle(MenuInput::Activate); // Play -> browser
        screen.handle(MenuInput::Down);
        screen.handle(MenuInput::Down);
        assert_eq!(screen.selected_server_index(), 2);

        screen.set_servers(vec![named_server("FIRST"), named_server("SECOND")]);
        assert_eq!(
            screen.selected_server_index(),
            1,
            "the nearest surviving server must stay selected"
        );
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_1");
        assert_eq!(item(&menu, "details_name").text, "SECOND");
    }

    #[test]
    fn a_resize_keeps_focus_on_the_named_control() {
        let mut screen = MenuScreen::new();
        screen.set_servers(
            (0..6)
                .map(|index| named_server(&format!("SERVER {index}")))
                .collect(),
        );
        screen.handle(MenuInput::Activate); // Play -> browser
        let (menu, _) = compiled(&screen);
        screen.focus = menu
            .items
            .iter()
            .position(|item| item.name == "refresh")
            .expect("refresh must exist");

        // Shrinking the window hides most server rows, which shifts every
        // later item's index. The highlight must stay on Refresh, and Enter
        // must still run it rather than silently doing nothing.
        screen.set_screen_size(800.0, 480.0);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "refresh");
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::RefreshServers)
        );
        assert_eq!(screen.screen(), Screen::ServerBrowser);
    }

    #[test]
    fn the_status_line_helper_still_truncates_to_one_row() {
        let long = "x".repeat(120);
        let truncated = truncate_status_line(&long);
        assert_eq!(truncated.chars().count(), 96);
        assert!(truncated.ends_with("..."));
        assert_eq!(truncate_status_line("short"), "short");
    }

    // ------------------------------------------------------------- browser tabs

    /// A server with its own address: Favorites and History key on the
    /// address, so a list of identically addressed servers cannot tell them
    /// apart. `named_server` is fine for layout, this is for tab semantics.
    fn distinct_server(index: usize) -> ServerEntry {
        let address = format!("127.0.0.1:770{index}");
        ServerEntry::new(&address).with_name(format!("SERVER {index}"))
    }

    #[test]
    fn each_tab_filters_the_table_and_names_its_own_empty_state() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![distinct_server(0), distinct_server(1)]);
        screen.handle(MenuInput::Activate); // Play -> browser

        // The Internet tab shows both rows.
        let (menu, _) = compiled(&screen);
        assert!(menu.items.iter().any(|item| item.name == "server_row_1"));

        // Favorites and History start empty and must complain in their own
        // words rather than pretending the refresh failed.
        assert_eq!(click(&mut screen, "tab_favorites"), None);
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "empty").text, "NO FAVORITE SERVERS");
        assert!(
            !item(&menu, "join").enabled,
            "an empty Favorites tab has nothing to join"
        );

        assert_eq!(click(&mut screen, "tab_history"), None);
        let (menu, _) = compiled(&screen);
        assert_eq!(item(&menu, "empty").text, "NO RECENT SESSIONS");

        // Back on the Internet tab, pin the first server with the panel's
        // own button — a click, not a key: the Favorites tab must work
        // without a binding behind it.
        assert_eq!(click(&mut screen, "tab_internet"), None);
        assert_eq!(click(&mut screen, "favorite"), None);
        assert_eq!(
            item(&compiled(&screen).0, "favorite").text,
            "UNPIN FAVORITE"
        );

        // Favorites now shows exactly the pinned server.
        assert_eq!(click(&mut screen, "tab_favorites"), None);
        let (menu, _) = compiled(&screen);
        assert!(menu.items.iter().any(|item| item.name == "server_row_0"));
        assert!(
            !menu.items.iter().any(|item| item.name == "server_row_1"),
            "only the pinned server belongs on Favorites"
        );
        assert!(item(&menu, "join").enabled);
        assert_eq!(item(&menu, "server_count").text, "1 SERVER");
        // Two of two rows are drawn, so the thumb covers its whole track —
        // there is nothing to scroll.
        assert_eq!(
            item(&menu, "scroll_thumb").size.y,
            item(&menu, "scroll_track").size.y
        );
    }

    #[test]
    fn pinning_survives_a_refresh_and_unpins_with_the_same_button() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![distinct_server(0), distinct_server(1)]);
        screen.handle(MenuInput::Activate); // Play -> browser
        let address = screen.servers[0].address.clone();

        assert_eq!(click(&mut screen, "favorite"), None);
        assert_eq!(screen.favorites, vec![address.clone()]);

        // A refresh rebuilds every row; the pin is keyed by address, so it
        // must not depend on the server landing in the same slot.
        screen.set_servers(vec![distinct_server(1), distinct_server(0)]);
        assert_eq!(screen.favorites, vec![address]);

        // The pin still reads when the pinned server is looked at again —
        // it now sits at the second row.
        screen.focus_name("server_row_1");
        assert_eq!(
            item(&compiled(&screen).0, "favorite").text,
            "UNPIN FAVORITE"
        );

        // The same button takes the pin away again.
        assert_eq!(click(&mut screen, "favorite"), None);
        assert!(screen.favorites.is_empty());
        assert_eq!(item(&compiled(&screen).0, "favorite").text, "PIN FAVORITE");
    }

    #[test]
    fn history_lists_joins_most_recent_first() {
        let mut screen = MenuScreen::new();
        screen.set_servers(vec![
            distinct_server(0),
            distinct_server(1),
            distinct_server(2),
        ]);
        screen.handle(MenuInput::Activate); // Play -> browser

        // Join server 0, abandon the attempt, come back to the table and
        // join server 2 — exactly what a player bouncing between servers does.
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::StartGame)
        );
        screen.screen = Screen::ServerBrowser;
        screen.focus_name("server_row_2");
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::StartGame)
        );
        screen.screen = Screen::ServerBrowser;

        assert_eq!(
            screen.history,
            vec![
                screen.servers[2].address.clone(),
                screen.servers[0].address.clone(),
            ],
            "the newest join leads, the older one is kept behind it"
        );

        // The tab walks the recorded addresses back to rows: newest first.
        screen.focus_name("tab_history");
        assert_eq!(screen.handle(MenuInput::Activate), None);
        assert_eq!(screen.tab_entries(), vec![2, 0]);
        let (menu, _) = compiled(&screen);
        assert!(menu.items.iter().any(|item| item.name == "server_row_1"));
        assert!(!menu.items.iter().any(|item| item.name == "server_row_2"));
        assert_eq!(item(&menu, "details_name").text, "SERVER 2");
    }

    #[test]
    fn an_empty_tab_clears_the_details_and_disables_join() {
        let mut screen = MenuScreen::new();
        screen.set_screen_size(960.0, 640.0);
        screen.set_servers(vec![distinct_server(0)]);
        screen.handle(MenuInput::Activate); // Play -> browser
        assert_eq!(click(&mut screen, "tab_favorites"), None);

        let (menu, _) = compiled(&screen);
        assert!(
            !item(&menu, "join").enabled,
            "nothing is shown, nothing joins"
        );
        assert!(
            !item(&menu, "favorite").enabled,
            "there is no server to pin from an empty list"
        );
        let values: Vec<&str> = menu
            .items
            .iter()
            .filter(|item| item.name == "details_value")
            .map(|item| item.text.as_str())
            .collect();
        assert!(
            values[0].starts_with("NO SERVER"),
            "the detail rows must not keep the previous tab's server: {values:?}"
        );
        assert_eq!(
            &values[1..],
            ["—", "—", "—"],
            "players and ping have nothing to show either"
        );
    }

    #[test]
    fn the_server_list_scrolls_to_reach_every_row() {
        let mut screen = MenuScreen::new();
        screen.set_screen_size(960.0, 640.0);
        screen.set_servers((0..10).map(distinct_server).collect());
        screen.handle(MenuInput::Activate); // Play -> browser

        let rows_visible = screen.server_rows_visible();
        assert!(
            rows_visible < 10,
            "the table must actually need a scroll, got {rows_visible} rows"
        );

        // The gutter scrollbar starts at the top of its track, with a thumb
        // as tall as the share of the list the window shows (five of ten).
        let (menu, _) = compiled(&screen);
        let track = item(&menu, "scroll_track");
        let thumb = item(&menu, "scroll_thumb");
        let (track_y, track_h, thumb_y) = (track.position.y, track.size.y, thumb.position.y);
        assert_eq!(thumb_y, track_y, "no scroll yet");
        assert!(
            (thumb.size.y - track_h * rows_visible as f32 / 10.0).abs() < 1.0,
            "thumb {} should cover {rows_visible}/10 of the track {track_h}",
            thumb.size.y
        );

        // Walk down through all ten servers: the window slides with the
        // highlight, so no server is unreachable on a minimum-size window.
        for step in 1..10 {
            screen.handle(MenuInput::Down);
            let (menu, _) = compiled(&screen);
            assert_eq!(
                menu.items[menu.selected_index].name,
                format!("server_row_{step}"),
                "Down from row {} must land on row {step}",
                step - 1
            );
        }
        assert_eq!(screen.selected_server_index(), 9);
        assert_eq!(screen.server_scroll, 10 - rows_visible);

        let (menu, _) = compiled(&screen);
        assert_eq!(
            item(&menu, "more").text,
            format!("ROWS {}-10 OF 10", rows_visible + 1)
        );
        assert!(
            !menu.items.iter().any(|item| item.name == "server_row_0"),
            "scrolled-out rows must leave the list, not pile up below it"
        );

        // Up walks back the same way. Row 8 is still inside the window, so
        // the range does not move; four more steps push the highlight above
        // the window and it slides down with it.
        screen.handle(MenuInput::Up);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_8");
        assert_eq!(
            item(&menu, "more").text,
            format!("ROWS {}-10 OF 10", rows_visible + 1)
        );
        for _ in 0..4 {
            screen.handle(MenuInput::Up);
        }
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_4");
        assert_eq!(
            item(&menu, "more").text,
            format!("ROWS {}-9 OF 10", rows_visible)
        );

        // The thumb followed the window down its track.
        let thumb = item(&menu, "scroll_thumb");
        assert!(
            thumb.position.y > track_y + thumb.size.y * 0.5,
            "thumb should have moved down: {} vs track {track_y}",
            thumb.position.y
        );
        assert!(
            thumb.position.y + thumb.size.y <= track_y + track_h + 0.5,
            "thumb must stay inside its track"
        );
    }

    #[test]
    fn the_wheel_scrolls_the_table_and_keeps_join_armed() {
        let mut screen = MenuScreen::new();
        screen.set_screen_size(960.0, 640.0);
        screen.set_servers((0..10).map(distinct_server).collect());
        screen.handle(MenuInput::Activate); // Play -> browser, focus on row 0

        // One line down walks the highlight like the arrow keys.
        assert_eq!(screen.handle(MenuInput::Wheel(1.0)), None);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_1");

        // A hard flick clamps at the last row: the wheel never wraps onto
        // the buttons below the table the way the arrow keys may.
        screen.handle(MenuInput::Wheel(50.0));
        assert_eq!(screen.selected_server_index(), 9);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_9");

        // Wheel-up clamps at the first row instead of wrapping either.
        screen.handle(MenuInput::Wheel(-50.0));
        assert_eq!(screen.selected_server_index(), 0);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "server_row_0");

        // A trackpad's half lines add up rather than rounding to nothing.
        screen.handle(MenuInput::Wheel(0.5));
        assert_eq!(screen.selected_server_index(), 0);
        screen.handle(MenuInput::Wheel(0.5));
        assert_eq!(screen.selected_server_index(), 1);

        // With Join focused the wheel browses servers while Enter stays on
        // Join — and joins the row the wheel stopped on.
        screen.focus_name("join");
        assert_eq!(screen.handle(MenuInput::Wheel(1.0)), None);
        assert_eq!(screen.selected_server_index(), 2);
        let (menu, _) = compiled(&screen);
        assert_eq!(menu.items[menu.selected_index].name, "join");
        assert_eq!(
            screen.handle(MenuInput::Activate),
            Some(MenuCommand::StartGame)
        );

        // Elsewhere the wheel has nothing to scroll and changes no focus.
        let mut settings = MenuScreen::new();
        settings.handle(MenuInput::Down);
        settings.handle(MenuInput::Activate);
        let focus_before = settings.focus;
        assert_eq!(settings.handle(MenuInput::Wheel(3.0)), None);
        assert_eq!(settings.focus, focus_before);
    }

    // ------------------------------------------------------------- compact layout

    /// Every focusable control must sit inside the window: on the minimum
    /// size and on a typical desktop size, on every screen that has one.
    fn assert_fits(screen: &MenuScreen, width: f32, height: f32, what: &str) {
        let (menu, _) = compiled(screen);
        for item in menu.items.iter().filter(|item| item.focusable) {
            let right = item.position.x + item.size.x;
            let bottom = item.position.y + item.size.y;
            assert!(
                item.position.x >= -0.5 && item.position.y >= -0.5,
                "{what}: {} starts outside the window at {:?}",
                item.name,
                item.position
            );
            assert!(
                right <= width + 0.5,
                "{what}: {} right edge {right} > {width}",
                item.name
            );
            assert!(
                bottom <= height + 0.5,
                "{what}: {} bottom edge {bottom} > {height}",
                item.name
            );
        }
    }

    #[test]
    fn every_screen_fits_the_minimum_and_desktop_window() {
        for (width, height) in [(960.0, 640.0), (1600.0, 900.0)] {
            let mut main = MenuScreen::new();
            main.set_screen_size(width, height);
            assert_fits(&main, width, height, "main menu");

            let mut browser = MenuScreen::new();
            browser.set_screen_size(width, height);
            browser.set_servers((0..10).map(distinct_server).collect());
            browser.handle(MenuInput::Activate); // Play -> browser
            assert_fits(&browser, width, height, "browser with rows");
            click(&mut browser, "tab_favorites");
            assert_fits(&browser, width, height, "browser with an empty tab");

            let mut settings = MenuScreen::new();
            settings.set_screen_size(width, height);
            settings.handle(MenuInput::Down);
            settings.handle(MenuInput::Activate);
            assert_fits(&settings, width, height, "settings");

            let mut paused = playing();
            paused.set_screen_size(width, height);
            paused.open_pause();
            assert_fits(&paused, width, height, "pause");

            let mut loading = enter_loading();
            loading.set_screen_size(width, height);
            assert_fits(&loading, width, height, "connecting");

            let mut failed = enter_loading();
            failed.set_screen_size(width, height);
            failed.connect_failed("no answer");
            assert_fits(&failed, width, height, "connection failed");
        }
    }
}
