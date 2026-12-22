use glam::{Vec2, Vec4};

use super::super::fonts::*;
use super::super::locale::{tr, translate};
use super::super::menu::*;
use super::super::screen::*;
use super::super::style::*;
use super::super::widgets::*;

pub fn build(screen: &MenuScreen) -> Vec<MenuItem> {
    let style = screen.style();
    let (w, h) = (screen.screen_size.x, screen.screen_size.y);
    let bar_y = (h - EDGE - LOADING_BAR_HEIGHT).max(0.0);
    let inner_width = (w - EDGE * 2.0).max(1.0);
    // The map line is 44px type (a ~55px line box), so the mode line has
    // to start more than that below its top or the two overlap.
    let map_y = (bar_y - 148.0).max(0.0);
    let mode_y = (bar_y - 82.0).max(0.0);
    let server_y = (bar_y - 54.0).max(0.0);
    let status_y = (bar_y - 30.0).max(0.0);
    let percent = (screen.progress * 100.0).round() as i32;
    let tip_y = (h * 0.56).max(EDGE + 120.0);

    vec![
        panel(
            &style,
            "bottom_shade",
            Vec2::new(0.0, h * 0.50),
            Vec2::new(w, h * 0.50),
            Vec4::new(0.0, 0.0, 0.0, 0.30),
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
            Vec2::new(300.0, 56.0),
            48.0,
            style.text,
            FONT_HEADING,
            MenuTextAlign::Left,
        ),
        panel(
            &style,
            "logo_bar",
            Vec2::new(EDGE, 110.0),
            Vec2::new(56.0, 4.0),
            style.accent,
        ),
        label(
            &style,
            "logo_tag",
            "CONNECTING",
            Vec2::new(EDGE, 124.0),
            Vec2::new(300.0, 18.0),
            12.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        button(
            &style,
            "cancel",
            "CANCEL   [ESC]",
            Vec2::new(w - EDGE - 180.0, 48.0),
            Vec2::new(180.0, 40.0),
            BUTTON_DARK,
            BUTTON_DARK_HOVER,
            12.0,
        ),
        label(
            &style,
            "map",
            &fit_text(
                Some(FONT_HEADING),
                &screen.loading_map,
                44.0,
                inner_width - 16.0,
            ),
            Vec2::new(EDGE, map_y),
            Vec2::new(inner_width, 52.0),
            44.0,
            style.text,
            FONT_HEADING,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "mode",
            &fit_text(Some(FONT_HEADING), &screen.loading_mode, 15.0, inner_width),
            Vec2::new(EDGE, mode_y),
            Vec2::new(inner_width, 22.0),
            15.0,
            style.accent,
            FONT_HEADING,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "server",
            &fit_text(
                Some(FONT_REGULAR),
                &screen.loading_server,
                13.0,
                inner_width,
            ),
            Vec2::new(EDGE, server_y),
            Vec2::new(inner_width, 18.0),
            13.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "status",
            &fit_text(
                Some(FONT_REGULAR),
                &truncate_status_line(&screen.status_line),
                13.0,
                inner_width - 120.0,
            ),
            Vec2::new(EDGE, status_y),
            Vec2::new((inner_width - 120.0).max(80.0), 18.0),
            13.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "percent",
            &format!("{percent}%"),
            Vec2::new(w - EDGE - 100.0, status_y),
            Vec2::new(100.0, 18.0),
            13.0,
            style.text,
            FONT_REGULAR,
            MenuTextAlign::Right,
        ),
        slider(
            &style,
            "progress",
            "",
            Vec2::new(EDGE, bar_y),
            Vec2::new(inner_width, LOADING_BAR_HEIGHT),
            screen.progress,
            style.accent,
        )
        .with_focusable(false),
        panel(
            &style,
            "tip_rule",
            Vec2::new(w * 0.5 - 20.0, tip_y - 18.0),
            Vec2::new(40.0, 2.0),
            style.accent_dim,
        ),
        label(
            &style,
            "tip",
            &format!(
                "{}   {}",
                tr(screen.locale, "TIP"),
                translate(screen.locale, screen.current_tip())
            ),
            Vec2::new(EDGE, tip_y),
            Vec2::new(inner_width, 22.0),
            15.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Center,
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
            "version",
            &format!("v{}", env!("CARGO_PKG_VERSION")),
            Vec2::new(w - EDGE - 160.0, h - EDGE),
            Vec2::new(160.0, 16.0),
            MenuTextAlign::Right,
        ),
    ]
}

// ------------------------------------------------------------- failure

pub fn background(style: &MenuStyle) -> Vec4 {
    style.loading_bg
}

pub fn back(screen: &mut MenuScreen) -> Option<MenuCommand> {
    screen.screen = screen.connect_return;
    screen.status_line.clear();
    screen.progress = 0.0;
    if screen.screen == Screen::ServerBrowser {
        screen.focus_selected_server();
    } else {
        screen.focus_name("play");
    }
    Some(MenuCommand::CancelConnect)
}
