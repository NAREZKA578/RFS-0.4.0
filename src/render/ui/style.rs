//! Design tokens for the menu system: one palette, one type scale, one
//! spacing scale.
//!
//! Every number here was lifted verbatim from the screens that used to spell
//! them out, so moving a screen onto [`MenuStyle`] is a rename, not a
//! redesign: the pixels are the same. A screen that needs a one-off size (the
//! 64px logo, the 44px map line) still writes that number next to the widget
//! it sizes; the scale covers the repeated roles.

use glam::Vec4;

// --------------------------------------------------------------- palette
//
// Re-exported through the screen module under these names because the
// screen tests pin them; the values are the single source of truth.

pub const ACCENT: Vec4 = Vec4::new(0.92, 0.60, 0.18, 1.0);
pub const ACCENT_DIM: Vec4 = Vec4::new(0.92, 0.60, 0.18, 0.45);
pub const ACCENT_HOVER: Vec4 = Vec4::new(1.0, 0.70, 0.28, 1.0);
pub const TEXT: Vec4 = Vec4::new(0.96, 0.97, 0.98, 1.0);
/// Label colour on a filled accent control. The accent is light enough that
/// white text loses contrast, so filled buttons use the dark ink instead.
pub const TEXT_ON_ACCENT: Vec4 = Vec4::new(0.055, 0.065, 0.080, 1.0);
pub const TEXT_MUTED: Vec4 = Vec4::new(0.64, 0.68, 0.73, 1.0);
pub const TEXT_DIM: Vec4 = Vec4::new(0.40, 0.44, 0.49, 1.0);
pub const MAIN_BG: Vec4 = Vec4::new(0.018, 0.024, 0.032, 0.55);
pub const SCREEN_BG: Vec4 = Vec4::new(0.018, 0.024, 0.032, 0.96);
pub const PAUSE_BG: Vec4 = Vec4::new(0.018, 0.024, 0.032, 0.66);
pub const LOADING_BG: Vec4 = Vec4::new(0.016, 0.021, 0.028, 0.985);
pub const FAILED_BG: Vec4 = Vec4::new(0.012, 0.016, 0.022, 0.90);
pub const PANEL: Vec4 = Vec4::new(0.052, 0.063, 0.078, 0.96);
pub const PANEL_DEEP: Vec4 = Vec4::new(0.030, 0.039, 0.050, 0.98);
pub const ROW_BG: Vec4 = Vec4::new(0.030, 0.039, 0.050, 0.86);
pub const ROW_SELECTED: Vec4 = Vec4::new(0.075, 0.098, 0.120, 1.0);
pub const ROW_FOCUS: Vec4 = Vec4::new(0.115, 0.150, 0.180, 1.0);
pub const LINE: Vec4 = Vec4::new(0.20, 0.23, 0.27, 0.75);
pub const BUTTON_DARK: Vec4 = Vec4::new(0.080, 0.095, 0.115, 1.0);
pub const BUTTON_DARK_HOVER: Vec4 = Vec4::new(0.135, 0.160, 0.190, 1.0);
pub const BUTTON_DISABLED: Vec4 = Vec4::new(0.050, 0.058, 0.068, 0.75);

/// The `Menu` model's own defaults (see `menu.rs`): kept here so the whole
/// interface reads its colours from one place.
pub const MENU_TITLE_TEXT: Vec4 = Vec4::new(1.0, 1.0, 1.0, 1.0);
pub const MENU_ITEM_TEXT: Vec4 = Vec4::new(1.0, 1.0, 1.0, 1.0);
pub const MENU_TRACK: Vec4 = Vec4::new(0.15, 0.15, 0.15, 1.0);

// ---------------------------------------------------------------- themes
//
// Two palettes, one type/spacing scale. Switching the theme must change every
// screen, so nothing outside this module may hard-code a palette colour: the
// screens take their colours from `MenuStyle`, and `MenuTheme` only chooses
// which `MenuStyle` that is. The amber one is the shipped look; the NVIDIA
// palette is the second, already present in `rhi::ui::theme`.

/// Which palette the interface speaks.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Default, serde::Serialize, serde::Deserialize,
)]
pub enum MenuTheme {
    /// The warm amber-on-near-black look the menus shipped with.
    #[default]
    Amber,
    /// The green-on-grey GeForce Experience palette.
    Nvidia,
}

impl MenuTheme {
    pub const ALL: [Self; 2] = [Self::Amber, Self::Nvidia];

    pub fn name(self) -> &'static str {
        match self {
            Self::Amber => "AMBER",
            Self::Nvidia => "NVIDIA",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Amber => Self::Nvidia,
            Self::Nvidia => Self::Amber,
        }
    }

    /// The same palette as an `rhi` theme, for the retained-element path.
    pub fn rhi_theme(self) -> super::super::super::rhi::ui::UiTheme {
        match self {
            Self::Amber => super::super::super::rhi::ui::UiTheme::amber(),
            Self::Nvidia => super::super::super::rhi::ui::UiTheme::nvidia_geforce(),
        }
    }
}

/// The interaction state a widget is drawn in.
///
/// The client's own table, next to the `rhi` one (`rhi::ui::theme::UiState`):
/// the menu model is where a row knows it is selected, so this is where the
/// state is decided; the renderer is where it becomes colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WidgetState {
    #[default]
    Normal,
    Hover,
    Pressed,
    Disabled,
    Focused,
    Selected,
}

impl WidgetState {
    /// Most specific flag wins, the same precedence `rhi::ui::theme::UiState`
    /// documents.
    pub fn of(enabled: bool, pressed: bool, hovered: bool, focused: bool, selected: bool) -> Self {
        if !enabled {
            Self::Disabled
        } else if pressed {
            Self::Pressed
        } else if focused {
            Self::Focused
        } else if selected {
            Self::Selected
        } else if hovered {
            Self::Hover
        } else {
            Self::Normal
        }
    }
}

// -------------------------------------------------------------- spacing
//
/// Horizontal/vertical margin from every screen edge.
pub const EDGE: f32 = 64.0;
/// Height of a nav row and the distance between stacked nav rows.
pub const NAV_HEIGHT: f32 = 44.0;
pub const NAV_PITCH: f32 = 56.0;
/// Nav label size. The reference's menu is type-led; this is the largest
/// body of text on the screen after the logo.
pub const NAV_TEXT_SIZE: f32 = 28.0;
/// Width of the server list's selected-row accent.
pub const ROW_ACCENT: f32 = 3.0;
/// Server rows are this tall, with a small gap between them.
pub const SERVER_ROW_HEIGHT: f32 = 52.0;
pub const SERVER_ROW_GAP: f32 = 4.0;
/// The details panel's floor: preview, name, address line, the four detail
/// rows and the join button with its padding.
pub const DETAILS_PANEL_HEIGHT: f32 = 424.0;
/// The loading screen's progress bar.
pub const LOADING_BAR_HEIGHT: f32 = 6.0;
/// How long each loading tip stays up.
pub const TIP_SECONDS: f32 = 7.0;
/// One arrow-key or click step on the wave-height slider.
pub const WAVE_STEP: f32 = 0.05;

/// The shared `Menu` layout (see `menu.rs`): title and item type, the pitch
// between stacked items, the header zone and the insets.
pub const MENU_TITLE_SIZE: f32 = 24.0;
pub const MENU_ITEM_TEXT_SIZE: f32 = 16.0;
pub const MENU_ITEM_PITCH: f32 = 48.0;
pub const MENU_HEADER_HEIGHT: f32 = 64.0;
pub const MENU_PAD: f32 = 24.0;
pub const MENU_BOX_PAD: f32 = 8.0;
pub const MENU_CHECKBOX_BOX: f32 = 20.0;
pub const MENU_CHECKBOX_FILL_INSET: f32 = 4.0;
pub const MENU_OUTLINE_THICKNESS: f32 = 2.0;
pub const MENU_NAV_BAR_WIDTH: f32 = 3.0;

/// One instance of the design tokens. Cheap to construct (all fields are
/// scalars and `Vec4`s), so screens make one per build instead of threading
/// a global.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuStyle {
    // Palette.
    pub accent: Vec4,
    pub accent_dim: Vec4,
    pub accent_hover: Vec4,
    pub text: Vec4,
    pub text_on_accent: Vec4,
    pub text_muted: Vec4,
    pub text_dim: Vec4,
    pub main_bg: Vec4,
    pub screen_bg: Vec4,
    pub pause_bg: Vec4,
    pub loading_bg: Vec4,
    pub failed_bg: Vec4,
    pub panel: Vec4,
    pub panel_deep: Vec4,
    pub row_bg: Vec4,
    pub row_selected: Vec4,
    pub row_focus: Vec4,
    pub line: Vec4,
    pub button_dark: Vec4,
    pub button_dark_hover: Vec4,
    pub button_disabled: Vec4,
    /// The generic `Menu` model's title/label ink and slider track. They live
    /// here so the model can be themed without changing what a `Menu` built
    /// with the amber default compiles to.
    pub menu_title_text: Vec4,
    pub menu_item_text: Vec4,
    pub menu_track: Vec4,

    // Type scale.
    pub title_size: f32,
    pub nav_text_size: f32,
    pub body_size: f32,
    pub small_size: f32,
    pub hint_size: f32,

    // Spacing and steps.
    pub edge: f32,
    pub nav_height: f32,
    pub nav_pitch: f32,
    pub row_accent: f32,
    pub server_row_height: f32,
    pub server_row_gap: f32,
    pub details_panel_height: f32,
    pub loading_bar_height: f32,
    pub tip_seconds: f32,
    pub wave_step: f32,
}

impl MenuStyle {
    pub const fn new() -> Self {
        Self {
            accent: ACCENT,
            accent_dim: ACCENT_DIM,
            accent_hover: ACCENT_HOVER,
            text: TEXT,
            text_on_accent: TEXT_ON_ACCENT,
            text_muted: TEXT_MUTED,
            text_dim: TEXT_DIM,
            main_bg: MAIN_BG,
            screen_bg: SCREEN_BG,
            pause_bg: PAUSE_BG,
            loading_bg: LOADING_BG,
            failed_bg: FAILED_BG,
            panel: PANEL,
            panel_deep: PANEL_DEEP,
            row_bg: ROW_BG,
            row_selected: ROW_SELECTED,
            row_focus: ROW_FOCUS,
            line: LINE,
            button_dark: BUTTON_DARK,
            button_dark_hover: BUTTON_DARK_HOVER,
            button_disabled: BUTTON_DISABLED,
            menu_title_text: MENU_TITLE_TEXT,
            menu_item_text: MENU_ITEM_TEXT,
            menu_track: MENU_TRACK,

            title_size: 40.0,
            nav_text_size: 28.0,
            body_size: 16.0,
            small_size: 13.0,
            hint_size: 11.0,

            edge: EDGE,
            nav_height: NAV_HEIGHT,
            nav_pitch: NAV_PITCH,
            row_accent: ROW_ACCENT,
            server_row_height: SERVER_ROW_HEIGHT,
            server_row_gap: SERVER_ROW_GAP,
            details_panel_height: DETAILS_PANEL_HEIGHT,
            loading_bar_height: LOADING_BAR_HEIGHT,
            tip_seconds: TIP_SECONDS,
            wave_step: WAVE_STEP,
        }
    }
}

impl Default for MenuStyle {
    fn default() -> Self {
        Self::new()
    }
}

impl MenuStyle {
    /// The palette for `theme`. Type and spacing are shared: a theme is a
    /// colour choice, not a layout one, so switching it can never move a
    /// control.
    pub fn themed(theme: MenuTheme) -> Self {
        match theme {
            MenuTheme::Amber => Self::new(),
            MenuTheme::Nvidia => Self::nvidia(),
        }
    }

    /// The NVIDIA GeForce Experience palette on the shared type scale.
    pub fn nvidia() -> Self {
        let mut style = Self::new();
        style.accent = Vec4::new(0.0, 0.85, 0.35, 1.0);
        style.accent_dim = Vec4::new(0.0, 0.85, 0.35, 0.45);
        style.accent_hover = Vec4::new(0.2, 1.0, 0.4, 1.0);
        style.text = Vec4::new(0.95, 0.95, 0.95, 1.0);
        style.text_on_accent = Vec4::new(0.08, 0.08, 0.08, 1.0);
        style.text_muted = Vec4::new(0.65, 0.65, 0.65, 1.0);
        style.text_dim = Vec4::new(0.35, 0.35, 0.35, 1.0);
        style.main_bg = Vec4::new(0.08, 0.08, 0.08, 0.55);
        style.screen_bg = Vec4::new(0.08, 0.08, 0.08, 0.96);
        style.pause_bg = Vec4::new(0.08, 0.08, 0.08, 0.66);
        style.loading_bg = Vec4::new(0.06, 0.06, 0.06, 0.985);
        style.failed_bg = Vec4::new(0.05, 0.05, 0.05, 0.9);
        style.panel = Vec4::new(0.15, 0.15, 0.15, 0.96);
        style.panel_deep = Vec4::new(0.12, 0.12, 0.12, 0.98);
        style.row_bg = Vec4::new(0.12, 0.12, 0.12, 0.86);
        style.row_selected = Vec4::new(0.18, 0.18, 0.18, 1.0);
        style.row_focus = Vec4::new(0.22, 0.22, 0.22, 1.0);
        style.line = Vec4::new(0.25, 0.25, 0.25, 0.75);
        style.button_dark = Vec4::new(0.15, 0.15, 0.15, 1.0);
        style.button_dark_hover = Vec4::new(0.2, 0.2, 0.2, 1.0);
        style.button_disabled = Vec4::new(0.08, 0.08, 0.08, 0.75);
        style.menu_title_text = Vec4::new(0.95, 0.95, 0.95, 1.0);
        style.menu_item_text = Vec4::new(0.95, 0.95, 0.95, 1.0);
        style.menu_track = Vec4::new(0.15, 0.15, 0.15, 1.0);
        style
    }

    /// The fill colour of a widget in `state`.
    pub fn state_fill(&self, state: WidgetState) -> Vec4 {
        match state {
            WidgetState::Normal => self.button_dark,
            WidgetState::Hover => self.button_dark_hover,
            WidgetState::Pressed => self.accent_dim,
            WidgetState::Disabled => self.button_disabled,
            WidgetState::Focused => self.accent,
            WidgetState::Selected => self.accent,
        }
    }

    /// The ink colour of a widget in `state`.
    pub fn state_text(&self, state: WidgetState) -> Vec4 {
        match state {
            WidgetState::Normal | WidgetState::Hover => self.text,
            WidgetState::Pressed | WidgetState::Focused | WidgetState::Selected => {
                self.text_on_accent
            }
            WidgetState::Disabled => self.text_dim,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_amber_theme_is_the_shipped_default_pixel_for_pixel() {
        let themed = MenuStyle::themed(MenuTheme::Amber);
        let default = MenuStyle::new();
        assert_eq!(themed, default);
        assert_eq!(themed.accent, ACCENT);
        assert_eq!(themed.text, TEXT);
        assert_eq!(themed.menu_item_text, MENU_ITEM_TEXT);
        assert_eq!(themed.menu_track, MENU_TRACK);
    }

    #[test]
    fn the_nvidia_theme_changes_colours_but_not_layout() {
        let amber = MenuStyle::themed(MenuTheme::Amber);
        let nvidia = MenuStyle::themed(MenuTheme::Nvidia);
        assert_ne!(amber.accent, nvidia.accent);
        assert_ne!(amber.screen_bg, nvidia.screen_bg);
        assert_ne!(amber.panel, nvidia.panel);
        // Every metric is the same: a theme switch may never move a control.
        assert_eq!(amber.edge, nvidia.edge);
        assert_eq!(amber.nav_pitch, nvidia.nav_pitch);
        assert_eq!(amber.title_size, nvidia.title_size);
        assert_eq!(amber.server_row_height, nvidia.server_row_height);
    }

    #[test]
    fn the_theme_cycles_and_names_itself() {
        assert_eq!(MenuTheme::default(), MenuTheme::Amber);
        assert_eq!(MenuTheme::Amber.next(), MenuTheme::Nvidia);
        assert_eq!(MenuTheme::Nvidia.next(), MenuTheme::Amber);
        assert_eq!(MenuTheme::Amber.name(), "AMBER");
    }

    #[test]
    fn each_state_resolves_to_its_own_colour() {
        let style = MenuStyle::new();
        let fills: Vec<Vec4> = [
            WidgetState::Normal,
            WidgetState::Hover,
            WidgetState::Pressed,
            WidgetState::Disabled,
            WidgetState::Focused,
            WidgetState::Selected,
        ]
        .iter()
        .map(|state| style.state_fill(*state))
        .collect();
        // Normal/Hover/Disabled/Focused must be distinguishable; Focused and
        // Selected are deliberately the same accent.
        assert_ne!(fills[0], fills[1]);
        assert_ne!(fills[1], fills[2]);
        assert_ne!(fills[2], fills[3]);
        assert_ne!(fills[3], fills[4]);
        assert_eq!(fills[4], fills[5]);
        assert_eq!(
            style.state_text(WidgetState::Selected),
            style.text_on_accent
        );
        assert_eq!(style.state_text(WidgetState::Disabled), style.text_dim);
    }
}
