//! The screen registry: one [`ScreenSpec`] per [`Screen`], and the single
//! lookup every "what does this screen look like" question goes through.
//!
//! Adding a simple screen is meant to be three touches: a variant on
//! [`Screen`], a file under `ui/screens/`, and one entry in [`SCREENS`]. The
//! registry test pins that every variant has exactly one entry, so a missing
//! one fails the build instead of falling through at run time.

use glam::Vec4;

use super::menu::{MenuItem, MenuType};
use super::screen::{MenuCommand, MenuScreen, Screen};
use super::screens::{failed, loading, main_menu, pause, playing, server_browser, settings};
use super::style::MenuStyle;

/// Everything the state machine asks of a screen.
#[derive(Debug, Clone, Copy)]
pub struct ScreenSpec {
    pub screen: Screen,
    pub menu_type: MenuType,
    /// The full-screen wash behind the items.
    pub background: fn(&MenuStyle) -> Vec4,
    /// The items this screen draws, in focus order.
    pub build: fn(&MenuScreen) -> Vec<MenuItem>,
    /// What Back (Escape, the back control) does on this screen.
    pub back: fn(&mut MenuScreen) -> Option<MenuCommand>,
}

/// Every screen, once. The order is the enum's own order, for readability
/// only; the lookup is by value.
pub const SCREENS: &[ScreenSpec] = &[
    ScreenSpec {
        screen: Screen::MainMenu,
        menu_type: MenuType::Main,
        background: main_menu::background,
        build: main_menu::build,
        back: main_menu::back,
    },
    ScreenSpec {
        screen: Screen::ServerBrowser,
        menu_type: MenuType::ServerBrowser,
        background: server_browser::background,
        build: server_browser::build,
        back: server_browser::back,
    },
    ScreenSpec {
        screen: Screen::Settings,
        menu_type: MenuType::Settings,
        background: settings::background,
        build: settings::build,
        back: settings::back,
    },
    ScreenSpec {
        screen: Screen::Paused,
        menu_type: MenuType::Pause,
        background: pause::background,
        build: pause::build,
        back: pause::back,
    },
    ScreenSpec {
        screen: Screen::Connecting,
        menu_type: MenuType::Loading,
        background: loading::background,
        build: loading::build,
        back: loading::back,
    },
    ScreenSpec {
        screen: Screen::ConnectFailed,
        menu_type: MenuType::ConnectionFailed,
        background: failed::background,
        build: failed::build,
        back: failed::back,
    },
    ScreenSpec {
        screen: Screen::Playing,
        menu_type: MenuType::InGame,
        background: playing::background,
        build: playing::build,
        back: playing::back,
    },
];

/// The spec for one screen. Every [`Screen`] has one (see the test), so the
/// state machine never has to match on the variants for looks.
pub fn spec(screen: Screen) -> &'static ScreenSpec {
    SCREENS
        .iter()
        .find(|spec| spec.screen == screen)
        .expect("every Screen has a ScreenSpec")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::ui::menu::Menu;
    use crate::render::ui::model::UiBatch;

    #[test]
    fn every_screen_has_exactly_one_spec() {
        for screen in Screen::ALL {
            let matches = SCREENS.iter().filter(|spec| spec.screen == screen).count();
            assert_eq!(matches, 1, "{screen:?} must be in SCREENS exactly once");
        }
        assert_eq!(
            SCREENS.len(),
            Screen::ALL.len(),
            "SCREENS has an entry that is not a Screen"
        );
    }

    /// The registry-level audit: every registered screen builds its items,
    /// the menu compiles them to commands, its menu type agrees, and Back is
    /// callable. The detailed overflow audit in `screen.rs` is unchanged and
    /// still walks the real states; this one pins the registry itself.
    #[test]
    fn every_registered_screen_builds_compiles_and_goes_back() {
        for spec in SCREENS {
            let mut screen = MenuScreen::new();
            screen.screen = spec.screen;
            assert_eq!(screen.menu_type(), spec.menu_type, "{:?}", spec.screen);

            let items = (spec.build)(&screen);
            let mut menu = Menu::new(spec.menu_type);
            menu.size = screen.screen_size();
            menu.items = items;
            let mut batch = UiBatch::default();
            menu.to_commands(&mut batch);

            let _ = (spec.back)(&mut screen);
        }
    }
}
