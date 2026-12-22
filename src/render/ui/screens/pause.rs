use glam::{Vec2, Vec4};

use super::super::fonts::*;
use super::super::layout::*;
use super::super::menu::*;
use super::super::screen::*;
use super::super::style::*;
use super::super::widgets::*;

pub fn build(screen: &MenuScreen) -> Vec<MenuItem> {
    let style = screen.style();
    let (w, h) = (screen.screen_size.x, screen.screen_size.y);
    let nav_width = (w * 0.34).clamp(320.0, 460.0);
    // Same bargain as the main menu: four rows that fit under the title
    // and stay above the footer. The sub-line is the part that gives way
    // when the window is short.
    let nav_min = 104.0;
    let nav_max = (h - EDGE - 16.0 - 3.0 * NAV_PITCH - NAV_HEIGHT).max(nav_min);
    let nav_y = (h - 120.0 - 3.0 * NAV_PITCH - NAV_HEIGHT).clamp(nav_min, nav_max);

    let mut items = vec![
        panel(
            &style,
            "left_shade",
            Vec2::ZERO,
            Vec2::new((w * 0.44).min(620.0), h),
            Vec4::new(0.006, 0.010, 0.015, 0.56),
        ),
        panel(
            &style,
            "top_rule",
            Vec2::ZERO,
            Vec2::new(w, 1.0),
            Vec4::new(1.0, 1.0, 1.0, 0.06),
        ),
        heading(
            &style,
            "title",
            "PAUSED",
            Vec2::new(EDGE, 48.0),
            Vec2::new(420.0, 48.0),
        ),
        panel(
            &style,
            "title_bar",
            Vec2::new(EDGE, 100.0),
            Vec2::new(72.0, 4.0),
            style.accent,
        ),
        hint(
            &style,
            "hint",
            "[ESC] RESUME",
            Vec2::new(EDGE, h - EDGE),
            Vec2::new(240.0, 16.0),
            MenuTextAlign::Left,
        ),
    ];
    let mut nav_column = Column::new(EDGE, nav_y, nav_width, NAV_PITCH);
    for (name, text) in [
        ("resume", "RESUME"),
        ("settings", "SETTINGS"),
        ("disconnect", "DISCONNECT"),
        ("exit", "EXIT TO DESKTOP"),
    ] {
        let (at, _) = nav_column.next(NAV_HEIGHT);
        items.push(nav(&style, name, text, at, nav_width));
    }

    // The sub-line only earns its place when the nav starts well below
    // the title rule; on a short window the four buttons take the room.
    if nav_y >= 164.0 {
        items.push(label(
            &style,
            "subtitle",
            "SESSION PAUSED",
            Vec2::new(EDGE, 120.0),
            Vec2::new(320.0, 20.0),
            13.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ));
    }
    items
}

// -------------------------------------------------------------- loading

pub fn background(style: &MenuStyle) -> Vec4 {
    style.pause_bg
}

pub fn back(screen: &mut MenuScreen) -> Option<MenuCommand> {
    screen.screen = Screen::Playing;
    Some(MenuCommand::Resume)
}
