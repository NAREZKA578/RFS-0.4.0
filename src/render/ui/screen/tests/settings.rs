//! The settings screen: the rail, the switches, the sliders and the
//! persisted snapshot.

use super::*;

#[test]
fn left_and_right_walk_the_settings_rail() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings, gameplay
    screen.focus_name("category_gameplay");
    screen.handle(MenuInput::Right);
    assert_eq!(screen.settings_category, SettingsCategory::Audio);
    let items = screen.build_items();
    assert_eq!(items[screen.focus()].name, "category_audio");
    screen.handle(MenuInput::Left);
    assert_eq!(screen.settings_category, SettingsCategory::Gameplay);
}

#[test]
fn left_and_right_flip_the_settings_switches() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings, gameplay panel

    screen.focus_name("language");
    assert_eq!(screen.locale, Locale::English);
    assert_eq!(
        screen.handle(MenuInput::Right),
        Some(MenuCommand::LanguageChanged(Locale::Russian))
    );
    assert_eq!(screen.locale, Locale::Russian);
    assert_eq!(
        screen.handle(MenuInput::Left),
        Some(MenuCommand::LanguageChanged(Locale::English))
    );

    screen.focus_name("compass_anchor");
    assert!(!screen.compass_top);
    assert_eq!(
        screen.handle(MenuInput::Right),
        Some(MenuCommand::CompassAnchorChanged(true))
    );
    assert!(screen.compass_top);
    assert_eq!(
        screen.handle(MenuInput::Left),
        Some(MenuCommand::CompassAnchorChanged(false))
    );

    // The video toggles answer arrows through the same commands Enter
    // sends, so the graph switches either way.
    screen.settings_category = SettingsCategory::Video;
    screen.focus_name("fxaa_toggle");
    let before = screen.fxaa_enabled;
    assert_eq!(
        screen.handle(MenuInput::Right),
        Some(MenuCommand::SetFxaaEnabled(!before))
    );
    assert_eq!(screen.fxaa_enabled, !before);
}

#[test]
fn the_wave_slider_moves_in_steps_and_clamps() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    assert_eq!(screen.focus(), index_of(&screen, "wave_height"));

    let changed = screen.handle(MenuInput::Right).expect("slider moved");
    match changed {
        MenuCommand::WaveHeightChanged(value) => {
            assert!((value - 0.55).abs() < 1e-6, "got {value}");
        }
        other => panic!("expected a wave-height command, got {other:?}"),
    }

    for _ in 0..40 {
        screen.handle(MenuInput::Right);
    }
    assert!((screen.wave_height() - 1.0).abs() < 1e-6);

    for _ in 0..40 {
        screen.handle(MenuInput::Left);
    }
    assert!(screen.wave_height().abs() < 1e-6);
}

#[test]
fn the_settings_rail_switches_the_panel_and_its_focus() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    assert_eq!(screen.screen(), Screen::Settings);
    assert_eq!(screen.settings_category, SettingsCategory::Gameplay);

    // Every rail entry is reachable and switches the panel.
    for category in SettingsCategory::ALL {
        screen.focus_name(&category.item_name());
        screen.handle(MenuInput::Activate);
        assert_eq!(screen.settings_category, category);
        // The panel's first control takes the focus when it has one.
        if let Some(control) = category.first_control() {
            let items = screen.build_items();
            assert_eq!(
                items.get(screen.focus()).map(|item| item.name.as_str()),
                Some(control),
                "{category:?} focused the wrong control"
            );
        }
    }

    // The rail is the only way to the audio panel's buses: from the
    // gameplay tab the master volume is not in the item list at all.
    screen.focus_name("category_gameplay");
    screen.handle(MenuInput::Activate);
    let names: Vec<String> = screen
        .build_items()
        .into_iter()
        .map(|item| item.name)
        .collect();
    assert!(!names.contains(&"volume_master".to_string()));
    screen.focus_name("category_audio");
    screen.handle(MenuInput::Activate);
    let names: Vec<String> = screen
        .build_items()
        .into_iter()
        .map(|item| item.name)
        .collect();
    assert!(names.contains(&"volume_master".to_string()));
}

#[test]
fn the_settings_rail_is_its_own_ring_and_the_panel_returns_to_it() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings, gameplay panel
    assert_eq!(screen.settings_category, SettingsCategory::Gameplay);

    // Up from the rail's first entry wraps to the last entry, not to the
    // Back button at the bottom of the list.
    screen.focus_name("category_gameplay");
    screen.handle(MenuInput::Up);
    let items = screen.build_items();
    assert_eq!(items[screen.focus()].name, "category_controls");
    screen.handle(MenuInput::Down);
    let items = screen.build_items();
    assert_eq!(items[screen.focus()].name, "category_gameplay");

    // Up from the panel's first control returns to the category that owns
    // the panel, not to the last rail entry.
    screen.handle(MenuInput::Activate);
    let items = screen.build_items();
    assert_eq!(items[screen.focus()].name, "wave_height");
    screen.handle(MenuInput::Up);
    let items = screen.build_items();
    assert_eq!(items[screen.focus()].name, "category_gameplay");
}

#[test]
fn the_compass_anchor_switches_in_the_settings() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    screen.focus_name("compass_anchor");
    assert!(!screen.compass_at_top(), "the compass starts at the bottom");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::CompassAnchorChanged(true))
    );
    assert!(screen.compass_at_top());
    let (menu, _) = compiled(&screen);
    assert!(
        menu.items.iter().any(|item| item.text == "COMPASS: TOP"),
        "the row must name the current edge"
    );
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::CompassAnchorChanged(false))
    );
    assert!(!screen.compass_at_top());
}

#[test]
fn the_video_tab_switches_reach_the_graph_through_commands() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    screen.focus_name("category_video");
    screen.handle(MenuInput::Activate);
    assert_eq!(screen.settings_category, SettingsCategory::Video);

    screen.focus_name("fxaa_toggle");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::SetFxaaEnabled(false))
    );
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::SetFxaaEnabled(true))
    );
    screen.focus_name("bloom_toggle");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::SetBloomEnabled(false))
    );
}

#[test]
fn the_language_row_switches_the_interface() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    screen.focus_name("language");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::LanguageChanged(Locale::Russian))
    );
    // The published menu already speaks Russian.
    let (menu, _) = compiled(&screen);
    assert!(
        menu.items.iter().any(|item| item.text == "НАСТРОЙКИ"),
        "the panel title was not translated"
    );
    assert!(
        menu.items.iter().any(|item| item.text == "ЯЗЫК: РУССКИЙ"),
        "the language row does not name the current language"
    );
    // Dynamic text is never mangled: the percentages stay percentages.
    assert!(menu.items.iter().any(|item| item.text.ends_with('%')));

    // And back.
    screen.handle(MenuInput::Activate);
    let (menu, _) = compiled(&screen);
    assert!(menu.items.iter().any(|item| item.text == "SETTINGS"));
    assert!(menu
        .items
        .iter()
        .any(|item| item.text == "LANGUAGE: ENGLISH"));
}

#[test]
fn the_settings_snapshot_round_trips_and_sanitises() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    screen.focus_name("wave_height");
    screen.handle(MenuInput::Right);
    screen.focus_name("language");
    screen.handle(MenuInput::Activate); // Russian
    screen.mixer_mut().set_volume(AudioGroup::Sfx, 0.25);

    let snapshot = screen.settings_snapshot();
    let json = serde_json::to_string(&snapshot).expect("the snapshot serializes");
    let parsed: SettingsSnapshot = serde_json::from_str(&json).expect("and parses back");
    assert_eq!(parsed, snapshot, "the file form loses nothing");

    let mut restored = MenuScreen::new();
    restored.apply_settings(&parsed);
    assert_eq!(restored.wave_height(), screen.wave_height());
    assert_eq!(restored.locale(), Locale::Russian);
    assert!(
        (restored.mixer().settings(AudioGroup::Sfx).volume() - 0.25).abs() < 1e-6,
        "the bus volume did not survive"
    );

    // A hand-edited file cannot inject out-of-range values or unknown buses.
    let hostile: SettingsSnapshot = serde_json::from_str(
        r#"{"locale":"English","wave_height":9.0,"fxaa_enabled":false,
            "bloom_enabled":false,"volumes":[["sfx",5.0],["nope",1.0]]}"#,
    )
    .expect("the hostile file still parses");
    restored.apply_settings(&hostile);
    assert!(
        (restored.wave_height() - 1.0).abs() < 1e-6,
        "the wave clamps"
    );
    assert!(
        (restored.mixer().settings(AudioGroup::Sfx).volume() - 1.0).abs() < 1e-6,
        "the bus clamps"
    );
    assert!(!restored.fxaa_enabled());
}

#[test]
fn the_wave_value_sits_beside_the_track() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings

    let (menu, _) = compiled(&screen);
    let slider = item(&menu, "wave_height");
    let value = item(&menu, "wave_value");
    assert_eq!(value.text, "50%");
    assert!(
        slider.position.x + slider.size.x <= value.position.x,
        "the value must not sit on the fill"
    );
    assert!(
        value.position.x + value.size.x <= 1280.0 - EDGE + 1e-4,
        "the value must stay inside the content panel"
    );
    assert!(
        (value.position.y + value.size.y * 0.5 - (slider.position.y + slider.size.y * 0.5)).abs()
            < 1e-4,
        "the value must be vertically centred on the track"
    );
}

#[test]
fn left_and_right_do_nothing_on_a_button() {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate); // Settings
    screen.focus_name("back"); // a button, not a slider
    assert_eq!(screen.handle(MenuInput::Right), None);
}

#[test]
fn a_click_selects_the_button_under_the_pointer() {
    let mut screen = MenuScreen::new();
    let index = index_of(&screen, "settings");
    let (menu, _) = compiled(&screen);
    let target = &menu.items[index];
    let point = target.position + target.size * 0.5;

    assert_eq!(
        screen.handle(MenuInput::PointerPressed(point)),
        Some(MenuCommand::OpenSettings)
    );
    assert_eq!(screen.screen(), Screen::Settings);
}

#[test]
fn a_click_outside_every_item_changes_nothing() {
    let mut screen = MenuScreen::new();
    assert_eq!(
        screen.handle(MenuInput::PointerPressed(Vec2::new(2.0, 2.0))),
        None
    );
    assert_eq!(screen.screen(), Screen::MainMenu);
}

#[test]
fn switching_the_theme_repaints_every_screen() {
    let mut screen = MenuScreen::new();
    screen.open_chat();
    for state in Screen::ALL {
        screen.screen = state;
        screen.set_theme(MenuTheme::Amber);
        let (_, amber) = compiled(&screen);
        screen.set_theme(MenuTheme::Nvidia);
        let (_, nvidia) = compiled(&screen);
        assert_ne!(amber, nvidia, "{state:?} did not react to the theme switch");
    }
}

#[test]
fn the_theme_survives_the_settings_snapshot() {
    let mut screen = MenuScreen::new();
    screen.set_theme(MenuTheme::Nvidia);
    let snapshot = screen.settings_snapshot();
    assert_eq!(snapshot.theme, MenuTheme::Nvidia);
    let mut restored = MenuScreen::new();
    restored.apply_settings(&snapshot);
    assert_eq!(restored.theme(), MenuTheme::Nvidia);
    // And an old file without the field still loads.
    let json = r#"{"locale":"English","wave_height":0.5}"#;
    let parsed: SettingsSnapshot = serde_json::from_str(json).expect("old settings file");
    assert_eq!(parsed.theme, MenuTheme::Amber);
}

#[test]
fn activating_the_theme_row_switches_and_reports_it() {
    let mut screen = MenuScreen::new();
    screen.screen = Screen::Settings;
    screen.settings_category = SettingsCategory::Video;
    screen.focus_name("theme");
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::ThemeChanged(MenuTheme::Nvidia))
    );
    assert_eq!(screen.theme(), MenuTheme::Nvidia);
}
