//! The server browser's tabs, selection, scrolling and wheel.

use super::*;

#[test]
fn joining_connects_to_the_row_the_tab_shows() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        ServerEntry::new("10.0.0.1:7777"),
        ServerEntry::new("10.0.0.2:7777"),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser
    screen.select_server(1);
    // Only the first server is a favourite, so the Favourites tab shows it
    // while the selection still points at the second.
    screen.favorites.push("10.0.0.1:7777".into());
    screen.set_browser_tab(BrowserTab::Favorites);
    assert_eq!(screen.tab_shown_index(), Some(0));

    screen.focus_name("join");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );
    assert_eq!(
        screen.selected_server_index(),
        0,
        "the join must name the row the tab showed, not the stale selection"
    );
}

/// A server with its own address: Favorites and History key on the
/// address, so a list of identically addressed servers cannot tell them
/// apart. `named_server` is fine for layout, this is for tab semantics.
#[test]
fn a_refresh_keeps_the_selected_server_by_address() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        distinct_server(0),
        distinct_server(1),
        distinct_server(2),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser
    screen.select_server(2);
    let address = screen.selected_address().expect("a row").to_string();
    // The refreshed list arrives in another order: the index means
    // nothing, the address does.
    screen.set_servers(vec![
        distinct_server(2),
        distinct_server(0),
        distinct_server(1),
    ]);
    assert_eq!(
        screen.selected_address(),
        Some(address.as_str()),
        "the selection must follow the server, not the row number"
    );
}

#[test]
fn each_tab_filters_the_table_and_names_its_own_empty_state() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![distinct_server(0), distinct_server(1)]);
    screen.handle(MenuInput::Activate); // Play -> browser

    // The Internet tab shows both rows.
    let (menu, _) = compiled(&screen);
    assert!(menu.items.iter().any(|item| item.name == "server_row_1"));

    // Favorites and History start empty and must complain in their own
    // words rather than pretending the refresh failed.
    assert_eq!(click(&mut screen, "tab_favorites"), None);
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "empty").text, "NO FAVORITE SERVERS");
    assert!(
        !item(&menu, "join").enabled,
        "an empty Favorites tab has nothing to join"
    );

    assert_eq!(click(&mut screen, "tab_history"), None);
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "empty").text, "NO RECENT SESSIONS");

    // Back on the Internet tab, pin the first server with the panel's
    // own button — a click, not a key: the Favorites tab must work
    // without a binding behind it.
    assert_eq!(click(&mut screen, "tab_internet"), None);
    assert_eq!(click(&mut screen, "favorite"), None);
    assert_eq!(
        item(&compiled(&screen).0, "favorite").text,
        "UNPIN FAVORITE"
    );

    // Favorites now shows exactly the pinned server.
    assert_eq!(click(&mut screen, "tab_favorites"), None);
    let (menu, _) = compiled(&screen);
    assert!(menu.items.iter().any(|item| item.name == "server_row_0"));
    assert!(
        !menu.items.iter().any(|item| item.name == "server_row_1"),
        "only the pinned server belongs on Favorites"
    );
    assert!(item(&menu, "join").enabled);
    assert_eq!(item(&menu, "server_count").text, "1 SERVER");
    // Two of two rows are drawn, so the thumb covers its whole track —
    // there is nothing to scroll.
    assert_eq!(
        item(&menu, "scroll_thumb").size.y,
        item(&menu, "scroll_track").size.y
    );
}

#[test]
fn pinning_survives_a_refresh_and_unpins_with_the_same_button() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![distinct_server(0), distinct_server(1)]);
    screen.handle(MenuInput::Activate); // Play -> browser
    let address = screen.servers[0].address.clone();

    assert_eq!(click(&mut screen, "favorite"), None);
    assert_eq!(screen.favorites, vec![address.clone()]);

    // A refresh rebuilds every row; the pin is keyed by address, so it
    // must not depend on the server landing in the same slot.
    screen.set_servers(vec![distinct_server(1), distinct_server(0)]);
    assert_eq!(screen.favorites, vec![address]);

    // The pin still reads when the pinned server is looked at again —
    // it now sits at the second row.
    screen.focus_name("server_row_1");
    assert_eq!(
        item(&compiled(&screen).0, "favorite").text,
        "UNPIN FAVORITE"
    );

    // The same button takes the pin away again.
    assert_eq!(click(&mut screen, "favorite"), None);
    assert!(screen.favorites.is_empty());
    assert_eq!(item(&compiled(&screen).0, "favorite").text, "PIN FAVORITE");
}

#[test]
fn history_lists_joins_most_recent_first() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        distinct_server(0),
        distinct_server(1),
        distinct_server(2),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser

    // Join server 0, abandon the attempt, come back to the table and
    // join server 2 — exactly what a player bouncing between servers does.
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );
    screen.screen = Screen::ServerBrowser;
    screen.focus_name("server_row_2");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );
    screen.screen = Screen::ServerBrowser;

    assert_eq!(
        screen.history,
        vec![
            screen.servers[2].address.clone(),
            screen.servers[0].address.clone(),
        ],
        "the newest join leads, the older one is kept behind it"
    );

    // The tab walks the recorded addresses back to rows: newest first.
    screen.focus_name("tab_history");
    assert_eq!(screen.handle(MenuInput::Activate), None);
    assert_eq!(screen.tab_entries(), vec![2, 0]);
    let (menu, _) = compiled(&screen);
    assert!(menu.items.iter().any(|item| item.name == "server_row_1"));
    assert!(!menu.items.iter().any(|item| item.name == "server_row_2"));
    assert_eq!(item(&menu, "details_name").text, "SERVER 2");
}

#[test]
fn an_empty_tab_clears_the_details_and_disables_join() {
    let mut screen = MenuScreen::new();
    screen.set_screen_size(960.0, 640.0);
    screen.set_servers(vec![distinct_server(0)]);
    screen.handle(MenuInput::Activate); // Play -> browser
    assert_eq!(click(&mut screen, "tab_favorites"), None);

    let (menu, _) = compiled(&screen);
    assert!(
        !item(&menu, "join").enabled,
        "nothing is shown, nothing joins"
    );
    assert!(
        !item(&menu, "favorite").enabled,
        "there is no server to pin from an empty list"
    );
    let values: Vec<&str> = menu
        .items
        .iter()
        .filter(|item| item.name == "details_value")
        .map(|item| item.text.as_str())
        .collect();
    assert!(
        values[0].starts_with("NO SERVER"),
        "the detail rows must not keep the previous tab's server: {values:?}"
    );
    assert_eq!(
        &values[1..],
        ["—", "—", "—"],
        "players and ping have nothing to show either"
    );
}

#[test]
fn the_server_list_scrolls_to_reach_every_row() {
    let mut screen = MenuScreen::new();
    screen.set_screen_size(960.0, 640.0);
    screen.set_servers((0..10).map(distinct_server).collect());
    screen.handle(MenuInput::Activate); // Play -> browser

    let rows_visible = screen.server_rows_visible();
    assert!(
        rows_visible < 10,
        "the table must actually need a scroll, got {rows_visible} rows"
    );

    // The gutter scrollbar starts at the top of its track, with a thumb
    // as tall as the share of the list the window shows (five of ten).
    let (menu, _) = compiled(&screen);
    let track = item(&menu, "scroll_track");
    let thumb = item(&menu, "scroll_thumb");
    let (track_y, track_h, thumb_y) = (track.position.y, track.size.y, thumb.position.y);
    assert_eq!(thumb_y, track_y, "no scroll yet");
    assert!(
        (thumb.size.y - track_h * rows_visible as f32 / 10.0).abs() < 1.0,
        "thumb {} should cover {rows_visible}/10 of the track {track_h}",
        thumb.size.y
    );

    // Walk down through all ten servers: the window slides with the
    // highlight, so no server is unreachable on a minimum-size window.
    for step in 1..10 {
        screen.handle(MenuInput::Down);
        let (menu, _) = compiled(&screen);
        assert_eq!(
            menu.items[menu.selected_index].name,
            format!("server_row_{step}"),
            "Down from row {} must land on row {step}",
            step - 1
        );
    }
    assert_eq!(screen.selected_server_index(), 9);
    assert_eq!(screen.server_scroll, 10 - rows_visible);

    let (menu, _) = compiled(&screen);
    assert_eq!(
        item(&menu, "more").text,
        format!("ROWS {}-10 OF 10", rows_visible + 1)
    );
    assert!(
        !menu.items.iter().any(|item| item.name == "server_row_0"),
        "scrolled-out rows must leave the list, not pile up below it"
    );
    // The drawn window starts at the top of the table whatever the scroll:
    // rows are laid out by their place in the window, not by their
    // absolute number (which pushed every row down by scroll * pitch).
    let first_visible = item(&menu, &format!("server_row_{}", screen.server_scroll));
    let last_visible = item(
        &menu,
        &format!("server_row_{}", screen.server_scroll + rows_visible - 1),
    );
    assert!(
        first_visible.position.y + first_visible.size.y < 640.0,
        "the first visible row is off screen at y {}",
        first_visible.position.y
    );
    assert!(
        last_visible.position.y + last_visible.size.y <= 640.0,
        "the last visible row ends at {} on a 640-high window",
        last_visible.position.y + last_visible.size.y
    );

    // Up walks back the same way. Row 8 is still inside the window, so
    // the range does not move; four more steps push the highlight above
    // the window and it slides down with it.
    screen.handle(MenuInput::Up);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_8");
    assert_eq!(
        item(&menu, "more").text,
        format!("ROWS {}-10 OF 10", rows_visible + 1)
    );
    for _ in 0..4 {
        screen.handle(MenuInput::Up);
    }
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_4");
    assert_eq!(
        item(&menu, "more").text,
        format!("ROWS {}-9 OF 10", rows_visible)
    );

    // The thumb followed the window down its track.
    let thumb = item(&menu, "scroll_thumb");
    assert!(
        thumb.position.y > track_y + thumb.size.y * 0.5,
        "thumb should have moved down: {} vs track {track_y}",
        thumb.position.y
    );
    assert!(
        thumb.position.y + thumb.size.y <= track_y + track_h + 0.5,
        "thumb must stay inside its track"
    );
}

#[test]
fn the_wheel_scrolls_the_table_and_keeps_join_armed() {
    let mut screen = MenuScreen::new();
    screen.set_screen_size(960.0, 640.0);
    screen.set_servers((0..10).map(distinct_server).collect());
    screen.handle(MenuInput::Activate); // Play -> browser, focus on row 0

    // One line down walks the highlight like the arrow keys.
    assert_eq!(screen.handle(MenuInput::Wheel(1.0)), None);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_1");

    // A hard flick clamps at the last row: the wheel never wraps onto
    // the buttons below the table the way the arrow keys may.
    screen.handle(MenuInput::Wheel(50.0));
    assert_eq!(screen.selected_server_index(), 9);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_9");

    // Wheel-up clamps at the first row instead of wrapping either.
    screen.handle(MenuInput::Wheel(-50.0));
    assert_eq!(screen.selected_server_index(), 0);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_0");

    // A trackpad's half lines add up rather than rounding to nothing.
    screen.handle(MenuInput::Wheel(0.5));
    assert_eq!(screen.selected_server_index(), 0);
    screen.handle(MenuInput::Wheel(0.5));
    assert_eq!(screen.selected_server_index(), 1);

    // With Join focused the wheel browses servers while Enter stays on
    // Join — and joins the row the wheel stopped on.
    screen.focus_name("join");
    assert_eq!(screen.handle(MenuInput::Wheel(1.0)), None);
    assert_eq!(screen.selected_server_index(), 2);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "join");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );

    // Elsewhere the wheel has nothing to scroll and changes no focus.
    let mut settings = MenuScreen::new();
    settings.handle(MenuInput::Down);
    settings.handle(MenuInput::Activate);
    let focus_before = settings.focus;
    assert_eq!(settings.handle(MenuInput::Wheel(3.0)), None);
    assert_eq!(settings.focus, focus_before);
}

/// A failed attempt must not leave the row claiming to be live: Internet is a
/// directory of servers that answer, so it drops; Favorites keeps the record
/// and names it OFFLINE. Refresh brings it back fresh.
#[test]
fn a_failed_attempt_hides_the_server_from_internet_but_not_from_favorites() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![distinct_server(0)]);
    screen.handle(MenuInput::Activate); // Play -> browser
    let address = screen.servers()[0].address.clone();
    screen.favorites.push(address);

    screen.mark_selected_server_offline();

    assert!(screen.servers()[0].offline);
    assert_eq!(screen.servers()[0].ping_label(), "OFFLINE");
    assert_eq!(
        screen.tab_shown_index(),
        None,
        "an offline row is not part of the Internet directory"
    );

    screen.set_browser_tab(BrowserTab::Favorites);
    assert_eq!(
        screen.tab_shown_index(),
        Some(0),
        "Favorites keeps the record"
    );

    // Refresh rebuilds from the configured source: the row is fresh again.
    screen.set_servers(vec![distinct_server(0)]);
    screen.set_browser_tab(BrowserTab::Internet);
    assert_eq!(screen.tab_shown_index(), Some(0));
    assert!(!screen.servers()[0].offline);
}
