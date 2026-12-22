//! UI Theme System - Nvidia GeForce Experience Style
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! This module provides a theme system styled after Nvidia GeForce Experience.
//! Features:
//! - Dark theme with green accents
//! - Modern flat design
//! - Semi-transparent panels
//! - Smooth animations
//! - Consistent styling across all UI elements

use super::UiAlignment;

/// Nvidia GeForce Experience color palette
pub mod nvidia_colors {
    /// Primary background - Deep dark gray (almost black)
    pub const BACKGROUND_PRIMARY: [f32; 4] = [0.08, 0.08, 0.08, 1.0];

    /// Secondary background - Slightly lighter dark gray
    pub const BACKGROUND_SECONDARY: [f32; 4] = [0.12, 0.12, 0.12, 1.0];

    /// Tertiary background - For elevated surfaces
    pub const BACKGROUND_TERTIARY: [f32; 4] = [0.18, 0.18, 0.18, 1.0];

    /// Panel background - Semi-transparent dark
    pub const PANEL_BACKGROUND: [f32; 4] = [0.15, 0.15, 0.15, 0.95];

    /// Nvidia Green - Primary accent color
    pub const NVIDIA_GREEN: [f32; 4] = [0.0, 0.85, 0.35, 1.0];

    /// Nvidia Green Light - Lighter accent for hover states
    pub const NVIDIA_GREEN_LIGHT: [f32; 4] = [0.2, 1.0, 0.4, 1.0];

    /// Nvidia Green Dark - Darker accent for pressed states
    pub const NVIDIA_GREEN_DARK: [f32; 4] = [0.0, 0.65, 0.25, 1.0];

    /// Text primary - Light gray for readability on dark backgrounds
    pub const TEXT_PRIMARY: [f32; 4] = [0.95, 0.95, 0.95, 1.0];

    /// Text secondary - Medium gray for secondary information
    pub const TEXT_SECONDARY: [f32; 4] = [0.65, 0.65, 0.65, 1.0];

    /// Text disabled - Dark gray for disabled elements
    pub const TEXT_DISABLED: [f32; 4] = [0.35, 0.35, 0.35, 1.0];

    /// Border color - Subtle gray for borders
    pub const BORDER: [f32; 4] = [0.25, 0.25, 0.25, 1.0];

    /// Border highlight - Nvidia green for active borders
    pub const BORDER_HIGHLIGHT: [f32; 4] = [0.0, 0.85, 0.35, 1.0];

    /// Success color - Green for positive actions
    pub const SUCCESS: [f32; 4] = [0.0, 0.85, 0.35, 1.0];

    /// Warning color - Orange for alerts
    pub const WARNING: [f32; 4] = [1.0, 0.65, 0.0, 1.0];

    /// Error color - Red for errors
    pub const ERROR: [f32; 4] = [0.95, 0.2, 0.2, 1.0];

    /// Info color - Blue for information
    pub const INFO: [f32; 4] = [0.2, 0.6, 1.0, 1.0];

    /// Overlay background - Semi-transparent black for overlays
    pub const OVERLAY: [f32; 4] = [0.0, 0.0, 0.0, 0.7];

    /// Tooltip background - Dark with high opacity
    pub const TOOLTIP_BACKGROUND: [f32; 4] = [0.2, 0.2, 0.2, 0.98];

    /// Progress bar fill - Nvidia green
    pub const PROGRESS_FILL: [f32; 4] = [0.0, 0.85, 0.35, 1.0];

    /// Progress bar background - Dark gray
    pub const PROGRESS_BACKGROUND: [f32; 4] = [0.15, 0.15, 0.15, 1.0];
}

/// The interaction state a widget is drawn in.
///
/// Ordered by precedence: a disabled control is disabled whatever else is true,
/// a pressed one is pressed even while hovered, and so on. [`UiState::of`]
/// applies that order once so the renderer and hit testing cannot disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UiState {
    #[default]
    Normal,
    Hover,
    Pressed,
    Disabled,
    Focused,
    Selected,
}

impl UiState {
    /// The state of a widget from its raw flags, most specific first.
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

/// The three colours a widget needs in one state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UiStateStyle {
    pub background: [f32; 4],
    pub foreground: [f32; 4],
    pub border: [f32; 4],
}

/// The amber palette the client's menu system shipped with: warm accent on a
/// near-black blue-grey. Kept here beside the NVIDIA one so both are selectable
/// from one place instead of one living in `render::ui` and the other in `rhi`.
pub mod amber_colors {
    pub const ACCENT: [f32; 4] = [0.92, 0.60, 0.18, 1.0];
    pub const ACCENT_DIM: [f32; 4] = [0.92, 0.60, 0.18, 0.45];
    pub const ACCENT_HOVER: [f32; 4] = [1.0, 0.70, 0.28, 1.0];
    pub const TEXT: [f32; 4] = [0.96, 0.97, 0.98, 1.0];
    pub const TEXT_ON_ACCENT: [f32; 4] = [0.055, 0.065, 0.080, 1.0];
    pub const TEXT_MUTED: [f32; 4] = [0.64, 0.68, 0.73, 1.0];
    pub const TEXT_DIM: [f32; 4] = [0.40, 0.44, 0.49, 1.0];
    pub const BACKGROUND: [f32; 4] = [0.018, 0.024, 0.032, 0.96];
    pub const PANEL: [f32; 4] = [0.052, 0.063, 0.078, 0.96];
    pub const LINE: [f32; 4] = [0.20, 0.23, 0.27, 0.75];
}

/// UI Theme
#[derive(Debug, Clone)]
pub struct UiTheme {
    /// Theme name
    pub name: String,

    /// Background colors
    pub background_primary: [f32; 4],
    pub background_secondary: [f32; 4],
    pub background_tertiary: [f32; 4],
    pub panel_background: [f32; 4],

    /// Text colors
    pub text_primary: [f32; 4],
    pub text_secondary: [f32; 4],
    pub text_disabled: [f32; 4],

    /// Accent colors
    pub accent_primary: [f32; 4],
    pub accent_secondary: [f32; 4],
    pub accent_tertiary: [f32; 4],

    /// Border colors
    pub border: [f32; 4],
    pub border_highlight: [f32; 4],

    /// Status colors
    pub success: [f32; 4],
    pub warning: [f32; 4],
    pub error: [f32; 4],
    pub info: [f32; 4],

    /// Button styles
    pub button_normal: [f32; 4],
    pub button_hover: [f32; 4],
    pub button_pressed: [f32; 4],
    pub button_disabled: [f32; 4],

    /// Input field styles
    pub input_background: [f32; 4],
    pub input_border: [f32; 4],
    pub input_text: [f32; 4],
    pub input_placeholder: [f32; 4],

    /// Scrollbar styles
    pub scrollbar_background: [f32; 4],
    pub scrollbar_thumb: [f32; 4],
    pub scrollbar_thumb_hover: [f32; 4],

    /// Progress bar styles
    pub progress_background: [f32; 4],
    pub progress_fill: [f32; 4],

    /// Checkbox and radio button styles
    pub checkbox_unchecked: [f32; 4],
    pub checkbox_checked: [f32; 4],
    pub checkbox_disabled: [f32; 4],

    /// Tooltip styles
    pub tooltip_background: [f32; 4],
    pub tooltip_text: [f32; 4],
    pub tooltip_border: [f32; 4],

    /// Panel styles
    pub panel_border: [f32; 4],
    pub panel_title: [f32; 4],

    /// Corner radius for various elements
    pub corner_radius_small: f32,
    pub corner_radius_medium: f32,
    pub corner_radius_large: f32,

    /// Border widths
    pub border_width_thin: f32,
    pub border_width_normal: f32,
    pub border_width_thick: f32,

    /// Shadows
    pub shadow_color: [f32; 4],
    pub shadow_blur: f32,
    pub shadow_offset: (f32, f32),

    /// Padding and spacing
    pub padding_small: f32,
    pub padding_medium: f32,
    pub padding_large: f32,
    pub spacing_small: f32,
    pub spacing_medium: f32,
    pub spacing_large: f32,

    /// Font sizes
    pub font_size_small: f32,
    pub font_size_medium: f32,
    pub font_size_large: f32,
    pub font_size_title: f32,

    /// Default font path
    pub default_font: Option<String>,

    /// Default text alignment
    pub default_alignment: UiAlignment,

    /// Animation settings
    pub animation_enabled: bool,
    pub animation_duration: f32,
    pub animation_easing: AnimationEasing,
}

/// Animation easing functions
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AnimationEasing {
    Linear,
    EaseInQuad,
    #[default]
    EaseOutQuad,
    EaseInOutQuad,
    EaseInCubic,
    EaseOutCubic,
    EaseInOutCubic,
    EaseInSine,
    EaseOutSine,
    EaseInOutSine,
}

impl AnimationEasing {
    /// Apply easing function to a value (0.0 to 1.0)
    pub fn apply(&self, t: f32) -> f32 {
        match self {
            AnimationEasing::Linear => t,
            AnimationEasing::EaseInQuad => t * t,
            AnimationEasing::EaseOutQuad => 1.0 - (1.0 - t) * (1.0 - t),
            AnimationEasing::EaseInOutQuad => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
                }
            }
            AnimationEasing::EaseInCubic => t * t * t,
            AnimationEasing::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
            AnimationEasing::EaseInOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    // The canonical second half: at t = 0.5 this is 0.5 and
                    // it is monotone. The old `(2t-2)^3 + 1` jumped back to 0
                    // in the middle (the /2 was lost).
                    1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
                }
            }
            AnimationEasing::EaseInSine => 1.0 - (t * std::f32::consts::PI / 2.0).cos(),
            AnimationEasing::EaseOutSine => (t * std::f32::consts::PI / 2.0).sin(),
            // Half a cosine period: symmetric around the midpoint. The old
            // formula was `sin(pi*t/2)` - EaseOutSine under another name.
            AnimationEasing::EaseInOutSine => (1.0 - (std::f32::consts::PI * t).cos()) / 2.0,
        }
    }
}

impl Default for UiTheme {
    fn default() -> Self {
        Self {
            name: "Nvidia GeForce Experience".to_string(),

            // Background colors
            background_primary: nvidia_colors::BACKGROUND_PRIMARY,
            background_secondary: nvidia_colors::BACKGROUND_SECONDARY,
            background_tertiary: nvidia_colors::BACKGROUND_TERTIARY,
            panel_background: nvidia_colors::PANEL_BACKGROUND,

            // Text colors
            text_primary: nvidia_colors::TEXT_PRIMARY,
            text_secondary: nvidia_colors::TEXT_SECONDARY,
            text_disabled: nvidia_colors::TEXT_DISABLED,

            // Accent colors (Nvidia Green)
            accent_primary: nvidia_colors::NVIDIA_GREEN,
            accent_secondary: nvidia_colors::NVIDIA_GREEN_LIGHT,
            accent_tertiary: nvidia_colors::NVIDIA_GREEN_DARK,

            // Border colors
            border: nvidia_colors::BORDER,
            border_highlight: nvidia_colors::BORDER_HIGHLIGHT,

            // Status colors
            success: nvidia_colors::SUCCESS,
            warning: nvidia_colors::WARNING,
            error: nvidia_colors::ERROR,
            info: nvidia_colors::INFO,

            // Button styles
            button_normal: [0.15, 0.15, 0.15, 1.0],
            button_hover: [0.2, 0.2, 0.2, 1.0],
            button_pressed: [0.1, 0.1, 0.1, 1.0],
            button_disabled: [0.08, 0.08, 0.08, 1.0],

            // Input field styles
            input_background: [0.12, 0.12, 0.12, 1.0],
            input_border: [0.25, 0.25, 0.25, 1.0],
            input_text: [0.95, 0.95, 0.95, 1.0],
            input_placeholder: [0.5, 0.5, 0.5, 1.0],

            // Scrollbar styles
            scrollbar_background: [0.1, 0.1, 0.1, 1.0],
            scrollbar_thumb: [0.25, 0.25, 0.25, 1.0],
            scrollbar_thumb_hover: [0.35, 0.35, 0.35, 1.0],

            // Progress bar styles
            progress_background: nvidia_colors::PROGRESS_BACKGROUND,
            progress_fill: nvidia_colors::PROGRESS_FILL,

            // Checkbox styles
            checkbox_unchecked: [0.25, 0.25, 0.25, 1.0],
            checkbox_checked: nvidia_colors::NVIDIA_GREEN,
            checkbox_disabled: [0.15, 0.15, 0.15, 1.0],

            // Tooltip styles
            tooltip_background: nvidia_colors::TOOLTIP_BACKGROUND,
            tooltip_text: [0.95, 0.95, 0.95, 1.0],
            tooltip_border: [0.4, 0.4, 0.4, 1.0],

            // Panel styles
            panel_border: [0.2, 0.2, 0.2, 1.0],
            panel_title: [0.95, 0.95, 0.95, 1.0],

            // Corner radii
            corner_radius_small: 2.0,
            corner_radius_medium: 4.0,
            corner_radius_large: 8.0,

            // Border widths
            border_width_thin: 1.0,
            border_width_normal: 2.0,
            border_width_thick: 3.0,

            // Shadows
            shadow_color: [0.0, 0.0, 0.0, 0.3],
            shadow_blur: 8.0,
            shadow_offset: (0.0, 2.0),

            // Padding and spacing
            padding_small: 4.0,
            padding_medium: 8.0,
            padding_large: 16.0,
            spacing_small: 4.0,
            spacing_medium: 8.0,
            spacing_large: 16.0,

            // Font sizes
            font_size_small: 12.0,
            font_size_medium: 14.0,
            font_size_large: 16.0,
            font_size_title: 20.0,

            // Default font
            default_font: None,

            // Default alignment
            default_alignment: UiAlignment::TopLeft,

            // Animation settings
            animation_enabled: true,
            animation_duration: 0.2,
            animation_easing: AnimationEasing::EaseOutQuad,
        }
    }
}

impl UiTheme {
    /// Create a new Nvidia GeForce Experience theme
    pub fn nvidia_geforce() -> Self {
        Self::default()
    }

    /// The client's amber palette, as a theme: the same colours the menu system
    /// has always drawn with, so switching to it changes nothing on screen.
    pub fn amber() -> Self {
        use amber_colors as c;
        Self {
            name: "Amber".to_string(),
            background_primary: [0.018, 0.024, 0.032, 1.0],
            background_secondary: [0.030, 0.039, 0.050, 1.0],
            background_tertiary: [0.052, 0.063, 0.078, 1.0],
            panel_background: c::PANEL,
            text_primary: c::TEXT,
            text_secondary: c::TEXT_MUTED,
            text_disabled: c::TEXT_DIM,
            accent_primary: c::ACCENT,
            accent_secondary: c::ACCENT_HOVER,
            accent_tertiary: c::ACCENT_DIM,
            border: c::LINE,
            border_highlight: c::ACCENT,
            button_normal: [0.080, 0.095, 0.115, 1.0],
            button_hover: [0.135, 0.160, 0.190, 1.0],
            button_pressed: [0.20, 0.24, 0.28, 1.0],
            button_disabled: [0.050, 0.058, 0.068, 0.75],
            input_background: [0.030, 0.039, 0.050, 0.98],
            input_border: c::LINE,
            input_text: c::TEXT,
            input_placeholder: c::TEXT_DIM,
            scrollbar_background: [0.030, 0.039, 0.050, 0.86],
            scrollbar_thumb: [0.20, 0.23, 0.27, 1.0],
            scrollbar_thumb_hover: c::ACCENT_DIM,
            progress_background: [0.15, 0.15, 0.15, 1.0],
            progress_fill: c::ACCENT,
            checkbox_unchecked: c::LINE,
            checkbox_checked: c::ACCENT,
            checkbox_disabled: [0.050, 0.058, 0.068, 0.75],
            tooltip_background: [0.030, 0.039, 0.050, 0.98],
            tooltip_text: c::TEXT,
            tooltip_border: c::LINE,
            panel_border: c::LINE,
            panel_title: c::TEXT,
            ..Self::default()
        }
    }

    /// The colours a widget takes in one interaction state.
    ///
    /// This is the single state table: a renderer that picks colours per
    /// element instead of asking here cannot be themed, and two of them will
    /// disagree about what "pressed" looks like.
    pub fn state_style(&self, state: UiState) -> UiStateStyle {
        match state {
            UiState::Normal => UiStateStyle {
                background: self.button_normal,
                foreground: self.text_primary,
                border: self.border,
            },
            UiState::Hover => UiStateStyle {
                background: self.button_hover,
                foreground: self.text_primary,
                border: self.accent_secondary,
            },
            UiState::Pressed => UiStateStyle {
                background: self.button_pressed,
                foreground: self.text_primary,
                border: self.accent_primary,
            },
            UiState::Disabled => UiStateStyle {
                background: self.button_disabled,
                foreground: self.text_disabled,
                border: self.background_tertiary,
            },
            UiState::Focused => UiStateStyle {
                background: self.button_normal,
                foreground: self.text_primary,
                border: self.accent_primary,
            },
            UiState::Selected => UiStateStyle {
                background: self.accent_primary,
                foreground: self.background_primary,
                border: self.accent_primary,
            },
        }
    }

    /// Create a dark theme
    pub fn dark() -> Self {
        Self {
            name: "Dark".to_string(),
            ..Self::default()
        }
    }

    /// Create a light theme (for contrast)
    pub fn light() -> Self {
        Self {
            name: "Light".to_string(),
            background_primary: [0.98, 0.98, 0.98, 1.0],
            background_secondary: [0.95, 0.95, 0.95, 1.0],
            background_tertiary: [0.90, 0.90, 0.90, 1.0],
            panel_background: [1.0, 1.0, 1.0, 0.95],
            text_primary: [0.1, 0.1, 0.1, 1.0],
            text_secondary: [0.4, 0.4, 0.4, 1.0],
            text_disabled: [0.65, 0.65, 0.65, 1.0],
            border: [0.8, 0.8, 0.8, 1.0],
            button_normal: [0.9, 0.9, 0.9, 1.0],
            button_hover: [0.85, 0.85, 0.85, 1.0],
            button_pressed: [0.8, 0.8, 0.8, 1.0],
            input_background: [1.0, 1.0, 1.0, 1.0],
            input_border: [0.7, 0.7, 0.7, 1.0],
            input_text: [0.1, 0.1, 0.1, 1.0],
            input_placeholder: [0.5, 0.5, 0.5, 1.0],
            scrollbar_background: [0.9, 0.9, 0.9, 1.0],
            scrollbar_thumb: [0.75, 0.75, 0.75, 1.0],
            tooltip_background: [1.0, 1.0, 1.0, 0.98],
            tooltip_text: [0.1, 0.1, 0.1, 1.0],
            panel_border: [0.7, 0.7, 0.7, 1.0],
            panel_title: [0.1, 0.1, 0.1, 1.0],
            shadow_color: [0.0, 0.0, 0.0, 0.1],
            ..Self::default()
        }
    }

    /// A panel or widget surface. The renderer needs one of these constantly and
    /// every call site was picking its own grey.
    pub fn surface(&self) -> [f32; 4] {
        self.panel_background
    }

    /// The one colour used to mean "this is interactive" - focus rings, the
    /// selected row, a checked box.
    ///
    /// Exists because a renderer that invents its own accent cannot be themed:
    /// change the palette and half the UI stays the old colour.
    pub fn accent(&self) -> [f32; 4] {
        self.accent_primary
    }

    /// A muted row or separator colour.
    pub fn muted(&self) -> [f32; 4] {
        self.background_tertiary
    }

    /// A handle or thumb the user can drag.
    pub fn border(&self) -> [f32; 4] {
        self.border
    }

    pub fn get_button_color(&self, state: ButtonState) -> [f32; 4] {
        match state {
            ButtonState::Normal => self.button_normal,
            ButtonState::Hover => self.button_hover,
            ButtonState::Pressed => self.button_pressed,
            ButtonState::Disabled => self.button_disabled,
            ButtonState::Focused => self.accent_primary,
        }
    }

    /// Get input field style for a given state
    pub fn get_input_style(&self, state: InputState) -> InputStyle {
        match state {
            InputState::Normal => InputStyle {
                background: self.input_background,
                border: self.input_border,
                text: self.input_text,
            },
            InputState::Focused => InputStyle {
                background: self.input_background,
                border: self.accent_primary,
                text: self.input_text,
            },
            InputState::Disabled => InputStyle {
                background: [0.1, 0.1, 0.1, 1.0],
                border: [0.2, 0.2, 0.2, 1.0],
                text: self.text_disabled,
            },
            InputState::Error => InputStyle {
                background: self.input_background,
                border: self.error,
                text: self.input_text,
            },
        }
    }

    /// Get progress bar color based on value
    pub fn get_progress_color(&self, progress: f32) -> [f32; 4] {
        if progress >= 0.75 {
            self.success
        } else if progress >= 0.5 {
            self.info
        } else if progress >= 0.25 {
            self.warning
        } else {
            self.error
        }
    }
}

/// Button state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonState {
    Normal,
    Hover,
    Pressed,
    Disabled,
    Focused,
}

/// Input field state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputState {
    Normal,
    Focused,
    Disabled,
    Error,
}

/// Input field style
#[derive(Debug, Clone)]
pub struct InputStyle {
    pub background: [f32; 4],
    pub border: [f32; 4],
    pub text: [f32; 4],
}

/// Theme manager for handling multiple themes
pub struct ThemeManager {
    /// Current theme
    current_theme: UiTheme,
    /// Available themes
    themes: std::collections::HashMap<String, UiTheme>,
}

impl ThemeManager {
    /// Create a new theme manager with default themes
    pub fn new() -> Self {
        let mut themes = std::collections::HashMap::new();

        // Add default themes
        themes.insert("nvidia".to_string(), UiTheme::nvidia_geforce());
        themes.insert("amber".to_string(), UiTheme::amber());
        themes.insert("dark".to_string(), UiTheme::dark());
        themes.insert("light".to_string(), UiTheme::light());

        Self {
            current_theme: UiTheme::nvidia_geforce(),
            themes,
        }
    }

    /// Get the current theme
    pub fn current(&self) -> &UiTheme {
        &self.current_theme
    }

    /// Get mutable current theme
    pub fn current_mut(&mut self) -> &mut UiTheme {
        &mut self.current_theme
    }

    /// Set the current theme by name
    pub fn set_theme(&mut self, name: &str) -> Option<()> {
        if let Some(theme) = self.themes.get(name) {
            self.current_theme = theme.clone();
            Some(())
        } else {
            None
        }
    }

    /// Add a new theme
    pub fn add_theme(&mut self, name: String, theme: UiTheme) {
        self.themes.insert(name, theme);
    }

    /// Remove a theme
    pub fn remove_theme(&mut self, name: &str) -> Option<UiTheme> {
        self.themes.remove(name)
    }

    /// Get a theme by name
    pub fn get_theme(&self, name: &str) -> Option<&UiTheme> {
        self.themes.get(name)
    }

    /// List all available theme names
    pub fn theme_names(&self) -> Vec<&String> {
        self.themes.keys().collect()
    }
}

impl Default for ThemeManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Apply Nvidia GeForce Experience style to a UI element
pub trait NvidiaStyle {
    /// Apply Nvidia button style
    fn apply_nvidia_button_style(&mut self);

    /// Apply Nvidia panel style
    fn apply_nvidia_panel_style(&mut self);

    /// Apply Nvidia input style
    fn apply_nvidia_input_style(&mut self);

    /// Apply Nvidia progress bar style
    fn apply_nvidia_progress_style(&mut self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_wins_over_every_other_flag() {
        assert_eq!(
            UiState::of(false, true, true, true, true),
            UiState::Disabled
        );
    }

    #[test]
    fn state_precedence_is_pressed_then_focused_then_selected_then_hover() {
        assert_eq!(UiState::of(true, true, true, true, true), UiState::Pressed);
        assert_eq!(UiState::of(true, false, true, true, true), UiState::Focused);
        assert_eq!(
            UiState::of(true, false, true, false, true),
            UiState::Selected
        );
        assert_eq!(UiState::of(true, false, true, false, false), UiState::Hover);
        assert_eq!(
            UiState::of(true, false, false, false, false),
            UiState::Normal
        );
    }

    #[test]
    fn every_state_has_a_distinct_enough_style() {
        let theme = UiTheme::amber();
        let normal = theme.state_style(UiState::Normal);
        let hover = theme.state_style(UiState::Hover);
        let pressed = theme.state_style(UiState::Pressed);
        let disabled = theme.state_style(UiState::Disabled);
        assert_ne!(normal.background, hover.background);
        assert_ne!(hover.background, pressed.background);
        assert_ne!(normal.background, disabled.background);
        assert_eq!(theme.state_style(UiState::Focused).border, theme.accent());
    }

    #[test]
    fn the_amber_theme_is_the_menu_palette() {
        let amber = UiTheme::amber();
        assert_eq!(amber.accent_primary, amber_colors::ACCENT);
        assert_eq!(amber.text_primary, amber_colors::TEXT);
        // And it is a different look from the NVIDIA default.
        assert_ne!(amber.accent_primary, UiTheme::default().accent_primary);
    }

    #[test]
    fn the_theme_manager_offers_both_shipped_palettes() {
        let mut manager = ThemeManager::new();
        assert!(manager.set_theme("amber").is_some());
        assert!(manager.set_theme("nvidia").is_some());
        assert!(manager.set_theme("no-such-theme").is_none());
    }

    /// The sine easings are three different curves, and each has the shape
    /// its name promises: ease-in starts slow, ease-out starts fast, and
    /// ease-in-out is symmetric around the midpoint.
    #[test]
    fn the_sine_easings_are_distinct_and_well_shaped() {
        use AnimationEasing::{EaseInOutSine, EaseInSine, EaseOutSine};
        let at = |easing: AnimationEasing, t: f32| easing.apply(t);

        // Endpoints are pinned for every easing.
        for easing in [EaseInSine, EaseOutSine, EaseInOutSine] {
            assert_eq!(at(easing, 0.0), 0.0, "{easing:?} does not start at 0");
            assert!(
                (at(easing, 1.0) - 1.0).abs() < 1e-6,
                "{easing:?} does not end at 1"
            );
        }
        // Ease-in starts slower than linear, ease-out faster.
        assert!(at(EaseInSine, 0.25) < 0.25);
        assert!(at(EaseOutSine, 0.25) > 0.25);
        // The midpoint of the symmetric one is exactly half.
        assert!((at(EaseInOutSine, 0.5) - 0.5).abs() < 1e-6);
        // EaseInOutSine used to be a copy of EaseOutSine.
        assert_ne!(at(EaseInOutSine, 0.25), at(EaseOutSine, 0.25));
        // EaseInSine used to be the mirror of EaseOutSine (an inverted curve).
        assert!(at(EaseInSine, 0.25) < at(EaseOutSine, 0.25));
    }
}
