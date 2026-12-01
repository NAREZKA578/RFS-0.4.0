//! Stage III / 6.4: the one weather state a match runs under.
//!
//! The owner's decision (plan §11) is one weather for the whole map, drawn
//! once at match start from a weighted table. There is no per-player weather
//! and no per-tick drift: a storm that "arrives" mid-battle is a later
//! upgrade, not the base. What the roadmap calls wind, precipitation, fog,
//! visibility and storm are therefore FIELDS OF ONE STATE, not five systems.
//!
//! Everything downstream reads `storm_force` (and the two related fields)
//! through the pure functions below. The server owns the state; the client
//! receives the same numbers on the wire and derives the same visible sea,
//! fog and detection horizon from them. A client may not roll its own weather.

use serde::{Deserialize, Serialize};

use crate::ocean::OceanSpec;

/// The clear-weather optical horizon, in metres. Visibility is a fraction of
/// this number, so detection range can stay a plain multiplier of a caller's
/// base range without a second distance scale anywhere.
pub const WEATHER_BASE_VISIBILITY: f32 = 20_000.0;
/// Even a storm has a floor: zero visibility would make every ship blind and
/// turn the weather knob into a match-ending switch.
pub const WEATHER_MIN_VISIBILITY: f32 = 250.0;

/// The one weighted table. (kind, weight, storm force, precipitation, fog).
/// Weight is an integer so the draw is a single bounded modulo, identical on
/// every machine — no float RNG and no platform-specific `rand` state.
pub const WEATHER_TABLE: [(WeatherKind, u32, f32, f32, f32); 4] = [
    (WeatherKind::Calm, 35, 0.0, 0.0, 0.0),
    (WeatherKind::Rain, 25, 0.35, 0.8, 0.2),
    (WeatherKind::Fog, 20, 0.2, 0.05, 0.95),
    (WeatherKind::Storm, 20, 0.9, 0.9, 0.5),
];

/// One of the weighted outcomes. Declaration order is the wire order; new
/// kinds are appended, never inserted, for the same reason `PacketType` is
/// append-only.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WeatherKind {
    Calm = 0,
    Rain = 1,
    Fog = 2,
    Storm = 3,
}

/// Authoritative weather for a whole match. Plain data: it travels on the
/// wire as-is and every effect is a pure function of these numbers.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherState {
    /// The roll this weather came from. Kept so a match can be reproduced
    /// exactly and so two clients can prove they were told the same weather.
    pub seed: u64,
    pub kind: WeatherKind,
    /// The single `0..=1` number the plan asks every other system to read.
    pub storm_force: f32,
    /// Unit horizontal wind direction. Straight from the seed, not from the
    /// ship: turning the hull must not turn the wind.
    pub wind_x: f32,
    pub wind_z: f32,
    /// Wind speed in m/s.
    pub wind_speed: f32,
    /// `0..=1`: how hard it is raining.
    pub precipitation: f32,
    /// `0..=1`: haze, independent of rain (a fog day need not be wet).
    pub fog: f32,
    /// Optical range in metres. The server's detection floor reads this; the
    /// client's distance fog reads the same number.
    pub visibility: f32,
}

/// SplitMix64: a fixed, cross-platform mixer. `rand`'s seeded generator is
/// deliberately NOT used — its output is allowed to change between versions,
/// and a replay from the same seed must draw the same weather forever.
fn mix64(mut value: u64) -> u64 {
    value ^= value >> 30;
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

impl WeatherState {
    /// The match roll. Identical bytes in, identical weather out, on server
    /// and client alike.
    pub fn from_seed(seed: u64) -> Self {
        let total: u32 = WEATHER_TABLE.iter().map(|entry| entry.1).sum();
        let roll = mix64(seed ^ 0x5745_5448_524f_4d00) % u64::from(total);
        let mut accumulated = 0u32;
        let mut chosen = WEATHER_TABLE[0];
        for entry in WEATHER_TABLE {
            accumulated += entry.1;
            if roll < u64::from(accumulated) {
                chosen = entry;
                break;
            }
        }
        let (_, _, storm_force, precipitation, fog) = chosen;

        let angle =
            (mix64(seed ^ 0x5749_4e44_5345_4544) as f64 / u64::MAX as f64) * std::f64::consts::TAU;
        let wind_x = angle.cos() as f32;
        let wind_z = angle.sin() as f32;
        let weather = Self {
            seed,
            kind: chosen.0,
            storm_force,
            wind_x,
            wind_z,
            wind_speed: 4.0 + 28.0 * storm_force,
            precipitation,
            fog,
            visibility: WEATHER_BASE_VISIBILITY,
        };
        weather.with_derived_visibility()
    }

    /// The explicit no-weather state. Golden replays use `None` instead, but
    /// this is the negative control for every weather effect installed live.
    pub fn calm() -> Self {
        Self {
            seed: 0,
            kind: WeatherKind::Calm,
            storm_force: 0.0,
            wind_x: 1.0,
            wind_z: 0.0,
            wind_speed: 0.0,
            precipitation: 0.0,
            fog: 0.0,
            visibility: WEATHER_BASE_VISIBILITY,
        }
    }

    /// Clamp every field that can arrive from the wire or a config file. A
    /// malformed weather packet must fog the view, not poison the simulation.
    #[must_use]
    pub fn sanitized(mut self) -> Self {
        let unit = |value: f32| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.0
            }
        };
        self.storm_force = unit(self.storm_force);
        self.precipitation = unit(self.precipitation);
        self.fog = unit(self.fog);
        if !self.wind_x.is_finite() || !self.wind_z.is_finite() {
            self.wind_x = 1.0;
            self.wind_z = 0.0;
        }
        let length = self.wind_x.hypot(self.wind_z);
        if length.is_finite() && length > 1e-6 {
            self.wind_x /= length;
            self.wind_z /= length;
        } else {
            self.wind_x = 1.0;
            self.wind_z = 0.0;
        }
        self.wind_speed = if self.wind_speed.is_finite() {
            self.wind_speed.clamp(0.0, 60.0)
        } else {
            0.0
        };
        self = self.with_derived_visibility();
        self
    }

    /// Visibility is always derived, never trusted from the wire: two peers
    /// must not disagree about the horizon because one packet lost a bit.
    fn with_derived_visibility(mut self) -> Self {
        let loss = 0.55 * self.fog + 0.25 * self.precipitation + 0.30 * self.storm_force;
        let visibility = WEATHER_BASE_VISIBILITY * (1.0 - loss).clamp(0.0, 1.0);
        self.visibility = if visibility.is_finite() {
            visibility.clamp(WEATHER_MIN_VISIBILITY, WEATHER_BASE_VISIBILITY)
        } else {
            WEATHER_MIN_VISIBILITY
        };
        self
    }

    /// Amplitude multiplier for the shared ocean spectrum. A storm scales the
    /// authored waves' amplitude without adding or reshaping them: directions
    /// and wavelengths still belong to the map, one number here owns the gain.
    pub fn wave_amplitude_multiplier(&self) -> f32 {
        (1.0 + 1.5 * self.storm_force).clamp(1.0, 3.0)
    }

    /// Faster, choppier water in a storm. The client's shader speed and the
    /// server's phase advance read this same number.
    pub fn wave_speed_multiplier(&self) -> f32 {
        (1.0 + 0.35 * self.storm_force).clamp(1.0, 2.0)
    }

    /// Apply the weather to an authored spectrum without changing its shape:
    /// directions and wavelengths are the map's, only amplitude and phase
    /// speed come from the weather.
    #[must_use]
    pub fn ocean(&self, spec: &OceanSpec) -> OceanSpec {
        let mut result = spec.clone();
        let amplitude = self.wave_amplitude_multiplier();
        let speed = self.wave_speed_multiplier();
        for wave in &mut result.waves {
            wave.amplitude *= amplitude;
            wave.angular_frequency *= speed;
        }
        result
    }

    /// Stage III / 6.4: propulsion and steering authority in this weather.
    /// Storm makes a hull slower to answer both, steering more than engines.
    pub fn mobility_multipliers(&self) -> (f32, f32) {
        (
            (1.0 - 0.25 * self.storm_force).clamp(0.25, 1.0),
            (1.0 - 0.45 * self.storm_force).clamp(0.25, 1.0),
        )
    }

    /// Detection range for an observer whose clear-weather range is `base`.
    /// This is the authoritative answer: a client must never compute its own
    /// spotting distance from a locally chosen fog value.
    pub fn detection_range(&self, base: f32) -> f32 {
        if !base.is_finite() || base <= 0.0 {
            return 0.0;
        }
        let range = base * (self.visibility / WEATHER_BASE_VISIBILITY);
        range.clamp(0.0, base)
    }

    /// Multiplier for the water shader's distance-fog density. The client
    /// owns the base density constant; weather only scales it, so a match
    /// with no weather keeps exactly the pre-6.4 picture.
    pub fn fog_density_multiplier(&self) -> f32 {
        (1.0 + 3.0 * self.storm_force + 2.0 * self.fog + 0.5 * self.precipitation).clamp(1.0, 8.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ocean::surface_height;

    #[test]
    fn a_seed_always_draws_the_same_weather() {
        for seed in 0..256 {
            let first = WeatherState::from_seed(seed);
            let again = WeatherState::from_seed(seed);
            assert_eq!(first, again, "seed {seed} drew two different weathers");
            assert_eq!(first.seed, seed);
            assert!(first.storm_force >= 0.0 && first.storm_force <= 1.0);
            assert!(first.visibility >= WEATHER_MIN_VISIBILITY);
            assert!((first.wind_x.hypot(first.wind_z) - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn the_weighted_table_can_draw_every_declared_kind() {
        let mut seen = [false; WEATHER_TABLE.len()];
        for seed in 0..4096 {
            let weather = WeatherState::from_seed(seed);
            let slot = WEATHER_TABLE
                .iter()
                .position(|entry| entry.0 == weather.kind)
                .expect("the draw left the table");
            seen[slot] = true;
            let (_, _, force, rain, fog) = WEATHER_TABLE[slot];
            assert_eq!(weather.storm_force, force);
            assert_eq!(weather.precipitation, rain);
            assert_eq!(weather.fog, fog);
        }
        assert!(
            seen.iter().all(|hit| *hit),
            "a weighted entry never won: {seen:?}"
        );
    }

    #[test]
    fn storm_changes_the_authoritative_surface_but_calm_does_not() {
        let spec = OceanSpec::default();
        let calm = WeatherState::calm().ocean(&spec);
        let storm = WeatherState {
            storm_force: 0.9,
            ..WeatherState::calm()
        }
        .ocean(&spec);
        assert_eq!(calm, spec, "the no-weather control changed the sea");
        assert_ne!(storm, spec);
        for (before, after) in spec.waves.iter().zip(&storm.waves) {
            assert!(after.amplitude > before.amplitude);
            assert!(after.angular_frequency > before.angular_frequency);
            assert_eq!(after.wavelength, before.wavelength);
            assert_eq!(after.direction_x, before.direction_x);
        }
        let point = (12.0_f64, -7.0_f64);
        assert_eq!(
            surface_height(&spec, 3.0, point.0, point.1),
            surface_height(&calm, 3.0, point.0, point.1)
        );
        assert_ne!(
            surface_height(&spec, 3.0, point.0, point.1),
            surface_height(&storm, 3.0, point.0, point.1)
        );
    }

    #[test]
    fn worse_weather_costs_mobility_and_detection() {
        let calm = WeatherState::calm();
        let storm = WeatherState {
            storm_force: 0.9,
            precipitation: 0.9,
            fog: 0.5,
            ..WeatherState::calm()
        }
        .sanitized();
        let (calm_thrust, calm_rudder) = calm.mobility_multipliers();
        let (storm_thrust, storm_rudder) = storm.mobility_multipliers();
        assert_eq!((calm_thrust, calm_rudder), (1.0, 1.0));
        assert!(storm_thrust < calm_thrust);
        assert!(storm_rudder < storm_thrust, "rudder must suffer more");
        assert_eq!(calm.detection_range(9000.0), 9000.0);
        assert!(storm.detection_range(9000.0) < 9000.0);
        assert_eq!(calm.fog_density_multiplier(), 1.0);
        assert!(storm.fog_density_multiplier() > 1.0);
    }

    #[test]
    fn a_malformed_wire_state_cannot_poison_the_simulation() {
        let bad = WeatherState {
            storm_force: f32::NAN,
            precipitation: 100.0,
            fog: -2.0,
            wind_x: f32::INFINITY,
            wind_z: 0.0,
            wind_speed: f32::NAN,
            visibility: 1e30,
            ..WeatherState::calm()
        }
        .sanitized();
        assert_eq!(bad.storm_force, 0.0);
        assert_eq!(bad.precipitation, 1.0);
        assert_eq!(bad.fog, 0.0);
        assert_eq!(bad.wind_speed, 0.0);
        assert_eq!(bad.wind_x, 1.0);
        assert!(bad.detection_range(1000.0).is_finite());
        assert_eq!(bad.visibility, WEATHER_BASE_VISIBILITY * (1.0 - 0.25));
    }
}
