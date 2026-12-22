//! UI Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

pub mod anim;
pub mod focus;
pub mod fonts;
pub mod hud;
pub mod input;
pub mod layout;
pub mod locale;
pub mod menu;
pub mod model;
pub mod registry;
pub mod screen;
pub mod screens;
pub mod scroll;
pub mod style;
pub mod text_edit;
pub mod widgets;

pub use anim::{Animations, Easing, Tween};
pub use hud::{HUDAlignment, HUD};
pub use input::{GamepadInput, MenuKey, MenuModifiers};
pub use locale::{tr, tr_args, translate, Locale};
pub use menu::{
    Menu, MenuItem, MenuItemType, MenuScrim, MenuTextAlign, MenuType, TextAction, WidgetAction,
    WidgetEvent,
};
pub use model::{UiBatch, UiGates, UiModel};
pub use registry::{ScreenSpec, SCREENS};
pub use screen::{
    MenuCommand, MenuInput, MenuScreen, Screen, ServerEntry, SettingsSnapshot, StationRow,
};
pub use scroll::ScrollView;
pub use style::{MenuStyle, MenuTheme, WidgetState};
pub use text_edit::TextEditor;
