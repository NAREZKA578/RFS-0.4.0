use glam::{Vec2, Vec4};

use crate::audio::AudioGroup;

use super::super::fonts::*;
use super::super::layout::*;
use super::super::menu::*;
use super::super::screen::*;
use super::super::style::*;
use super::super::widgets::*;

pub fn build(screen: &MenuScreen) -> Vec<MenuItem> {
    let style = screen.style();
    let (w, h) = (screen.screen_size.x, screen.screen_size.y);
    let content_x = EDGE + 280.0;
    let content_y = 160.0;
    let content_w = (w - content_x - EDGE).max(360.0);
    // The panel stops short of the Back button instead of sliding under
    // it: the ceiling is the room above the button, the floor is the
    // height the panel's own controls need.
    let content_room = (h - content_y - EDGE - 44.0 - 16.0).max(0.0);
    let content_h = (h - content_y - 120.0).max(260.0).min(content_room);

    let mut items = vec![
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
            "SETTINGS",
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
        label(
            &style,
            "logo",
            "RFS",
            Vec2::new(w - EDGE - 120.0, 52.0),
            Vec2::new(120.0, 24.0),
            20.0,
            style.text,
            FONT_HEADING,
            MenuTextAlign::Right,
        ),
    ];
    // The rail: one focusable entry per category, the active one drawn
    // bright with its accent bar (the Nav type's selected marker).
    let mut rail = Column::new(EDGE, 160.0, 220.0, 40.0);
    for rail_category in SettingsCategory::ALL {
        let (at, _) = rail.next(28.0);
        items.push(category(&style, screen, rail_category, at));
    }
    items.push(panel(
        &style,
        "content",
        Vec2::new(content_x, content_y),
        Vec2::new(content_w, content_h),
        style.panel,
    ));
    match screen.settings_category {
        SettingsCategory::Gameplay => {
            settings_gameplay(screen, &mut items, content_x, content_y, content_w)
        }
        SettingsCategory::Audio => {
            settings_audio(screen, &mut items, content_x, content_y, content_w)
        }
        SettingsCategory::Video => {
            settings_video(screen, &mut items, content_x, content_y, content_w)
        }
        SettingsCategory::Controls => {
            settings_controls(screen, &mut items, content_x, content_y, content_w)
        }
    }
    items.push(dark_button(
        &style,
        "back",
        "BACK",
        Vec2::new(EDGE, h - EDGE - 44.0),
        Vec2::new(180.0, 44.0),
    ));
    items.push(hint(
        &style,
        "settings_hint",
        "[←→] ADJUST / TOGGLE    [ENTER] SELECT    [ESC] BACK",
        Vec2::new(w - EDGE - 420.0, h - EDGE - 32.0),
        Vec2::new(420.0, 16.0),
        MenuTextAlign::Right,
    ));
    items
}

/// The gameplay panel: the one thing that moves the sea today.
fn settings_gameplay(screen: &MenuScreen, items: &mut Vec<MenuItem>, x: f32, y: f32, width: f32) {
    let style = screen.style();
    let percent = (screen.wave_height * 100.0).round() as i32;
    // The value sits beside the track, not on top of it: the fill is light
    // enough that a label over it would lose contrast at high values.
    let value_w = 64.0;
    let value_gap = 16.0;
    let slider_w = (width - 56.0 - value_w - value_gap).max(120.0);
    let value_x = x + width - 28.0 - value_w;
    items.push(section(&style, "section", "ENVIRONMENT", x, y, width));
    items.push(label(
        &style,
        "wave_title",
        "WAVE HEIGHT",
        Vec2::new(x + 28.0, y + 56.0),
        Vec2::new(width - 56.0, 30.0),
        22.0,
        style.text,
        FONT_HEADING,
        MenuTextAlign::Left,
    ));
    items.push(label(
        &style,
        "wave_hint",
        "SEA STATE",
        Vec2::new(x + 28.0, y + 88.0),
        Vec2::new(width - 56.0, 18.0),
        12.0,
        style.text_muted,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
    items.push(slider(
        &style,
        "wave_height",
        "",
        Vec2::new(x + 28.0, y + 120.0),
        Vec2::new(slider_w, 44.0),
        screen.wave_height,
        style.accent,
    ));
    items.push(label(
        &style,
        "wave_value",
        &format!("{percent}%"),
        Vec2::new(value_x, y + 120.0 + 13.0),
        Vec2::new(value_w, 18.0),
        14.0,
        style.text,
        FONT_REGULAR,
        MenuTextAlign::Right,
    ));
    items.push(rule(
        &style,
        "content_rule",
        Vec2::new(x + 28.0, y + 190.0),
        width - 56.0,
    ));
    items.push(label(
        &style,
        "content_note",
        "LEFT/RIGHT ADJUSTS THE FOCUSED CONTROL.",
        Vec2::new(x + 28.0, y + 202.0),
        Vec2::new(width - 56.0, 18.0),
        11.0,
        style.text_dim,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
    items.push(section(
        &style,
        "interface_section",
        "INTERFACE",
        x,
        y + 226.0,
        width,
    ));
    items.push(nav(
        &style,
        "language",
        &format!("LANGUAGE: {}", screen.locale.name()),
        Vec2::new(x + 28.0, y + 262.0),
        width - 56.0,
    ));
    items.push(nav(
        &style,
        "compass_anchor",
        &format!(
            "COMPASS: {}",
            if screen.compass_top { "TOP" } else { "BOTTOM" }
        ),
        Vec2::new(x + 28.0, y + 306.0),
        width - 56.0,
    ));
}

/// The audio panel: every bus as a compact slider, two columns by five
/// rows, so the whole set fits at the minimum window.
fn settings_audio(screen: &MenuScreen, items: &mut Vec<MenuItem>, x: f32, y: f32, width: f32) {
    let style = screen.style();
    items.push(section(&style, "audio_section", "AUDIO", x, y, width));
    let column_width = ((width - 56.0 - 16.0) * 0.5).max(140.0);
    let row_height = 30.0;
    for (index, group) in AudioGroup::ALL.iter().enumerate() {
        let column = index % 2;
        let row = index / 2;
        let at = Vec2::new(
            x + 28.0 + column as f32 * (column_width + 16.0),
            y + 56.0 + row as f32 * row_height,
        );
        let volume = screen.mixer.settings(*group).volume();
        items.push(slider(
            &style,
            &format!("volume_{}", group.name()),
            &group.name().to_uppercase(),
            at,
            Vec2::new(column_width - 72.0, 24.0),
            volume,
            style.accent,
        ));
        items.push(label(
            &style,
            "volume_value",
            &format!("{:.0}%", volume * 100.0),
            Vec2::new(at.x + column_width - 68.0, at.y + 3.0),
            Vec2::new(60.0, 18.0),
            11.0,
            style.text,
            FONT_REGULAR,
            MenuTextAlign::Right,
        ));
    }
    items.push(label(
        &style,
        "content_note",
        "LEFT/RIGHT ADJUSTS THE FOCUSED BUS.",
        Vec2::new(x + 28.0, y + 56.0 + 5.0 * row_height + 4.0),
        Vec2::new(width - 56.0, 18.0),
        11.0,
        style.text_dim,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
}

/// The video panel: switches that reach the live graph.
fn settings_video(screen: &MenuScreen, items: &mut Vec<MenuItem>, x: f32, y: f32, width: f32) {
    let style = screen.style();
    items.push(section(&style, "video_section", "VIDEO", x, y, width));
    items.push(checkbox(
        &style,
        "fxaa_toggle",
        "EDGE SMOOTHING (FXAA)",
        Vec2::new(x + 28.0, y + 58.0),
        Vec2::new(width - 56.0, 28.0),
        screen.fxaa_enabled,
    ));
    items.push(checkbox(
        &style,
        "bloom_toggle",
        "BLOOM",
        Vec2::new(x + 28.0, y + 98.0),
        Vec2::new(width - 56.0, 28.0),
        screen.bloom_enabled,
    ));
    // The theme row: a switch like the others, its label interpolated so the
    // palette's name is translated too.
    let theme_name = super::super::locale::tr(
        screen.locale,
        match screen.theme {
            MenuTheme::Amber => "theme.amber",
            MenuTheme::Nvidia => "theme.nvidia",
        },
    );
    items.push(nav(
        &style,
        "theme",
        &super::super::locale::tr_args(screen.locale, "settings.theme", &[("theme", theme_name)]),
        Vec2::new(x + 28.0, y + 138.0),
        width - 56.0,
    ));
    items.push(label(
        &style,
        "content_note",
        "ENTER TOGGLES; CHANGES APPLY TO THE LIVE FRAME.",
        Vec2::new(x + 28.0, y + 190.0),
        Vec2::new(width - 56.0, 18.0),
        11.0,
        style.text_dim,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
}

/// The controls panel: read-only, and honest about it.
fn settings_controls(screen: &MenuScreen, items: &mut Vec<MenuItem>, x: f32, y: f32, width: f32) {
    let style = screen.style();
    items.push(section(&style, "controls_section", "CONTROLS", x, y, width));
    let rows = [
        ("MOVE", "WASD / Q E"),
        ("LOOK", "ARROWS / MOUSE"),
        ("FIRE", "F"),
        ("RELOAD", "R"),
        ("AMMO", "1 - 7"),
        ("PUMP", "P"),
        ("EXTINGUISH", "X"),
        ("BULKHEAD", "B / N"),
        ("REPAIR", "Y"),
        ("STATION", "E"),
        ("CHAT / STATIONS", "T / TAB"),
        ("MAP", "M"),
        ("PAUSE", "ESC"),
    ];
    let column_width = ((width - 56.0 - 16.0) * 0.5).max(140.0);
    for (row_index, pair) in rows.chunks(2).enumerate() {
        let mut cells = Row::new(
            x + 28.0,
            y + 56.0 + row_index as f32 * 26.0,
            18.0,
            column_width + 16.0,
        );
        for (column, (action, keys)) in pair.iter().enumerate() {
            let index = row_index * 2 + column;
            let (at, _) = cells.next(column_width);
            items.push(label(
                &style,
                &format!("controls_action_{index}"),
                action,
                at,
                Vec2::new(column_width * 0.6, 18.0),
                12.0,
                style.text_muted,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
            items.push(label(
                &style,
                &format!("controls_keys_{index}"),
                keys,
                Vec2::new(at.x + column_width * 0.6, at.y),
                Vec2::new(column_width * 0.4, 18.0),
                12.0,
                style.text,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
        }
    }
    items.push(label(
        &style,
        "content_note",
        "KEY REMAPPING IS NOT EDITABLE YET.",
        // Below the last row, not beside it: 13 entries make 7 rows, and
        // the note at 6 rows sat under the seventh row's text.
        Vec2::new(x + 28.0, y + 56.0 + 7.0 * 26.0 + 6.0),
        Vec2::new(width - 56.0, 18.0),
        11.0,
        style.text_dim,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
}

// ---------------------------------------------------------------- pause

/// One rail entry: the label plus the accent bar the active one draws (the
/// bar is the Nav type's selected marker).
pub fn category(
    style: &MenuStyle,
    screen: &MenuScreen,
    category: SettingsCategory,
    position: Vec2,
) -> MenuItem {
    let active = category == screen.settings_category;
    MenuItem::new(&category.item_name(), MenuItemType::Nav)
        .with_text(&category.name().to_uppercase())
        .with_position(position)
        .with_size(Vec2::new(220.0, 28.0))
        .with_text_size(if active { 18.0 } else { 16.0 })
        .with_text_color(if active { style.text } else { style.text_dim })
        .with_selected_text_color(style.text)
        .with_font(FONT_HEADING)
        .with_text_align(MenuTextAlign::Left)
        .with_colors(style.accent, style.accent, style.accent_dim)
}

pub fn background(style: &MenuStyle) -> Vec4 {
    style.screen_bg
}

pub fn back(screen: &mut MenuScreen) -> Option<MenuCommand> {
    screen.screen = screen.settings_return;
    if screen.screen == Screen::Paused {
        screen.focus_name("resume");
    } else {
        screen.focus_name("play");
    }
    Some(MenuCommand::Back)
}
