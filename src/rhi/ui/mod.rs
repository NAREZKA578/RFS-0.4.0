//! UI System for RHI
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Combined UI system that provides:
//! - Immediate mode UI rendering
//! - Retained mode UI elements
//! - HUD (Heads-Up Display) support
//! - Menu system
//! - Debug overlays
//!
//! # Architecture
//!
//! The UI system is designed to work with all RHI backends (Vulkan, D3D12, D3D11).
//! It provides both immediate mode (for simple debugging) and retained mode (for complex UIs).

pub mod bitmap_font;
pub mod elements;
pub mod input;
pub mod layout;
pub mod pass;
pub mod renderer;
pub mod shaders;
pub mod text;

/// NVIDIA GeForce Experience styling. Was written, and never connected — the
/// same failure as the module itself once being absent from `lib.rs`, one level
/// down. A theme nothing can reach is indistinguishable from no theme at all,
/// except that it still shows up in line counts.
///
/// Connected now, and `tests/module_tree_reachability.rs` fails if it is ever
/// orphaned again.
pub mod theme;

pub use theme::{
    AnimationEasing, ButtonState, InputState, NvidiaStyle, ThemeManager, UiState, UiStateStyle,
    UiTheme,
};

pub use elements::{
    SliderOrientation, UiElement, UiElementBuilder, UiElementData, UiElementId, UiElementType,
    UiVisualStyle,
};
pub use input::UiModifiers;
pub use input::{
    draw_order, hit_test, hit_test_clipped, modal_scope, next_focusable, next_focusable_in,
    update as update_input, UiClick, UiInputEvent, UiInputState, UiInteraction, UiKey,
};
pub use layout::{
    intersect_rect, rect_contains_point, resolve_clips, UiAnchor, UiConstraints, UiLayout,
    UiLayoutMode, UiLayoutResult, UiRect,
};
pub use pass::{ui_ortho_projection, UiRenderPass};
pub use renderer::{UiRenderStats, UiRenderTarget, UiRenderer, UiRendererConfig, UiVertex};
pub use shaders::{UiShaderManager, UiShaderSource, UiShaderType};
pub use text::{
    UiBlockFont, UiFont, UiGlyph, UiPlacedGlyph, UiTextLayout, UiTextLine, UiTextStyle,
};

/// UI command for immediate mode rendering
#[derive(Debug, Clone, PartialEq)]
pub enum UiCommand {
    Text {
        content: String,
        x: f32,
        y: f32,
        size: f32,
        color: [f32; 4],
        font: Option<String>,
    },
    /// A text run laid out through [`text::UiTextLayout`]: wrapped at
    /// `max_width` and aligned inside it. `Text` stays the unwrapped
    /// single-line form every existing caller emits.
    TextBlock {
        content: String,
        x: f32,
        y: f32,
        size: f32,
        color: [f32; 4],
        font: Option<String>,
        max_width: f32,
        align: UiAlignment,
    },
    Rectangle {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
        corner_radius: f32,
    },
    RectangleOutline {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: [f32; 4],
        thickness: f32,
        corner_radius: f32,
    },
    Image {
        texture_id: u64,
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        uv_min: [f32; 2],
        uv_max: [f32; 2],
        color: [f32; 4],
    },
    Line {
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        color: [f32; 4],
        thickness: f32,
    },
    ProgressBar {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        progress: f32,
        background_color: [f32; 4],
        fill_color: [f32; 4],
        corner_radius: f32,
    },
    CircularProgress {
        center_x: f32,
        center_y: f32,
        radius: f32,
        progress: f32,
        color: [f32; 4],
        background_color: [f32; 4],
        thickness: f32,
    },
    ScissorBegin {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
    ScissorEnd,
    GroupBegin {
        transform: [f32; 6],
    },
    GroupEnd,
    SetCursor {
        x: f32,
        y: f32,
    },
    PushCursor,
    PopCursor,
}

/// UI configuration
#[derive(Debug, Clone)]
pub struct UiConfig {
    pub screen_width: u32,
    pub screen_height: u32,
    pub dpi_scale: f32,
    pub default_font_size: f32,
    pub default_font_path: Option<String>,
    pub debug_overlays: bool,
    pub hot_reload_shaders: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            screen_width: 1920,
            screen_height: 1080,
            dpi_scale: 1.0,
            default_font_size: 16.0,
            default_font_path: None,
            debug_overlays: false,
            hot_reload_shaders: true,
        }
    }
}

/// Color utilities
pub mod color {
    pub const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
    pub const BLACK: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
    pub const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
    pub const GREEN: [f32; 4] = [0.0, 1.0, 0.0, 1.0];
    pub const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];
    pub const YELLOW: [f32; 4] = [1.0, 1.0, 0.0, 1.0];
    pub const CYAN: [f32; 4] = [0.0, 1.0, 1.0, 1.0];
    pub const MAGENTA: [f32; 4] = [1.0, 0.0, 1.0, 1.0];
    pub const TRANSPARENT: [f32; 4] = [0.0, 0.0, 0.0, 0.0];
    pub const GRAY: [f32; 4] = [0.5, 0.5, 0.5, 1.0];
    pub const LIGHT_GRAY: [f32; 4] = [0.8, 0.8, 0.8, 1.0];
    pub const DARK_GRAY: [f32; 4] = [0.2, 0.2, 0.2, 1.0];
    pub const ORANGE: [f32; 4] = [1.0, 0.5, 0.0, 1.0];
    pub const PURPLE: [f32; 4] = [0.5, 0.0, 0.5, 1.0];
    pub const BROWN: [f32; 4] = [0.6, 0.4, 0.2, 1.0];
    pub const GOLD: [f32; 4] = [1.0, 0.84, 0.0, 1.0];
    pub const SILVER: [f32; 4] = [0.75, 0.75, 0.75, 1.0];
}

/// Alignment options
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum UiAlignment {
    #[default]
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl UiAlignment {
    pub fn to_anchor(&self) -> (f32, f32) {
        match self {
            UiAlignment::TopLeft => (0.0, 0.0),
            UiAlignment::TopCenter => (0.5, 0.0),
            UiAlignment::TopRight => (1.0, 0.0),
            UiAlignment::CenterLeft => (0.0, 0.5),
            UiAlignment::Center => (0.5, 0.5),
            UiAlignment::CenterRight => (1.0, 0.5),
            UiAlignment::BottomLeft => (0.0, 1.0),
            UiAlignment::BottomCenter => (0.5, 1.0),
            UiAlignment::BottomRight => (1.0, 1.0),
        }
    }
}

/// UI error types
#[derive(Debug, Clone, thiserror::Error)]
pub enum UiError {
    #[error("UI renderer not initialized")]
    RendererNotInitialized,
    #[error("Shader compilation failed: {0}")]
    ShaderCompilationFailed(String),
    #[error("Backend error: {0}")]
    BackendError(String),
}

pub type UiResult<T> = std::result::Result<T, UiError>;
