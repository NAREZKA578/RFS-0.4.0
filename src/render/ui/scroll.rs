//! A scroll viewport as a component: the window, the wheel, the bar, and
//! "make this row visible".
//!
//! The server table had this logic inlined (an offset, a wheel accumulator, a
//! clamp) and the chat log had a different half of it. This is the one place
//! that owns the arithmetic: an offset in pixels, clamped to the content, with
//! fractional wheel lines accumulated across events and a thumb sized from the
//! visible fraction.
//!
//! Everything here is pure data - no screen, no renderer - so the behaviour a
//! scrolled-out row depends on is testable without a window.

use glam::Vec2;

use super::layout::WheelAccumulator;

/// A viewport over taller content.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollView {
    viewport: Vec2,
    content: Vec2,
    offset: Vec2,
}

impl ScrollView {
    /// A view with its offset at the top-left.
    pub fn new(viewport: Vec2, content: Vec2) -> Self {
        let mut view = Self {
            viewport: Vec2::ZERO,
            content: Vec2::ZERO,
            offset: Vec2::ZERO,
        };
        view.set_viewport(viewport);
        view.set_content(content);
        view
    }

    pub fn viewport(&self) -> Vec2 {
        self.viewport
    }

    pub fn content(&self) -> Vec2 {
        self.content
    }

    pub fn offset(&self) -> Vec2 {
        self.offset
    }

    /// Resize the window, keeping the offset inside the new range.
    pub fn set_viewport(&mut self, viewport: Vec2) {
        self.viewport = if viewport.is_finite() {
            viewport.max(Vec2::ZERO)
        } else {
            Vec2::ZERO
        };
        self.clamp();
    }

    /// Replace the content size (after a refresh, a resize of the list), keeping
    /// the offset valid.
    pub fn set_content(&mut self, content: Vec2) {
        self.content = if content.is_finite() {
            content.max(Vec2::ZERO)
        } else {
            Vec2::ZERO
        };
        self.clamp();
    }

    /// The furthest the offset may go: zero when the content fits.
    pub fn max_offset(&self) -> Vec2 {
        (self.content - self.viewport).max(Vec2::ZERO)
    }

    pub fn clamp(&mut self) {
        if !self.offset.is_finite() {
            self.offset = Vec2::ZERO;
            return;
        }
        self.offset = self.offset.clamp(Vec2::ZERO, self.max_offset());
    }

    /// Move by `delta` pixels, clamped.
    pub fn scroll_by(&mut self, delta: Vec2) {
        if !delta.is_finite() {
            return;
        }
        self.offset += delta;
        self.clamp();
    }

    /// Wheel input in lines: whole lines move the view by `row_height` pixels.
    /// Fractional lines accumulate in `accum` across events instead of being
    /// rounded away, so a trackpad that reports half a line still scrolls.
    /// Positive lines run toward the end. Returns the whole ticks applied.
    pub fn wheel(&mut self, lines: f32, accum: &mut WheelAccumulator, row_height: f32) -> i32 {
        let ticks = accum.push(lines);
        if ticks != 0 {
            self.scroll_by(Vec2::new(0.0, ticks as f32 * row_height));
        }
        ticks
    }

    /// A page of scrolling, `direction` pages forward or back.
    pub fn page(&mut self, direction: isize) {
        self.scroll_by(Vec2::new(0.0, direction as f32 * self.viewport.y));
    }

    /// Run to the end (the chat log's "newest line" pin).
    pub fn scroll_to_end(&mut self) {
        self.offset = self.max_offset();
    }

    /// Move the window just enough to include `top..top+height`.
    pub fn ensure_visible(&mut self, top: f32, height: f32) {
        if !top.is_finite() || !height.is_finite() {
            return;
        }
        let height = height.max(0.0);
        if top < self.offset.y {
            self.offset.y = top;
        } else if top + height > self.offset.y + self.viewport.y {
            self.offset.y = top + height - self.viewport.y;
        }
        self.clamp();
    }

    /// The rows of `row_height` that are at least partly visible, as
    /// `first..end`.
    pub fn visible_rows(&self, row_height: f32, total: usize) -> std::ops::Range<usize> {
        if !(row_height.is_finite() && row_height > 0.0) {
            return 0..total;
        }
        let first = (self.offset.y / row_height).floor().max(0.0) as usize;
        let shown = (self.viewport.y / row_height).ceil().max(1.0) as usize;
        let first = first.min(total);
        first..(first + shown).min(total)
    }

    /// The vertical thumb as `(offset_pixels, size_pixels)` inside a track of
    /// `track` pixels, or `None` when everything fits.
    pub fn thumb(&self, track: f32, min_size: f32) -> Option<(f32, f32)> {
        if !(track.is_finite() && track > 0.0) || self.content.y <= self.viewport.y {
            return None;
        }
        let fraction = (self.viewport.y / self.content.y).clamp(0.0, 1.0);
        let size = (track * fraction).max(min_size.min(track));
        let max = self.max_offset().y;
        let t = if max > 0.0 {
            (self.offset.y / max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        Some((t * (track - size), size))
    }

    /// The visible rectangle, given the viewport's top-left corner.
    pub fn visible_rect(&self, origin: Vec2) -> [f32; 4] {
        [origin.x, origin.y, self.viewport.x, self.viewport.y]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> ScrollView {
        ScrollView::new(Vec2::new(100.0, 50.0), Vec2::new(100.0, 500.0))
    }

    #[test]
    fn content_that_fits_cannot_scroll() {
        let mut view = ScrollView::new(Vec2::new(100.0, 100.0), Vec2::new(100.0, 20.0));
        assert_eq!(view.max_offset(), Vec2::ZERO);
        view.scroll_by(Vec2::new(0.0, 40.0));
        assert_eq!(view.offset(), Vec2::ZERO);
        assert!(view.thumb(100.0, 8.0).is_none());
    }

    #[test]
    fn the_offset_is_clamped_to_the_content() {
        let mut view = view();
        view.scroll_by(Vec2::new(0.0, 10_000.0));
        assert_eq!(view.offset(), Vec2::new(0.0, 450.0));
        view.scroll_by(Vec2::new(0.0, -10_000.0));
        assert_eq!(view.offset(), Vec2::ZERO);
    }

    #[test]
    fn shrinking_the_content_pulls_the_offset_back() {
        let mut view = view();
        view.scroll_to_end();
        assert_eq!(view.offset(), Vec2::new(0.0, 450.0));
        view.set_content(Vec2::new(100.0, 60.0));
        assert_eq!(view.offset(), Vec2::new(0.0, 10.0));
    }

    #[test]
    fn fractional_wheel_lines_accumulate() {
        let mut view = view();
        let mut accum = WheelAccumulator::default();
        assert_eq!(view.wheel(0.5, &mut accum, 10.0), 0);
        assert_eq!(view.offset().y, 0.0);
        assert_eq!(view.wheel(0.5, &mut accum, 10.0), 1);
        assert_eq!(view.offset().y, 10.0);
        assert_eq!(view.wheel(-1.0, &mut accum, 10.0), -1);
        assert_eq!(view.offset().y, 0.0);
    }

    #[test]
    fn ensure_visible_moves_the_window_just_enough() {
        let mut view = view();
        // A row already inside leaves the window alone.
        view.ensure_visible(10.0, 10.0);
        assert_eq!(view.offset().y, 0.0);
        // A row below scrolls down to its bottom edge.
        view.ensure_visible(100.0, 10.0);
        assert_eq!(view.offset().y, 60.0);
        // A row above scrolls up to its top.
        view.ensure_visible(5.0, 10.0);
        assert_eq!(view.offset().y, 5.0);
    }

    #[test]
    fn the_visible_row_range_follows_the_offset() {
        let mut view = ScrollView::new(Vec2::new(100.0, 100.0), Vec2::new(100.0, 1000.0));
        assert_eq!(view.visible_rows(25.0, 40), 0..4);
        view.scroll_by(Vec2::new(0.0, 60.0));
        // 60 / 25 = 2.4: rows 2.. are at least partly visible.
        assert_eq!(view.visible_rows(25.0, 40), 2..6);
        view.scroll_to_end();
        assert_eq!(view.visible_rows(25.0, 40), 36..40);
    }

    #[test]
    fn the_thumb_is_sized_by_the_visible_fraction() {
        let mut view = view();
        let (offset, size) = view.thumb(100.0, 8.0).unwrap();
        assert_eq!(offset, 0.0);
        // 50 visible of 500 content: a tenth of the track.
        assert_eq!(size, 10.0);
        view.scroll_to_end();
        let (offset, size) = view.thumb(100.0, 8.0).unwrap();
        assert_eq!(offset, 90.0);
        assert_eq!(size, 10.0);
    }

    #[test]
    fn a_nonsensical_viewport_does_not_poison_the_math() {
        let mut view = ScrollView::new(Vec2::new(f32::NAN, -5.0), Vec2::new(f32::INFINITY, 10.0));
        assert_eq!(view.viewport(), Vec2::ZERO);
        assert_eq!(view.content(), Vec2::ZERO);
        view.scroll_by(Vec2::new(f32::NAN, 10.0));
        assert_eq!(view.offset(), Vec2::ZERO);
    }
}
