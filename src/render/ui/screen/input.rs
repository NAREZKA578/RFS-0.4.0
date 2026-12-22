//! Input dispatch: one event in, one command out.

use glam::Vec2;

use super::super::input::{GamepadInput, MenuKey, MenuModifiers};
use super::super::menu::MenuItem;
use super::{volume_group_in, MenuCommand, MenuInput, MenuScreen, Screen, WAVE_STEP};

impl MenuScreen {
    /// Handle one input. Returns the effect the owner must apply, if any.
    ///
    /// Pointer coordinates arrive in physical pixels; the layout is logical,
    /// so they are divided by [`Self::dpi_scale`] once, here.
    pub fn handle(&mut self, input: MenuInput) -> Option<MenuCommand> {
        if self.screen == Screen::Playing {
            return self.handle_playing(input);
        }

        // A stick is four directions, not a new vocabulary: fold it (and the
        // triggers) into the navigation the rest of this match speaks.
        let input = match input {
            MenuInput::Gamepad(GamepadInput::LeftStick(x, y)) => {
                match GamepadInput::stick_direction(x, y) {
                    Some((dx, dy)) if dx.abs() >= dy.abs() => {
                        if dx < 0 {
                            MenuInput::Left
                        } else {
                            MenuInput::Right
                        }
                    }
                    Some((_, dy)) if dy < 0 => MenuInput::Up,
                    Some(_) => MenuInput::Down,
                    None => return None,
                }
            }
            MenuInput::Gamepad(GamepadInput::LeftTrigger(value)) if value > 0.5 => MenuInput::Left,
            MenuInput::Gamepad(GamepadInput::RightTrigger(value)) if value > 0.5 => {
                MenuInput::Right
            }
            other => other,
        };

        match input {
            MenuInput::Up | MenuInput::Gamepad(GamepadInput::DPadUp) => {
                self.move_focus(-1);
                None
            }
            MenuInput::Down | MenuInput::Gamepad(GamepadInput::DPadDown) => {
                self.move_focus(1);
                None
            }
            MenuInput::Left | MenuInput::Gamepad(GamepadInput::DPadLeft) => {
                self.adjust_focused(-WAVE_STEP)
            }
            MenuInput::Right | MenuInput::Gamepad(GamepadInput::DPadRight) => {
                self.adjust_focused(WAVE_STEP)
            }
            MenuInput::Activate
            | MenuInput::Gamepad(GamepadInput::South)
            | MenuInput::Gamepad(GamepadInput::Start) => {
                // The displayed highlight is `effective_focus`; make sure the
                // raw index agrees before Enter acts on it.
                self.ensure_focus();
                self.activate(self.focus)
            }
            MenuInput::Back | MenuInput::Gamepad(GamepadInput::East) => self.back(),
            MenuInput::PointerMoved(point) => {
                let point = point / self.dpi_scale;
                if let Some((index, items)) = self.hit_items(point) {
                    self.focus = index;
                    self.sync_selection_from_items(&items);
                    self.hover_pointer(&items, index);
                }
                None
            }
            MenuInput::PointerPressed(point) => {
                let point = point / self.dpi_scale;
                self.press_seen = true;
                let (index, items) = self.hit_items(point)?;
                self.focus = index;
                self.sync_selection_from_items(&items);
                self.pressed_item = Some(index);
                let command = self.pointer_activate(&items, index, point);
                self.press_activated = true;
                command
            }
            MenuInput::PointerReleased(point) => {
                let point = point / self.dpi_scale;
                let pressed = self.pressed_item.take();
                let was_activated = std::mem::take(&mut self.press_activated);
                let press_seen = std::mem::take(&mut self.press_seen);
                let (index, items) = match (pressed, self.hit_items(point)) {
                    // Press and release on the same item, and the press did
                    // not already fire: the click happens now.
                    (Some(pressed), Some((released, items)))
                        if pressed == released && !was_activated =>
                    {
                        (released, items)
                    }
                    // A release with no press in the stream at all: the
                    // owner sends only the completed click.
                    (None, Some((released, items))) if !press_seen => (released, items),
                    _ => return None,
                };
                self.focus = index;
                self.sync_selection_from_items(&items);
                self.pointer_activate(&items, index, point)
            }
            MenuInput::Wheel(lines) => {
                self.wheel_scroll(lines);
                None
            }
            MenuInput::Key { code, modifiers } => self.handle_key(code, modifiers),
            MenuInput::Text(ch) => self.handle_text(ch),
            MenuInput::Gamepad(_) => None,
        }
    }

    /// A press on an item: a slider takes the value under the pointer, a
    /// button is activated. `items` is the list the hit was resolved against,
    /// reused rather than rebuilt.
    fn pointer_activate(
        &mut self,
        items: &[MenuItem],
        index: usize,
        point: Vec2,
    ) -> Option<MenuCommand> {
        let item = items.get(index)?;
        if item.name == "wave_height" {
            let ratio = ((point.x - item.position.x) / item.size.x.max(1.0)).clamp(0.0, 1.0);
            self.wave_height = ratio;
            Some(MenuCommand::WaveHeightChanged(ratio))
        } else if let Some(group) = volume_group_in(items, index) {
            // Same geometry rule as the wave slider: the pointer sets the
            // value under it.
            let ratio = ((point.x - item.position.x) / item.size.x.max(1.0)).clamp(0.0, 1.0);
            self.mixer.set_volume(group, ratio);
            Some(MenuCommand::GroupVolumeChanged(group))
        } else {
            self.activate(index)
        }
    }

    /// Point the hover tween at `index`, fading the previous one out.
    fn hover_pointer(&mut self, items: &[MenuItem], index: usize) {
        if self.hovered_item == Some(index) {
            return;
        }
        if let Some(previous) = self.hovered_item {
            if let Some(name) = items.get(previous).map(|item| item.name.clone()) {
                self.hover.set(&name, 0.0);
            }
        }
        if let Some(name) = items.get(index).map(|item| item.name.clone()) {
            self.hover.set(&name, 1.0);
        }
        self.hovered_item = Some(index);
    }

    /// Physical keys, as the interface reads them.
    fn handle_key(&mut self, code: MenuKey, modifiers: MenuModifiers) -> Option<MenuCommand> {
        match code {
            MenuKey::Up => {
                self.move_focus(-1);
                None
            }
            MenuKey::Down => {
                self.move_focus(1);
                None
            }
            MenuKey::Left => self.adjust_focused(-WAVE_STEP),
            MenuKey::Right => self.adjust_focused(WAVE_STEP),
            MenuKey::Enter | MenuKey::Space => {
                self.ensure_focus();
                self.activate(self.focus)
            }
            MenuKey::Escape => self.back(),
            MenuKey::Tab => {
                self.move_focus(if modifiers.shift { -1 } else { 1 });
                None
            }
            MenuKey::Backspace | MenuKey::Delete => {
                self.handle_text_key(code, modifiers);
                None
            }
            MenuKey::Home | MenuKey::End | MenuKey::PageUp | MenuKey::PageDown => None,
        }
    }

    /// Input while the game is live: the chat line owns the keyboard while it
    /// is open, the station picker owns the arrows while it is up.
    fn handle_playing(&mut self, input: MenuInput) -> Option<MenuCommand> {
        if self.chat.is_some() {
            match input {
                MenuInput::Text(ch) => {
                    self.handle_text(ch);
                }
                MenuInput::Key { code, modifiers } => self.handle_text_key(code, modifiers),
                MenuInput::Back => self.close_chat(),
                MenuInput::Wheel(lines) => {
                    // The wheel walks the log while the line is being typed;
                    // the input caret keeps its place.
                    let mut view = self.chat_view();
                    view.wheel(lines, &mut self.wheel_accum, 20.0);
                    self.chat_scroll = view;
                }
                _ => {}
            }
            return None;
        }
        if self.picker.is_none() {
            return None;
        }
        match input {
            MenuInput::Up | MenuInput::Gamepad(GamepadInput::DPadUp) => {
                self.move_picker(-1);
                None
            }
            MenuInput::Down | MenuInput::Gamepad(GamepadInput::DPadDown) => {
                self.move_picker(1);
                None
            }
            MenuInput::Activate | MenuInput::Gamepad(GamepadInput::South) => self.activate_picker(),
            MenuInput::Back | MenuInput::Gamepad(GamepadInput::East) => {
                self.picker = None;
                None
            }
            _ => None,
        }
    }
}
