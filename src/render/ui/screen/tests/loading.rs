//! The loading takeover and the failure dialog.

use super::*;

#[test]
fn the_loading_screen_lays_out_like_the_reference() {
    let mut screen = enter_loading();
    screen.set_loading_details("Open Sea", "Naval Domination", "Home Waters");
    screen.set_status_line("SERVER ACCEPTED — LOADING WORLD...");
    screen.set_progress(0.25);

    let (menu, commands) = compiled(&screen);
    assert_eq!(item(&menu, "map").text, "OPEN SEA");
    assert_eq!(item(&menu, "mode").text, "NAVAL DOMINATION");
    assert_eq!(item(&menu, "server").text, "Home Waters");
    assert_eq!(item(&menu, "percent").text, "25%");
    assert_eq!(item(&menu, "cancel").text, "CANCEL   [ESC]");
    assert_eq!(item(&menu, "map").text_size, Some(44.0));
    assert_eq!(item(&menu, "logo").font.as_deref(), Some(FONT_HEADING));
    assert_eq!(item(&menu, "status").font.as_deref(), Some(FONT_REGULAR));

    let bar = item(&menu, "progress");
    assert_eq!(bar.position.x, EDGE);
    assert!(
        (bar.size.x - (1280.0 - EDGE * 2.0)).abs() < 1e-4,
        "the bar spans the inner width"
    );
    assert!(
        (bar.position.y + bar.size.y - (720.0 - EDGE)).abs() < 1e-4,
        "the bar's bottom edge sits on the margin line"
    );
    let progress = commands.iter().find_map(|command| match command {
        UiCommand::ProgressBar { progress, .. } => Some(*progress),
        _ => None,
    });
    assert_eq!(progress, Some(0.25));
}

#[test]
fn the_loading_screen_is_a_full_screen_takeover() {
    let screen = enter_loading();
    let (menu, commands) = compiled(&screen);

    assert!(menu.position.abs_diff_eq(Vec2::ZERO, 1e-4));
    assert!(menu.size.abs_diff_eq(Vec2::new(1280.0, 720.0), 1e-4));
    assert!(menu.scrim.is_none());
    assert!(menu.title.is_empty());
    assert!(menu.background_color.w > 0.95);
    match &commands[1] {
        UiCommand::Rectangle {
            x,
            y,
            width,
            height,
            ..
        } => assert_eq!((*x, *y, *width, *height), (0.0, 0.0, 1280.0, 720.0)),
        other => panic!("the first drawn command must be the takeover, got {other:?}"),
    }
}

#[test]
fn no_loading_tip_advertises_a_feature_that_is_not_shipped() {
    fn references_minimap(tip: &str) -> bool {
        let lower = tip.to_ascii_lowercase();
        lower.contains("minimap") || lower.contains("mini-map")
    }

    // Negative control: the guard has to reject the old tip, otherwise a
    // future reintroduction would pass simply because the check is broken.
    assert!(
        references_minimap("Use the minimap to keep track of your squadron."),
        "the negative control must be recognised as a missing-feature tip"
    );
    for tip in TIPS {
        assert!(
            !references_minimap(tip),
            "a loading tip advertises a minimap that production does not publish: {tip}"
        );
    }
}

#[test]
fn the_loading_tip_rotates_over_time() {
    let mut screen = enter_loading();
    let first = screen.current_tip();
    assert_eq!(screen.tip_index(), 0);
    screen.update(TIP_SECONDS - 0.1);
    assert_eq!(screen.current_tip(), first);
    screen.update(0.2);
    assert_ne!(screen.current_tip(), first);
    assert_eq!(screen.tip_index(), 1);
}

#[test]
fn the_progress_bar_follows_the_stages_and_clamps() {
    let mut screen = enter_loading();
    screen.set_progress(0.10);
    assert!((screen.progress() - 0.10).abs() < 1e-6);
    screen.set_progress(0.55);
    assert!((screen.progress() - 0.55).abs() < 1e-6);
    screen.set_progress(2.0);
    assert!((screen.progress() - 1.0).abs() < 1e-6);
    screen.set_progress(-1.0);
    assert!((screen.progress() - 0.0).abs() < 1e-6);
}

#[test]
fn a_successful_connection_enters_the_game_and_hides_the_menu() {
    let mut screen = enter_loading();
    screen.connect_succeeded();

    assert_eq!(screen.screen(), Screen::Playing);
    assert!(screen.status_line().is_empty());
    assert!((screen.progress() - 1.0).abs() < 1e-6);

    let mut model = UiModel::new();
    screen.sync(&mut model);
    assert!(model.menu.is_none(), "the HUD has no menu in play");
}

#[test]
fn a_world_snapshot_outside_the_attempt_does_not_start_the_game() {
    let mut screen = MenuScreen::new();
    screen.connect_succeeded();
    assert_eq!(screen.screen(), Screen::MainMenu);
}

#[test]
fn cancel_on_the_loading_screen_returns_to_the_browser() {
    let mut screen = enter_loading();
    assert_eq!(
        screen.handle(MenuInput::Back),
        Some(MenuCommand::CancelConnect)
    );
    assert_eq!(screen.screen(), Screen::ServerBrowser);
    assert!(screen.status_line().is_empty());
    let (menu, _) = compiled(&screen);
    assert_eq!(menu.items[menu.selected_index].name, "server_row_0");
}

#[test]
fn a_failed_attempt_opens_the_failure_dialog_and_returns_to_the_browser() {
    let mut screen = enter_loading();
    screen.connect_failed("Could not connect: no answer");

    assert_eq!(screen.screen(), Screen::ConnectFailed);
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "title").text, "CONNECTION FAILED");
    assert_eq!(item(&menu, "reason").text, "Could not connect: no answer");
    assert_eq!(
        item(&menu, "hint").text,
        "CHECK THAT THE SERVER IS RUNNING AND TRY AGAIN."
    );
    assert_eq!(menu.items[menu.selected_index].name, "return");
    assert_eq!(item(&menu, "return").text_color, Some(TEXT_ON_ACCENT));
    assert_eq!(
        item(&menu, "return").selected_text_color,
        Some(TEXT_ON_ACCENT)
    );

    assert_eq!(screen.handle(MenuInput::Activate), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::ServerBrowser);
    assert!(screen.failure_reason().is_empty());
}

#[test]
fn a_lost_link_reuses_the_failure_dialog() {
    let mut screen = enter_loading();
    screen.connect_succeeded();
    screen.open_pause();
    assert_eq!(screen.screen(), Screen::Paused);

    screen.connection_lost("Connection lost: timed out");
    assert_eq!(screen.screen(), Screen::ConnectFailed);
    let (menu, _) = compiled(&screen);
    assert_eq!(item(&menu, "title").text, "CONNECTION LOST");
    assert_eq!(
        item(&menu, "hint").text,
        "THE LINK TO THE SERVER WAS LOST. RETURN TO THE BROWSER TO RECONNECT."
    );
    assert_eq!(screen.handle(MenuInput::Back), Some(MenuCommand::Back));
    assert_eq!(screen.screen(), Screen::ServerBrowser);
}

#[test]
fn the_failure_reason_is_cut_to_fit_the_modal() {
    let long = "x".repeat(200);
    let fitted = fit_text(Some(FONT_REGULAR), &long, 14.0, 300.0);
    assert!(fitted.ends_with("..."));
    assert!(text_width_in(Some(FONT_REGULAR), &fitted, 14.0) <= 300.0 + 1.0);
    assert_eq!(fit_text(Some(FONT_REGULAR), "short", 14.0, 300.0), "short");
}
