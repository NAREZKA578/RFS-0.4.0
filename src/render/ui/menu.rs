//! Menu
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::render::textures::Texture;
use crate::rhi::ui::UiCommand;
use glam::{Vec2, Vec4};
use std::sync::Arc;

use super::model::{rgba, UiBatch};

/// Menu layout. Asserted exactly in `ui_pass_model.rs`, so it is named once
/// here and cited there.
const TITLE_SIZE: f32 = 24.0;
const ITEM_TEXT_SIZE: f32 = 16.0;
/// Vertical distance between stacked item tops.
const ITEM_PITCH: f32 = 48.0;
/// Height of the title zone, where stacked items start below.
const HEADER_HEIGHT: f32 = 64.0;
const MENU_PAD: f32 = 24.0;
/// Text inset inside an item's own rectangle.
const BOX_PAD: f32 = 8.0;
const CHECKBOX_BOX: f32 = 20.0;
/// Inside inset of a checkbox's filled square: 20 - 4 - 4 = 12 side.
const CHECKBOX_FILL_INSET: f32 = 4.0;
const OUTLINE_THICKNESS: f32 = 2.0;
const TITLE_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const ITEM_TEXT_COLOR: [f32; 4] = [1.0, 1.0, 1.0, 1.0];
const TRACK_COLOR: [f32; 4] = [0.15, 0.15, 0.15, 1.0];
/// The selected-item marker on a [`MenuItemType::Nav`] row.
const NAV_BAR_WIDTH: f32 = 3.0;

/// A full-screen dim layer drawn behind a menu panel.
///
/// The menu itself only knows its own rectangle; the scrim is what makes a
/// menu readable over a live scene. It is optional because `Menu::new` is also
/// used for panels that should not dim the picture (the scoreboard, debug
/// menus), and an absent scrim must compile to exactly the commands it did
/// before this field existed.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MenuScrim {
    pub position: Vec2,
    pub size: Vec2,
    pub color: Vec4,
}

/// Menu type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MenuType {
    #[default]
    Main,
    Settings,
    ShipSelection,
    LoadoutSelection,
    Pause,
    InGame,
    Scoreboard,
    /// The full-screen loading screen shown while the client connects to
    /// the server and waits for the world (the Squad-style takeover, not a
    /// floating panel).
    Loading,
    /// The server list reached from Play: a table on the left, the selected
    /// server's details on the right, one join control.
    ServerBrowser,
    /// The modal shown when a connection attempt fails or a live link dies:
    /// the reason and one way back to the server browser.
    ConnectionFailed,
}

/// Menu
pub struct Menu {
    pub menu_type: MenuType,
    pub title: String,
    pub position: Vec2,
    pub size: Vec2,
    pub background_color: Vec4,
    pub background_texture: Option<Arc<Texture>>,
    /// Optional full-screen dim layer behind the panel.
    pub scrim: Option<MenuScrim>,
    pub visible: bool,
    pub items: Vec<MenuItem>,
    pub selected_index: usize,
}

impl Menu {
    pub fn new(menu_type: MenuType) -> Self {
        let (title, items) = default_content(menu_type);

        Self {
            menu_type,
            title,
            position: Vec2::new(0.0, 0.0),
            size: Vec2::new(400.0, 600.0),
            background_color: Vec4::new(0.1, 0.1, 0.1, 0.9),
            background_texture: None,
            scrim: None,
            visible: true,
            items,
            selected_index: 0,
        }
    }

    pub fn menu_type(&self) -> MenuType {
        self.menu_type
    }

    pub fn set_menu_type(&mut self, menu_type: MenuType) {
        self.menu_type = menu_type;
        // Rebuild menu items for the new type
        let (title, items) = default_content(menu_type);
        self.title = title;
        self.items = items;
        self.selected_index = 0;
    }

    pub fn set_position(&mut self, position: Vec2) {
        self.position = position;
    }

    pub fn set_size(&mut self, size: Vec2) {
        self.size = size;
    }

    pub fn set_background_color(&mut self, color: Vec4) {
        self.background_color = color;
    }

    pub fn set_background_texture(&mut self, texture: Arc<Texture>) {
        self.background_texture = Some(texture);
    }

    /// Draw (or stop drawing) a full-screen dim layer behind the panel.
    pub fn set_scrim(&mut self, scrim: Option<MenuScrim>) {
        self.scrim = scrim;
    }

    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub fn add_item(&mut self, item: MenuItem) {
        self.items.push(item);
    }

    pub fn remove_item(&mut self, index: usize) -> Option<MenuItem> {
        if index < self.items.len() {
            Some(self.items.remove(index))
        } else {
            None
        }
    }

    pub fn get_item(&self, index: usize) -> Option<&MenuItem> {
        self.items.get(index)
    }

    pub fn get_item_mut(&mut self, index: usize) -> Option<&mut MenuItem> {
        self.items.get_mut(index)
    }

    pub fn selected_index(&self) -> usize {
        self.selected_index
    }

    pub fn set_selected_index(&mut self, index: usize) {
        if index < self.items.len() {
            self.selected_index = index;
        }
    }

    pub fn next_item(&mut self) {
        if self.selected_index + 1 < self.items.len() {
            self.selected_index += 1;
        }
    }

    pub fn previous_item(&mut self) {
        if self.selected_index > 0 {
            self.selected_index -= 1;
        }
    }

    pub fn select_item(&mut self) -> Option<&MenuItem> {
        self.items.get(self.selected_index)
    }

    pub fn update(&mut self, delta_time: std::time::Duration) {
        // Update menu items
        for item in &mut self.items {
            item.update(delta_time);
        }
    }

    /// Compiles the menu into `UiCommand`s, replacing the stub `render` and
    /// its nine `render_*` helpers this once replaced (Bug №724).
    ///
    /// Layout: the background fills `position..position+size`; the title text
    /// sits at the top-left padding; items are either at their explicit
    /// `position` or stacked one `ITEM_PITCH` apart below the header. Selected
    /// highlighting uses the menu's `selected_index` when the item is enabled;
    /// otherwise the item's own colour rule applies.
    ///
    /// v1 scope, on the record: a dropdown renders like a button (no expanded
    /// option list) and carries only its name — per-option lists are v2.
    pub fn to_commands(&self, batch: &mut UiBatch) {
        if !self.visible {
            return;
        }
        let (x, y, w, h) = (self.position.x, self.position.y, self.size.x, self.size.y);

        // Behind everything, including the panel: a menu over a live scene is
        // unreadable without the dim, and the panel is what has to stay crisp.
        if let Some(scrim) = self.scrim {
            batch.commands.push(UiCommand::Rectangle {
                x: scrim.position.x,
                y: scrim.position.y,
                width: scrim.size.x,
                height: scrim.size.y,
                color: rgba(scrim.color),
                corner_radius: 0.0,
            });
        }

        if let Some(texture) = &self.background_texture {
            let id = batch.push_texture(texture);
            batch.commands.push(UiCommand::Image {
                texture_id: id,
                x,
                y,
                width: w,
                height: h,
                uv_min: [0.0, 0.0],
                uv_max: [1.0, 1.0],
                color: rgba(self.background_color),
            });
        } else {
            batch.commands.push(UiCommand::Rectangle {
                x,
                y,
                width: w,
                height: h,
                color: rgba(self.background_color),
                corner_radius: 0.0,
            });
        }

        if !self.title.is_empty() {
            batch.commands.push(UiCommand::Text {
                content: self.title.clone(),
                x: x + MENU_PAD,
                y: y + MENU_PAD,
                size: TITLE_SIZE,
                color: TITLE_COLOR,
                font: None,
            });
        }

        for (index, item) in self.items.iter().enumerate() {
            let at = if item.position == Vec2::ZERO {
                Vec2::new(x + MENU_PAD, y + HEADER_HEIGHT + index as f32 * ITEM_PITCH)
            } else {
                item.position
            };
            let selected = index == self.selected_index && item.enabled;
            let color = if selected {
                rgba(item.selected_color)
            } else {
                rgba(item.color())
            };
            match item.item_type {
                MenuItemType::Button | MenuItemType::Dropdown => {
                    batch.commands.push(rect(at, item.size, color));
                    push_item_text(batch, item, at, selected);
                }
                MenuItemType::Label => push_item_text(batch, item, at, selected),
                MenuItemType::Panel => {
                    batch.commands.push(rect(at, item.size, color));
                }
                MenuItemType::Outline => {
                    batch.commands.push(UiCommand::RectangleOutline {
                        x: at.x,
                        y: at.y,
                        width: item.size.x,
                        height: item.size.y,
                        color,
                        thickness: OUTLINE_THICKNESS,
                        corner_radius: 0.0,
                    });
                    push_item_text(batch, item, at, selected);
                }
                MenuItemType::Nav => {
                    // A nav row is type, not a box: the selected row gets the
                    // accent marker the reference puts beside its active
                    // entry, and the text itself carries the emphasis.
                    if selected {
                        batch
                            .commands
                            .push(rect(at, Vec2::new(NAV_BAR_WIDTH, item.size.y), color));
                    }
                    push_item_text(batch, item, at, selected);
                }
                MenuItemType::Slider => {
                    batch.commands.push(UiCommand::ProgressBar {
                        x: at.x,
                        y: at.y,
                        width: item.size.x,
                        height: item.size.y,
                        progress: range_ratio(item.value, item.min_value, item.max_value),
                        background_color: TRACK_COLOR,
                        fill_color: color,
                        corner_radius: 0.0,
                    });
                    push_item_text(batch, item, at, selected);
                }
                MenuItemType::Checkbox => {
                    // The square is vertically centred in the item row, the
                    // label sits right of it.
                    let box_y = at.y + (item.size.y - CHECKBOX_BOX) * 0.5;
                    batch.commands.push(UiCommand::RectangleOutline {
                        x: at.x,
                        y: box_y,
                        width: CHECKBOX_BOX,
                        height: CHECKBOX_BOX,
                        color,
                        thickness: OUTLINE_THICKNESS,
                        corner_radius: 0.0,
                    });
                    if item.checked {
                        batch.commands.push(UiCommand::Rectangle {
                            x: at.x + CHECKBOX_FILL_INSET,
                            y: box_y + CHECKBOX_FILL_INSET,
                            width: CHECKBOX_BOX - CHECKBOX_FILL_INSET * 2.0,
                            height: CHECKBOX_BOX - CHECKBOX_FILL_INSET * 2.0,
                            color,
                            corner_radius: 0.0,
                        });
                    }
                    let text_at = Vec2::new(at.x + CHECKBOX_BOX, at.y);
                    push_item_text(batch, item, text_at, selected);
                }
                MenuItemType::TextInput => {
                    batch.commands.push(UiCommand::RectangleOutline {
                        x: at.x,
                        y: at.y,
                        width: item.size.x,
                        height: item.size.y,
                        color,
                        thickness: OUTLINE_THICKNESS,
                        corner_radius: 0.0,
                    });
                    push_item_text(batch, item, at, selected);
                }
            }
        }
    }

    /// The text an item displays. A text input shows what has been typed; when
    /// that is empty it falls back to the item's own text, which for inputs
    /// doubles as the prompt.
    fn item_content(item: &MenuItem) -> String {
        if item.input_text.is_empty() {
            item.text.clone()
        } else {
            item.input_text.clone()
        }
    }
}

/// `(value - min) / (max - min)` clamped into 0..1, degenerate range handled:
/// without the guard a zero-height range divides by zero and hands the GPU NaN.
fn range_ratio(value: f32, min: f32, max: f32) -> f32 {
    if max > min {
        ((value - min) / (max - min)).clamp(0.0, 1.0)
    } else {
        0.0
    }
}

/// A flat quad at an item's position and size. The renderer skips any
/// rectangle with a positive `corner_radius`, so v1 compiles square ones.
fn rect(at: Vec2, size: Vec2, color: [f32; 4]) -> UiCommand {
    UiCommand::Rectangle {
        x: at.x,
        y: at.y,
        width: size.x,
        height: size.y,
        color,
        corner_radius: 0.0,
    }
}

/// An item's label, centred vertically inside its own row height. The size
/// and colour default to the shared values every menu got before the
/// per-item overrides existed.
///
/// Horizontal alignment is resolved here rather than in the renderer: a
/// `UiCommand::Text` carries no alignment field, so the model measures the
/// run with [`text_width`] and places its left edge. The estimate is close
/// enough for menu labels, and it keeps the command stream the same shape it
/// has always had.
fn push_item_text(batch: &mut UiBatch, item: &MenuItem, at: Vec2, selected: bool) {
    let content = Menu::item_content(item);
    if content.is_empty() {
        return;
    }
    let size = item.text_size.unwrap_or(ITEM_TEXT_SIZE);
    let base_color = item.text_color.unwrap_or(Vec4::from(ITEM_TEXT_COLOR));
    let color = if selected {
        item.selected_text_color.unwrap_or(base_color)
    } else {
        base_color
    };
    let pad = item.text_pad.unwrap_or(BOX_PAD);
    let width = text_width(&content, size);
    let x = match item.text_align {
        MenuTextAlign::Left => at.x + pad,
        MenuTextAlign::Center => at.x + ((item.size.x - width) * 0.5).max(pad),
        MenuTextAlign::Right => (at.x + item.size.x - pad - width).max(at.x + pad),
    };
    batch.commands.push(UiCommand::Text {
        content,
        x,
        y: at.y + (item.size.y - size) * 0.5,
        size,
        color: rgba(color),
        // The item's own face, or the renderer default (the placeholder)
        // when the menu did not opt into the real one.
        font: item.font.clone(),
    });
}

/// A cheap, deterministic advance estimate for menu layout. The renderer has
/// the real metrics; the model only needs to decide where a centred or
/// right-aligned run starts, and an error of a few pixels there is invisible.
/// The class table is tuned to Inter's proportions, not to the placeholder.
pub(crate) fn text_width(text: &str, size: f32) -> f32 {
    let mut width = 0.0;
    for ch in text.chars() {
        let factor = match ch {
            ' ' => 0.28,
            'i' | 'l' | 'j' | 't' | 'f' | 'r' | 'I' | '1' | '.' | ',' | ':' | ';' | '|' | '\''
            | '!' => 0.31,
            'm' | 'w' | 'M' | 'W' => 0.86,
            '0'..='9' => 0.56,
            'A'..='Z' => 0.64,
            _ => 0.53,
        };
        width += factor * size;
    }
    width
}

impl Default for Menu {
    fn default() -> Self {
        Self::new(MenuType::Main)
    }
}

/// The stock contents of each menu type. `MenuScreen` replaces the items with
/// its own layout, but keeping the defaults here preserves the public
/// `Menu::new(MenuType::…)` contract every other caller and test relies on.
fn default_content(menu_type: MenuType) -> (String, Vec<MenuItem>) {
    match menu_type {
        MenuType::Main => (
            "Main Menu".to_string(),
            vec![
                MenuItem::new("Single Player", MenuItemType::Button),
                MenuItem::new("Multiplayer", MenuItemType::Button),
                MenuItem::new("Settings", MenuItemType::Button),
                MenuItem::new("Quit", MenuItemType::Button),
            ],
        ),
        MenuType::Settings => (
            "Settings".to_string(),
            vec![
                MenuItem::new("Graphics", MenuItemType::Slider),
                MenuItem::new("Audio", MenuItemType::Slider),
                MenuItem::new("Controls", MenuItemType::Button),
                MenuItem::new("Back", MenuItemType::Button),
            ],
        ),
        MenuType::ShipSelection => (
            "Ship Selection".to_string(),
            vec![
                MenuItem::new("Frigate", MenuItemType::Button),
                MenuItem::new("Destroyer", MenuItemType::Button),
                MenuItem::new("Battleship", MenuItemType::Button),
                MenuItem::new("Back", MenuItemType::Button),
            ],
        ),
        MenuType::LoadoutSelection => (
            "Loadout Selection".to_string(),
            vec![
                MenuItem::new("Primary Weapon", MenuItemType::Dropdown),
                MenuItem::new("Secondary Weapon", MenuItemType::Dropdown),
                MenuItem::new("Armor", MenuItemType::Slider),
                MenuItem::new("Back", MenuItemType::Button),
            ],
        ),
        MenuType::Pause => (
            "Pause".to_string(),
            vec![
                MenuItem::new("Resume", MenuItemType::Button),
                MenuItem::new("Settings", MenuItemType::Button),
                MenuItem::new("Quit to Menu", MenuItemType::Button),
                MenuItem::new("Quit Game", MenuItemType::Button),
            ],
        ),
        MenuType::InGame => (
            "".to_string(),
            vec![
                MenuItem::new("Objective", MenuItemType::Label),
                MenuItem::new("Score: 0", MenuItemType::Label),
                MenuItem::new("Time: 00:00", MenuItemType::Label),
            ],
        ),
        MenuType::Scoreboard => (
            "Scoreboard".to_string(),
            vec![
                MenuItem::new("Player 1 - 100", MenuItemType::Label),
                MenuItem::new("Player 2 - 80", MenuItemType::Label),
                MenuItem::new("Player 3 - 60", MenuItemType::Label),
                MenuItem::new("Back", MenuItemType::Button),
            ],
        ),
        MenuType::Loading | MenuType::ServerBrowser | MenuType::ConnectionFailed => {
            (String::new(), Vec::new())
        }
    }
}

/// Menu item type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MenuItemType {
    #[default]
    Button,
    Label,
    Slider,
    Dropdown,
    Checkbox,
    TextInput,
    /// A text row with no box. When selected it grows a thin accent bar at
    /// its left edge — the vertical-menu idiom the reference uses.
    Nav,
    /// A plain filled rectangle: background bands, dividers, previews.
    Panel,
    /// A rectangular outline with a label, for secondary controls.
    Outline,
}

/// Horizontal placement of an item's text inside its own rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MenuTextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// Menu item
#[derive(Debug, Clone)]
pub struct MenuItem {
    pub name: String,
    pub item_type: MenuItemType,
    pub text: String,
    pub position: Vec2,
    pub size: Vec2,
    pub normal_color: Vec4,
    pub selected_color: Vec4,
    pub disabled_color: Vec4,
    pub enabled: bool,
    pub selected: bool,
    /// Whether arrow keys and the pointer may land on this item. Static
    /// panels and read-only labels set this to `false`; otherwise the
    /// highlight would walk across text that cannot be activated.
    pub focusable: bool,
    /// Per-item text size. `None` is the shared `ITEM_TEXT_SIZE` every
    /// caller got before this field existed, so the default keeps every
    /// existing menu pixel-identical; the loading screen's logo and map
    /// name are what need a bigger type.
    pub text_size: Option<f32>,
    /// Per-item text colour. `None` is the shared white; the loading
    /// screen's sub-line is the muted case.
    pub text_color: Option<Vec4>,
    /// Text colour while this item is selected. `None` keeps `text_color`,
    /// which is what every pre-existing menu expects.
    pub selected_text_color: Option<Vec4>,
    /// Horizontal placement inside the item rectangle.
    pub text_align: MenuTextAlign,
    /// Left/right inset for the text. `None` is [`BOX_PAD`].
    pub text_pad: Option<f32>,
    /// Per-item typeface, by registered name (`src/render/ui/fonts.rs`
    /// registers the real faces). `None` keeps the renderer's default —
    /// the 8×8 placeholder — so every menu that does not opt in stays
    /// pixel-identical; the loading screen is what opted in.
    pub font: Option<String>,
    /// For sliders
    pub value: f32,
    pub min_value: f32,
    pub max_value: f32,
    /// For dropdowns
    pub options: Vec<String>,
    pub selected_option: usize,
    /// For checkboxes
    pub checked: bool,
    /// For text inputs
    pub input_text: String,
    pub cursor_position: usize,
}

impl MenuItem {
    pub fn new(name: &str, item_type: MenuItemType) -> Self {
        Self {
            name: name.to_string(),
            item_type,
            text: name.to_string(),
            position: Vec2::ZERO,
            size: Vec2::new(200.0, 40.0),
            normal_color: Vec4::new(0.8, 0.8, 0.8, 1.0),
            selected_color: Vec4::new(1.0, 1.0, 0.5, 1.0),
            disabled_color: Vec4::new(0.5, 0.5, 0.5, 0.5),
            enabled: true,
            selected: false,
            focusable: true,
            text_size: None,
            text_color: None,
            selected_text_color: None,
            text_align: MenuTextAlign::Left,
            text_pad: None,
            font: None,
            value: 0.5,
            min_value: 0.0,
            max_value: 1.0,
            options: Vec::new(),
            selected_option: 0,
            checked: false,
            input_text: String::new(),
            cursor_position: 0,
        }
    }

    pub fn with_text(mut self, text: &str) -> Self {
        self.text = text.to_string();
        self
    }

    pub fn with_position(mut self, position: Vec2) -> Self {
        self.position = position;
        self
    }

    pub fn with_size(mut self, size: Vec2) -> Self {
        self.size = size;
        self
    }

    pub fn with_colors(mut self, normal: Vec4, selected: Vec4, disabled: Vec4) -> Self {
        self.normal_color = normal;
        self.selected_color = selected;
        self.disabled_color = disabled;
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Make this item part of (or exempt from) keyboard and pointer focus.
    pub fn with_focusable(mut self, focusable: bool) -> Self {
        self.focusable = focusable;
        self
    }

    /// Override this item's text size (see [`MenuItem::text_size`]).
    pub fn with_text_size(mut self, size: f32) -> Self {
        self.text_size = Some(size.max(1.0));
        self
    }

    /// Override this item's text colour (see [`MenuItem::text_color`]).
    pub fn with_text_color(mut self, color: Vec4) -> Self {
        self.text_color = Some(color);
        self
    }

    /// Set the colour the label takes while this item is selected.
    pub fn with_selected_text_color(mut self, color: Vec4) -> Self {
        self.selected_text_color = Some(color);
        self
    }

    /// Place the label left, centred or right inside the item rectangle.
    pub fn with_text_align(mut self, align: MenuTextAlign) -> Self {
        self.text_align = align;
        self
    }

    /// Override the label's left/right inset (see [`MenuItem::text_pad`]).
    pub fn with_text_pad(mut self, pad: f32) -> Self {
        self.text_pad = Some(pad.max(0.0));
        self
    }

    /// Set this item's typeface by registered name
    /// (see [`MenuItem::font`]).
    pub fn with_font(mut self, font: &str) -> Self {
        self.font = Some(font.to_string());
        self
    }

    pub fn with_value_range(mut self, value: f32, min: f32, max: f32) -> Self {
        self.value = value.clamp(min, max);
        self.min_value = min;
        self.max_value = max;
        self
    }

    pub fn with_options(mut self, options: Vec<String>) -> Self {
        self.options = options;
        self
    }

    pub fn with_checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn update(&mut self, _delta_time: std::time::Duration) {
        // Update menu item (animations, etc.)
    }

    pub fn color(&self) -> Vec4 {
        if !self.enabled {
            self.disabled_color
        } else if self.selected {
            self.selected_color
        } else {
            self.normal_color
        }
    }

    pub fn set_value(&mut self, value: f32) {
        self.value = value.clamp(self.min_value, self.max_value);
    }

    pub fn set_selected_option(&mut self, index: usize) {
        if index < self.options.len() {
            self.selected_option = index;
        }
    }

    pub fn set_checked(&mut self, checked: bool) {
        self.checked = checked;
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
    }

    pub fn set_input_text(&mut self, text: &str) {
        self.input_text = text.to_string();
    }

    pub fn set_cursor_position(&mut self, position: usize) {
        self.cursor_position = position.min(self.input_text.len());
    }
}

impl Default for MenuItem {
    fn default() -> Self {
        Self::new("default", MenuItemType::Button)
    }
}
