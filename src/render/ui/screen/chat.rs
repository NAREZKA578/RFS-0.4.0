//! The in-game chat: the input line, the recent-lines log and its overlay.

use glam::{Vec2, Vec4};

use super::super::fonts::FONT_REGULAR;
use super::super::input::{MenuKey, MenuModifiers};
use super::super::locale::translate;
use super::super::menu::{fit_text, Menu, MenuItem, MenuItemType, MenuType};
use super::super::text_edit::TextEditor;
use super::{MenuCommand, MenuScreen, EDGE};

impl MenuScreen {
    /// The longest chat line, in characters. The server caps at 200 bytes;
    /// this is the client's own courtesy bound while typing.
    pub const CHAT_MAX_CHARS: usize = 200;

    /// Open the chat line. While it is open, printable keys belong to it.
    pub fn open_chat(&mut self) {
        if self.chat.is_none() {
            self.chat = Some(TextEditor::new("").with_max_chars(Self::CHAT_MAX_CHARS));
        }
    }

    pub fn chat_open(&self) -> bool {
        self.chat.is_some()
    }

    pub fn chat_text(&self) -> Option<&str> {
        self.chat.as_ref().map(TextEditor::text)
    }

    /// The chat line's editor, for a caller that needs the caret or selection.
    pub fn chat_editor(&self) -> Option<&TextEditor> {
        self.chat.as_ref()
    }

    pub fn chat_editor_mut(&mut self) -> Option<&mut TextEditor> {
        self.chat.as_mut()
    }

    /// Append typed text at the caret, up to the cap and without control
    /// characters.
    pub fn push_chat(&mut self, text: &str) {
        if let Some(chat) = &mut self.chat {
            chat.insert_str(text);
        }
    }

    /// Remove the character before the caret (or the selection).
    pub fn backspace_chat(&mut self) {
        if let Some(chat) = &mut self.chat {
            chat.backspace();
        }
    }

    /// Close the chat line without sending it.
    pub fn close_chat(&mut self) {
        self.chat = None;
    }

    /// Take the typed line, closing the chat.
    pub fn take_chat(&mut self) -> Option<String> {
        self.chat.take().map(|editor| editor.text().to_string())
    }

    /// How many chat lines stay on screen.
    pub const CHAT_LOG_LINES: usize = 6;

    /// Append one received chat or server line to the on-screen log.
    pub fn push_chat_log(&mut self, line: String) {
        self.chat_log.push(line);
        if self.chat_log.len() > Self::CHAT_LOG_LINES {
            self.chat_log.remove(0);
        }
        // The newest line is the one that must stay visible, as it always was.
        let mut view = self.chat_view();
        view.scroll_to_end();
        self.chat_scroll = view;
    }

    /// The chat log's scroll window at the current layout: the space above the
    /// input line, over one line per entry.
    pub(super) fn chat_view(&self) -> super::super::scroll::ScrollView {
        let line_height = 20.0;
        let input_y = (self.screen_size.y - EDGE - 40.0).max(0.0);
        let width = (self.screen_size.x - EDGE * 2.0).max(40.0);
        let mut view = self.chat_scroll;
        view.set_viewport(Vec2::new(width, (input_y - 8.0).max(0.0)));
        view.set_content(Vec2::new(width, self.chat_log.len() as f32 * line_height));
        view
    }

    /// The recent lines, oldest first.
    pub fn chat_log(&self) -> &[String] {
        &self.chat_log
    }

    /// The chat overlay drawn over the live game: recent lines, then the
    /// input row while it is open. No wash, so the game stays visible.
    pub(super) fn chat_menu(&self, text: Option<&str>) -> Menu {
        let style = self.style();
        let mut menu = Menu::new(MenuType::InGame);
        menu.title.clear();
        menu.position = Vec2::ZERO;
        menu.size = self.screen_size;
        // No background wash: the game stays visible under the overlay.
        menu.background_color = Vec4::ZERO;
        menu.set_scrim(None);

        let line_height = 20.0;
        let input_y = (self.screen_size.y - EDGE - 40.0).max(0.0);
        let width = (self.screen_size.x - EDGE * 2.0).max(40.0);
        // The newest line sits above the input; the window is the scroll
        // component's, so a short window shows fewer and the wheel can walk
        // back through older lines.
        let view = self.chat_view();
        let rows = view.visible_rows(line_height, self.chat_log.len());
        let shown = rows.len();
        let mut items = Vec::new();
        // Oldest first, the newest line right above the input.
        for (offset, line) in self.chat_log[rows].iter().enumerate() {
            let rows_above = shown - offset;
            let mut item = MenuItem::new("chat_log", MenuItemType::Label);
            item.text = fit_text(Some(FONT_REGULAR), line, 13.0, width - 8.0);
            item.position = Vec2::new(EDGE, input_y - 8.0 - line_height * rows_above as f32);
            item.size = Vec2::new(width, line_height);
            item.text_size = Some(13.0);
            item.text_color = Some(style.text_muted);
            item.font = Some(FONT_REGULAR.to_string());
            item.focusable = false;
            items.push(item);
        }
        if let Some(text) = text {
            // The prompt and the typed text are one label: the input's
            // `input_text` would replace the prompt instead of following it.
            let mut item = MenuItem::new("chat_line", MenuItemType::TextInput);
            // The chat overlay is built outside `localized()` (it is drawn in
            // Playing), so the prompt is translated here or not at all.
            let prompt = format!("{} ", translate(self.locale, "SAY:"));
            item.text = format!("{prompt}{text}");
            item.position = Vec2::new(EDGE, input_y);
            item.size = Vec2::new(width, 40.0);
            item.text_size = Some(16.0);
            item.text_color = Some(style.text);
            item.font = Some(FONT_REGULAR.to_string());
            // The caret sits after the prompt plus the editor's own caret.
            item.cursor_position =
                prompt.chars().count() + self.chat.as_ref().map_or(0, TextEditor::caret);
            item.focused = true;
            items.push(item);
        }
        menu.selected_index = items.len().saturating_sub(1);
        menu.items = items;
        menu
    }

    /// Produced text: the chat line while it is open, otherwise the focused
    /// text field's editor if one exists.
    pub(super) fn handle_text(&mut self, ch: char) -> Option<MenuCommand> {
        if let Some(chat) = self.chat.as_mut() {
            chat.insert_char(ch);
        }
        None
    }

    /// Editing keys for the open text editor.
    pub(super) fn handle_text_key(&mut self, code: MenuKey, modifiers: MenuModifiers) {
        let Some(chat) = self.chat.as_mut() else {
            return;
        };
        match code {
            MenuKey::Backspace => {
                chat.backspace();
            }
            MenuKey::Delete => {
                chat.delete();
            }
            MenuKey::Left => chat.move_caret(-1, modifiers.shift),
            MenuKey::Right => chat.move_caret(1, modifiers.shift),
            MenuKey::Home => chat.home(modifiers.shift),
            MenuKey::End => chat.end(modifiers.shift),
            _ => {}
        }
    }
}
