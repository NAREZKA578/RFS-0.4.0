//! Shared fixtures for the screen tests: a compiled menu, named controls and
//! the states the layout audit walks.

use super::*;

mod browser;
mod layout;
mod loading;
mod menu_flow;
mod settings;

pub(super) use crate::audio::AudioGroup;
pub(super) use crate::render::ui::fonts::{FONT_HEADING, FONT_REGULAR};
pub(super) use crate::render::ui::menu::{fit_text, text_width_in, MenuItemType};
pub(super) use crate::render::ui::style::MenuTheme;
pub(super) use crate::rhi::ui::UiCommand;

fn compiled(screen: &MenuScreen) -> (Menu, Vec<UiCommand>) {
    let mut model = UiModel::new();
    screen.sync(&mut model);
    let menu = model.menu.expect("the screen must publish a menu");
    let mut batch = crate::render::ui::UiBatch::default();
    menu.to_commands(&mut batch);
    (menu, batch.commands)
}

fn item<'a>(menu: &'a Menu, name: &str) -> &'a MenuItem {
    menu.items
        .iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| {
            panic!(
                "no item named {name}: {:?}",
                menu.items.iter().map(|i| &i.name).collect::<Vec<_>>()
            )
        })
}

fn index_of(screen: &MenuScreen, name: &str) -> usize {
    let (menu, _) = compiled(screen);
    menu.items
        .iter()
        .position(|item| item.name == name)
        .unwrap_or_else(|| panic!("no item named {name}"))
}

fn enter_server_browser() -> MenuScreen {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![ServerEntry::new("127.0.0.1:7777")]);
    assert_eq!(screen.handle(MenuInput::Activate), None);
    assert_eq!(screen.screen(), Screen::ServerBrowser);
    screen
}

fn enter_loading() -> MenuScreen {
    let mut screen = enter_server_browser();
    assert_eq!(
        screen.handle(MenuInput::Activate),
        Some(MenuCommand::StartGame)
    );
    assert_eq!(screen.screen(), Screen::Connecting);
    screen
}

fn playing() -> MenuScreen {
    let mut screen = enter_loading();
    screen.connect_succeeded();
    assert_eq!(screen.screen(), Screen::Playing);
    screen
}

fn click(screen: &mut MenuScreen, name: &str) -> Option<MenuCommand> {
    let (menu, _) = compiled(screen);
    let target = item(&menu, name);
    let point = target.position + target.size * 0.5;
    screen.handle(MenuInput::PointerPressed(point))
}

fn named_server(name: &str) -> ServerEntry {
    ServerEntry::new("127.0.0.1:7777").with_name(name)
}

fn reachable_names(screen: &mut MenuScreen) -> Vec<String> {
    reachable_names_stepping(screen, MenuInput::Down)
}

/// The same walk in an arbitrary direction: the settings rail is a ring,
/// so some entries are only on the upward path from a given panel.
fn reachable_names_stepping(screen: &mut MenuScreen, step: MenuInput) -> Vec<String> {
    let (menu, _) = compiled(screen);
    let count = menu
        .items
        .iter()
        .filter(|item| item.focusable && item.enabled)
        .count();
    let mut names = Vec::new();
    for index in 0..count {
        let (menu, _) = compiled(screen);
        names.push(menu.items[menu.selected_index].name.clone());
        if index + 1 < count {
            screen.handle(step);
        }
    }
    names
}

fn distinct_server(index: usize) -> ServerEntry {
    let address = format!("127.0.0.1:770{index}");
    ServerEntry::new(&address).with_name(format!("SERVER {index}"))
}

/// Every focusable control must sit inside the window: on the minimum
/// size and on a typical desktop size, on every screen that has one.
fn assert_fits(screen: &MenuScreen, width: f32, height: f32, what: &str) {
    let (menu, _) = compiled(screen);
    for item in menu.items.iter().filter(|item| item.focusable) {
        let right = item.position.x + item.size.x;
        let bottom = item.position.y + item.size.y;
        assert!(
            item.position.x >= -0.5 && item.position.y >= -0.5,
            "{what}: {} starts outside the window at {:?}",
            item.name,
            item.position
        );
        assert!(
            right <= width + 0.5,
            "{what}: {} right edge {right} > {width}",
            item.name
        );
        assert!(
            bottom <= height + 0.5,
            "{what}: {} bottom edge {bottom} > {height}",
            item.name
        );
    }
}

/// The window sizes the audit walks: the enforced minimum, 720p, the
/// default 1600x900 and 1080p. The minimum is what the window clamps to,
/// so nothing below it needs a layout.
const AUDIT_SIZES: [(f32, f32); 4] = [
    (960.0, 640.0),
    (1280.0, 720.0),
    (1600.0, 900.0),
    (1920.0, 1080.0),
];

/// A server row whose every text field is long enough to need fitting:
/// the browser's columns are the first place a long string would paint
/// over its neighbour.
fn long_server(index: usize) -> ServerEntry {
    ServerEntry::new(&format!("10.20.30.{index}:7777"))
        .with_name(format!(
            "THE VERY LONG SERVER NAME OF BATTLESHIP GROUP {index}"
        ))
        .with_map("AN EXTREMELY LONG MAP NAME THAT DOES NOT FIT")
        .with_mode("NAVAL DOMINATION WITH EXTRA WORDS")
        .with_players(64, 64)
        .with_ping(Some(1234))
}

/// Every screen state the audit walks, freshly built and named for the
/// failure report: the whole visible interface, not just the happy path.
fn audit_states() -> Vec<(&'static str, MenuScreen)> {
    let mut states: Vec<(&'static str, MenuScreen)> = vec![("main menu", MenuScreen::new())];

    let mut browser = MenuScreen::new();
    browser.set_servers((0..10).map(long_server).collect());
    browser.handle(MenuInput::Activate); // Play -> browser
    states.push(("server browser", browser));

    let mut favorites = MenuScreen::new();
    favorites.set_servers((0..3).map(long_server).collect());
    favorites.favorites = favorites
        .servers
        .iter()
        .map(|server| server.address.clone())
        .collect();
    favorites.handle(MenuInput::Activate);
    favorites.set_browser_tab(BrowserTab::Favorites);
    states.push(("favorites tab", favorites));

    let mut history = MenuScreen::new();
    history.set_servers((0..3).map(long_server).collect());
    history.history = history
        .servers
        .iter()
        .rev()
        .map(|server| server.address.clone())
        .collect();
    history.handle(MenuInput::Activate);
    history.set_browser_tab(BrowserTab::History);
    states.push(("history tab", history));

    let mut empty = MenuScreen::new();
    empty.handle(MenuInput::Activate);
    states.push(("empty browser", empty));

    for category in SettingsCategory::ALL {
        let mut settings = MenuScreen::new();
        settings.handle(MenuInput::Down);
        settings.handle(MenuInput::Activate);
        settings.settings_category = category;
        settings.focus_settings_control();
        states.push(("settings panel", settings));
    }

    let mut paused = playing();
    paused.open_pause();
    states.push(("pause", paused));

    let mut loading = enter_loading();
    loading.set_loading_details(
        "A VERY LONG MAP NAME FOR THE LOADING SCREEN",
        "NAVAL DOMINATION EXTENDED",
        "RFS DEDICATED SERVER WITH A LONG NAME",
    );
    loading.set_status_line(
        "CONTACTING SERVER... WAITING FOR THE WORLD SNAPSHOT TO ARRIVE OVER THE WIRE",
    );
    states.push(("connecting", loading));

    let mut failed = enter_loading();
    failed.connect_failed(
        "the server refused the connection: wrong protocol version (client 7, server 6)",
    );
    states.push(("connection failed", failed));

    let mut chat = playing();
    chat.open_chat();
    chat.push_chat_log(
        "SERVER: the match starts in two minutes, all hands to stations".to_string(),
    );
    chat.push_chat_log(
        "PLAYER: a very long chat line that goes on and on and on and on and on and on and on"
            .to_string(),
    );
    chat.push_chat("typing a long message that is still going somewhere");
    states.push(("chat", chat));

    let mut picker = playing();
    picker.set_station_rows(
        (0..40)
            .map(|index| StationRow {
                id: index,
                label: format!("STATION {index}: SOMETHING VERY LONG TO READ"),
                enabled: index % 5 != 0,
            })
            .collect(),
    );
    picker.open_picker();
    states.push(("station picker", picker));

    states
}

/// Audits one screen at one size: every text run against the item box it
/// belongs to, every compiled command against the window, and the
/// settings panel's content against the panel. Violations are appended
/// to `failures` instead of panicking on the first one, so one run shows
/// the whole list.
fn audit_screen(
    name: &str,
    state: &MenuScreen,
    width: f32,
    height: f32,
    failures: &mut Vec<String>,
) {
    let (menu, commands) = compiled(state);
    let at = format!("{name} at {width}x{height} ({:?})", state.locale());

    // 1. A text run must stay inside the item it labels. The run is the
    // one the menu will actually draw (it fits every label at compile
    // time), so this catches a box too small even for the ellipsis. The
    // expected run and position are compared against the compiled Text
    // commands in order: recomputing them from the item alone would have
    // missed a double inset (the checkbox label used to start 40px in).
    let drawn_texts: Vec<(&str, f32)> = commands
        .iter()
        .filter_map(|command| match command {
            UiCommand::Text { content, x, .. } => Some((content.as_str(), *x)),
            _ => None,
        })
        .collect();
    let mut next_text = 0;
    for item in &menu.items {
        let raw = if item.input_text.is_empty() {
            item.text.as_str()
        } else {
            item.input_text.as_str()
        };
        if raw.is_empty() {
            continue;
        }
        let size = item.text_size.unwrap_or(16.0);
        let pad = item.text_pad.unwrap_or(8.0);
        let inset = match item.item_type {
            MenuItemType::Checkbox => 20.0,
            _ => 0.0,
        };
        let available = match item.text_align {
            MenuTextAlign::Left => item.size.x - inset - pad,
            MenuTextAlign::Center | MenuTextAlign::Right => item.size.x - inset - 2.0 * pad,
        }
        .max(0.0);
        let content = fit_text(item.font.as_deref(), raw, size, available);
        if content.is_empty() {
            failures.push(format!(
                "{at}: {} \"{raw}\" has no room for even an ellipsis in its {}px box",
                item.name, item.size.x
            ));
            continue;
        }
        let run = text_width_in(item.font.as_deref(), &content, size);
        let left = item.position.x + inset;
        let right = item.position.x + item.size.x;
        let text_x = match item.text_align {
            MenuTextAlign::Left => left + pad,
            MenuTextAlign::Center => left + ((item.size.x - inset - run) * 0.5).max(pad),
            MenuTextAlign::Right => (right - pad - run).max(left + pad),
        };
        if text_x < left - 1.0 || text_x + run > right + 1.0 {
            failures.push(format!(
                "{at}: {} \"{content}\" spans {text_x:.1}..{:.1}, outside its box {left:.1}..{right:.1}",
                item.name,
                text_x + run
            ));
        }
        match drawn_texts.get(next_text) {
            Some((drawn, drawn_x)) => {
                if *drawn != content || (*drawn_x - text_x).abs() > 0.5 {
                    failures.push(format!(
                        "{at}: {} should draw \"{content}\" at x {text_x:.1}, \
                         the model drew \"{drawn}\" at x {drawn_x:.1}",
                        item.name
                    ));
                }
                next_text += 1;
            }
            None => failures.push(format!(
                "{at}: {} should draw \"{content}\", but the command stream has no text left",
                item.name
            )),
        }
    }

    // 2. Every drawn primitive must stay inside the window. Text is
    // measured, not guessed: its width is the run's real advance width.
    for command in &commands {
        match command {
            UiCommand::Text {
                content,
                x,
                y,
                size,
                font,
                ..
            } => {
                let run = text_width_in(font.as_deref(), content, *size);
                let line = size * 1.25;
                if *x < -0.5 || *y < -0.5 || x + run > width + 0.5 || y + line > height + 0.5 {
                    failures.push(format!(
                        "{at}: text \"{content}\" at ({x:.1},{y:.1}) {run:.1}x{line:.1} leaves the window"
                    ));
                }
            }
            UiCommand::TextBlock {
                x,
                y,
                size,
                max_width,
                ..
            } => {
                let line = size * 1.25;
                if *x < -0.5 || *y < -0.5 || x + max_width > width + 0.5 || y + line > height + 0.5
                {
                    failures.push(format!(
                        "{at}: text block at ({x:.1},{y:.1}) {max_width:.1} wide leaves the window"
                    ));
                }
            }
            UiCommand::Rectangle {
                x,
                y,
                width: w,
                height: h,
                ..
            }
            | UiCommand::RectangleOutline {
                x,
                y,
                width: w,
                height: h,
                ..
            }
            | UiCommand::Image {
                x,
                y,
                width: w,
                height: h,
                ..
            }
            | UiCommand::ProgressBar {
                x,
                y,
                width: w,
                height: h,
                ..
            } => {
                if *x < -0.5 || *y < -0.5 || x + w > width + 0.5 || y + h > height + 0.5 {
                    failures.push(format!(
                        "{at}: quad at ({x:.1},{y:.1}) {w:.1}x{h:.1} leaves the window"
                    ));
                }
            }
            UiCommand::Line { x1, y1, x2, y2, .. } => {
                if x1.min(*x2) < -0.5
                    || y1.min(*y2) < -0.5
                    || x1.max(*x2) > width + 0.5
                    || y1.max(*y2) > height + 0.5
                {
                    failures.push(format!(
                        "{at}: line ({x1},{y1})..({x2},{y2}) leaves the window"
                    ));
                }
            }
            UiCommand::ScissorBegin { .. }
            | UiCommand::ScissorEnd
            | UiCommand::CircularProgress { .. }
            | UiCommand::GroupBegin { .. }
            | UiCommand::GroupEnd
            | UiCommand::SetCursor { .. }
            | UiCommand::PushCursor
            | UiCommand::PopCursor => {}
        }
    }

    // 3. Two text runs must not paint over each other. Neighbouring
    // labels on one row are fine while their boxes stay apart; a real
    // intersection is the "наезд" this audit exists for.
    let mut text_boxes: Vec<(&str, f32, f32, f32, f32)> = Vec::new();
    for command in &commands {
        if let UiCommand::Text {
            content,
            x,
            y,
            size,
            font,
            ..
        } = command
        {
            let run = text_width_in(font.as_deref(), content, *size);
            text_boxes.push((content, *x, *y, run, size * 1.25));
        }
    }
    for (index, a) in text_boxes.iter().enumerate() {
        for b in text_boxes.iter().skip(index + 1) {
            let overlap_x = (a.1 + a.3).min(b.1 + b.3) - a.1.max(b.1);
            let overlap_y = (a.2 + a.4).min(b.2 + b.4) - a.2.max(b.2);
            if overlap_x > 1.0 && overlap_y > 1.0 {
                failures.push(format!(
                    "{at}: text \"{}\" overlaps \"{}\" by {overlap_x:.1}x{overlap_y:.1}",
                    a.0, b.0
                ));
            }
        }
    }

    // 4. On the settings screen, controls must stay inside the content
    // panel they are drawn on (a control below the panel's floor paints
    // over the background instead of the panel).
    if state.screen == Screen::Settings {
        if let Some(content) = menu.items.iter().find(|item| item.name == "content") {
            let bottom = content.position.y + content.size.y;
            for item in menu.items.iter().filter(|item| {
                // The footer hint sits below the panel on purpose.
                item.position.x >= content.position.x - 1.0 && item.name != "settings_hint"
            }) {
                let item_bottom = item.position.y + item.size.y;
                if item_bottom > bottom + 1.0 {
                    failures.push(format!(
                        "{at}: {} bottom {item_bottom:.1} is below the content panel {bottom:.1}",
                        item.name
                    ));
                }
            }
        }
    }
}

/// The browser state most states below start from: two configured rows,
/// already on the table.
fn browser_with_servers() -> MenuScreen {
    let mut screen = MenuScreen::new();
    screen.set_servers(vec![named_server("HOME WATERS"), named_server("FAR FLEET")]);
    screen.handle(MenuInput::Activate); // Play -> browser
    screen
}

/// The settings screen on its default panel.
fn settings_screen() -> MenuScreen {
    let mut screen = MenuScreen::new();
    screen.handle(MenuInput::Down);
    screen.handle(MenuInput::Activate);
    screen
}

/// Every screen a pointer can be on, as fresh instances: one control's
/// activation (which may switch screens) must not hide the next one.
fn pointer_states() -> Vec<(&'static str, Box<dyn Fn() -> MenuScreen>)> {
    vec![
        ("main menu", Box::new(MenuScreen::new)),
        ("browser", Box::new(browser_with_servers)),
        (
            "browser with a pinned favorite",
            Box::new(|| {
                let mut screen = browser_with_servers();
                click(&mut screen, "favorite");
                click(&mut screen, "tab_favorites");
                screen
            }),
        ),
        (
            "browser history tab",
            Box::new(|| {
                let mut screen = browser_with_servers();
                click(&mut screen, "tab_history");
                screen
            }),
        ),
        (
            "browser without servers",
            Box::new(|| {
                let mut screen = MenuScreen::new();
                screen.handle(MenuInput::Activate);
                screen
            }),
        ),
        ("settings", Box::new(settings_screen)),
        (
            "settings, audio panel",
            Box::new(|| {
                let mut screen = settings_screen();
                click(&mut screen, "category_audio");
                screen
            }),
        ),
        (
            "settings, video panel",
            Box::new(|| {
                let mut screen = settings_screen();
                click(&mut screen, "category_video");
                screen
            }),
        ),
        (
            "pause",
            Box::new(|| {
                let mut screen = playing();
                screen.open_pause();
                screen
            }),
        ),
        ("connecting", Box::new(enter_loading)),
        (
            "connection failed",
            Box::new(|| {
                let mut screen = enter_loading();
                screen.connect_failed("no answer");
                screen
            }),
        ),
    ]
}
