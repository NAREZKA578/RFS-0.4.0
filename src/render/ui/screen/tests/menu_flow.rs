//! The screen state machine: entry flow, pause, chat, the station picker and
//! the per-button coverage.

use super::*;

#[test]
fn the_main_menu_is_a_full_screen_nav_over_the_live_scene() {
    let screen = MenuScreen::new();
    let (menu, commands) = compiled(&screen);

    assert!(menu.position.abs_diff_eq(Vec2::ZERO, 1e-4));
    assert!(menu.size.abs_diff_eq(Vec2::new(1280.0, 720.0), 1e-4));
    assert!(menu.scrim.is_none(), "the background is the wash");
    assert!(menu.title.is_empty(), "the logo item is the title");
    assert!(menu.background_color.w < 1.0, "the scene must show through");

    let play = item(&menu, "play");
    assert_eq!(play.text, "PLAY");
    assert_eq!(play.item_type, MenuItemType::Nav);
    assert_eq!(play.font.as_deref(), Some(FONT_HEADING));
    assert_eq!(play.text_size, Some(NAV_TEXT_SIZE));
    assert_eq!(item(&menu, "settings").text, "SETTINGS");
    assert_eq!(item(&menu, "quit").text, "QUIT");
    assert_eq!(menu.selected_index, index_of(&screen, "play"));

    // The nav sits in the lower-left, one pitch apart.
    assert_eq!(play.position.x, EDGE);
    let settings = item(&menu, "settings");
    assert!((settings.position.y - play.position.y - NAV_PITCH).abs() < 1e-4);

    // The first drawn command is the full-screen wash (the menu opens
    // with its clip rectangle, which draws nothing).
    match &commands[1] {
        UiCommand::Rectangle {
            x,
            y,
            width,
            height,
            ..
        } => assert_eq!((*x, *y, *width, *height), (0.0, 0.0, 1280.0, 720.0)),
        other => panic!("expected the background, got {other:?}"),
    }
}

#[test]
fn play_opens_the_server_browser_not_the_connection() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![ServerEntry::new("127.0.0.1:7777")]);

    assert_eq!(screen.handle(MenuInput::Activate), None);
    assert_eq!(screen.screen(), Screen::ServerBrowser);

    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "server_row_0").text, "");
    assert!(item(&menu, "server_row_0").focusable);
    assert_eq!(menu.selected_index, index_of(&screen, "server_row_0"));
    assert_eq!(item(&menu, "join").text, "JOIN SERVER");
    assert_eq!(item(&menu, "join").text_color, Some(TEXT_ON_ACCENT));
    assert_eq!(
        item(&menu, "join").selected_text_color,
        Some(TEXT_ON_ACCENT)
    );
}

#[test]
fn joining_the_selected_server_starts_the_loading_screen() {
    let mut screen = enter_server_browser();
    screen.select_server(0);

    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );
    assert_eq!(screen.screen(), Screen::Connecting);
    assert_eq!(screen.loading_name(), "OPEN SEA");
    assert_eq!(screen.loading_mode(), "NAVAL DOMINATION");
    assert_eq!(screen.loading_server(), "RFS DEDICATED SERVER");
}

#[test]
fn the_server_browser_lists_every_configured_server_and_selects_with_focus() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        ServerEntry::new("127.0.0.1:7777")
            .with_name("HOME WATERS")
            .with_map("NORTH SEA")
            .with_mode("CONQUEST"),
        ServerEntry::new("10.0.0.5:7777")
            .with_name("FAR FLEET")
            .with_map("CORAL PASS")
            .with_mode("DOMINATION")
            .with_ping(Some(42)),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser

    let (menu, _) = compiled(&screen);
    // The rows are table rows now (the Phase 2 component), not bare panels;
    // the geometry and behaviour are otherwise unchanged.
    assert_eq!(
        item(&menu, "server_row_0").item_type,
        MenuItemType::TableRow
    );
    assert_eq!(
        item(&menu, "server_row_1").item_type,
        MenuItemType::TableRow
    );
    assert_eq!(item(&menu, "details_name").text, "HOME WATERS");
    assert_eq!(item(&menu, "preview_map").text, "NORTH SEA");

    // Down moves to the second row and the details panel follows it.
    screen.handle(MenuInput::Down);
    assert_eq!(screen.selected_server_index(), 1);
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "details_name").text, "FAR FLEET");
    assert_eq!(item(&menu, "preview_map").text, "CORAL PASS");
    assert!(
        menu.items.iter().any(|item| item.text == "42 MS"),
        "the ping row must show the configured ping"
    );
}

#[test]
fn clicking_a_server_row_selects_and_joins_it() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        ServerEntry::new("127.0.0.1:7777")
            .with_name("HOME WATERS")
            .with_map("NORTH SEA")
            .with_mode("CONQUEST"),
        ServerEntry::new("10.0.0.5:7777")
            .with_name("FAR FLEET")
            .with_map("CORAL PASS")
            .with_mode("DOMINATION"),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser
    let (menu, _) = compiled(&screen);
    let row = item(&menu, "server_row_1");
    let point = row.position + row.size * 0.5;

    assert_eq!(
        screen.handle(MenuInput::PointerPressed(point)),
        Some(MenuCommand::StartGame),
        "the row under the pointer is the row that joins"
    );
    assert_eq!(screen.selected_server_index(), 1);
    assert_eq!(screen.loading_name(), "CORAL PASS");
    assert_eq!(screen.loading_mode(), "DOMINATION");
    assert_eq!(screen.loading_server(), "FAR FLEET");
}

#[test]
fn returning_to_the_browser_focus_and_selection_agree() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        ServerEntry::new("127.0.0.1:7777")
            .with_name("HOME WATERS")
            .with_map("NORTH SEA")
            .with_mode("CONQUEST"),
        ServerEntry::new("10.0.0.5:7777")
            .with_name("FAR FLEET")
            .with_map("CORAL PASS")
            .with_mode("DOMINATION"),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser
    screen.handle(MenuInput::Down); // select FAR FLEET
    assert_eq!(screen.selected_server_index(), 1);
    assert_eq!(
        screen.handle(MenuInput::Activate), // Join FAR FLEET
        Some(MenuCommand::StartGame)
    );

    screen.connect_failed("Could not connect: timed out");
    screen.handle(MenuInput::Activate); // Return to browser

    assert_eq!(screen.screen(), Screen::ServerBrowser);
    assert_eq!(
        screen.selected_server_index(),
        1,
        "the selected server must survive the failed attempt"
    );
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "details_name").text, "FAR FLEET");
    assert_eq!(
        menu.items[menu.selected_index].name, "server_row_1",
        "focus and the details panel must point at the same row"
    );
}

#[test]
fn refresh_is_reachable_and_returns_its_command() {
    let mut screen = enter_server_browser();
    let index = index_of(&screen, "refresh");
    let (menu, _) = compiled(&screen);
    let item = &menu.items[index];
    let point = item.position + item.size * 0.5;
    assert_eq!(
        screen.handle(MenuInput::PointerPressed(point)),
        Some(MenuCommand::RefreshServers)
    );
    assert_eq!(screen.screen(), Screen::ServerBrowser);
}

#[test]
fn an_empty_browser_disables_join_and_focuses_refresh() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Activate); // Play -> empty browser

    let (menu, _) = compiled(&screen);
    assert!(!item(&menu, "join").enabled, "nothing to join");
    assert_eq!(
        item(&menu, "join").text_color,
        Some(crate::render::ui::style::TEXT),
        "the disabled join needs the light label on its dark fill"
    );
    assert_eq!(item(&menu, "empty").text, "NO SERVERS CONFIGURED");
    assert_eq!(
        menu.items[menu.selected_index].name, "refresh",
        "the first action must be usable"
    );
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::RefreshServers)
    );
}

#[test]
fn back_from_the_browser_returns_to_the_main_menu() {
    let mut screen = enter_server_browser();
    assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::MainMenu);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "play");
}

#[test]
fn escape_pauses_and_resumes() {
    let mut screen = enter_loading();
    screen.connect_succeeded();

    screen.open_pause();
    assert_eq!(screen.screen(), Screen::Paused);
    assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Resume));
    assert_eq!(screen.screen(), Screen::Playing);
}

#[test]
fn settings_returns_to_the_screen_it_came_from() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![ServerEntry::new("127.0.0.1:7777")]);
    screen.handle(MenuInput::Down); // SETTINGS
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::OpenSettings)
    );
    assert_eq!(screen.screen(), Screen::Settings);
    assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::MainMenu);

    // The same Settings item is reachable from pause, and Back must go
    // back there rather than to the main menu.
    screen.handle(MenuInput::Activate); // Play -> browser
    screen.handle(MenuInput::Activate); // Join -> connecting
    screen.connect_succeeded();
    screen.open_pause();
    screen.handle(MenuInput::Down); // SETTINGS
    screen.handle(MenuInput::Activate);
    assert_eq!(screen.screen(), Screen::Settings);
    screen.handle(MenuInput::Back);
    assert_eq!(screen.screen(), Screen::Paused);
}

#[test]
fn left_and_right_choose_a_pause_row() {
    let mut screen = playing();
    screen.open_pause();
    screen.focus_name("resume");
    assert_eq!(screen.handle(MenuInput::Right), Some(MenuCommand::Resume));
    assert_eq!(screen.screen(), Screen::Playing);
}

#[test]
fn the_full_screen_menu_rebuilds_on_resize() {
    let mut screen = MenuScreen::new();
    screen.set_screen_size(1920.0, 1080.0);
    let mut model = UiModel::new();
    screen.sync(&mut model);
    let menu = model.menu.unwrap();
    assert!(menu.size.abs_diff_eq(Vec2::new(1920.0, 1080.0), 1e-4));
    let play = menu.items.iter().find(|item| item.name == "play").unwrap();
    assert_eq!(play.position.x, EDGE, "the nav stays on the left margin");
    assert!(play.position.y > 500.0, "the nav stays near the bottom");
}

#[test]
fn the_pause_menu_uses_nav_rows_and_returns_commands() {
    let mut screen = enter_loading();
    screen.connect_succeeded();
    screen.open_pause();

    let (menu, _) = compiled(&screen);
    let resume = item(&menu, "resume");
    assert_eq!(resume.item_type, MenuItemType::Nav);
    assert_eq!(resume.text, "RESUME");
    assert_eq!(menu.items[menu.selected_index].name, "resume");

    // Disconnect leaves the session; the state machine goes to the main
    // menu and asks the owner to stop the link.
    let disconnect = index_of(&screen, "disconnect");
    screen.focus = disconnect;
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::QuitToMenu)
    );
    assert_eq!(screen.screen(), Screen::MainMenu);
}

#[test]
fn the_chat_line_opens_types_and_goes_away() {
    let mut screen = playing();
    assert!(!screen.chat_open());
    screen.open_chat();
    assert!(screen.chat_open());
    screen.push_chat("all hands");
    screen.push_chat("!\n"); // control characters are dropped
    assert_eq!(screen.chat_text(), Some("all hands!"));

    let (menu, _) = compiled(&screen);
    // The prompt and the typed text are one label: the input's
    // `input_text` would replace the prompt instead of following it.
    assert_eq!(item(&menu, "chat_line").text, "SAY: all hands!");
    assert_eq!(item(&menu, "chat_line").input_text, "");

    screen.backspace_chat();
    assert_eq!(screen.chat_text(), Some("all hands"));
    assert_eq!(screen.take_chat(), Some("all hands".to_string()));
    assert!(!screen.chat_open(), "taking the line closes it");

    screen.open_chat();
    for _ in 0..MenuScreen::CHAT_MAX_CHARS + 10 {
        screen.push_chat("x");
    }
    assert_eq!(
        screen.chat_text().expect("open").chars().count(),
        MenuScreen::CHAT_MAX_CHARS,
        "the field is capped while typing"
    );
    screen.close_chat();
    assert!(!screen.chat_open());

    // The log survives the input line and is capped.
    screen.push_chat_log("hello".to_string());
    let (menu, _) = compiled(&screen);
    assert!(menu.items.iter().any(|row| row.text == "hello"));
    for index in 0..MenuScreen::CHAT_LOG_LINES + 4 {
        screen.push_chat_log(format!("line {index}"));
    }
    assert_eq!(screen.chat_log().len(), MenuScreen::CHAT_LOG_LINES);
    assert!(!screen.chat_log().contains(&"hello".to_string()));
}

#[test]
fn the_station_picker_skips_unusable_posts_and_names_its_choice() {
    let mut screen = playing();
    screen.set_station_rows(vec![
        StationRow {
            id: 200,
            label: "GUN #200 occupied".into(),
            enabled: false,
        },
        StationRow {
            id: 201,
            label: "HELM #201 free".into(),
            enabled: true,
        },
        StationRow {
            id: 202,
            label: "PUMP #202 free".into(),
            enabled: true,
        },
    ]);
    screen.open_picker();
    assert!(screen.picker_open());
    assert_eq!(
        screen.picker_selected(),
        Some(201),
        "the picker opens on the first usable post"
    );

    // Moving up from 201 skips the disabled row 200 and wraps to 202.
    assert_eq!(screen.handle(MenuInput::Up), None);
    assert_eq!(screen.picker_selected(), Some(202));

    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::EnterStation(202))
    );
    assert!(!screen.picker_open(), "choosing closes the picker");

    screen.open_picker();
    assert_eq!(screen.handle(MenuInput::Back), None);
    assert!(!screen.picker_open());
}

#[test]
fn a_focused_volume_slider_moves_its_bus() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    screen.focus_name("category_audio"); // the buses live behind it
    screen.handle(MenuInput::Activate);
    screen.focus_name("volume_sfx");
    // Start below the ceiling, or "right" would have nowhere to go.
    screen.mixer_mut().set_volume(AudioGroup::Sfx, 0.5);
    let before = screen.mixer().settings(AudioGroup::Sfx).volume();

    let command = screen.handle(MenuInput::Right).expect("the slider moved");
    assert_eq!(command, MenuCommand::GroupVolumeChanged(AudioGroup::Sfx));
    assert!(
        (screen.mixer().settings(AudioGroup::Sfx).volume() - (before + WAVE_STEP)).abs() < 1e-6
    );
    assert_eq!(
        screen.mixer().settings(AudioGroup::Master).volume(),
        1.0,
        "only the focused bus moves"
    );
}

#[test]
fn every_main_menu_and_settings_button_works() {
    let mut screen = MenuScreen::new();
    assert_eq!(
        click(&mut screen, "settings"),
        Some(MenuCommand::OpenSettings)
    );
    assert_eq!(screen.screen(), Screen::Settings);
    assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::MainMenu);

    assert_eq!(click(&mut screen, "play"), None);
    assert_eq!(screen.screen(), Screen::ServerBrowser);
    assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::MainMenu);

    assert_eq!(click(&mut screen, "quit"), Some(MenuCommand::Quit));
    assert_eq!(screen.screen(), Screen::MainMenu);
    assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Quit));
}

#[test]
fn every_server_browser_button_works() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![named_server("HOME WATERS"), named_server("FAR FLEET")]);
    screen.handle(MenuInput::Activate); // Play -> browser

    // Hovering a row selects it without joining; the Join button then
    // uses that row, not the first one.
    let (menu, _) = compiled(&screen);
    let row = item(&menu, "server_row_1");
    let point = row.position + row.size * 0.5;
    assert_eq!(screen.handle(MenuInput::PointerMoved(point)), None);
    assert_eq!(screen.selected_server_index(), 1);
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "details_name").text, "FAR FLEET");

    assert_eq!(click(&mut screen, "join"), Some(MenuCommand::StartGame));
    assert_eq!(screen.screen(), Screen::Connecting);
    assert_eq!(screen.loading_server(), "FAR FLEET");
    assert_eq!(
        click(&mut screen, "cancel"),
        Some(MenuCommand::CancelConnect)
    );
    assert_eq!(screen.screen(), Screen::ServerBrowser);

    assert_eq!(
        click(&mut screen, "refresh"),
        Some(MenuCommand::RefreshServers)
    );
    assert_eq!(screen.screen(), Screen::ServerBrowser);
    assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::MainMenu);

    // With no configured server Join is disabled and a click on it must
    // not do anything; Refresh is the usable first action.
    let mut empty = MenuScreen::new();
    empty.handle(MenuInput::Activate); // Play -> empty browser
    assert_eq!(click(&mut empty, "join"), None);
    assert_eq!(empty.screen(), Screen::ServerBrowser);
    assert_eq!(
        empty.handle(MenuInput::Activate),
        Some(MenuCommand::RefreshServers)
    );
}

#[test]
fn every_pause_button_works() {
    let mut screen = playing();
    screen.open_pause();
    assert_eq!(click(&mut screen, "resume"), Some(MenuCommand::Resume));
    assert_eq!(screen.screen(), Screen::Playing);

    screen.open_pause();
    assert_eq!(
        click(&mut screen, "settings"),
        Some(MenuCommand::OpenSettings)
    );
    assert_eq!(screen.screen(), Screen::Settings);
    assert_eq!(click(&mut screen, "back"), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::Paused);

    assert_eq!(
        click(&mut screen, "disconnect"),
        Some(MenuCommand::QuitToMenu)
    );
    assert_eq!(screen.screen(), Screen::MainMenu);

    let mut screen = playing();
    screen.open_pause();
    assert_eq!(click(&mut screen, "exit"), Some(MenuCommand::Quit));
}

#[test]
fn every_loading_and_failure_button_works() {
    let mut screen = enter_loading();
    assert_eq!(
        click(&mut screen, "cancel"),
        Some(MenuCommand::CancelConnect)
    );
    assert_eq!(screen.screen(), Screen::ServerBrowser);

    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );
    screen.connect_failed("Could not connect: no answer");
    assert_eq!(screen.screen(), Screen::ConnectFailed);
    assert_eq!(click(&mut screen, "return"), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::ServerBrowser);
}

#[test]
fn clicking_the_wave_slider_sets_the_value_under_the_pointer() {
    let mut screen = MenuScreen::new();
    assert_eq!(
        click(&mut screen, "settings"),
        Some(MenuCommand::OpenSettings)
    );

    let (menu, _) = compiled(&screen);
    let slider = item(&menu, "wave_height");
    let point = Vec2::new(
        slider.position.x + slider.size.x * 0.25,
        slider.position.y + slider.size.y * 0.5,
    );
    match screen.handle(MenuInput::PointerPressed(point)) {
        Some(MenuCommand::WaveHeightChanged(value)) => {
            assert!((value - 0.25).abs() < 1e-4, "got {value}");
        }
        other => panic!("expected the slider command, got {other:?}"),
    }
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "wave_value").text, "25%");
    assert_eq!(menu.items[menu.selected_index].name, "wave_height");
    assert_eq!(
        item(&menu, "wave_height").selected_color,
        ACCENT_HOVER,
        "the focused slider must be visibly brighter"
    );

    let slider = item(&menu, "wave_height");
    let point = Vec2::new(
        slider.position.x + slider.size.x * 0.75,
        slider.position.y + slider.size.y * 0.5,
    );
    match screen.handle(MenuInput::PointerPressed(point)) {
        Some(MenuCommand::WaveHeightChanged(value)) => {
            assert!((value - 0.75).abs() < 1e-4, "got {value}");
        }
        other => panic!("expected the slider command, got {other:?}"),
    }
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "wave_value").text, "75%");
}

#[test]
fn every_control_is_reachable_with_arrow_keys() {
    let mut main = MenuScreen::new();
    assert_eq!(reachable_names(&mut main), vec!["play", "settings", "quit"]);

    let mut browser = MenuScreen::new();
    browser.set_servers(vec![named_server("HOME WATERS"), named_server("FAR FLEET")]);
    browser.handle(MenuInput::Activate);
    assert_eq!(
        reachable_names(&mut browser),
        vec![
            "server_row_0",
            "server_row_1",
            "favorite",
            "join",
            "back",
            "refresh",
            "tab_internet",
            "tab_favorites",
            "tab_history",
        ]
    );

    let mut settings = MenuScreen::new();
    settings.handle(MenuInput::Down);
    settings.handle(MenuInput::Activate);
    // Down from the open category enters its panel; the rest of the rail
    // is a ring, so the walk from the first entry visits the panel first
    // and the rail again after the Back button.
    settings.focus_name("category_gameplay");
    assert_eq!(
        reachable_names(&mut settings),
        vec![
            "category_gameplay",
            "wave_height",
            "language",
            "compass_anchor",
            "back",
            "category_gameplay",
            "wave_height",
            "language",
        ]
    );
    // The audio tab swaps the gameplay control for every bus, and the
    // wave slider is gone from the walk entirely.
    settings.focus_name("category_audio");
    settings.handle(MenuInput::Activate);
    let names = reachable_names(&mut settings);
    for group in AudioGroup::ALL {
        assert!(
            names.contains(&format!("volume_{}", group.name())),
            "{} is not reachable",
            group.name()
        );
    }
    assert!(!names.contains(&"wave_height".to_string()));

    // The video tab's toggles are on the walk as well — and only the
    // gameplay slider leaves it.
    settings.focus_name("category_video");
    settings.handle(MenuInput::Activate);
    let names = reachable_names(&mut settings);
    for control in ["fxaa_toggle", "bloom_toggle", "back"] {
        assert!(
            names.contains(&control.to_string()),
            "{control} is not reachable on the video panel"
        );
    }
    assert!(!names.contains(&"wave_height".to_string()));
    assert!(!names.contains(&"volume_master".to_string()));

    // The controls tab is read-only: the rail and Back, nothing else —
    // a control that cannot be activated must not sit in the walk.
    settings.focus_name("category_controls");
    settings.handle(MenuInput::Activate);
    // The rail is a ring: from the controls tab the other categories are
    // on the upward walk, not the downward one.
    let mut names = reachable_names(&mut settings);
    names.extend(reachable_names_stepping(&mut settings, MenuInput::Up));
    for control in [
        "category_gameplay",
        "category_audio",
        "category_video",
        "category_controls",
        "back",
    ] {
        assert!(
            names.contains(&control.to_string()),
            "{control} is not reachable on the controls panel"
        );
    }
    assert!(!names.contains(&"fxaa_toggle".to_string()));
    assert!(!names.contains(&"volume_master".to_string()));

    let mut paused = playing();
    paused.open_pause();
    assert_eq!(
        reachable_names(&mut paused),
        vec!["resume", "settings", "disconnect", "exit"]
    );

    let mut loading = enter_loading();
    assert_eq!(reachable_names(&mut loading), vec!["cancel"]);

    let mut failed = enter_loading();
    failed.connect_failed("no answer");
    assert_eq!(reachable_names(&mut failed), vec!["return"]);

    let mut empty = MenuScreen::new();
    empty.handle(MenuInput::Activate);
    // With no rows the walk starts on Refresh and wraps forward through
    // the tabs — they sit above the table in the item order — before it
    // reaches Back at the bottom bar.
    assert_eq!(
        reachable_names(&mut empty),
        vec![
            "refresh",
            "tab_internet",
            "tab_favorites",
            "tab_history",
            "back",
        ]
    );
}

#[test]
fn a_refresh_that_drops_the_selected_row_keeps_the_nearest_server() {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![
        named_server("FIRST"),
        named_server("SECOND"),
        named_server("THIRD"),
    ]);
    screen.handle(MenuInput::Activate); // Play -> browser
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Down);
    assert_eq!(screen.selected_server_index(), 2);

    screen.set_servers(vec![named_server("FIRST"), named_server("SECOND")]);
    assert_eq!(
        screen.selected_server_index(),
        1,
        "the nearest surviving server must stay selected"
    );
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_1");
    assert_eq!(item(&menu, "details_name").text, "SECOND");
}

#[test]
fn a_resize_keeps_focus_on_the_named_control() {
    let mut screen = MenuScreen::new();
    screen.set_servers(
        (0..6)
            .map(|index| named_server(&format!("SERVER {index}")))
            .collect(),
    );
    screen.handle(MenuInput::Activate); // Play -> browser
    let (menu, _) = compiled(&screen);
    screen.focus = menu
        .items
        .iter()
        .position(|item| item.name == "refresh")
        .expect("refresh must exist");

    // Shrinking the window hides most server rows, which shifts every
    // later item's index. The highlight must stay on Refresh, and Enter
    // must still run it rather than silently doing nothing.
    screen.set_screen_size(800.0, 480.0);
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "refresh");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::RefreshServers)
    );
    assert_eq!(screen.screen(), Screen::ServerBrowser);
}

#[test]
fn the_status_line_helper_still_truncates_to_one_row() {
    let long = "x".repeat(120);
    let truncated = truncate_status_line(&long);
    assert_eq!(truncated.chars().count(), 96);
    assert!(truncated.ends_with("..."));
    assert_eq!(truncate_status_line("short"), "short");
}

#[test]
fn the_chat_field_edits_at_the_caret() {
    let mut screen = MenuScreen::new();
    screen.screen = Screen::Playing;
    screen.open_chat();
    for ch in "abc".chars() {
        screen.handle(MenuInput::Text(ch));
    }
    assert_eq!(screen.chat_text(), Some("abc"));
    // Left, then type in the middle.
    screen.handle(MenuInput::Key {
        code: MenuKey::Left,
        modifiers: MenuModifiers::NONE,
    });
    screen.handle(MenuInput::Text('X'));
    assert_eq!(screen.chat_text(), Some("abXc"));
    // Backspace removes the character before the caret, not the last one.
    screen.handle(MenuInput::Key {
        code: MenuKey::Backspace,
        modifiers: MenuModifiers::NONE,
    });
    assert_eq!(screen.chat_text(), Some("abc"));
    // A multi-byte character is removed whole.
    screen.handle(MenuInput::Key {
        code: MenuKey::End,
        modifiers: MenuModifiers::NONE,
    });
    screen.handle(MenuInput::Text('Ж'));
    assert_eq!(screen.chat_text(), Some("abcЖ"));
    screen.handle(MenuInput::Key {
        code: MenuKey::Backspace,
        modifiers: MenuModifiers::NONE,
    });
    assert_eq!(screen.chat_text(), Some("abc"));
}

#[test]
fn shift_arrows_select_and_typing_replaces_the_selection() {
    let mut screen = MenuScreen::new();
    screen.screen = Screen::Playing;
    screen.open_chat();
    for ch in "hello".chars() {
        screen.handle(MenuInput::Text(ch));
    }
    screen.handle(MenuInput::Key {
        code: MenuKey::Home,
        modifiers: MenuModifiers::NONE,
    });
    for _ in 0..3 {
        screen.handle(MenuInput::Key {
            code: MenuKey::Right,
            modifiers: MenuModifiers::SHIFT,
        });
    }
    let editor = screen.chat_editor().expect("open");
    assert_eq!(editor.selection(), Some((0, 3)));
    screen.handle(MenuInput::Text('X'));
    assert_eq!(screen.chat_text(), Some("Xlo"));
}

#[test]
fn the_wheel_walks_the_chat_log_while_the_line_is_open() {
    let mut screen = MenuScreen::new();
    screen.screen = Screen::Playing;
    // A small window so the six-line log does not fit at once.
    screen.set_screen_size(320.0, 160.0);
    for index in 0..6 {
        screen.push_chat_log(format!("line {index}"));
    }
    screen.open_chat();
    // The tail is shown by default...
    let (menu, _) = compiled(&screen);
    assert!(
        menu.items.iter().any(|item| item.text.contains("line 5")),
        "the newest line must be visible by default"
    );
    // ...and a wheel-up walks back through older lines.
    screen.handle(MenuInput::Wheel(-6.0));
    let (menu, _) = compiled(&screen);
    assert!(
        menu.items.iter().any(|item| item.text.contains("line 0")),
        "the wheel did not move the chat window"
    );
}
