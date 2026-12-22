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
    let panel_width = (w * 0.30).clamp(300.0, 430.0);
    let panel_x = w - EDGE - panel_width;
    let table_right = (panel_x - 24.0).max(EDGE + 240.0);
    let table_width = (table_right - EDGE).max(200.0);
    let panel_y = 160.0;
    // The panel holds its own content down to the join button; shorter
    // windows get the floor rather than a squeezed layout, and the floor
    // still fits inside the minimum window size.
    let panel_height = (h - panel_y - 110.0).max(DETAILS_PANEL_HEIGHT);
    let table_top = 212.0;
    // The table's viewport: rows are clipped to it when the list is taller
    // than the window.
    let table_clip = [
        EDGE,
        table_top,
        table_width,
        (h - 120.0 - table_top).max(0.0),
    ];
    // The drawn window: a slice of the current tab's list. The window owns
    // the clamping, so a stale offset from before a refresh is harmless.
    let visible = screen.tab_entries();
    let window = ScrollWindow::new(
        screen.clamped_server_scroll(),
        screen.server_rows_visible(),
        visible.len(),
    );
    let scroll = window.offset();
    let rows_end = window.range().end;
    let rows = window.len();

    // The last two columns are sized by their content, not by taste:
    // "PLAYERS" and a right-aligned "PING" header plus its inset need the
    // room at the minimum window, or the header paints past its column.
    let name_w = table_width * 0.42;
    let map_w = table_width * 0.22;
    let mode_w = table_width * 0.18;
    let players_w = table_width * 0.10;
    let ping_w = table_width * 0.08;
    let map_x = EDGE + name_w;
    let mode_x = map_x + map_w;
    let players_x = mode_x + mode_w;
    let ping_x = players_x + players_w;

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
            "SERVER BROWSER",
            Vec2::new(EDGE, 48.0),
            Vec2::new(520.0, 48.0),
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
        // The table header band and columns. The tabs are appended just
        // below this block: they are focusable, and a loop builds them.
        panel(
            &style,
            "table_header_bg",
            Vec2::new(EDGE, 176.0),
            Vec2::new(table_width, 28.0),
            Vec4::new(0.028, 0.035, 0.045, 0.86),
        ),
        label(
            &style,
            "col_name",
            "SERVER NAME",
            Vec2::new(EDGE + 12.0, 180.0),
            Vec2::new(name_w - 20.0, 20.0),
            11.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Left,
        )
        .with_text_pad(4.0),
        label(
            &style,
            "col_map",
            "MAP",
            Vec2::new(map_x, 180.0),
            Vec2::new(map_w - 8.0, 20.0),
            11.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Left,
        )
        .with_text_pad(4.0),
        label(
            &style,
            "col_mode",
            "MODE",
            Vec2::new(mode_x, 180.0),
            Vec2::new(mode_w - 8.0, 20.0),
            11.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Left,
        )
        .with_text_pad(4.0),
        label(
            &style,
            "col_players",
            "PLAYERS",
            Vec2::new(players_x, 180.0),
            Vec2::new(players_w, 20.0),
            11.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Right,
        )
        .with_text_pad(4.0),
        label(
            &style,
            "col_ping",
            "PING",
            Vec2::new(ping_x, 180.0),
            Vec2::new(ping_w - 8.0, 20.0),
            11.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Right,
        )
        .with_text_pad(4.0),
    ];

    // Tabs: three views over the same table. Each is focusable — a click
    // switches the list and the underline marks the active view. The x
    // positions are thirds of the table, so on a narrow window the row
    // cannot slide under the details panel.
    let tab_step = table_width / 3.0;
    for (index, (tab, name, text)) in [
        (BrowserTab::Internet, "tab_internet", "INTERNET"),
        (BrowserTab::Favorites, "tab_favorites", "FAVORITES"),
        (BrowserTab::History, "tab_history", "HISTORY"),
    ]
    .into_iter()
    .enumerate()
    {
        items.push(
            MenuItem::new(name, MenuItemType::Tab)
                .with_text(text)
                .with_position(Vec2::new(EDGE + index as f32 * tab_step, 124.0))
                .with_size(Vec2::new((tab_step - 16.0).max(40.0), 28.0))
                .with_text_size(14.0)
                .with_text_color(if screen.browser_tab == tab {
                    style.text
                } else {
                    style.text_dim
                })
                .with_selected_text_color(style.accent_hover)
                .with_font(FONT_HEADING)
                .with_text_align(MenuTextAlign::Left)
                .with_colors(Vec4::ZERO, Vec4::ZERO, Vec4::ZERO)
                .with_active(screen.browser_tab == tab)
                .with_focusable(true),
        );
    }
    let active_tab = match screen.browser_tab {
        BrowserTab::Internet => 0,
        BrowserTab::Favorites => 1,
        BrowserTab::History => 2,
    };
    items.push(panel(
        &style,
        "tab_underline",
        Vec2::new(EDGE + active_tab as f32 * tab_step, 154.0),
        Vec2::new(96.0, 3.0),
        style.accent,
    ));

    if visible.is_empty() {
        // Each tab names its own emptiness: "no servers" is only the
        // Internet list's complaint, and the other two must not read
        // like a failed refresh.
        let (line, hint_line) = match screen.browser_tab {
            BrowserTab::Internet => (
                "NO SERVERS CONFIGURED",
                "SET RFS_SERVER OR START THE LOCAL SERVER, THEN REFRESH.",
            ),
            BrowserTab::Favorites => (
                "NO FAVORITE SERVERS",
                "PIN A SERVER WITH THE BUTTON IN ITS DETAILS.",
            ),
            BrowserTab::History => (
                "NO RECENT SESSIONS",
                "JOIN A SERVER AND IT WILL SHOW UP HERE.",
            ),
        };
        items.push(label(
            &style,
            "empty",
            line,
            Vec2::new(EDGE + 12.0, table_top + 12.0),
            Vec2::new(table_width - 24.0, 24.0),
            16.0,
            style.text_muted,
            FONT_HEADING,
            MenuTextAlign::Left,
        ));
        items.push(hint(
            &style,
            "empty_hint",
            hint_line,
            Vec2::new(EDGE + 12.0, table_top + 40.0),
            Vec2::new(table_width - 24.0, 18.0),
            MenuTextAlign::Left,
        ));
    } else {
        for (position, &index) in visible.iter().enumerate().skip(scroll).take(rows) {
            // The position names the row (`server_row_N` lives in the
            // tab's list); the index is where that row sits in `servers`.
            let server = &screen.servers[index];
            let selected = index == screen.selected_server;
            // `position` is the row's absolute number in the tab; the drawn
            // window starts at `scroll`, so the first visible row sits at
            // the top of the table no matter how far it scrolled.
            let y = table_top + (position - scroll) as f32 * (SERVER_ROW_HEIGHT + SERVER_ROW_GAP);
            let normal = if selected { ROW_SELECTED } else { ROW_BG };
            items.push(
                MenuItem::new(&format!("server_row_{position}"), MenuItemType::TableRow)
                    .with_text("")
                    .with_position(Vec2::new(EDGE, y))
                    .with_size(Vec2::new(table_width, SERVER_ROW_HEIGHT))
                    .with_colors(normal, ROW_FOCUS, normal)
                    // The table's own viewport: a row scrolled past it is
                    // neither painted nor clickable.
                    .with_clip(table_clip)
                    .with_focusable(true),
            );
            if selected {
                items.push(panel(
                    &style,
                    "row_accent",
                    Vec2::new(EDGE, y),
                    Vec2::new(ROW_ACCENT, SERVER_ROW_HEIGHT),
                    style.accent,
                ));
            } else {
                // Keep one accent item per row even when it is invisible:
                // a conditional item shifts every later index, and the
                // focus index must stay valid across a selection change.
                items.push(panel(
                    &style,
                    "row_accent",
                    Vec2::new(EDGE, y),
                    Vec2::new(ROW_ACCENT, SERVER_ROW_HEIGHT),
                    Vec4::ZERO,
                ));
            }
            let text_color = if selected {
                style.text
            } else {
                style.text_muted
            };
            let name = fit_text(
                Some(FONT_HEADING),
                &server.name,
                15.0,
                (name_w - 28.0).max(40.0),
            );
            items.push(label(
                &style,
                "row_name",
                &name,
                Vec2::new(EDGE + 14.0, y),
                Vec2::new((name_w - 20.0).max(40.0), SERVER_ROW_HEIGHT),
                15.0,
                text_color,
                FONT_HEADING,
                MenuTextAlign::Left,
            ));
            items.push(label(
                &style,
                "row_map",
                &fit_text(
                    Some(FONT_REGULAR),
                    &server.map,
                    12.0,
                    (map_w - 12.0).max(30.0),
                ),
                Vec2::new(map_x, y),
                Vec2::new((map_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                12.0,
                text_color,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
            items.push(label(
                &style,
                "row_mode",
                &fit_text(
                    Some(FONT_REGULAR),
                    &server.mode,
                    12.0,
                    (mode_w - 12.0).max(30.0),
                ),
                Vec2::new(mode_x, y),
                Vec2::new((mode_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                12.0,
                text_color,
                FONT_REGULAR,
                MenuTextAlign::Left,
            ));
            items.push(label(
                &style,
                "row_players",
                &server.player_label(),
                Vec2::new(players_x, y),
                Vec2::new((players_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                12.0,
                text_color,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ));
            items.push(label(
                &style,
                "row_ping",
                &server.ping_label(),
                Vec2::new(ping_x, y),
                Vec2::new((ping_w - 8.0).max(30.0), SERVER_ROW_HEIGHT),
                12.0,
                text_color,
                FONT_REGULAR,
                MenuTextAlign::Right,
            ));
        }
        if visible.len() > rows {
            items.push(hint(
                &style,
                "more",
                &format!("ROWS {}-{} OF {}", scroll + 1, rows_end, visible.len()),
                Vec2::new(EDGE + 12.0, table_top + rows as f32 * 56.0),
                Vec2::new(table_width - 24.0, 18.0),
                MenuTextAlign::Left,
            ));
        }
    }

    // Scrollbar: a slim thumb in the 24px gutter between the table and
    // the details panel, so the window's place in the list is readable
    // without the "ROWS" line. Both pieces are always pushed — coloured
    // to nothing when the list fits — because a conditional item would
    // shift every focus index below it.
    let track_x = table_right + 8.0;
    let track_top = table_top;
    let track_h = (rows as f32) * (SERVER_ROW_HEIGHT + SERVER_ROW_GAP) - SERVER_ROW_GAP;
    let total = visible.len().max(1);
    let scrollable = visible.len() > rows;
    items.push(panel(
        &style,
        "scroll_track",
        Vec2::new(track_x, track_top),
        Vec2::new(3.0, track_h.max(1.0)),
        if scrollable {
            Vec4::new(1.0, 1.0, 1.0, 0.06)
        } else {
            Vec4::ZERO
        },
    ));
    let thumb_h = if scrollable {
        track_h * rows as f32 / total as f32
    } else {
        track_h
    };
    // Linear against the scroll: at the start the thumb sits on the
    // track's first pixel, at the end on its last.
    let offset = if scrollable && total > rows {
        (scroll as f32 / (total - rows) as f32) * (track_h - thumb_h)
    } else {
        0.0
    };
    items.push(panel(
        &style,
        "scroll_thumb",
        Vec2::new(track_x, track_top + offset.max(0.0)),
        Vec2::new(3.0, thumb_h.max(1.0)),
        if scrollable {
            style.accent_dim
        } else {
            Vec4::ZERO
        },
    ));

    // Details panel: the selected row, enlarged. Everything below the
    // preview is driven by the same `ServerEntry`.
    items.push(panel(
        &style,
        "details",
        Vec2::new(panel_x, panel_y),
        Vec2::new(panel_width, panel_height),
        style.panel,
    ));
    items.push(panel(
        &style,
        "preview",
        Vec2::new(panel_x + 1.0, panel_y + 1.0),
        Vec2::new(panel_width - 2.0, 158.0),
        PANEL_DEEP,
    ));
    items.push(panel(
        &style,
        "preview_band",
        Vec2::new(panel_x + 1.0, panel_y + 1.0),
        Vec2::new(panel_width - 2.0, 3.0),
        style.accent_dim,
    ));

    // The panel describes the row the player can act on: the selected one
    // when this tab shows it, the tab's first row otherwise.
    let selected = screen
        .tab_shown_index()
        .and_then(|index| screen.servers.get(index))
        .cloned();
    let map_name = selected
        .as_ref()
        .map(|server| server.map.to_uppercase())
        .unwrap_or_else(|| "NO SERVER SELECTED".to_string());
    let mode_name = selected
        .as_ref()
        .map(|server| server.mode.to_uppercase())
        .unwrap_or_else(|| "—".to_string());
    let server_name = selected
        .as_ref()
        .map(|server| server.name.clone())
        .unwrap_or_else(|| "NO SERVER SELECTED".to_string());
    let address = selected
        .as_ref()
        .map(|server| server.address.clone())
        .unwrap_or_else(|| "—".to_string());

    items.push(label(
        &style,
        "preview_map",
        &fit_text(Some(FONT_HEADING), &map_name, 30.0, panel_width - 40.0),
        Vec2::new(panel_x + 20.0, panel_y + 40.0),
        Vec2::new(panel_width - 40.0, 40.0),
        30.0,
        style.text,
        FONT_HEADING,
        MenuTextAlign::Center,
    ));
    items.push(label(
        &style,
        "preview_mode",
        &fit_text(Some(FONT_HEADING), &mode_name, 13.0, panel_width - 40.0),
        Vec2::new(panel_x + 20.0, panel_y + 88.0),
        Vec2::new(panel_width - 40.0, 20.0),
        13.0,
        style.accent,
        FONT_HEADING,
        MenuTextAlign::Center,
    ));
    items.push(label(
        &style,
        "details_name",
        &fit_text(Some(FONT_HEADING), &server_name, 18.0, panel_width - 48.0),
        Vec2::new(panel_x + 24.0, panel_y + 176.0),
        Vec2::new(panel_width - 48.0, 26.0),
        18.0,
        style.text,
        FONT_HEADING,
        MenuTextAlign::Left,
    ));
    // The pin button shares the address's line, so the panel keeps its
    // height and the join button keeps its place. It is mouse-first: the
    // Favorites tab needs a pointer action, not a key binding.
    let pin_width = 150.0;
    let address_w = (panel_width - 48.0 - pin_width - 12.0).max(70.0);
    items.push(label(
        &style,
        "details_address",
        &fit_text(Some(FONT_REGULAR), &address, 12.0, address_w),
        Vec2::new(panel_x + 24.0, panel_y + 204.0),
        Vec2::new(address_w, 18.0),
        12.0,
        style.text_muted,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
    items.push(
        dark_button(
            &style,
            "favorite",
            if screen.shown_is_favorite() {
                "UNPIN FAVORITE"
            } else {
                "PIN FAVORITE"
            },
            Vec2::new(panel_x + panel_width - 24.0 - pin_width, panel_y + 204.0),
            Vec2::new(pin_width, 26.0),
        )
        .with_text_size(12.0)
        .with_enabled(selected.is_some()),
    );
    items.push(rule(
        &style,
        "details_rule",
        Vec2::new(panel_x + 24.0, panel_y + 232.0),
        panel_width - 48.0,
    ));

    let mut rows = Column::new(panel_x + 24.0, panel_y + 248.0, panel_width, 24.0);
    for (key, val) in [
        ("MAP", map_name.clone()),
        ("MODE", mode_name.clone()),
        (
            "PLAYERS",
            selected
                .as_ref()
                .map(ServerEntry::player_label)
                .unwrap_or_else(|| "—".to_string()),
        ),
        (
            "PING",
            selected
                .as_ref()
                .map(ServerEntry::ping_label)
                .unwrap_or_else(|| "—".to_string()),
        ),
    ] {
        let (at, _) = rows.next(18.0);
        items.extend(row(
            &style,
            "details_key",
            key,
            Vec2::new(panel_x + 24.0, at.y),
            120.0,
            "details_value",
            &val,
            Vec2::new(panel_x + 154.0, at.y),
            panel_width - 48.0 - 130.0,
            18.0,
        ));
    }

    let join_y = panel_y + panel_height - 24.0 - 46.0;
    // Dark ink reads on the accent fill; the disabled join keeps the
    // normal light label because its background falls back to the dark
    // disabled colour. "Nothing to join" is this tab's list being empty,
    // not the configuration: a pin-less Favorites tab joins nothing too.
    let joinable = selected.is_some();
    let join_ink = if joinable {
        style.text_on_accent
    } else {
        style.text
    };
    items.push(
        button(
            &style,
            "join",
            "JOIN SERVER",
            Vec2::new(panel_x + 24.0, join_y),
            Vec2::new(panel_width - 48.0, 46.0),
            style.accent,
            style.accent_hover,
            15.0,
        )
        .with_text_color(join_ink)
        .with_selected_text_color(join_ink)
        .with_enabled(joinable),
    );

    // Bottom bar: the browser's secondary actions live at the left edge,
    // the way the reference keeps Back out of the detail panel.
    let bottom_y = h - EDGE - 40.0;
    items.push(dark_button(
        &style,
        "back",
        "BACK",
        Vec2::new(EDGE, bottom_y),
        Vec2::new(150.0, 40.0),
    ));
    items.push(dark_button(
        &style,
        "refresh",
        "REFRESH",
        Vec2::new(EDGE + 166.0, bottom_y),
        Vec2::new(150.0, 40.0),
    ));
    items.push(label(
        &style,
        "server_count",
        &format!(
            "{} SERVER{}",
            visible.len(),
            if visible.len() == 1 { "" } else { "S" }
        ),
        Vec2::new(EDGE + 332.0, bottom_y + 12.0),
        Vec2::new(200.0, 16.0),
        11.0,
        style.text_dim,
        FONT_REGULAR,
        MenuTextAlign::Left,
    ));
    // The key hint only has room when the details panel stops short of
    // the bottom bar; on a short window the panel wins over a hint line.
    if panel_y + panel_height < h - EDGE - 24.0 {
        items.push(hint(
            &style,
            "browser_hint",
            "[↑↓/WHEEL] SELECT    [ENTER] JOIN    [ESC] BACK",
            Vec2::new(w - EDGE - 420.0, bottom_y + 12.0),
            Vec2::new(420.0, 16.0),
            MenuTextAlign::Right,
        ));
    }

    items
}

// -------------------------------------------------------------- settings

pub fn background(style: &MenuStyle) -> Vec4 {
    style.screen_bg
}

pub fn back(screen: &mut MenuScreen) -> Option<MenuCommand> {
    screen.screen = Screen::MainMenu;
    screen.focus_name("play");
    Some(MenuCommand::Back)
}
