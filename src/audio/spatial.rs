//! Where a sound is, and what reaches each ear.

use glam::Vec3;

/// The ear: position and orientation, refreshed from the camera each frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Listener {
    pub position: Vec3,
    pub forward: Vec3,
    pub up: Vec3,
}

impl Default for Listener {
    fn default() -> Self {
        // The renderer's convention: at yaw 0 the camera looks down +Z with
        // +Y up.
        Self {
            position: Vec3::ZERO,
            forward: Vec3::Z,
            up: Vec3::Y,
        }
    }
}

impl Listener {
    /// A listener that cannot be reasoned about is repaired, not propagated.
    ///
    /// Non-finite vectors fall back to the defaults and the forward axis is
    /// re-orthogonalised against `up`; otherwise every pan and distance below
    /// would be NaN, and a NaN gain poisons the whole mix buffer.
    pub fn sanitized(self) -> Self {
        let finite = |v: Vec3, fallback: Vec3| if v.is_finite() { v } else { fallback };
        let up = finite(self.up, Vec3::Y).normalize_or_zero();
        let up = if up == Vec3::ZERO { Vec3::Y } else { up };
        let forward = finite(self.forward, Vec3::Z);
        let forward = (forward - up * forward.dot(up)).normalize_or_zero();
        let forward = if forward == Vec3::ZERO {
            Vec3::Z
        } else {
            forward
        };
        Self {
            position: finite(self.position, Vec3::ZERO),
            forward,
            up,
        }
    }

    /// The listener's right axis, the pan reference.
    pub fn right(&self) -> Vec3 {
        let right = self.forward.cross(self.up);
        if right.length_squared() > 1e-12 {
            right.normalize()
        } else {
            Vec3::X
        }
    }
}

/// Distance attenuation: full inside `min_distance`, silent past
/// `max_distance`, squared-linear rolloff between.
///
/// Squared rather than `1/d`: an inverse-distance law never reaches zero, so a
/// distant source would linger at a whisper across the whole map and every
/// voice slot would stay busy. The squared window is monotone, exactly zero at
/// the edge, and still steep near the source. Unusable input is silence.
pub fn attenuation(distance: f32, min_distance: f32, max_distance: f32) -> f32 {
    if !distance.is_finite() || distance < 0.0 {
        return 0.0;
    }
    let min = if min_distance.is_finite() && min_distance > 0.0 {
        min_distance
    } else {
        1.0
    };
    let max = if max_distance.is_finite() && max_distance > min {
        max_distance
    } else {
        min
    };
    if distance <= min {
        return 1.0;
    }
    if distance >= max {
        return 0.0;
    }
    let t = (distance - min) / (max - min);
    (1.0 - t) * (1.0 - t)
}

/// Equal-power pan gains `(left, right)` for a sound heard from `direction`
/// (listener to source, any length).
///
/// Equal power, not linear: a linear crossfade dips in the middle, so a sound
/// passing in front of the listener would drop in loudness exactly where it
/// should be loudest. `cos`/`sin` of the quarter turn keep
/// `left² + right² = 1` for every direction.
pub fn equal_power_pan(direction: Vec3, listener: Listener) -> (f32, f32) {
    let listener = listener.sanitized();
    let direction = if direction.is_finite() && direction.length_squared() > 0.0 {
        direction.normalize()
    } else {
        listener.forward
    };
    let x = direction.dot(listener.right()).clamp(-1.0, 1.0);
    let angle = (x + 1.0) * 0.25 * std::f32::consts::PI;
    (angle.cos(), angle.sin())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sound_at_the_listener_is_full_and_centred() {
        let listener = Listener::default();
        assert_eq!(attenuation(0.0, 5.0, 100.0), 1.0);
        assert_eq!(attenuation(5.0, 5.0, 100.0), 1.0);
        let (left, right) = equal_power_pan(Vec3::Z, listener);
        assert!((left - right).abs() < 1e-6, "a sound ahead must be centred");
    }

    #[test]
    fn distance_rolls_off_monotonically_to_exactly_zero() {
        let mut previous = attenuation(0.0, 5.0, 100.0);
        for step in 1..=200 {
            let distance = step as f32 * 0.5;
            let value = attenuation(distance, 5.0, 100.0);
            assert!(value <= previous + 1e-7, "attenuation rose at {distance}");
            assert!((0.0..=1.0).contains(&value));
            previous = value;
        }
        assert_eq!(attenuation(100.0, 5.0, 100.0), 0.0);
        assert_eq!(attenuation(1_000.0, 5.0, 100.0), 0.0);
    }

    #[test]
    fn unusable_distances_are_silence() {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
            assert_eq!(attenuation(bad, 5.0, 100.0), 0.0, "{bad} was a distance");
        }
        // A broken window still answers something sane rather than dividing by zero.
        assert!(attenuation(2.0, f32::NAN, f32::NAN).is_finite());
    }

    #[test]
    fn the_pan_keeps_equal_power_and_follows_the_right_axis() {
        let listener = Listener::default();
        let right = listener.right();
        let (left, right_gain) = equal_power_pan(right, listener);
        assert!(right_gain > 0.99 && left < 0.01, "a source to the right");
        let (left, right_gain) = equal_power_pan(-right, listener);
        assert!(left > 0.99 && right_gain < 0.01, "a source to the left");
        for direction in [Vec3::X, -Vec3::X, Vec3::Z, Vec3::new(1.0, 2.0, -3.0)] {
            let (l, r) = equal_power_pan(direction, listener);
            assert!((l * l + r * r - 1.0).abs() < 1e-5, "power drifted");
        }
    }

    #[test]
    fn a_degenerate_listener_is_repaired_not_propagated() {
        let listener = Listener {
            position: Vec3::new(f32::NAN, 0.0, 0.0),
            forward: Vec3::ZERO,
            up: Vec3::ZERO,
        }
        .sanitized();
        assert!(listener.position.is_finite());
        assert!(listener.forward.is_finite() && listener.forward.length() > 0.9);
        assert!(listener.up.is_finite() && listener.up.length() > 0.9);
        let (l, r) = equal_power_pan(Vec3::new(f32::NAN, 1.0, 0.0), listener);
        assert!(l.is_finite() && r.is_finite());
    }
}
