//! The station picker drawn over the live game.

use glam::{Vec2, Vec4};

use super::super::fonts::{FONT_HEADING, FONT_REGULAR};
use super::super::layout::{fit_to_box, Align, ScrollWindow};
use super::super::menu::{Menu, MenuItem, MenuItemType, MenuType};
use super::{MenuCommand, MenuScreen, EDGE};

/// One row of the station picker: the post's id, its label and whether it can
/// be entered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StationRow {
    pub id: u64,
    pub label: String,
    pub enabled: bool,
}

impl MenuScreen {
    /// Replace the rows the picker shows. Called by the game each frame the
    /// picker is open, from the snapshot's own station list.
    pub fn set_station_rows(&mut self, rows: Vec<StationRow>) {
        let selected = self
            .picker
            .and_then(|index| self.station_rows.get(index))
            .map(|row| row.id);
        self.station_rows = rows;
        if let Some(index) = self.picker {
            // Keep the highlight on the same post when the list is rebuilt.
            self.picker = selected
                .and_then(|id| self.station_rows.iter().position(|row| row.id == id))
                .or_else(|| self.first_enabled())
                .or(if self.station_rows.is_empty() {
                    None
                } else {
                    Some(index.min(self.station_rows.len() - 1))
                });
        }
    }

    fn first_enabled(&self) -> Option<usize> {
        self.station_rows.iter().position(|row| row.enabled)
    }

    /// Open the picker on the first usable post.
    pub fn open_picker(&mut self) {
        if self.picker.is_none() {
            self.picker = self.first_enabled().or(Some(0));
        }
    }

    pub fn close_picker(&mut self) {
        self.picker = None;
    }

    pub fn picker_open(&self) -> bool {
        self.picker.is_some()
    }

    /// The post the picker is on, if any.
    pub fn picker_selected(&self) -> Option<u64> {
        self.picker
            .and_then(|index| self.station_rows.get(index))
            .map(|row| row.id)
    }

    /// Move the highlight to the next enabled row in `direction`, wrapping.
    pub(super) fn move_picker(&mut self, direction: isize) {
        let Some(current) = self.picker else {
            return;
        };
        let len = self.station_rows.len();
        if len == 0 {
            return;
        }
        let mut index = current;
        for _ in 0..len {
            index = (index as isize + direction).rem_euclid(len as isize) as usize;
            if self.station_rows[index].enabled {
                self.picker = Some(index);
                return;
            }
        }
        // Nothing enabled: keep the highlight where it is.
    }

    pub(super) fn activate_picker(&mut self) -> Option<MenuCommand> {
        let index = self.picker?;
        let row = self.station_rows.get(index)?;
        if !row.enabled {
            return None;
        }
        let id = row.id;
        self.picker = None;
        Some(MenuCommand::EnterStation(id))
    }

    /// The station list drawn over the live game: a title, one row per post,
    /// the highlighted one in the accent colour.
    pub(super) fn picker_menu(&self) -> Menu {
        let style = self.style();
        let mut menu = Menu::new(MenuType::InGame);
        menu.title.clear();
        menu.position = Vec2::ZERO;
        menu.size = self.screen_size;
        menu.background_color = Vec4::ZERO;
        menu.set_scrim(None);

        let row_height = 28.0;
        let width = (self.screen_size.x - EDGE * 2.0).max(120.0);
        // One title row plus as many posts as the window holds; a long list
        // scrolls around the highlight instead of running off the bottom.
        let room = (self.screen_size.y - EDGE * 2.0 - row_height).max(row_height);
        let max_rows = ((room / row_height).floor() as usize).max(1);
        let len = self.station_rows.len();
        // The rows the window holds, centred on the highlight and clamped to
        // the list.
        let window = ScrollWindow::centered(self.picker.unwrap_or(0), max_rows, len);
        let shown = window.len();
        let start = window.offset();
        let block = (shown + 1) as f32 * row_height;
        let panel_top = Align::Center.place_margin(0.0, self.screen_size.y, block, EDGE);
        let mut items = Vec::new();
        let mut title = MenuItem::new("stations_title", MenuItemType::Label);
        title.text = if len > shown {
            format!(
                "STATIONS · {}-{} OF {len} · TAB TO CLOSE",
                start + 1,
                start + shown
            )
        } else {
            "STATIONS · TAB TO CLOSE".to_string()
        };
        title.position = Vec2::new(EDGE, panel_top);
        title.size = Vec2::new(width, row_height);
        title.text_size = Some(16.0);
        title.text_color = Some(style.accent);
        title.font = Some(FONT_HEADING.to_string());
        title.focusable = false;
        items.push(title);

        let rows_top = panel_top + row_height;
        if self.station_rows.is_empty() {
            let mut empty = MenuItem::new("stations_empty", MenuItemType::Label);
            empty.text = "NO STATIONS IN VIEW".to_string();
            empty.position = Vec2::new(EDGE, rows_top);
            empty.size = Vec2::new(width, row_height);
            empty.text_size = Some(14.0);
            empty.text_color = Some(style.text_muted);
            empty.font = Some(FONT_REGULAR.to_string());
            empty.focusable = false;
            items.push(empty);
        }
        for (offset, row) in self.station_rows.iter().enumerate().skip(start).take(shown) {
            let mut item = MenuItem::new(&format!("station_{}", row.id), MenuItemType::Label);
            item.text = fit_to_box(Some(FONT_REGULAR), &row.label, 14.0, width, 8.0);
            item.position = Vec2::new(EDGE, rows_top + row_height * (offset - start) as f32);
            item.size = Vec2::new(width, row_height);
            item.text_size = Some(14.0);
            item.text_color = Some(if row.enabled {
                style.text
            } else {
                style.text_dim
            });
            item.selected_text_color = Some(style.accent_hover);
            item.font = Some(FONT_REGULAR.to_string());
            item.focusable = row.enabled;
            items.push(item);
        }
        // Row 0 is the title; the picker's index is offset by it and by the
        // scrolled window, so the highlight lands on the drawn row.
        menu.selected_index = self.picker.map(|picker| picker - start + 1).unwrap_or(0);
        menu.items = items;
        menu
    }
}
