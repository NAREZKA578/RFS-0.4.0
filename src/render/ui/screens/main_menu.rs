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
    let nav_width = (w * 0.30).clamp(280.0, 420.0);
    let nav_bottom = h - 112.0;
    // The nav sits under the tagline, and on a short window above the
    // footer rather than under it: the three buttons are what must fit,
    // so the floor is the smallest clear gap and the ceiling keeps the
    // last row out of the footer line.
    let nav_min = 164.0;
    let nav_max = (h - EDGE - 16.0 - 2.0 * NAV_PITCH - NAV_HEIGHT).max(nav_min);
    let nav_y = (nav_bottom - NAV_HEIGHT - 2.0 * NAV_PITCH).clamp(nav_min, nav_max);

    let mut items = vec![
        // The live scene stays visible; two translucent bands give the
        // left column the reference's darker footing without hiding it.
        panel(
            &style,
            "left_shade",
            Vec2::ZERO,
            Vec2::new((w * 0.46).min(640.0), h),
            Vec4::new(0.008, 0.012, 0.018, 0.44),
        ),
        panel(
            &style,
            "left_shade_deep",
            Vec2::ZERO,
            Vec2::new((w * 0.27).min(380.0), h),
            Vec4::new(0.0, 0.0, 0.0, 0.22),
        ),
        panel(
            &style,
            "top_rule",
            Vec2::ZERO,
            Vec2::new(w, 1.0),
            Vec4::new(1.0, 1.0, 1.0, 0.06),
        ),
        label(
            &style,
            "logo",
            "RFS",
            Vec2::new(EDGE, 48.0),
            Vec2::new(300.0, 64.0),
            64.0,
            style.text,
            FONT_HEADING,
            MenuTextAlign::Left,
        ),
        panel(
            &style,
            "logo_bar",
            Vec2::new(EDGE, 120.0),
            Vec2::new(64.0, 4.0),
            style.accent,
        ),
        label(
            &style,
            "tagline",
            "NAVAL COMBAT",
            Vec2::new(EDGE, 136.0),
            Vec2::new(300.0, 20.0),
            13.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "version",
            &format!("v{}", env!("CARGO_PKG_VERSION")),
            Vec2::new(w - EDGE - 140.0, 56.0),
            Vec2::new(140.0, 20.0),
            12.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Right,
        ),
        hint(
            &style,
            "build",
            "RFS CLIENT",
            Vec2::new(EDGE, h - EDGE),
            Vec2::new(240.0, 16.0),
            MenuTextAlign::Left,
        ),
        hint(
            &style,
            "hint",
            "[^v] NAVIGATE    [ENTER] SELECT    [ESC] BACK",
            Vec2::new(w - EDGE - 460.0, h - EDGE),
            Vec2::new(460.0, 16.0),
            MenuTextAlign::Right,
        ),
    ];
    let mut nav_column = Column::new(EDGE, nav_y, nav_width, NAV_PITCH);
    for (name, text) in [("play", "PLAY"), ("settings", "SETTINGS"), ("quit", "QUIT")] {
        let (at, _) = nav_column.next(NAV_HEIGHT);
        items.push(nav(&style, name, text, at, nav_width));
    }
    items
}

pub fn background(style: &MenuStyle) -> Vec4 {
    style.main_bg
}

pub fn back(_screen: &mut MenuScreen) -> Option<MenuCommand> {
    // The main menu is the root: Back asks to leave the game.
    Some(MenuCommand::Quit)
}
