//! Layout primitives shared by the screens: cursors, alignment, a scroll
//! window and a text-fitting helper.
//!
//! These are the pieces every screen re-derived by hand before: a column of
//! rows at a fixed pitch, a centred block that must stay inside the margins,
//! the "draw only the slice of the list that fits and keep the highlight in
//! it" window, and "cut this run to the width of its box".
//!
//! Every helper is arithmetic on the numbers the screens already used, so
//! moving a screen onto one is a refactor, not a layout change.

use glam::Vec2;

use super::fonts::measure_text;
use super::menu::fit_text;

// --------------------------------------------------------------- cursors

/// A vertical cursor: rows of one width stacked `pitch` apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Column {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub pitch: f32,
}

impl Column {
    pub const fn new(x: f32, y: f32, width: f32, pitch: f32) -> Self {
        Self { x, y, width, pitch }
    }

    /// The next row's `(position, size)`; `height` is the row's own height,
    /// the cursor advances by the pitch regardless.
    pub fn next(&mut self, height: f32) -> (Vec2, Vec2) {
        let at = Vec2::new(self.x, self.y);
        self.y += self.pitch;
        (at, Vec2::new(self.width, height))
    }

    /// Advance without consuming a row.
    pub fn skip(&mut self, rows: usize) {
        self.y += self.pitch * rows as f32;
    }
}

/// A horizontal cursor: cells of one height placed `pitch` apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Row {
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub pitch: f32,
}

impl Row {
    pub const fn new(x: f32, y: f32, height: f32, pitch: f32) -> Self {
        Self {
            x,
            y,
            height,
            pitch,
        }
    }

    /// The next cell's `(position, size)`.
    pub fn next(&mut self, width: f32) -> (Vec2, Vec2) {
        let at = Vec2::new(self.x, self.y);
        self.x += self.pitch;
        (at, Vec2::new(width, self.height))
    }

    pub fn skip(&mut self, cells: usize) {
        self.x += self.pitch * cells as f32;
    }
}

// ------------------------------------------------------------- alignment

/// Where a span sits inside a longer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Start,
    Center,
    End,
}

impl Align {
    /// The offset of a `size`-long span inside `outer`.
    pub fn offset(self, outer: f32, size: f32) -> f32 {
        match self {
            Self::Start => 0.0,
            Self::Center => (outer - size) * 0.5,
            Self::End => outer - size,
        }
    }

    /// The absolute start of a `size`-long span inside `start..start+outer`.
    pub fn place(self, start: f32, outer: f32, size: f32) -> f32 {
        start + self.offset(outer, size)
    }

    /// Centred, but never closer than `margin` to either end of the outer
    /// span (a block taller than the room wins the margin over the centre).
    pub fn place_margin(self, start: f32, outer: f32, size: f32, margin: f32) -> f32 {
        let low = start + margin;
        let high = (start + outer - size - margin).max(low);
        self.place(start, outer, size).clamp(low, high)
    }
}

// ---------------------------------------------------------- scroll window

/// The slice of a list that is drawn: an offset, a capacity and the total.
///
/// Constructing one clamps the offset to the end of the list, so a caller can
/// hand it a stale offset from before a refresh and still get a valid range.
/// `ensure_visible` is the other direction: move the window just enough to
/// include a row, which is what keeps the highlight and the drawn rows in
/// step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScrollWindow {
    offset: usize,
    capacity: usize,
    total: usize,
}

impl ScrollWindow {
    pub fn new(offset: usize, capacity: usize, total: usize) -> Self {
        let mut window = Self {
            offset,
            capacity,
            total,
        };
        window.offset = window.offset.min(window.max_offset());
        window
    }

    /// A window pinned to the end of the list (the chat log, whose newest
    /// line is the one that must stay visible).
    pub fn tail(total: usize, capacity: usize) -> Self {
        Self::new(total.saturating_sub(capacity), capacity, total)
    }

    /// A window centred on `position` (the station picker), clamped to the
    /// list.
    pub fn centered(position: usize, capacity: usize, total: usize) -> Self {
        let offset = if total > capacity {
            position.saturating_sub(capacity / 2).min(total - capacity)
        } else {
            0
        };
        Self::new(offset, capacity, total)
    }

    pub fn offset(&self) -> usize {
        self.offset
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn max_offset(&self) -> usize {
        self.total.saturating_sub(self.capacity)
    }

    /// How many rows are actually drawn: the capacity, or less near the end.
    pub fn len(&self) -> usize {
        (self.offset + self.capacity).min(self.total) - self.offset
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The drawn slice, as a range.
    pub fn range(&self) -> std::ops::Range<usize> {
        self.offset..self.offset + self.len()
    }

    /// Move the window just enough to include `position`.
    pub fn ensure_visible(&mut self, position: usize) {
        if position < self.offset {
            self.offset = position;
        } else if position >= self.offset + self.capacity {
            self.offset = position + 1 - self.capacity;
        }
        self.offset = self.offset.min(self.max_offset());
    }

    /// Whole wheel lines from `lines`, the fraction carried in `accum`
    /// across events. Positive runs toward the end of the list.
    pub fn wheel(&mut self, lines: f32, accum: &mut WheelAccumulator) -> i32 {
        accum.push(lines)
    }
}

/// Fractional wheel lines waiting for a whole tick: a trackpad's half lines
/// add up instead of rounding to nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WheelAccumulator {
    accum: f32,
}

impl WheelAccumulator {
    /// One flick can never queue more than this many lines.
    pub const LIMIT: f32 = 12.0;

    pub fn reset(&mut self) {
        self.accum = 0.0;
    }

    /// Add `lines`, returning the whole ticks now ready: positive toward the
    /// end of the list. Non-finite input is ignored.
    pub fn push(&mut self, lines: f32) -> i32 {
        if !lines.is_finite() {
            return 0;
        }
        self.accum = (self.accum + lines).clamp(-Self::LIMIT, Self::LIMIT);
        let mut ticks = 0;
        while self.accum >= 1.0 {
            self.accum -= 1.0;
            ticks += 1;
        }
        while self.accum <= -1.0 {
            self.accum += 1.0;
            ticks -= 1;
        }
        ticks
    }
}

// ----------------------------------------------------------------- text

/// `text` cut to fit a box `width` wide with `reserved` pixels taken by
/// something else (an inset, a checkbox square), drawn in `font` at `size`.
pub fn fit_to_box(font: Option<&str>, text: &str, size: f32, width: f32, reserved: f32) -> String {
    fit_text(font, text, size, (width - reserved).max(0.0))
}

/// The advance width of `text`, exact when the face is registered, estimated
/// otherwise.
pub fn width_in(font: Option<&str>, text: &str, size: f32) -> f32 {
    font.and_then(|name| measure_text(name, text, size))
        .unwrap_or_else(|| super::menu::text_width(text, size))
}
