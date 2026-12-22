//! Layout and interaction coverage: every screen fits, nothing overflows,
//! every control answers the pointer and a clipped row is not clickable.

use super::*;

#[test]
fn every_screen_fits_the_minimum_and_desktop_window() {
    for (width, height) in [(960.0, 640.0), (1600.0, 900.0)] {
        let mut main = MenuScreen::new();
        main.set_screen_size(width, height);
        assert_fits(&main, width, height, "main menu");

        let mut browser = MenuScreen::new();
        browser.set_screen_size(width, height);
        browser.set_servers((0..10).map(distinct_server).collect());
        browser.handle(MenuInput::Activate); // Play -> browser
        assert_fits(&browser, width, height, "browser with rows");
        click(&mut browser, "tab_favorites");
        assert_fits(&browser, width, height, "browser with an empty tab");

        let mut settings = MenuScreen::new();
        settings.set_screen_size(width, height);
        settings.handle(MenuInput::Down);
        settings.handle(MenuInput::Activate);
        assert_fits(&settings, width, height, "settings");

        let mut paused = playing();
        paused.set_screen_size(width, height);
        paused.open_pause();
        assert_fits(&paused, width, height, "pause");

        let mut loading = enter_loading();
        loading.set_screen_size(width, height);
        assert_fits(&loading, width, height, "connecting");

        let mut failed = enter_loading();
        failed.set_screen_size(width, height);
        failed.connect_failed("no answer");
        assert_fits(&failed, width, height, "connection failed");
    }
}

/// The whole interface, every state, every size, both languages: nothing
/// leaves the window, nothing paints outside its own row, and the
/// settings content stays on its panel.
#[test]
fn nothing_paints_outside_the_window_or_its_box() {
    let mut failures = Vec::new();
    for (name, mut state) in audit_states() {
        for (width, height) in AUDIT_SIZES {
            state.set_screen_size(width, height);
            for locale in Locale::ALL {
                state.locale = locale;
                audit_screen(name, &state, width, height, &mut failures);
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} overflow(s) in the UI audit:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// The mechanical sweep over the whole interface: every focusable
/// control on every screen must take the hover (which also proves no
/// other control sits on top of it), and every click must hit it — a
/// disabled one without doing anything. This is the test that fails when
/// a button is moved under another item or stops answering the pointer.
#[test]
fn every_focusable_control_answers_to_the_pointer() {
    for (state, build) in pointer_states() {
        let probe = build();
        let (menu, _) = compiled(&probe);
        for (index, target) in menu.items.iter().enumerate() {
            if !target.focusable {
                continue;
            }
            let center = target.position + target.size * 0.5;
            let mut hovered = build();
            assert_eq!(
                hovered.handle(MenuInput::PointerMoved(center)),
                None,
                "{state}: hovering {} must not issue a command",
                target.name
            );
            if target.enabled {
                assert_eq!(
                    hovered.focus, index,
                    "{state}: hover must land on {} (item #{index})",
                    target.name
                );
                // Activation may move on to another screen; the promise
                // is only that the click reaches this control and
                // nothing panics on the way.
                let mut clicked = build();
                clicked.handle(MenuInput::PointerPressed(center));
            } else {
                assert_ne!(
                    hovered.focus, index,
                    "{state}: the disabled {} must not take the hover",
                    target.name
                );
                let mut clicked = build();
                assert_eq!(
                    clicked.handle(MenuInput::PointerPressed(center)),
                    None,
                    "{state}: clicking the disabled {} must do nothing",
                    target.name
                );
            }
        }
    }
}

#[test]
fn a_clipped_row_is_not_clickable_outside_its_viewport() {
    let items = vec![MenuItem::new("row", MenuItemType::Button)
        .with_position(Vec2::new(100.0, 100.0))
        .with_size(Vec2::new(200.0, 100.0))
        .with_clip([100.0, 100.0, 200.0, 40.0])];
    // Inside both the row and the clip.
    assert_eq!(item_at_in(&items, Vec2::new(200.0, 120.0)), Some(0));
    // Inside the row's rectangle, but scrolled out of the viewport.
    assert_eq!(item_at_in(&items, Vec2::new(200.0, 180.0)), None);
    // Outside the row entirely.
    assert_eq!(item_at_in(&items, Vec2::new(20.0, 120.0)), None);
}

#[test]
fn a_row_fully_outside_its_clip_compiles_to_nothing() {
    let mut menu = Menu::new(MenuType::Main);
    menu.size = Vec2::new(800.0, 600.0);
    menu.items = vec![
        MenuItem::new("shown", MenuItemType::Panel)
            .with_position(Vec2::new(100.0, 100.0))
            .with_size(Vec2::new(100.0, 50.0))
            .with_clip([100.0, 100.0, 200.0, 100.0]),
        MenuItem::new("hidden", MenuItemType::Panel)
            .with_position(Vec2::new(100.0, 400.0))
            .with_size(Vec2::new(100.0, 50.0))
            .with_clip([100.0, 100.0, 200.0, 100.0]),
    ];
    let mut batch = crate::render::ui::UiBatch::default();
    menu.to_commands(&mut batch);
    let rects: Vec<&UiCommand> = batch
        .commands
        .iter()
        .filter(|command| matches!(command, UiCommand::Rectangle { .. }))
        .collect();
    // The menu background plus the visible item; the hidden one emits no
    // geometry at all.
    assert_eq!(rects.len(), 2, "a fully clipped item was still drawn");
}

#[test]
fn a_high_dpi_pointer_is_converted_to_logical_coordinates() {
    let mut screen = MenuScreen::new();
    screen.set_screen_size(2560.0, 1440.0);
    screen.set_dpi_scale(2.0);
    assert_eq!(screen.screen_size(), Vec2::new(1280.0, 720.0));

    // Move the highlight away first, so landing back on Play proves the
    // pointer did it.
    screen.handle(MenuInput::Down);
    let (menu, _) = compiled(&screen);
    let play = item(&menu, "play");
    // Published items are physically scaled.
    let centre = play.position + play.size * 0.5;
    assert_eq!(screen.handle(MenuInput::PointerMoved(centre)), None);
    assert_eq!(screen.focus, index_of(&screen, "play"));
}

#[test]
fn a_release_without_a_press_clicks_and_a_press_release_does_not_double_fire() {
    // The owner may send only the completed click.
    let mut screen = MenuScreen::new();
    let (menu, _) = compiled(&screen);
    let target = item(&menu, "settings");
    let point = target.position + target.size * 0.5;
    assert_eq!(
        screen.handle(MenuInput::PointerReleased(point)),
        Some(MenuCommand::OpenSettings)
    );

    // And a stream with both must fire once.
    let mut screen = MenuScreen::new();
    assert_eq!(
        screen.handle(MenuInput::PointerPressed(point)),
        Some(MenuCommand::OpenSettings)
    );
    assert_eq!(screen.handle(MenuInput::PointerReleased(point)), None);
}
