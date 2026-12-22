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

use super::focus::FocusRing;
use super::input::{GamepadInput, MenuKey, MenuModifiers};
use super::layout::WheelAccumulator;
pub use super::locale::Locale;
pub use super::menu::MenuTextAlign;
use super::menu::{Menu, MenuItem, MenuType};
use super::model::UiModel;
use super::text_edit::TextEditor;
use crate::audio::Mixer;

// The split into submodules keeps every item at its original path: the
// declarations below re-export what used to live in this one file, so
// `screen::Foo` and `crate::render::ui::screen::Foo` keep resolving.
mod browser;
mod chat;
mod input;
mod loading;
mod settings;
mod stations;
#[cfg(test)]
mod tests;

pub(crate) use browser::BrowserTab;
pub use browser::ServerEntry;
pub(crate) use loading::truncate_status_line;
pub use settings::{SettingsCategory, SettingsSnapshot};
pub use stations::StationRow;

// The design tokens live in `style.rs`; the names the tests pin are
// re-exported here so `screen::EDGE` keeps resolving.
use super::style::MenuTheme;
pub use super::style::{
    ACCENT_HOVER, EDGE, NAV_PITCH, NAV_TEXT_SIZE, TEXT_ON_ACCENT, TIP_SECONDS, WAVE_STEP,
};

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

impl Screen {
    /// Every variant, in enum order. The fixed-length array is deliberate:
    /// adding a variant without listing it here is a compile error, and the
    /// registry test walks this list to prove each one has a spec.
    pub const ALL: [Self; 7] = [
        Self::MainMenu,
        Self::ServerBrowser,
        Self::Settings,
        Self::Paused,
        Self::Connecting,
        Self::ConnectFailed,
        Self::Playing,
    ];
}

/// One input event, already translated out of winit's vocabulary.
///
/// The first group is the original navigation vocabulary (kept because every
/// caller and test speaks it). The second is the unified stream: pointer
/// release, a physical key with its modifiers, produced text, the wheel, and a
/// gamepad. A screen matches on intent, so the same action can arrive from any
/// of them.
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
    /// The primary button was released. A press/release over the same item is
    /// the click; a drag that ends elsewhere is not.
    PointerReleased(Vec2),
    /// Scroll one or more lines with the mouse wheel. Positive runs toward
    /// the end of a list (winit's wheel-down sign flipped by the owner);
    /// sub-line amounts are accumulated by the screen rather than dropped.
    Wheel(f32),
    /// A physical key and the modifiers held with it. Printable text arrives
    /// through [`MenuInput::Text`] instead, because that is what the layout
    /// produced.
    Key {
        code: MenuKey,
        modifiers: MenuModifiers,
    },
    /// One character produced by the keyboard layout.
    Text(char),
    /// A gamepad event, already in the standard mapping.
    Gamepad(GamepadInput),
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
    /// Enter the station the picker named (its entity id).
    EnterStation(u64),
    /// A bus volume moved on the settings screen. The value lives in
    /// [`MenuScreen::mixer`]; the owner reads it there.
    GroupVolumeChanged(crate::audio::AudioGroup),
    /// The interface language changed. The screen already speaks it; the
    /// owner is told so it can persist the choice when settings do.
    LanguageChanged(Locale),
    /// The interface theme changed. Every screen reads its palette from the
    /// screen, so this is only so the owner can persist the choice.
    ThemeChanged(MenuTheme),
    /// The video tab's edge-smoothing switch: enable or disable the FXAA
    /// pass in the live graph.
    SetFxaaEnabled(bool),
    /// The video tab's bloom switch: enable or disable the bloom pass.
    SetBloomEnabled(bool),
    /// The compass's screen edge: `true` docks it to the top.
    CompassAnchorChanged(bool),
}

/// The menu state machine.
pub struct MenuScreen {
    pub(crate) screen: Screen,
    /// Where Settings returns to: the main menu or the pause menu.
    pub(crate) settings_return: Screen,
    /// Where a cancelled/failed connection returns to: the server browser.
    pub(crate) connect_return: Screen,
    /// Logical (DPI-independent) screen size. Every screen lays out in these
    /// coordinates; the command compiler multiplies by [`Self::dpi_scale`] on
    /// the way out, and pointer input divides by it on the way in.
    pub(crate) screen_size: Vec2,
    /// The presentation extent as the owner published it, in physical pixels.
    pub(crate) physical_size: Vec2,
    /// Logical-to-physical factor. 1.0 is the identity.
    pub(crate) dpi_scale: f32,
    pub(crate) wave_height: f32,
    /// The item index the highlight sits on. Static panels and labels are
    /// skipped by the focus walk, so this is not a position in the
    /// focusable-only list.
    pub(crate) focus: usize,
    /// The loading screen's read-only line: what the client is doing or why
    /// it stopped.
    pub(crate) status_line: String,
    /// The loading screen's progress, `0.0..=1.0`.
    pub(crate) progress: f32,
    /// The loading screen's big line. The reference puts the map name there;
    /// that is exactly what this is.
    pub(crate) loading_map: String,
    pub(crate) loading_mode: String,
    pub(crate) loading_server: String,
    /// The server browser's rows, and which one the details panel describes.
    pub(crate) servers: Vec<ServerEntry>,
    /// Index into `servers` (not into the visible tab list: a row the player
    /// picked stays picked when they tab away and back).
    pub(crate) selected_server: usize,
    /// The table's current view.
    pub(crate) browser_tab: BrowserTab,
    /// Addresses pinned with the details panel's button, in marking order.
    /// Addresses rather than names: renaming a server keeps its pin.
    pub(crate) favorites: Vec<String>,
    /// Addresses joined this session, most recent first. This is what the
    /// History tab filters by; capped so a long session cannot grow it.
    pub(crate) history: Vec<String>,
    /// First drawn row of the visible list, counted inside the current tab.
    /// The table scrolls by whole rows when the list outruns the space.
    pub(crate) server_scroll: usize,
    /// Wheel lines waiting for a full row: a tick the operating system split
    /// across two events still scrolls once instead of never.
    pub(crate) wheel_accum: WheelAccumulator,
    /// The failure dialog's reason.
    pub(crate) failure_reason: String,
    /// Whether the dialog is about an established link that died (`true`)
    /// rather than an attempt that never connected (`false`). The title and
    /// hint differ, because "check that the server is running" is the wrong
    /// advice after a session was already up.
    pub(crate) failure_lost: bool,
    /// Animation clock for the loading tip.
    pub(crate) elapsed: f32,
    pub(crate) tip_index: usize,
    /// The chat line being typed, when the player opened it.
    pub(crate) chat: Option<TextEditor>,
    /// Recent chat and server lines, oldest first, capped.
    pub(crate) chat_log: Vec<String>,
    /// Scroll window over the chat log. Pinned to the newest line whenever a
    /// line arrives, so the default view is the tail it always was; the wheel
    /// walks back through older lines while the chat is open.
    pub(crate) chat_scroll: super::scroll::ScrollView,
    /// Rows the station picker shows, published by the game.
    pub(crate) station_rows: Vec<StationRow>,
    /// The highlighted row while the picker is open.
    pub(crate) picker: Option<usize>,
    /// The audio bus table the settings screen edits. The sound engine reads
    /// it; the screen never touches the engine itself.
    pub(crate) mixer: Mixer,
    /// The settings panel shown by the rail.
    pub(crate) settings_category: SettingsCategory,
    /// The video tab's switches, applied to the live graph by the owner.
    pub(crate) fxaa_enabled: bool,
    pub(crate) bloom_enabled: bool,
    /// Whether the HUD compass docks to the top edge instead of the bottom.
    pub(crate) compass_top: bool,
    /// The interface language, applied to every published menu text.
    pub(crate) locale: Locale,
    /// The interface palette, applied to every published menu.
    pub(crate) theme: MenuTheme,
    /// Hover/press fade for the item under the pointer, keyed by item name.
    pub(crate) hover: super::anim::Animations,
    /// The item a pointer press landed on, waiting for its release.
    pub(crate) pressed_item: Option<usize>,
    /// The press already produced its command, so the release must not fire
    /// it a second time (the legacy press-to-click path and the new
    /// press-then-release path both exist).
    pub(crate) press_activated: bool,
    /// Any press arrived since the last release, even one that hit nothing.
    /// A release with no press at all is a completed click from an owner that
    /// sends only that; a release after a miss must not be.
    pub(crate) press_seen: bool,
    /// The item the pointer is over, for hover styling.
    pub(crate) hovered_item: Option<usize>,
}

impl MenuScreen {
    pub fn new() -> Self {
        let mut screen = Self {
            screen: Screen::MainMenu,
            settings_return: Screen::MainMenu,
            connect_return: Screen::ServerBrowser,
            // Replaced by the presentation extent before the first frame.
            screen_size: Vec2::new(1280.0, 720.0),
            physical_size: Vec2::new(1280.0, 720.0),
            dpi_scale: 1.0,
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
            wheel_accum: WheelAccumulator::default(),
            failure_reason: String::new(),
            failure_lost: false,
            elapsed: 0.0,
            tip_index: 0,
            chat: None,
            chat_log: Vec::new(),
            chat_scroll: super::scroll::ScrollView::default(),
            station_rows: Vec::new(),
            picker: None,
            mixer: Mixer::new(),
            settings_category: SettingsCategory::Gameplay,
            fxaa_enabled: true,
            bloom_enabled: true,
            compass_top: false,
            locale: Locale::English,
            theme: MenuTheme::Amber,
            hover: super::anim::Animations::new(0.12),
            pressed_item: None,
            press_activated: false,
            press_seen: false,
            hovered_item: None,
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

    /// Logical-to-physical factor.
    pub fn dpi_scale(&self) -> f32 {
        self.dpi_scale
    }

    /// The presentation extent in physical pixels.
    pub fn physical_size(&self) -> Vec2 {
        self.physical_size
    }

    /// Set the logical-to-physical factor. Layout stays in logical
    /// coordinates; text is rasterised at the physical size and pointer input
    /// is divided by this on the way in.
    pub fn set_dpi_scale(&mut self, scale: f32) {
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let scale = scale.clamp(0.5, 4.0);
        if scale == self.dpi_scale {
            return;
        }
        let focused = self.focused_item_name();
        self.dpi_scale = scale;
        self.screen_size = self.physical_size / self.dpi_scale;
        if let Some(name) = focused {
            self.focus_name(&name);
        } else {
            self.ensure_focus();
        }
    }

    /// The focused item's index in the current screen's item list.
    pub fn focus(&self) -> usize {
        self.focus
    }

    pub fn set_screen_size(&mut self, width: f32, height: f32) {
        let focused = self.focused_item_name();
        self.physical_size = Vec2::new(width.max(1.0), height.max(1.0));
        self.screen_size = self.physical_size / self.dpi_scale;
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

    // ---------------------------------------------------------- publication

    /// Publish this screen's menu into the UI model.
    ///
    /// The menu is rebuilt rather than mutated: item positions depend on the
    /// current extent, and the model is the batch the pass compiles. On
    /// `Playing` the menu is removed entirely.
    pub fn sync(&self, model: &mut UiModel) {
        if self.screen == Screen::Playing {
            // In play the menu is gone, except for the chat overlay: the
            // input line while it is open and the recent lines while any are
            // remembered.
            model.menu = if self.picker.is_some() {
                Some(self.publish(self.picker_menu()))
            } else if self.chat.is_some() || !self.chat_log.is_empty() {
                Some(self.publish(self.chat_menu(self.chat.as_ref().map(TextEditor::text))))
            } else {
                None
            };
            return;
        }

        let items = self.localized(self.build_items());
        let mut menu = Menu::new(self.menu_type());
        menu.title.clear();
        menu.position = Vec2::ZERO;
        menu.size = self.target_size();
        menu.background_color = self.background_color();
        menu.set_scrim(None);
        menu.selected_index = self.effective_focus(&items);
        menu.items = items;
        model.menu = Some(self.publish(menu));
    }

    /// The presentation extent: logical layout times the DPI factor.
    fn target_size(&self) -> Vec2 {
        self.screen_size * self.dpi_scale
    }

    /// Finish a menu for publication: its palette, its physical size, and its
    /// items scaled out of logical coordinates.
    ///
    /// The layout above is DPI-independent; this is the one point where it
    /// becomes pixels, so text is rasterised at the physical size and pointer
    /// input (which is physical) divides by the same factor to meet it.
    fn publish(&self, mut menu: Menu) -> Menu {
        menu.style = self.style();
        menu.size = self.target_size();
        if (self.dpi_scale - 1.0).abs() > f32::EPSILON {
            menu.items = self.scale_items(std::mem::take(&mut menu.items));
        }
        menu
    }

    fn scale_items(&self, items: Vec<MenuItem>) -> Vec<MenuItem> {
        let scale = self.dpi_scale;
        items
            .into_iter()
            .map(|mut item| {
                item.position *= scale;
                item.size *= scale;
                if let Some(size) = item.text_size.as_mut() {
                    *size *= scale;
                }
                if let Some(pad) = item.text_pad.as_mut() {
                    *pad *= scale;
                }
                if let Some(clip) = item.clip.as_mut() {
                    for value in clip.iter_mut() {
                        *value *= scale;
                    }
                }
                item
            })
            .collect()
    }

    /// The items with every static text in the chosen language.
    ///
    /// Applied at publication, not at build time: the builders stay English
    /// (readable in the code and in the tests), and the dictionary is the one
    /// place a translation lives.
    fn localized(&self, items: Vec<MenuItem>) -> Vec<MenuItem> {
        items
            .into_iter()
            .map(|mut item| {
                item.text = super::locale::translate(self.locale, &item.text).to_string();
                item
            })
            .collect()
    }

    // -------------------------------------------------------------- layout

    pub(crate) fn menu_type(&self) -> MenuType {
        super::registry::spec(self.screen).menu_type
    }

    fn background_color(&self) -> Vec4 {
        let style = self.style();
        (super::registry::spec(self.screen).background)(&style)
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

    pub(crate) fn focus_name(&mut self, name: &str) {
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
        let ring = FocusRing::from_items(&items);
        self.focus = ring
            .position(name)
            .map(|position| ring.index_at(position))
            .unwrap_or_else(|| first_focusable_in(&items));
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

    /// The hit item and the list it was resolved against: one build serves the
    /// hit test and every question asked about the hit item afterwards.
    fn hit_items(&self, point: Vec2) -> Option<(usize, Vec<MenuItem>)> {
        let items = self.build_items();
        let index = item_at_in(&items, point)?;
        Some((index, items))
    }

    fn is_wave_slider(&self, index: usize) -> bool {
        self.build_items()
            .get(index)
            .map(|item| item.name == "wave_height")
            .unwrap_or(false)
    }

    fn sync_selection_from_focus(&mut self) {
        let items = self.build_items();
        self.sync_selection_from_items(&items);
    }

    fn sync_selection_from_items(&mut self, items: &[MenuItem]) {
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

    fn build_items(&self) -> Vec<MenuItem> {
        let mut items = (super::registry::spec(self.screen).build)(self);
        // Hover fades in over the animation clock; at rest (t = 0) nothing
        // changes, so the shipped look is the default and the animation is an
        // addition, not a restyle.
        for item in items.iter_mut() {
            let t = self.hover.get(&item.name).clamp(0.0, 1.0);
            if t <= 0.0 {
                continue;
            }
            item.hovered = true;
            if let Some(target) = item.hover_color {
                item.normal_color = item.normal_color.lerp(target, t);
            }
        }
        items
    }

    // ----------------------------------------------------------- behaviour

    fn move_focus(&mut self, delta: isize) {
        if self.screen == Screen::ServerBrowser && self.slide_server_list(delta) {
            return;
        }
        let items = self.build_items();
        let ring = FocusRing::from_items(&items);
        let position = items
            .get(self.focus)
            .and_then(|item| ring.position(&item.name));

        // The settings screen is two groups: the rail of categories and the
        // panel under the active one. The rail is its own ring (up from the
        // first entry is the last one, not the Back button), and leaving the
        // panel upwards returns to the category that owns it instead of
        // walking backwards into an unrelated tab.
        if self.screen == Screen::Settings {
            let nested = self.settings_ring();
            match nested.step(&ring, position, delta) {
                Some(super::focus::Step::Focus(name)) => {
                    self.focus_name(&name);
                    return;
                }
                Some(super::focus::Step::NextMain) => {
                    // A read-only panel has no control to enter: Down leaves
                    // the rail for the next focusable after it (the Back
                    // button), or Back would be unreachable.
                    if let Some(next) = ring.step(ring.position(&nested.owner), 1) {
                        self.focus = ring.index_at(next);
                        self.sync_selection_from_focus();
                    }
                    return;
                }
                None => {}
            }
        }

        if let Some(next) = ring.step(position, delta) {
            self.focus = ring.index_at(next);
            self.sync_selection_from_focus();
        }
    }

    fn back(&mut self) -> Option<MenuCommand> {
        (super::registry::spec(self.screen).back)(self)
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
                    self.focus_settings_control();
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
                _ if name.starts_with("category_") => {
                    let category = SettingsCategory::ALL
                        .iter()
                        .copied()
                        .find(|category| category.item_name() == name)?;
                    self.settings_category = category;
                    if let Some(control) = category.first_control() {
                        self.focus_name(control);
                    }
                    None
                }
                "fxaa_toggle" => {
                    self.fxaa_enabled = !self.fxaa_enabled;
                    Some(MenuCommand::SetFxaaEnabled(self.fxaa_enabled))
                }
                "bloom_toggle" => {
                    self.bloom_enabled = !self.bloom_enabled;
                    Some(MenuCommand::SetBloomEnabled(self.bloom_enabled))
                }
                "language" => {
                    self.locale = self.locale.next();
                    Some(MenuCommand::LanguageChanged(self.locale))
                }
                "compass_anchor" => {
                    self.compass_top = !self.compass_top;
                    Some(MenuCommand::CompassAnchorChanged(self.compass_top))
                }
                "theme" => {
                    self.theme = self.theme.next();
                    Some(MenuCommand::ThemeChanged(self.theme))
                }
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
                    self.focus_settings_control();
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
                "return" => self.back(),
                _ => None,
            },
            Screen::Playing => None,
        }
    }
}

fn first_focusable_in(items: &[MenuItem]) -> usize {
    items
        .iter()
        .position(|item| item.focusable && item.enabled)
        .unwrap_or(0)
}

/// The topmost focusable item containing `point`, respecting each item's clip.
///
/// Split out of `MenuScreen` so the clip rule is testable with hand-built items:
/// a row scrolled out of its viewport is still laid out but not visible, so it
/// must not take the click either.
fn item_at_in(items: &[MenuItem], point: Vec2) -> Option<usize> {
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
                && item.clip.is_none_or(|clip| {
                    point.x >= clip[0]
                        && point.x <= clip[0] + clip[2]
                        && point.y >= clip[1]
                        && point.y <= clip[1] + clip[3]
                })
        })
        .map(|(index, _)| index)
}

/// The audio bus a row edits, if the row is a volume slider.
fn volume_group_in(items: &[MenuItem], index: usize) -> Option<crate::audio::AudioGroup> {
    let name = items.get(index)?.name.strip_prefix("volume_")?;
    crate::audio::AudioGroup::ALL
        .iter()
        .copied()
        .find(|group| group.name() == name)
}

impl Default for MenuScreen {
    fn default() -> Self {
        Self::new()
    }
}
