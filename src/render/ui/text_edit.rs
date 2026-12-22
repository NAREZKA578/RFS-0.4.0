//! The text-field component: buffer, caret, selection and the editing verbs.
//!
//! The chat line was the only editable field and it was a `String` that could
//! only append and pop - no caret in the middle, no selection, no delete. This
//! is the same field with the state a text input actually needs, kept as pure
//! data so every verb (insert, backspace, delete, move, select, cut) is
//! testable without a keyboard.
//!
//! # Indices
//!
//! `caret` and the selection anchor are **character** indices, not bytes.
//! Every mutation converts to a byte offset at the last moment, so a
//! multi-byte character is inserted and removed whole and the buffer can
//! never hold invalid UTF-8.

/// An editable line of text.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextEditor {
    text: String,
    caret: usize,
    /// Where a shift-selection started. `None` means no selection.
    anchor: Option<usize>,
    max_chars: Option<usize>,
}

impl TextEditor {
    pub fn new(text: &str) -> Self {
        let mut editor = Self::default();
        editor.set_text(text);
        editor
    }

    /// The same editor with a character cap.
    pub fn with_max_chars(mut self, max: usize) -> Self {
        self.max_chars = Some(max);
        self.set_text(&self.text.clone());
        self
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Caret position, in characters.
    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// Replace the buffer, caret at the end, no selection.
    pub fn set_text(&mut self, text: &str) {
        self.text = text.chars().filter(|c| !c.is_control()).collect();
        if let Some(max) = self.max_chars {
            self.text = self.text.chars().take(max).collect();
        }
        self.caret = self.len();
        self.anchor = None;
    }

    /// Clear the buffer.
    pub fn clear(&mut self) {
        self.text.clear();
        self.caret = 0;
        self.anchor = None;
    }

    /// The selected character range, if any.
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.anchor?;
        if anchor == self.caret {
            return None;
        }
        Some((anchor.min(self.caret), anchor.max(self.caret)))
    }

    /// The selected text.
    pub fn selected_text(&self) -> String {
        match self.selection() {
            Some((start, end)) => {
                let from = byte_of(&self.text, start);
                let to = byte_of(&self.text, end);
                self.text[from..to].to_string()
            }
            None => String::new(),
        }
    }

    /// The whole buffer with the selection cut out (copy semantics).
    pub fn copy(&self) -> String {
        match self.selection() {
            Some(_) => self.selected_text(),
            None => self.text.clone(),
        }
    }

    /// Remove the selection and return what was removed.
    pub fn cut(&mut self) -> String {
        let removed = self.selected_text();
        if !removed.is_empty() {
            self.remove_selection();
        }
        removed
    }

    /// Insert one printable character at the caret, replacing the selection.
    /// Returns whether it was accepted (a full field rejects it).
    pub fn insert_char(&mut self, ch: char) -> bool {
        if ch.is_control() {
            return false;
        }
        let removed = self.selection().map(|(a, b)| b - a).unwrap_or(0);
        if let Some(max) = self.max_chars {
            if self.len() - removed >= max {
                return false;
            }
        }
        self.remove_selection();
        let at = byte_of(&self.text, self.caret);
        self.text.insert(at, ch);
        self.caret += 1;
        self.anchor = None;
        true
    }

    /// Insert a whole string at the caret, character by character.
    pub fn insert_str(&mut self, text: &str) {
        for ch in text.chars() {
            self.insert_char(ch);
        }
    }

    /// Remove the character before the caret (or the selection).
    pub fn backspace(&mut self) -> Option<char> {
        if self.selection().is_some() {
            let removed: Vec<char> = self.selected_text().chars().collect();
            self.remove_selection();
            return removed.first().copied();
        }
        if self.caret == 0 {
            return None;
        }
        let from = byte_of(&self.text, self.caret - 1);
        let to = byte_of(&self.text, self.caret);
        let removed = self.text[from..to].chars().next();
        self.text.replace_range(from..to, "");
        self.caret -= 1;
        self.anchor = None;
        removed
    }

    /// Remove the character at the caret (or the selection).
    pub fn delete(&mut self) -> Option<char> {
        if self.selection().is_some() {
            let removed: Vec<char> = self.selected_text().chars().collect();
            self.remove_selection();
            return removed.first().copied();
        }
        if self.caret >= self.len() {
            return None;
        }
        let from = byte_of(&self.text, self.caret);
        let to = byte_of(&self.text, self.caret + 1);
        let removed = self.text[from..to].chars().next();
        self.text.replace_range(from..to, "");
        self.anchor = None;
        removed
    }

    fn remove_selection(&mut self) {
        let Some((start, end)) = self.selection() else {
            return;
        };
        let from = byte_of(&self.text, start);
        let to = byte_of(&self.text, end);
        self.text.replace_range(from..to, "");
        self.caret = start;
        self.anchor = None;
    }

    /// Move the caret `delta` characters, extending the selection when
    /// `extend` (shift) is held.
    pub fn move_caret(&mut self, delta: isize, extend: bool) {
        let target = (self.caret as isize + delta).clamp(0, self.len() as isize) as usize;
        self.move_to(target, extend);
    }

    /// Move to an absolute character index.
    pub fn move_to(&mut self, target: usize, extend: bool) {
        let target = target.min(self.len());
        if extend {
            if self.anchor.is_none() {
                self.anchor = Some(self.caret);
            }
        } else {
            self.anchor = None;
        }
        self.caret = target;
    }

    pub fn home(&mut self, extend: bool) {
        self.move_to(0, extend);
    }

    pub fn end(&mut self, extend: bool) {
        self.move_to(self.len(), extend);
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.len();
    }

    /// Drop the selection, keeping the caret.
    pub fn deselect(&mut self) {
        self.anchor = None;
    }

    /// The byte offset of the caret, for a renderer that draws it.
    pub fn caret_byte(&self) -> usize {
        byte_of(&self.text, self.caret)
    }

    /// The text split at the caret: `(before, after)`, for a renderer that
    /// measures the prefix to place the caret.
    pub fn split_at_caret(&self) -> (&str, &str) {
        self.text.split_at(self.caret_byte())
    }
}

/// Byte offset of character index `chars`, clamped to the end.
fn byte_of(text: &str, chars: usize) -> usize {
    text.char_indices()
        .nth(chars)
        .map(|(byte, _)| byte)
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_inserts_at_the_caret() {
        let mut editor = TextEditor::new("ac");
        editor.move_to(1, false);
        assert!(editor.insert_char('b'));
        assert_eq!(editor.text(), "abc");
        assert_eq!(editor.caret(), 2);
    }

    #[test]
    fn backspace_removes_a_whole_multibyte_character() {
        let mut editor = TextEditor::new("aЖ");
        assert_eq!(editor.backspace(), Some('Ж'));
        assert_eq!(editor.text(), "a");
        assert_eq!(editor.caret(), 1);
        // And it is gone whole: the buffer is still valid UTF-8.
        assert!(std::str::from_utf8(editor.text().as_bytes()).is_ok());
    }

    #[test]
    fn backspace_at_the_start_is_harmless() {
        let mut editor = TextEditor::new("");
        assert_eq!(editor.backspace(), None);
        assert_eq!(editor.text(), "");
        assert_eq!(editor.caret(), 0);
    }

    #[test]
    fn delete_removes_forward() {
        let mut editor = TextEditor::new("abc");
        editor.move_to(0, false);
        assert_eq!(editor.delete(), Some('a'));
        assert_eq!(editor.text(), "bc");
    }

    #[test]
    fn a_selection_is_replaced_by_typing() {
        let mut editor = TextEditor::new("hello");
        editor.move_to(1, false);
        editor.move_to(4, true);
        assert_eq!(editor.selection(), Some((1, 4)));
        assert!(editor.insert_char('X'));
        assert_eq!(editor.text(), "hXo");
        assert_eq!(editor.caret(), 2);
        assert_eq!(editor.selection(), None);
    }

    #[test]
    fn shift_movement_extends_and_plain_movement_collapses() {
        let mut editor = TextEditor::new("abcd");
        editor.move_to(1, false);
        editor.move_caret(2, true);
        assert_eq!(editor.selection(), Some((1, 3)));
        editor.move_caret(1, false);
        assert_eq!(editor.selection(), None);
        assert_eq!(editor.caret(), 4);
    }

    #[test]
    fn home_end_and_select_all() {
        let mut editor = TextEditor::new("hello");
        editor.home(false);
        assert_eq!(editor.caret(), 0);
        editor.end(false);
        assert_eq!(editor.caret(), 5);
        editor.select_all();
        assert_eq!(editor.selection(), Some((0, 5)));
        assert_eq!(editor.selected_text(), "hello");
    }

    #[test]
    fn cut_removes_the_selection_and_returns_it() {
        let mut editor = TextEditor::new("abcdef");
        editor.move_to(2, false);
        editor.move_to(5, true);
        assert_eq!(editor.cut(), "cde");
        assert_eq!(editor.text(), "abf");
        assert_eq!(editor.caret(), 2);
    }

    #[test]
    fn the_character_cap_is_enforced() {
        let mut editor = TextEditor::new("").with_max_chars(3);
        editor.insert_str("abcd");
        assert_eq!(editor.text(), "abc");
        assert!(!editor.insert_char('d'));
        // With a selection, replacing counts the removed characters.
        editor.select_all();
        assert!(editor.insert_char('z'));
        assert_eq!(editor.text(), "z");
    }

    #[test]
    fn control_characters_never_enter_the_buffer() {
        let mut editor = TextEditor::new("");
        assert!(!editor.insert_char('\n'));
        assert!(!editor.insert_char('\u{7}'));
        editor.insert_str("a\nb");
        assert_eq!(editor.text(), "ab");
    }

    #[test]
    fn the_caret_splits_on_a_character_boundary() {
        let mut editor = TextEditor::new("aЖb");
        editor.move_to(2, false);
        let (before, after) = editor.split_at_caret();
        assert_eq!(before, "aЖ");
        assert_eq!(after, "b");
    }
}
