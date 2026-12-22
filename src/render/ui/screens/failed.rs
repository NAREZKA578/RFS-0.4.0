use glam::{Vec2, Vec4};

use super::super::fonts::*;
use super::super::menu::*;
use super::super::screen::*;
use super::super::style::*;
use super::super::widgets::*;

pub fn build(screen: &MenuScreen) -> Vec<MenuItem> {
    let style = screen.style();
    let (w, h) = (screen.screen_size.x, screen.screen_size.y);
    let modal_w = (w * 0.48).clamp(440.0, 640.0);
    let modal_h = 264.0;
    let modal_x = ((w - modal_w) * 0.5).max(0.0);
    let modal_y = ((h - modal_h) * 0.5).max(0.0);
    let inner_w = (modal_w - 64.0).max(120.0);
    let title = if screen.failure_lost {
        "CONNECTION LOST"
    } else {
        "CONNECTION FAILED"
    };
    let hint = if screen.failure_lost {
        "THE LINK TO THE SERVER WAS LOST. RETURN TO THE BROWSER TO RECONNECT."
    } else {
        "CHECK THAT THE SERVER IS RUNNING AND TRY AGAIN."
    };

    vec![
        panel(
            &style,
            "modal",
            Vec2::new(modal_x, modal_y),
            Vec2::new(modal_w, modal_h),
            style.panel,
        ),
        panel(
            &style,
            "modal_bar",
            Vec2::new(modal_x, modal_y),
            Vec2::new(modal_w, 4.0),
            style.accent,
        ),
        label(
            &style,
            "title",
            title,
            Vec2::new(modal_x + 32.0, modal_y + 32.0),
            Vec2::new(inner_w, 34.0),
            28.0,
            style.text,
            FONT_HEADING,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "reason",
            &fit_text(
                Some(FONT_REGULAR),
                &screen.failure_reason,
                14.0,
                inner_w - 16.0,
            ),
            Vec2::new(modal_x + 32.0, modal_y + 88.0),
            Vec2::new(inner_w, 24.0),
            14.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        label(
            &style,
            "hint",
            &fit_text(Some(FONT_REGULAR), hint, 11.0, inner_w - 16.0),
            Vec2::new(modal_x + 32.0, modal_y + 140.0),
            Vec2::new(inner_w, 20.0),
            11.0,
            style.text_muted,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        button(
            &style,
            "return",
            "RETURN TO SERVER BROWSER",
            Vec2::new(modal_x + 32.0, modal_y + modal_h - 32.0 - 46.0),
            Vec2::new(inner_w, 46.0),
            style.accent,
            style.accent_hover,
            14.0,
        )
        .with_text_color(style.text_on_accent)
        .with_selected_text_color(style.text_on_accent),
    ]
}

pub fn background(style: &MenuStyle) -> Vec4 {
    style.failed_bg
}

pub fn back(screen: &mut MenuScreen) -> Option<MenuCommand> {
    screen.screen = screen.connect_return;
    screen.failure_reason.clear();
    screen.failure_lost = false;
    screen.status_line.clear();
    screen.progress = 0.0;
    if screen.screen == Screen::ServerBrowser {
        screen.focus_selected_server();
    } else {
        screen.focus_name("play");
    }
    Some(MenuCommand::Back)
}
