//! The in-game screen: no menu of its own. The chat line and station picker
//! are overlays built by `MenuScreen` directly while this is the active
//! screen.

use glam::Vec4;

use super::super::menu::MenuItem;
use super::super::screen::{MenuCommand, MenuScreen};
use super::super::style::MenuStyle;

pub fn background(_style: &MenuStyle) -> Vec4 {
    Vec4::ZERO
}

pub fn build(_screen: &MenuScreen) -> Vec<MenuItem> {
    Vec::new()
}

pub fn back(_screen: &mut MenuScreen) -> Option<MenuCommand> {
    None
}
