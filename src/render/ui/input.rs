//! The interface's input vocabulary, translated out of `winit`'s.
//!
//! One event shape for every source - pointer, keyboard, text, wheel, gamepad -
//! so a screen matches on intent instead of on which windowing library
//! delivered it. The owner (`main.rs`) translates; the screens consume.
//!
//! Printable text is separate from keys on purpose: a key event is a physical
//! press (`Backspace`, `Enter`), a text event is what the layout produced
//! (`ж`, `Ж`, `!`) and is the only thing a text field should insert.

/// A key with a defined interface meaning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MenuKey {
    Enter,
    Escape,
    Tab,
    Space,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
}

/// Modifier keys held when an event fired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct MenuModifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
}

impl MenuModifiers {
    pub const NONE: Self = Self {
        shift: false,
        control: false,
        alt: false,
    };

    pub const SHIFT: Self = Self {
        shift: true,
        control: false,
        alt: false,
    };

    pub fn any(self) -> bool {
        self.shift || self.control || self.alt
    }
}

/// A gamepad event, from the standard mapping.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GamepadInput {
    /// The bottom face button: activate.
    South,
    /// The right face button: back.
    East,
    /// The top face button.
    North,
    /// The left face button.
    West,
    DPadUp,
    DPadDown,
    DPadLeft,
    DPadRight,
    /// Left stick, `-1..=1` on each axis, y positive down.
    LeftStick(f32, f32),
    /// Right stick, `-1..=1` on each axis.
    RightStick(f32, f32),
    /// Triggers, `0..=1`.
    LeftTrigger(f32),
    RightTrigger(f32),
    Start,
    Select,
}

impl GamepadInput {
    /// The dead zone below which a stick is treated as centred.
    pub const DEAD_ZONE: f32 = 0.25;

    /// The navigation intent of a stick, if it is pushed past the dead zone.
    pub fn stick_direction(x: f32, y: f32) -> Option<(i32, i32)> {
        let (x, y) = if x.is_finite() && y.is_finite() {
            (x, y)
        } else {
            (0.0, 0.0)
        };
        if x.abs().max(y.abs()) < Self::DEAD_ZONE {
            return None;
        }
        let dx = if x > Self::DEAD_ZONE {
            1
        } else if x < -Self::DEAD_ZONE {
            -1
        } else {
            0
        };
        let dy = if y > Self::DEAD_ZONE {
            1
        } else if y < -Self::DEAD_ZONE {
            -1
        } else {
            0
        };
        (dx != 0 || dy != 0).then_some((dx, dy))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_centred_stick_is_not_a_direction() {
        assert_eq!(GamepadInput::stick_direction(0.0, 0.0), None);
        assert_eq!(GamepadInput::stick_direction(0.2, -0.2), None);
        assert_eq!(GamepadInput::stick_direction(f32::NAN, f32::NAN), None);
    }

    #[test]
    fn a_pushed_stick_maps_to_one_direction() {
        assert_eq!(GamepadInput::stick_direction(0.9, 0.1), Some((1, 0)));
        assert_eq!(GamepadInput::stick_direction(-0.9, 0.1), Some((-1, 0)));
        assert_eq!(GamepadInput::stick_direction(0.1, 0.9), Some((0, 1)));
        assert_eq!(GamepadInput::stick_direction(0.9, -0.9), Some((1, -1)));
    }

    #[test]
    fn modifiers_default_to_none() {
        assert!(!MenuModifiers::default().any());
        assert!(MenuModifiers::SHIFT.any());
    }
}
