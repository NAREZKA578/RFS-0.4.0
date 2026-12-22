//! Free builder functions for the menu's widgets.
//!
//! Each one returns a ready [`MenuItem`] and takes the design tokens as
//! [`MenuStyle`], so a screen file writes content and geometry, never colours
//! or typefaces. These were the `impl MenuScreen` helpers before; they moved
//! out unchanged (same fields, same numbers) so a screen does not need the
//! state machine to build a label.

use glam::{Vec2, Vec4};

use super::fonts::{FONT_HEADING, FONT_REGULAR};
use super::menu::{fit_text, MenuItem, MenuItemType, MenuTextAlign};
use super::style::MenuStyle;

/// A flat filled rectangle: background bands, dividers, previews.
pub fn panel(_style: &MenuStyle, name: &str, position: Vec2, size: Vec2, color: Vec4) -> MenuItem {
    MenuItem::new(name, MenuItemType::Panel)
        .with_text("")
        .with_position(position)
        .with_size(size)
        .with_colors(color, color, color)
        .with_focusable(false)
}

/// A read-only text run inside a rectangle. `font` is a registered face name.
#[allow(clippy::too_many_arguments)]
pub fn label(
    _style: &MenuStyle,
    name: &str,
    text: &str,
    position: Vec2,
    size: Vec2,
    text_size: f32,
    color: Vec4,
    font: &str,
    align: MenuTextAlign,
) -> MenuItem {
    MenuItem::new(name, MenuItemType::Label)
        .with_text(text)
        .with_position(position)
        .with_size(size)
        .with_text_size(text_size)
        .with_text_color(color)
        .with_font(font)
        .with_text_align(align)
        .with_colors(color, color, color)
        .with_focusable(false)
}

/// The screen's big title: heading face, title size, left aligned.
pub fn heading(style: &MenuStyle, name: &str, text: &str, position: Vec2, size: Vec2) -> MenuItem {
    label(
        style,
        name,
        text,
        position,
        size,
        style.title_size,
        style.text,
        FONT_HEADING,
        MenuTextAlign::Left,
    )
}

/// A vertical-menu row: type, not a box. The selected row grows the accent
/// marker at its left edge (the Nav type's selected style).
pub fn nav(style: &MenuStyle, name: &str, text: &str, position: Vec2, width: f32) -> MenuItem {
    MenuItem::new(name, MenuItemType::Nav)
        .with_text(text)
        .with_position(position)
        .with_size(Vec2::new(width, style.nav_height))
        .with_text_size(style.nav_text_size)
        .with_text_color(style.text_muted)
        .with_selected_text_color(style.text)
        .with_font(FONT_HEADING)
        .with_text_pad(24.0)
        .with_colors(style.accent, style.accent, style.accent_dim)
}

/// A filled control. `normal`/`selected` are the fill colours; the disabled
/// fill is the shared dark one.
#[allow(clippy::too_many_arguments)]
pub fn button(
    style: &MenuStyle,
    name: &str,
    text: &str,
    position: Vec2,
    size: Vec2,
    normal: Vec4,
    selected: Vec4,
    text_size: f32,
) -> MenuItem {
    MenuItem::new(name, MenuItemType::Button)
        .with_text(text)
        .with_position(position)
        .with_size(size)
        .with_text_size(text_size)
        .with_text_color(style.text)
        .with_font(FONT_HEADING)
        .with_text_align(MenuTextAlign::Center)
        .with_colors(normal, selected, style.button_disabled)
}

/// The secondary control: dark fill, small type.
pub fn dark_button(
    style: &MenuStyle,
    name: &str,
    text: &str,
    position: Vec2,
    size: Vec2,
) -> MenuItem {
    button(
        style,
        name,
        text,
        position,
        size,
        style.button_dark,
        style.button_dark_hover,
        13.0,
    )
}

/// A checkbox: the square plus its label.
pub fn checkbox(
    style: &MenuStyle,
    name: &str,
    text: &str,
    position: Vec2,
    size: Vec2,
    checked: bool,
) -> MenuItem {
    MenuItem::new(name, MenuItemType::Checkbox)
        .with_text(text)
        .with_position(position)
        .with_size(size)
        .with_checked(checked)
        .with_text_size(14.0)
        .with_text_color(style.text)
        .with_font(FONT_REGULAR)
        .with_text_align(MenuTextAlign::Left)
        .with_text_pad(12.0)
        .with_colors(style.accent, style.accent_hover, style.button_disabled)
}

/// A slider: the track plus its label. The focused fill is the brighter
/// accent, so arrows visibly have a target.
pub fn slider(
    style: &MenuStyle,
    name: &str,
    text: &str,
    position: Vec2,
    size: Vec2,
    value: f32,
    fill: Vec4,
) -> MenuItem {
    MenuItem::new(name, MenuItemType::Slider)
        .with_text(text)
        .with_position(position)
        .with_size(size)
        .with_value_range(value, 0.0, 1.0)
        .with_text_size(14.0)
        .with_text_color(style.text)
        .with_font(FONT_REGULAR)
        .with_text_align(MenuTextAlign::Right)
        .with_text_pad(12.0)
        .with_colors(fill, style.accent_hover, fill)
}

/// A one-pixel horizontal rule.
pub fn rule(style: &MenuStyle, name: &str, position: Vec2, width: f32) -> MenuItem {
    panel(style, name, position, Vec2::new(width, 1.0), style.line)
}

/// A small dim footer line.
pub fn hint(
    style: &MenuStyle,
    name: &str,
    text: &str,
    position: Vec2,
    size: Vec2,
    align: MenuTextAlign,
) -> MenuItem {
    label(
        style,
        name,
        text,
        position,
        size,
        style.hint_size,
        style.text_dim,
        FONT_REGULAR,
        align,
    )
}

/// A section heading inside a content panel.
pub fn section(style: &MenuStyle, name: &str, text: &str, x: f32, y: f32, width: f32) -> MenuItem {
    label(
        style,
        name,
        text,
        Vec2::new(x + 28.0, y + 24.0),
        Vec2::new(width - 56.0, 18.0),
        12.0,
        style.accent,
        FONT_HEADING,
        MenuTextAlign::Left,
    )
}

/// A two-cell read-only row: a dim key on the left, a bright value on the
/// right, the value fitted to its cell.
#[allow(clippy::too_many_arguments)]
pub fn row(
    style: &MenuStyle,
    key_name: &str,
    key: &str,
    key_position: Vec2,
    key_width: f32,
    value_name: &str,
    value: &str,
    value_position: Vec2,
    value_width: f32,
    height: f32,
) -> [MenuItem; 2] {
    [
        label(
            style,
            key_name,
            key,
            key_position,
            Vec2::new(key_width, height),
            11.0,
            style.text_dim,
            FONT_REGULAR,
            MenuTextAlign::Left,
        ),
        label(
            style,
            value_name,
            &fit_text(Some(FONT_REGULAR), value, 12.0, value_width),
            value_position,
            Vec2::new(value_width, height),
            12.0,
            style.text,
            FONT_REGULAR,
            MenuTextAlign::Right,
        ),
    ]
}
