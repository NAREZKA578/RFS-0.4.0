//! The server browser: its tabs, the drawn window, scrolling, favorites and
//! the join action.

use super::super::focus::{FocusRing, RingMode};
use super::super::layout::ScrollWindow;
use super::super::style::{SERVER_ROW_GAP, SERVER_ROW_HEIGHT};
use super::{MenuCommand, MenuScreen, Screen};

/// Which list the server browser's table shows. Only the Internet list has
/// a configured source; Favorites and History are filtered views over the
/// same rows, so they show exactly the servers that are both configured and
/// marked, never a stale entry of their own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BrowserTab {
    Internet,
    Favorites,
    History,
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
    /// A connection attempt to this address failed. The row stops being
    /// presented as live in the Internet list; Refresh rebuilds it fresh.
    pub offline: bool,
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
            offline: false,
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

    pub fn with_offline(mut self, offline: bool) -> Self {
        self.offline = offline;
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
        if self.offline {
            "OFFLINE".to_string()
        } else if self.is_local() {
            "LOCAL".to_string()
        } else {
            self.ping
                .map(|ping| format!("{ping} MS"))
                .unwrap_or_else(|| "—".to_string())
        }
    }
}

impl MenuScreen {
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

    /// The address of the server the details panel describes, if this tab
    /// has one: the selected row when it belongs to this tab, the tab's
    /// first row otherwise.
    pub(crate) fn tab_shown_index(&self) -> Option<usize> {
        let visible = self.tab_entries();
        if visible.contains(&self.selected_server) {
            Some(self.selected_server)
        } else {
            visible.first().copied()
        }
    }

    /// Server indexes, in table order, that the current tab shows.
    pub(crate) fn tab_entries(&self) -> Vec<usize> {
        match self.browser_tab {
            BrowserTab::Internet => (0..self.servers.len())
                .filter(|&index| !self.servers[index].offline)
                .collect(),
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
    pub(crate) fn tab_index_at(&self, position: usize) -> Option<usize> {
        self.tab_entries().get(position).copied()
    }

    /// Translate a `servers` index to a position inside the visible list.
    pub(crate) fn tab_position_of(&self, server_index: usize) -> Option<usize> {
        self.tab_entries()
            .iter()
            .position(|&index| index == server_index)
    }

    /// Switch the table's view. The selection follows into the new list —
    /// the first row when the picked server is not part of it — so the
    /// details panel always describes a row the player can see.
    pub(crate) fn set_browser_tab(&mut self, tab: BrowserTab) {
        if self.browser_tab == tab {
            return;
        }
        self.browser_tab = tab;
        self.server_scroll = 0;
        self.wheel_accum.reset();
        if let Some(shown) = self.tab_shown_index() {
            self.selected_server = shown;
        }
    }

    /// Pin or unpin the server the details panel shows. The panel's own
    /// button calls this: a mouse action, deliberately, so the Favorites tab
    /// works without a key binding behind it.
    pub(super) fn toggle_favorite(&mut self) {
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
    pub(crate) fn shown_is_favorite(&self) -> bool {
        self.tab_shown_index()
            .map(|index| self.favorites.contains(&self.servers[index].address))
            .unwrap_or(false)
    }

    /// How many rows fit between the table header and the bottom bar.
    pub(crate) fn server_rows_visible(&self) -> usize {
        const TABLE_TOP: f32 = 212.0;
        let h = self.screen_size.y;
        (((h - 120.0 - TABLE_TOP) / (SERVER_ROW_HEIGHT + SERVER_ROW_GAP))
            .floor()
            .max(1.0)) as usize
    }

    /// The drawn server window: the tab's rows, the capacity the height
    /// allows, and the clamped offset.
    fn server_window(&self) -> ScrollWindow {
        ScrollWindow::new(
            self.server_scroll,
            self.server_rows_visible(),
            self.tab_len(),
        )
    }

    /// The scroll position, clamped so the window can never run past the
    /// end of the visible list.
    pub(crate) fn clamped_server_scroll(&self) -> usize {
        self.server_window().offset()
    }

    /// Scroll the drawn window to include the selected row. Called whenever
    /// the selection moves, so the highlighted row and the details panel
    /// always name the same server.
    pub(super) fn ensure_server_visible(&mut self) {
        let Some(shown) = self.tab_shown_index() else {
            self.server_scroll = 0;
            return;
        };
        let Some(position) = self.tab_position_of(shown) else {
            self.server_scroll = 0;
            return;
        };
        let mut window = self.server_window();
        window.ensure_visible(position);
        self.server_scroll = window.offset();
    }

    /// Replace the browser's rows. The owner calls this at start-up and when
    /// the Refresh command is applied.
    pub fn set_servers(&mut self, servers: Vec<ServerEntry>) {
        let focused = self.focused_item_name();
        let focused_row = focused
            .as_deref()
            .is_some_and(|name| name.starts_with("server_row_"));
        // The selection is an index into `servers`, but the tabs filter by
        // address: after a refresh the same server can sit at another index.
        // Follow the address, or the details panel would describe a server
        // that is no longer the highlighted one.
        let selected_address = self
            .servers
            .get(self.selected_server)
            .map(|server| server.address.clone());
        self.servers = servers;
        if let Some(address) = selected_address {
            // Only an unambiguous address moves the selection: two rows may
            // legitimately share one (the browser is built from one
            // `RFS_SERVER`), and then the old index is the better guess.
            let matches: Vec<usize> = self
                .servers
                .iter()
                .enumerate()
                .filter(|(_, server)| server.address == address)
                .map(|(index, _)| index)
                .collect();
            if let [index] = matches.as_slice() {
                self.selected_server = *index;
            }
        }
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

    /// The join attempt just failed: stop presenting the row as live.
    ///
    /// It leaves the Internet list (that tab is a directory of things that
    /// answer) but stays reachable by address in Favorites and History, where
    /// it is a record rather than a claim. Refresh rebuilds it as fresh.
    pub fn mark_selected_server_offline(&mut self) {
        if let Some(server) = self.servers.get_mut(self.selected_server) {
            server.offline = true;
        }
        if let Some(shown) = self.tab_shown_index() {
            self.selected_server = shown;
        }
        self.ensure_server_visible();
    }

    pub fn select_server(&mut self, index: usize) {
        if index < self.servers.len() {
            self.selected_server = index;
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
    pub(crate) fn focus_selected_server(&mut self) {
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

    /// Arrow movement across the table's own rows. The drawn window is only
    /// as tall as the space allows, so moving past its last row scrolls the
    /// list instead of letting the highlight jump down to Join: every server
    /// on the tab stays reachable. Returns `false` when the movement belongs
    /// to the normal walk — leaving the first row upwards, or falling off
    /// the last row onto the buttons below the table.
    pub(super) fn slide_server_list(&mut self, delta: isize) -> bool {
        let items = self.build_items();
        // The table is a ring over the whole tab, not over the rows the
        // window happens to show: moving past the last drawn row scrolls the
        // list instead of leaving it.
        let ring = FocusRing::numbered("server_row_", self.tab_len());
        let Some(name) = items.get(self.focus).map(|item| item.name.as_str()) else {
            return false;
        };
        match ring.step_within(name, "server_row_", delta, RingMode::Clamp) {
            Some(next) => {
                self.focus_name(&next);
                true
            }
            None => false,
        }
    }

    /// Scroll a list with the mouse wheel, `lines` positive toward its end.
    /// Fractional ticks (trackpad pixel deltas) accumulate instead of being
    /// rounded away; the cap keeps one huge flick from walking off the list.
    pub(super) fn wheel_scroll(&mut self, lines: f32) {
        if self.screen != Screen::ServerBrowser || !lines.is_finite() {
            return;
        }
        let mut window = self.server_window();
        let ticks = window.wheel(lines, &mut self.wheel_accum);
        for _ in 0..ticks.unsigned_abs() {
            self.wheel_tick(ticks.signum() as isize);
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
        if name.starts_with("server_row_") {
            let ring = FocusRing::numbered("server_row_", length);
            if let Some(next) = ring.step_within(&name, "server_row_", direction, RingMode::Clamp) {
                self.focus_name(&next);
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

    pub(super) fn join_selected(&mut self) -> Option<MenuCommand> {
        // The row the tab shows is the one the player is looking at: keep the
        // selection in step with it, or the owner (which reads
        // `selected_server` after the command) connects to a different server
        // than the details panel described.
        let index = self.tab_shown_index()?;
        self.selected_server = index;
        let server = self.servers[index].clone();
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
}
