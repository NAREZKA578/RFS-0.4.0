//! Integration tests for the render::ui module.
//!
//! Covers: Menu, MenuItem, MenuItemType, MenuType, HUD, HUDElement,
//! HUDAlignment.

use glam::{Vec2, Vec4};
use rfs_client::render::ui::hud::{HUDAlignment, HUDDamageIndicator, HUDElement, HUD};
use rfs_client::render::ui::menu::{Menu, MenuItem, MenuItemType, MenuType};
use std::time::Duration;

const EPSILON: f32 = 1e-3;

#[test]
fn menu_main_contains_default_items() {
    let menu = Menu::new(MenuType::Main);
    assert_eq!(menu.menu_type, MenuType::Main);
    assert!(!menu.title.is_empty());
    assert!(menu.visible);
    assert_eq!(menu.items.len(), 4);
    assert!(menu.get_item(0).is_some());
}

#[test]
fn menu_add_and_get_item() {
    let mut menu = Menu::new(MenuType::Pause);
    let before = menu.items.len();
    menu.add_item(MenuItem::new("Resume", MenuItemType::Button).with_text("Resume"));
    assert_eq!(menu.items.len(), before + 1);
    let item = menu.get_item(menu.items.len() - 1).unwrap();
    assert_eq!(item.name, "Resume");
    assert_eq!(item.item_type, MenuItemType::Button);
}

#[test]
fn menu_remove_item() {
    let mut menu = Menu::new(MenuType::Settings);
    let before = menu.items.len();
    let removed = menu.remove_item(0);
    assert!(removed.is_some());
    assert_eq!(menu.items.len(), before - 1);
}

#[test]
fn menu_selection_navigation() {
    let mut menu = Menu::new(MenuType::Main);
    menu.set_selected_index(0);
    assert_eq!(menu.selected_index(), 0);

    menu.next_item();
    assert_eq!(menu.selected_index(), 1);

    menu.previous_item();
    assert_eq!(menu.selected_index(), 0);

    assert!(menu.select_item().is_some());
    assert_eq!(menu.select_item().unwrap().name, "Single Player");
}

#[test]
fn menu_set_selected_index_bound() {
    let mut menu = Menu::new(MenuType::Settings);
    let last = menu.items.len() - 1;
    menu.set_selected_index(last);
    assert_eq!(menu.selected_index(), last);
    assert!(menu.get_item(last).is_some());
}

#[test]
fn menu_visibility_flags() {
    let mut menu = Menu::new(MenuType::InGame);
    assert!(menu.visible);
    menu.set_visible(false);
    assert!(!menu.visible);
}

#[test]
fn hud_screen_size() {
    let hud = HUD::new(1920, 1080);
    assert_eq!(hud.screen_size(), Vec2::new(1920.0, 1080.0));
}

#[test]
fn hud_add_get_remove_element() {
    let mut hud = HUD::new(1280, 720);
    hud.add_element(HUDElement::new("health_bar"));
    assert!(hud.get_element("health_bar").is_some());

    let element = hud.get_element_mut("health_bar").unwrap();
    element.visible = false;
    assert!(!hud.get_element("health_bar").unwrap().visible);

    assert!(hud.remove_element("health_bar").is_some());
    assert!(hud.get_element("health_bar").is_none());
}

#[test]
fn hud_element_alignment_positions() {
    let mut element = HUDElement::new("crosshair")
        .with_position(Vec2::new(10.0, 20.0))
        .with_size(Vec2::new(40.0, 40.0))
        .with_alignment(HUDAlignment::TopLeft);
    element.visible = true;

    let screen = Vec2::new(1920.0, 1080.0);
    let top_left = element.calculate_position(screen);
    assert_eq!(top_left, Vec2::new(10.0, 20.0));

    element.alignment = HUDAlignment::TopRight;
    let top_right = element.calculate_position(screen);
    // The returned point is the top-left of a 40x40 rect: subtract the size
    // as well as the inset or the element hangs off the right edge.
    assert_eq!(top_right, Vec2::new(1870.0, 20.0));

    element.alignment = HUDAlignment::CenterLeft;
    let center_left = element.calculate_position(screen);
    assert!((center_left.x - 10.0).abs() < EPSILON);
    // Centred means the rect's mid-height lands on the screen midpoint plus
    // the inset: 1080/2 + 20 - 40/2 = 540.
    assert!((center_left.y - 540.0).abs() < EPSILON);

    element.alignment = HUDAlignment::BottomRight;
    let bottom_right = element.calculate_position(screen);
    assert_eq!(bottom_right, Vec2::new(1870.0, 1020.0));
}

#[test]
fn hud_element_defaults() {
    let element = HUDElement::default();
    assert_eq!(element.name, "default");
    assert_eq!(element.position, Vec2::ZERO);
    assert_eq!(element.size, Vec2::ONE);
    assert_eq!(element.alignment, HUDAlignment::Center);
    assert_eq!(element.color, Vec4::ONE);
    assert!(element.visible);
    assert_eq!(element.z_index, 0);
}

#[test]
fn hud_update_does_not_panic() {
    let mut hud = HUD::new(1920, 1080);
    hud.set_screen_size(2560, 1440);
    assert_eq!(hud.screen_size(), Vec2::new(2560.0, 1440.0));
    hud.update(Duration::from_secs_f32(0.016));
}

#[test]
fn hud_damage_indicators_expire() {
    // The indicator's own clock is the contract HUD::update relies on to drop
    // it: alive inside its lifetime, expired at the end.
    let mut indicator = HUDDamageIndicator::new(Vec2::new(100.0, 100.0), Vec2::new(1.0, 0.0), 1.0);
    assert!(!indicator.expired(), "a fresh indicator is alive");
    indicator.update(Duration::from_secs_f32(0.5));
    assert!(!indicator.expired(), "half a lifetime is not expired");
    assert!((indicator.lifetime - 0.5).abs() < EPSILON);
    indicator.update(Duration::from_secs_f32(0.6));
    assert!(indicator.expired(), "past max_lifetime it must expire");

    // The HUD accepts the same cycle: add, tick (the expired indicator is
    // dropped), tick again on the now-empty list.
    let mut hud = HUD::new(1920, 1080);
    hud.add_damage_indicator(indicator);
    hud.update(Duration::from_secs_f32(0.1));
    hud.update(Duration::from_secs_f32(0.1));
}
