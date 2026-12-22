//! Menu
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::render::textures::Texture;
use crate::rhi::ui::UiCommand;
use glam::{Vec2, Vec4};
use std::sync::Arc;

use super::input::{MenuKey, MenuModifiers};
use super::model::{rgba, UiBatch};
use super::style::{
    MenuStyle, WidgetState, MENU_BOX_PAD as BOX_PAD, MENU_CHECKBOX_BOX as CHECKBOX_BOX,
    MENU_CHECKBOX_FILL_INSET as CHECKBOX_FILL_INSET, MENU_HEADER_HEIGHT as HEADER_HEIGHT,
    MENU_ITEM_PITCH as ITEM_PITCH, MENU_ITEM_TEXT_SIZE as ITEM_TEXT_SIZE,
    MENU_NAV_BAR_WIDTH as NAV_BAR_WIDTH, MENU_OUTLINE_THICKNESS as OUTLINE_THICKNESS, MENU_PAD,
    MENU_TITLE_SIZE as TITLE_SIZE,
};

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
    /// The palette this menu draws with. The amber default is exactly what
    /// the pre-theme constants were, so a `Menu` built by hand is unchanged.
    pub style: MenuStyle,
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
            style: MenuStyle::new(),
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
    /// Items may carry their own clip rectangle ([`MenuItem::clip`]). A run of
    /// items sharing one is wrapped in a single scissor pair, an item wholly
    /// outside it compiles to nothing at all, and a partially visible one is
    /// left to the GPU's scissor - so a row scrolled out of its viewport is
    /// neither painted nor (see `MenuScreen::item_at`) clickable.
    pub fn to_commands(&self, batch: &mut UiBatch) {
        if !self.visible {
            return;
        }
        let style = self.style;
        let (x, y, w, h) = (self.position.x, self.position.y, self.size.x, self.size.y);

        // Behind everything, including the panel: a menu over a live scene is
        // unreadable without the dim, and the panel is what has to stay crisp.
        // The scrim is deliberately outside the panel's clip below: it covers
        // the screen, not the menu rect.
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

        // Everything the menu itself draws is clipped to its own rectangle.
        // The text command carries no per-item clipping: a label wider than
        // its row would otherwise paint over its neighbour or off the screen
        // edge. One scissor for the whole menu keeps the text in one batch.
        batch.commands.push(UiCommand::ScissorBegin {
            x,
            y,
            width: w,
            height: h,
        });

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
                color: style.menu_title_text.to_array(),
                font: None,
            });
        }

        // The clip run currently open, if any. Closed at the end and whenever
        // the next item's clip differs.
        let mut open_clip: Option<[f32; 4]> = None;
        for (index, item) in self.items.iter().enumerate() {
            if item.clip != open_clip {
                if open_clip.is_some() {
                    batch.commands.push(UiCommand::ScissorEnd);
                }
                if let Some(clip) = item.clip {
                    batch.commands.push(UiCommand::ScissorBegin {
                        x: clip[0],
                        y: clip[1],
                        width: clip[2],
                        height: clip[3],
                    });
                }
                open_clip = item.clip;
            }
            // (0,0) means "no position given" for stacked controls, but it is a
            // real position for panels: the screen's full-width top rule and
            // left shade live exactly at the origin, and stacking them under
            // the header moved both.
            let at =
                if item.position == Vec2::ZERO && !matches!(item.item_type, MenuItemType::Panel) {
                    Vec2::new(x + MENU_PAD, y + HEADER_HEIGHT + index as f32 * ITEM_PITCH)
                } else {
                    item.position
                };
            // A run entirely outside its clip would only cost a draw; skipping
            // it is what "scrolled out is not drawn" means in the command list.
            if let Some(clip) = item.clip {
                if !rects_overlap(at, item.size, clip) {
                    continue;
                }
            }
            let selected = index == self.selected_index && item.enabled;
            let state = item.state_with_selected(selected);
            let color = item.fill_for(state);
            match item.item_type {
                MenuItemType::Button | MenuItemType::Dropdown | MenuItemType::Modal => {
                    batch.commands.push(rect(at, item.size, color));
                    push_item_text(batch, item, at, selected, &style);
                }
                MenuItemType::Label => push_item_text(batch, item, at, selected, &style),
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
                        corner_radius: item.corner_radius,
                    });
                    push_item_text(batch, item, at, selected, &style);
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
                    push_item_text(batch, item, at, selected, &style);
                }
                MenuItemType::Tab => {
                    // A tab is a label with an underline under the active one.
                    // The active marker is the screen's own (it aligns with the
                    // table); this adds only the keyboard-focus underline, so a
                    // focused active tab is not underlined twice.
                    if selected && !item.active {
                        batch.commands.push(rect(
                            Vec2::new(at.x, at.y + item.size.y - 3.0),
                            Vec2::new(item.size.x, 3.0),
                            rgba(style.accent),
                        ));
                    }
                    push_item_text(batch, item, at, selected, &style);
                }
                MenuItemType::TableRow => {
                    // A row is a filled band first: its fill *is* the row.
                    batch.commands.push(rect(at, item.size, color));
                    push_item_text(batch, item, at, selected, &style);
                }
                MenuItemType::Slider => {
                    batch.commands.push(UiCommand::ProgressBar {
                        x: at.x,
                        y: at.y,
                        width: item.size.x,
                        height: item.size.y,
                        progress: range_ratio(item.value, item.min_value, item.max_value),
                        background_color: style.menu_track.to_array(),
                        fill_color: color,
                        corner_radius: item.corner_radius,
                    });
                    push_item_text(batch, item, at, selected, &style);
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
                    // The label's 20px offset from the square is applied by
                    // push_item_text itself (the checkbox inset); adding it
                    // here as well started the text 40px in and could push it
                    // past the row's right edge.
                    push_item_text(batch, item, at, selected, &style);
                }
                MenuItemType::TextInput => {
                    batch.commands.push(UiCommand::RectangleOutline {
                        x: at.x,
                        y: at.y,
                        width: item.size.x,
                        height: item.size.y,
                        color,
                        thickness: OUTLINE_THICKNESS,
                        corner_radius: item.corner_radius,
                    });
                    push_item_text(batch, item, at, selected, &style);
                    // The caret is a one-pixel bar after the drawn prefix, so
                    // it sits exactly where the next character will go.
                    if selected || item.focused {
                        let content = Menu::item_content(item);
                        let size = item.text_size.unwrap_or(ITEM_TEXT_SIZE);
                        let prefix: String = content.chars().take(item.cursor_position).collect();
                        let caret_x =
                            at.x + BOX_PAD + text_width_in(item.font.as_deref(), &prefix, size);
                        batch.commands.push(UiCommand::Rectangle {
                            x: caret_x,
                            y: at.y + 4.0,
                            width: 1.5,
                            height: (item.size.y - 8.0).max(1.0),
                            color: rgba(style.accent),
                            corner_radius: 0.0,
                        });
                    }
                }
            }
        }
        if open_clip.is_some() {
            batch.commands.push(UiCommand::ScissorEnd);
        }

        batch.commands.push(UiCommand::ScissorEnd);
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
fn push_item_text(
    batch: &mut UiBatch,
    item: &MenuItem,
    at: Vec2,
    selected: bool,
    style: &MenuStyle,
) {
    let raw = Menu::item_content(item);
    if raw.is_empty() {
        return;
    }
    let size = item.text_size.unwrap_or(ITEM_TEXT_SIZE);
    let base_color = item.text_color.unwrap_or(style.menu_item_text);
    let color = if selected {
        item.selected_text_color.unwrap_or(base_color)
    } else {
        base_color
    };
    let pad = item.text_pad.unwrap_or(BOX_PAD);
    // The label may never paint outside its own row: a server name, a chat
    // line or a translated button can be longer than the box that holds it,
    // and the text command has no clipping of its own. The room left for the
    // run is the box minus the checkbox square and the insets the alignment
    // will apply, so the fit and the placement agree by construction.
    let inset = match item.item_type {
        MenuItemType::Checkbox => CHECKBOX_BOX,
        _ => 0.0,
    };
    let available = match item.text_align {
        MenuTextAlign::Left => item.size.x - inset - pad,
        MenuTextAlign::Center | MenuTextAlign::Right => item.size.x - inset - 2.0 * pad,
    }
    .max(0.0);
    let y = at.y + (item.size.y - size) * 0.5;
    if item.wrap {
        // Wrapped runs are laid out by the renderer, which is where the font
        // metrics live: `UiTextLayout` breaks lines, honours `max_width` and
        // aligns the result. The model only names the box and the alignment.
        let align = match item.text_align {
            MenuTextAlign::Left => crate::rhi::ui::UiAlignment::TopLeft,
            MenuTextAlign::Center => crate::rhi::ui::UiAlignment::TopCenter,
            MenuTextAlign::Right => crate::rhi::ui::UiAlignment::TopRight,
        };
        batch.commands.push(UiCommand::TextBlock {
            content: raw,
            x: at.x + inset + pad,
            y,
            size,
            color: rgba(color),
            font: item.font.clone(),
            max_width: available,
            align,
        });
        return;
    }
    let content = fit_text(item.font.as_deref(), &raw, size, available);
    if content.is_empty() {
        return;
    }
    let width = text_width_in(item.font.as_deref(), &content, size);
    let x = match item.text_align {
        MenuTextAlign::Left => at.x + inset + pad,
        MenuTextAlign::Center => at.x + inset + ((item.size.x - inset - width) * 0.5).max(pad),
        MenuTextAlign::Right => (at.x + item.size.x - pad - width).max(at.x + inset + pad),
    };
    batch.commands.push(UiCommand::Text {
        content,
        x,
        y,
        size,
        color: rgba(color),
        // The item's own face, or the renderer default (the placeholder)
        // when the menu did not opt into the real one.
        font: item.font.clone(),
    });
}

/// Whether an item rectangle has any area inside `clip`.
fn rects_overlap(at: Vec2, size: Vec2, clip: [f32; 4]) -> bool {
    at.x < clip[0] + clip[2]
        && at.x + size.x > clip[0]
        && at.y < clip[1] + clip[3]
        && at.y + size.y > clip[1]
}

/// Cut `text` drawn in `font` to the widest prefix that still fits
/// `max_width` once an ellipsis is added. Callers that know a row's inner
/// width use this to keep a run inside its box; the menu's own text
/// compilation applies it to every label.
pub(crate) fn fit_text(font: Option<&str>, text: &str, size: f32, max_width: f32) -> String {
    if max_width <= 0.0 {
        return String::new();
    }
    let width = |text: &str| text_width_in(font, text, size);
    if width(text) <= max_width {
        return text.to_string();
    }
    let ellipsis = "...";
    if width(ellipsis) >= max_width {
        return String::new();
    }
    // Cut from the full run and re-measure the *whole* candidate including
    // the ellipsis: the ellipsis' own width is not additive, because kerning
    // between the last kept character and the first dot changes it. That
    // difference is exactly what let a fitted label end a few pixels past
    // its box.
    let mut out: String = text.chars().collect();
    while !out.is_empty() {
        out.pop();
        let candidate = format!("{out}{ellipsis}");
        if width(&candidate) <= max_width {
            return candidate;
        }
    }
    String::new()
}

/// A cheap, deterministic advance estimate for menu layout. The renderer has
/// the real metrics; the model only needs to decide where a centred or
/// right-aligned run starts, and an error of a few pixels there is invisible.
/// The class table is tuned to Inter's proportions, not to the placeholder.
/// Width of `text` at `size`, in `font` when that face is one the client
/// shipped (exact metrics), through the estimate otherwise.
///
/// Every caller that knows which font an item draws with should come through
/// here: the estimate is Latin-tuned, and a Cyrillic label measured short is
/// exactly how right-aligned text ends up outside its box.
pub(crate) fn text_width_in(font: Option<&str>, text: &str, size: f32) -> f32 {
    font.and_then(|name| super::fonts::measure_text(name, text, size))
        .unwrap_or_else(|| text_width(text, size))
}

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
    /// A tab in a strip: a label with an underline under the active one.
    Tab,
    /// One row of a table: a fill only when hovered/selected, then its label.
    TableRow,
    /// A modal panel: focus and pointer input are trapped in it while open.
    Modal,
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
    /// Pointer is over this item (set by the widget event layer).
    pub hovered: bool,
    /// Pointer is held on this item.
    pub pressed: bool,
    /// Keyboard focus is on this item.
    pub focused: bool,
    /// Fill while hovered. `None` keeps the normal colour, so an item that
    /// never opted in is unchanged.
    pub hover_color: Option<Vec4>,
    /// Fill while pressed. `None` keeps the selected colour.
    pub pressed_color: Option<Vec4>,
    /// The item is the active member of its group (the open tab), even when
    /// focus is elsewhere.
    pub active: bool,
    /// A dropdown's option list is expanded.
    pub options_open: bool,
    /// Inherited clip rectangle `[x, y, w, h]`; the item is drawn and clicked
    /// only inside it.
    pub clip: Option<[f32; 4]>,
    /// Let the renderer wrap the label to the item's width through
    /// `UiTextLayout` instead of cutting it with an ellipsis.
    pub wrap: bool,
    /// SDF corner radius for this item's filled shapes.
    pub corner_radius: f32,
}

/// What a widget decided an input meant.
///
/// The screen applies the action to its own state; the widget only names the
/// intent, so the same mapping serves keyboard, pointer and gamepad.
#[derive(Debug, Clone, PartialEq)]
pub enum WidgetAction {
    /// Click, Enter, Space, gamepad South.
    Activate,
    /// The slider moved by this much, in its own units.
    Adjust(f32),
    /// The text field wants this edit.
    Text(TextAction),
    /// A dropdown opened its list.
    Open,
    /// A dropdown or modal closed.
    Close,
    /// A dropdown or list picked option `n`.
    Select(usize),
    /// A list-like widget moved by `n` entries (negative is up/left).
    Step(isize),
}

/// One text-editing verb, applied by whoever owns the buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextAction {
    Insert(char),
    Backspace,
    Delete,
    Left { extend: bool },
    Right { extend: bool },
    Home { extend: bool },
    End { extend: bool },
    SelectAll,
    Copy,
    Cut,
    Paste(String),
}

/// One input addressed to a widget.
#[derive(Debug, Clone, PartialEq)]
pub enum WidgetEvent {
    PointerEnter,
    PointerLeave,
    PointerDown,
    PointerUp,
    Wheel(f32),
    Key(MenuKey, MenuModifiers),
    Text(char),
    /// A paste from the platform clipboard: the text travels in the event
    /// because a widget has no clipboard of its own.
    Paste(String),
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
            hovered: false,
            pressed: false,
            focused: false,
            hover_color: None,
            pressed_color: None,
            active: false,
            options_open: false,
            clip: None,
            wrap: false,
            corner_radius: 0.0,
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

    /// The interaction state, with the menu's own "this is the selected row"
    /// folded in.
    pub fn state(&self) -> WidgetState {
        WidgetState::of(
            self.enabled,
            self.pressed,
            self.hovered,
            self.focused,
            self.selected,
        )
    }

    /// [`Self::state`] with the menu's selected index treated as selection.
    pub fn state_with_selected(&self, selected: bool) -> WidgetState {
        WidgetState::of(
            self.enabled,
            self.pressed,
            self.hovered,
            self.focused,
            self.selected || selected,
        )
    }

    /// The fill colour for `state`: the explicit per-item colours keep their
    /// old meaning, the optional hover/pressed ones override only when set.
    pub fn fill_for(&self, state: WidgetState) -> [f32; 4] {
        let color = match state {
            WidgetState::Pressed => self.pressed_color.unwrap_or(self.selected_color),
            WidgetState::Hover => self.hover_color.unwrap_or(self.normal_color),
            WidgetState::Disabled => self.disabled_color,
            WidgetState::Focused | WidgetState::Selected => self.selected_color,
            WidgetState::Normal => self.normal_color,
        };
        rgba(color)
    }

    /// Clip the item to a rectangle `[x, y, w, h]`.
    pub fn with_clip(mut self, clip: [f32; 4]) -> Self {
        self.clip = Some(clip);
        self
    }

    /// Wrap the label to the item's width instead of cutting it.
    pub fn with_wrap(mut self) -> Self {
        self.wrap = true;
        self
    }

    /// Mark this item as the active member of its group.
    pub fn with_active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }

    /// Round this item's filled shapes.
    pub fn with_corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius.max(0.0);
        self
    }

    /// The hover fill, for a control that wants one.
    pub fn with_hover_color(mut self, color: Vec4) -> Self {
        self.hover_color = Some(color);
        self
    }

    /// The pressed fill, for a control that wants one.
    pub fn with_pressed_color(mut self, color: Vec4) -> Self {
        self.pressed_color = Some(color);
        self
    }

    /// Feed one input to this widget and get its intent back.
    ///
    /// The mapping is the widget's own definition: a checkbox toggles, a
    /// slider adjusts, a text field edits, a dropdown opens. The caller (the
    /// screen) owns the state the action applies to, which is what lets one
    /// action layer serve a rebuilt-every-frame item list.
    pub fn on_event(&mut self, event: WidgetEvent) -> Option<WidgetAction> {
        // Pointer bookkeeping first: it is the same for every widget.
        match &event {
            WidgetEvent::PointerEnter => {
                self.hovered = true;
                return None;
            }
            WidgetEvent::PointerLeave => {
                self.hovered = false;
                self.pressed = false;
                return None;
            }
            WidgetEvent::PointerDown => {
                self.pressed = true;
                return None;
            }
            WidgetEvent::PointerUp => {
                let was_pressed = self.pressed;
                self.pressed = false;
                if !self.enabled {
                    return None;
                }
                // A release outside the item is not a click.
                if !was_pressed && !self.hovered {
                    return None;
                }
                return self.activate_action();
            }
            _ => {}
        }
        if !self.enabled {
            return None;
        }
        match (self.item_type, event) {
            // Text-like widgets.
            (MenuItemType::TextInput, WidgetEvent::Text(ch)) => {
                Some(WidgetAction::Text(TextAction::Insert(ch)))
            }
            (MenuItemType::TextInput, WidgetEvent::Paste(text)) => {
                Some(WidgetAction::Text(TextAction::Paste(text)))
            }
            (MenuItemType::TextInput, WidgetEvent::Key(key, modifiers)) => {
                let extend = modifiers.shift;
                let action = if modifiers.control {
                    match key {
                        MenuKey::Space => TextAction::SelectAll,
                        MenuKey::Enter => TextAction::Copy,
                        MenuKey::Delete => TextAction::Cut,
                        _ => return None,
                    }
                } else {
                    match key {
                        MenuKey::Backspace => TextAction::Backspace,
                        MenuKey::Delete => TextAction::Delete,
                        MenuKey::Left => TextAction::Left { extend },
                        MenuKey::Right => TextAction::Right { extend },
                        MenuKey::Home => TextAction::Home { extend },
                        MenuKey::End => TextAction::End { extend },
                        MenuKey::Space => TextAction::Insert(' '),
                        _ => return None,
                    }
                };
                Some(WidgetAction::Text(action))
            }
            // A slider is adjusted, not activated, by the arrows and the wheel.
            (MenuItemType::Slider, WidgetEvent::Key(key, _)) => match key {
                MenuKey::Left => Some(WidgetAction::Adjust(-1.0)),
                MenuKey::Right => Some(WidgetAction::Adjust(1.0)),
                MenuKey::Enter | MenuKey::Space => Some(WidgetAction::Activate),
                _ => None,
            },
            (MenuItemType::Slider, WidgetEvent::Wheel(lines)) => {
                Some(WidgetAction::Adjust(lines.signum()))
            }
            // A dropdown opens, closes, and walks its list.
            (MenuItemType::Dropdown, WidgetEvent::Key(key, _)) => match key {
                MenuKey::Enter | MenuKey::Space => self.activate_action(),
                MenuKey::Down => Some(WidgetAction::Step(1)),
                MenuKey::Up => Some(WidgetAction::Step(-1)),
                MenuKey::Escape => {
                    self.options_open = false;
                    Some(WidgetAction::Close)
                }
                _ => None,
            },
            (MenuItemType::Dropdown, WidgetEvent::Wheel(lines)) => {
                Some(WidgetAction::Step(if lines > 0.0 { 1 } else { -1 }))
            }
            // Tabs and table rows move with the arrows.
            (MenuItemType::Tab, WidgetEvent::Key(MenuKey::Left, _)) => Some(WidgetAction::Step(-1)),
            (MenuItemType::Tab, WidgetEvent::Key(MenuKey::Right, _)) => Some(WidgetAction::Step(1)),
            (MenuItemType::TableRow, WidgetEvent::Key(MenuKey::Up, _)) => {
                Some(WidgetAction::Step(-1))
            }
            (MenuItemType::TableRow, WidgetEvent::Key(MenuKey::Down, _)) => {
                Some(WidgetAction::Step(1))
            }
            // Modal: Escape closes; Tab stays inside (the screen's trap).
            (MenuItemType::Modal, WidgetEvent::Key(MenuKey::Escape, _)) => {
                Some(WidgetAction::Close)
            }
            // Everything else activates on the usual verbs.
            (_, WidgetEvent::Key(MenuKey::Enter | MenuKey::Space, _)) => self.activate_action(),
            _ => None,
        }
    }

    /// The action a plain activation means for this widget's kind.
    fn activate_action(&mut self) -> Option<WidgetAction> {
        match self.item_type {
            MenuItemType::Checkbox => {
                self.checked = !self.checked;
                Some(WidgetAction::Activate)
            }
            MenuItemType::Dropdown => {
                self.options_open = !self.options_open;
                Some(if self.options_open {
                    WidgetAction::Open
                } else {
                    WidgetAction::Close
                })
            }
            MenuItemType::Modal => Some(WidgetAction::Close),
            _ => Some(WidgetAction::Activate),
        }
    }
}

impl Default for MenuItem {
    fn default() -> Self {
        Self::new("default", MenuItemType::Button)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: MenuItemType) -> MenuItem {
        MenuItem::new("widget", kind)
    }

    fn key(code: MenuKey) -> WidgetEvent {
        WidgetEvent::Key(code, MenuModifiers::NONE)
    }

    #[test]
    fn a_button_activates_on_release_or_enter() {
        let mut button = item(MenuItemType::Button);
        assert_eq!(button.on_event(WidgetEvent::PointerDown), None);
        assert_eq!(
            button.on_event(WidgetEvent::PointerUp),
            Some(WidgetAction::Activate)
        );
        assert_eq!(
            button.on_event(key(MenuKey::Enter)),
            Some(WidgetAction::Activate)
        );
        assert_eq!(
            button.on_event(key(MenuKey::Space)),
            Some(WidgetAction::Activate)
        );
    }

    #[test]
    fn a_disabled_widget_does_nothing() {
        let mut button = item(MenuItemType::Button).with_enabled(false);
        button.on_event(WidgetEvent::PointerDown);
        assert_eq!(button.on_event(WidgetEvent::PointerUp), None);
        assert_eq!(button.on_event(key(MenuKey::Enter)), None);
    }

    #[test]
    fn a_checkbox_toggles_itself() {
        let mut checkbox = item(MenuItemType::Checkbox);
        assert!(!checkbox.checked);
        assert_eq!(
            checkbox.on_event(key(MenuKey::Space)),
            Some(WidgetAction::Activate)
        );
        assert!(checkbox.checked);
        checkbox.on_event(key(MenuKey::Space));
        assert!(!checkbox.checked);
    }

    #[test]
    fn a_slider_adjusts_with_arrows_and_wheel() {
        let mut slider = item(MenuItemType::Slider);
        assert_eq!(
            slider.on_event(key(MenuKey::Left)),
            Some(WidgetAction::Adjust(-1.0))
        );
        assert_eq!(
            slider.on_event(key(MenuKey::Right)),
            Some(WidgetAction::Adjust(1.0))
        );
        assert_eq!(
            slider.on_event(WidgetEvent::Wheel(-2.0)),
            Some(WidgetAction::Adjust(-1.0))
        );
        assert_eq!(slider.on_event(key(MenuKey::Down)), None);
    }

    #[test]
    fn a_text_field_maps_text_and_editing_keys() {
        let mut field = item(MenuItemType::TextInput);
        assert_eq!(
            field.on_event(WidgetEvent::Text('ж')),
            Some(WidgetAction::Text(TextAction::Insert('ж')))
        );
        assert_eq!(
            field.on_event(key(MenuKey::Backspace)),
            Some(WidgetAction::Text(TextAction::Backspace))
        );
        assert_eq!(
            field.on_event(key(MenuKey::Delete)),
            Some(WidgetAction::Text(TextAction::Delete))
        );
        assert_eq!(
            field.on_event(WidgetEvent::Key(MenuKey::Left, MenuModifiers::SHIFT)),
            Some(WidgetAction::Text(TextAction::Left { extend: true }))
        );
        assert_eq!(
            field.on_event(WidgetEvent::Key(
                MenuKey::Space,
                MenuModifiers {
                    control: true,
                    ..MenuModifiers::NONE
                }
            )),
            Some(WidgetAction::Text(TextAction::SelectAll))
        );
    }

    #[test]
    fn a_dropdown_opens_walks_and_closes() {
        let mut dropdown = item(MenuItemType::Dropdown);
        assert_eq!(
            dropdown.on_event(key(MenuKey::Enter)),
            Some(WidgetAction::Open)
        );
        assert!(dropdown.options_open);
        assert_eq!(
            dropdown.on_event(key(MenuKey::Down)),
            Some(WidgetAction::Step(1))
        );
        assert_eq!(
            dropdown.on_event(key(MenuKey::Escape)),
            Some(WidgetAction::Close)
        );
        assert!(!dropdown.options_open);
    }

    #[test]
    fn tabs_and_table_rows_step_sideways_and_vertically() {
        let mut tab = item(MenuItemType::Tab);
        assert_eq!(
            tab.on_event(key(MenuKey::Right)),
            Some(WidgetAction::Step(1))
        );
        assert_eq!(tab.on_event(key(MenuKey::Up)), None);
        let mut row = item(MenuItemType::TableRow);
        assert_eq!(
            row.on_event(key(MenuKey::Down)),
            Some(WidgetAction::Step(1))
        );
        assert_eq!(row.on_event(key(MenuKey::Right)), None);
    }

    #[test]
    fn a_modal_closes_on_escape() {
        let mut modal = item(MenuItemType::Modal);
        assert_eq!(
            modal.on_event(key(MenuKey::Escape)),
            Some(WidgetAction::Close)
        );
    }

    #[test]
    fn hover_and_press_are_tracked_from_pointer_events() {
        let mut button = item(MenuItemType::Button);
        button.on_event(WidgetEvent::PointerEnter);
        assert!(button.hovered);
        button.on_event(WidgetEvent::PointerDown);
        assert!(button.pressed);
        assert_eq!(button.state(), WidgetState::Pressed);
        button.on_event(WidgetEvent::PointerUp);
        assert!(!button.pressed);
        button.on_event(WidgetEvent::PointerLeave);
        assert!(!button.hovered);
    }

    #[test]
    fn a_release_that_never_saw_a_press_and_is_not_hovered_is_not_a_click() {
        let mut button = item(MenuItemType::Button);
        assert_eq!(button.on_event(WidgetEvent::PointerUp), None);
        button.on_event(WidgetEvent::PointerEnter);
        assert_eq!(
            button.on_event(WidgetEvent::PointerUp),
            Some(WidgetAction::Activate),
            "a release over the hovered item is a click"
        );
    }

    #[test]
    fn a_wrapped_label_compiles_to_a_text_block_with_its_box() {
        let mut menu = Menu::new(MenuType::Main);
        menu.items = vec![MenuItem::new("wrapped", MenuItemType::Label)
            .with_text("a long line that must wrap")
            .with_position(Vec2::new(10.0, 10.0))
            .with_size(Vec2::new(120.0, 40.0))
            .with_text_pad(5.0)
            .with_wrap()];
        let mut batch = UiBatch::default();
        menu.to_commands(&mut batch);
        let block = batch
            .commands
            .iter()
            .find_map(|command| match command {
                UiCommand::TextBlock {
                    max_width, align, ..
                } => Some((*max_width, *align)),
                _ => None,
            })
            .expect("a wrapped label must compile to a TextBlock");
        // The inner width, same arithmetic as the unwrapped path.
        assert_eq!(block.0, 115.0);
        assert_eq!(block.1, crate::rhi::ui::UiAlignment::TopLeft);
    }

    #[test]
    fn an_item_outside_its_clip_emits_no_commands() {
        let mut menu = Menu::new(MenuType::Main);
        menu.items = vec![MenuItem::new("off", MenuItemType::Panel)
            .with_position(Vec2::new(0.0, 500.0))
            .with_size(Vec2::new(20.0, 20.0))
            .with_clip([0.0, 0.0, 100.0, 100.0])];
        let mut batch = UiBatch::default();
        menu.to_commands(&mut batch);
        // Background plus the menu scissor pair; the item contributed nothing.
        let rects = batch
            .commands
            .iter()
            .filter(|command| matches!(command, UiCommand::Rectangle { .. }))
            .count();
        assert_eq!(rects, 1);
    }
}
