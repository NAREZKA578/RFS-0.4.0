//! Deterministic time-based tweens for the interface.
//!
//! A tween is pure data: `from`, `to`, elapsed time and an easing curve. It
//! never reads a clock - the caller advances it with the frame's delta - so the
//! same sequence of deltas always produces the same values, and a test can step
//! it exactly instead of sleeping.
//!
//! [`Animations`] is the per-widget table on top: a named tween that retargets
//! from wherever it currently is, so a hover that reverses mid-fade eases back
//! from the halfway value instead of snapping.

use std::collections::HashMap;

/// An easing curve over `0..=1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Easing {
    Linear,
    EaseOutQuad,
    #[default]
    EaseInOutQuad,
    EaseOutCubic,
}

impl Easing {
    /// Map progress `t` (clamped to `0..=1`) through the curve. Every curve
    /// keeps the endpoints: `apply(0) == 0`, `apply(1) == 1`.
    pub fn apply(self, t: f32) -> f32 {
        let t = if t.is_finite() {
            t.clamp(0.0, 1.0)
        } else {
            0.0
        };
        match self {
            Self::Linear => t,
            Self::EaseOutQuad => 1.0 - (1.0 - t) * (1.0 - t),
            Self::EaseInOutQuad => {
                if t < 0.5 {
                    2.0 * t * t
                } else {
                    1.0 - (-2.0 * t + 2.0).powi(2) / 2.0
                }
            }
            Self::EaseOutCubic => 1.0 - (1.0 - t).powi(3),
        }
    }
}

/// One scalar fading from `from` to `to` over `duration` seconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tween {
    from: f32,
    to: f32,
    elapsed: f32,
    duration: f32,
    easing: Easing,
}

impl Tween {
    /// A tween that starts at `from` and reaches `to` after `duration`
    /// seconds. A zero (or invalid) duration is an instant jump.
    pub fn new(from: f32, to: f32, duration: f32, easing: Easing) -> Self {
        let duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        Self {
            from,
            to,
            elapsed: 0.0,
            duration,
            easing,
        }
    }

    /// An instant tween: the value is `value` from the first frame.
    pub fn settled(value: f32) -> Self {
        Self::new(value, value, 0.0, Easing::Linear)
    }

    pub fn from(&self) -> f32 {
        self.from
    }

    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn easing(&self) -> Easing {
        self.easing
    }

    /// The interpolated value right now.
    pub fn value(&self) -> f32 {
        if self.duration <= 0.0 {
            return self.to;
        }
        let t = (self.elapsed / self.duration).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * self.easing.apply(t)
    }

    /// Aim the tween somewhere else, starting from where it is now.
    ///
    /// Re-setting the same target is a no-op: restarting the clock would make
    /// a value that is already there flicker back towards its old `from`.
    pub fn set_target(&mut self, to: f32) {
        if !to.is_finite() || to == self.to {
            return;
        }
        self.from = self.value();
        self.to = to;
        self.elapsed = 0.0;
    }

    /// Jump to `value` with no animation.
    pub fn snap(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.from = value;
        self.to = value;
        self.elapsed = self.duration;
    }

    /// Advance by `dt` seconds. Negative, NaN and infinite deltas are ignored:
    /// a clock that goes backwards must not un-fade a widget.
    pub fn update(&mut self, dt: f32) {
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        self.elapsed = (self.elapsed + dt).min(self.duration.max(0.0));
    }

    pub fn is_done(&self) -> bool {
        self.elapsed >= self.duration
    }
}

/// A named table of tweens, one per widget, sharing one duration.
#[derive(Debug, Clone)]
pub struct Animations {
    duration: f32,
    easing: Easing,
    tweens: HashMap<String, Tween>,
}

impl Default for Animations {
    fn default() -> Self {
        Self::new(0.15)
    }
}

impl Animations {
    pub fn new(duration: f32) -> Self {
        Self {
            duration: if duration.is_finite() && duration > 0.0 {
                duration
            } else {
                0.0
            },
            easing: Easing::default(),
            tweens: HashMap::new(),
        }
    }

    pub fn with_easing(mut self, easing: Easing) -> Self {
        self.easing = easing;
        self
    }

    pub fn duration(&self) -> f32 {
        self.duration
    }

    /// Aim the tween named `key` at `target`, creating it at zero if new.
    pub fn set(&mut self, key: &str, target: f32) {
        match self.tweens.get_mut(key) {
            Some(tween) => tween.set_target(target),
            None => {
                self.tweens.insert(
                    key.to_string(),
                    Tween::new(0.0, target, self.duration, self.easing),
                );
            }
        }
    }

    /// The current value of `key`: 0 for a widget that never animated.
    pub fn get(&self, key: &str) -> f32 {
        self.tweens.get(key).map_or(0.0, Tween::value)
    }

    /// Whether the tween is at its target (or does not exist).
    pub fn settled(&self, key: &str) -> bool {
        self.tweens.get(key).is_none_or(Tween::is_done)
    }

    /// Advance every tween.
    pub fn update(&mut self, dt: f32) {
        for tween in self.tweens.values_mut() {
            tween.update(dt);
        }
    }

    /// Forget tweens whose key is gone from the interface, so a long session
    /// does not accumulate one entry per control ever hovered.
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.tweens.retain(|key, _| keep(key));
    }

    pub fn len(&self) -> usize {
        self.tweens.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tweens.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_easing_keeps_the_endpoints() {
        for easing in [
            Easing::Linear,
            Easing::EaseOutQuad,
            Easing::EaseInOutQuad,
            Easing::EaseOutCubic,
        ] {
            assert_eq!(easing.apply(0.0), 0.0, "{easing:?}");
            assert_eq!(easing.apply(1.0), 1.0, "{easing:?}");
            // Clamped outside the unit range, and never NaN.
            assert_eq!(easing.apply(-5.0), 0.0, "{easing:?}");
            assert_eq!(easing.apply(5.0), 1.0, "{easing:?}");
            assert_eq!(easing.apply(f32::NAN), 0.0, "{easing:?}");
        }
    }

    #[test]
    fn a_tween_interpolates_by_elapsed_time() {
        let mut tween = Tween::new(0.0, 10.0, 1.0, Easing::Linear);
        assert_eq!(tween.value(), 0.0);
        tween.update(0.25);
        assert_eq!(tween.value(), 2.5);
        tween.update(0.25);
        assert_eq!(tween.value(), 5.0);
        tween.update(10.0);
        assert_eq!(tween.value(), 10.0, "the end was overshot or clamped wrong");
        assert!(tween.is_done());
    }

    #[test]
    fn easing_makes_the_midpoint_different_from_linear() {
        let mut linear = Tween::new(0.0, 100.0, 1.0, Easing::Linear);
        let mut eased = Tween::new(0.0, 100.0, 1.0, Easing::EaseOutQuad);
        linear.update(0.5);
        eased.update(0.5);
        assert_eq!(linear.value(), 50.0);
        assert!(
            eased.value() > 50.0,
            "ease-out should be ahead at half time"
        );
    }

    #[test]
    fn a_negative_or_non_finite_delta_does_not_move_the_tween() {
        let mut tween = Tween::new(0.0, 10.0, 1.0, Easing::Linear);
        tween.update(0.5);
        let before = tween.value();
        for bad in [-1.0, f32::NAN, f32::INFINITY] {
            tween.update(bad);
            assert_eq!(tween.value(), before, "delta {bad} moved the tween");
        }
    }

    #[test]
    fn retargeting_starts_from_the_current_value() {
        let mut tween = Tween::new(0.0, 10.0, 1.0, Easing::Linear);
        tween.update(0.5); // 5.0
        tween.set_target(0.0);
        assert_eq!(tween.value(), 5.0, "the retarget snapped instead of easing");
        tween.update(0.5);
        assert_eq!(tween.value(), 2.5);
    }

    #[test]
    fn retargeting_to_the_same_value_is_a_no_op() {
        let mut tween = Tween::new(0.0, 10.0, 1.0, Easing::Linear);
        tween.update(0.5);
        tween.set_target(10.0);
        assert_eq!(
            tween.value(),
            5.0,
            "the tween restarted on an unchanged target"
        );
    }

    #[test]
    fn a_zero_duration_jumps_immediately() {
        let mut tween = Tween::new(0.0, 3.0, 0.0, Easing::Linear);
        assert_eq!(tween.value(), 3.0);
        assert!(tween.is_done());
        tween.update(0.1);
        assert_eq!(tween.value(), 3.0);
    }

    #[test]
    fn a_table_tracks_named_tweens_and_forgets_the_gone_ones() {
        let mut animations = Animations::new(1.0);
        assert_eq!(animations.get("play"), 0.0);
        animations.set("play", 1.0);
        animations.set("quit", 1.0);
        animations.update(0.5);
        assert_eq!(animations.get("play"), 0.5);
        assert!(!animations.settled("play"));
        animations.update(0.5);
        assert!(animations.settled("play"));
        assert_eq!(animations.len(), 2);
        animations.retain(|key| key == "play");
        assert_eq!(animations.len(), 1);
        assert_eq!(animations.get("quit"), 0.0);
    }

    #[test]
    fn the_same_deltas_always_produce_the_same_values() {
        let run = || {
            let mut animations = Animations::new(0.2).with_easing(Easing::EaseOutCubic);
            animations.set("row", 1.0);
            let mut seen = Vec::new();
            for _ in 0..5 {
                animations.update(0.05);
                seen.push(animations.get("row"));
            }
            seen
        };
        assert_eq!(run(), run());
    }
}
