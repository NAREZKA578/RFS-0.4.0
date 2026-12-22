//! Stage III / 6.3: the one ocean model both the server and the client sample.
//!
//! Before this module the server had two unrelated seas. `ShipPhysics` made a
//! sine out of `position.x * 0.01` (a ship sitting still saw a flat sea forever)
//! and never used `dt`, while the client drew four Gerstner waves whose phase
//! came from wall-clock frame time. The hull could therefore float above or
//! sink into the water it was drawn against.
//!
//! A spec is plain data, so it can be authored once and used by both sides:
//! the server turns a local sample into authoritative heave/buoyancy forces,
//! the client turns the SAME sample into the visible surface. Every sum walks
//! the fixed four-wave array in order, so two processes evaluate the same
//! spec at the same tick get the same number.
//!
//! This is the sea model only: it owns directions, wavelengths and the phase
//! origin. Weather is decided once in [`crate::weather`] and scales this spec
//! through [`crate::weather::WeatherState::ocean`]; nothing here rolls weather.

use serde::{Deserialize, Serialize};

/// The shader wraps its wave clock at one hour to keep sin/cos precise; the
/// CPU samples must wrap at exactly the same point or the mesh drifts away
/// from the normals after a long session.
pub const OCEAN_TIME_WRAP: f64 = 3600.0;

/// Four components: one long swell and three crossing seas. Fixed size keeps
/// the sum order deterministic and the spec cheap to copy into every hull.
pub const OCEAN_WAVE_COUNT: usize = 4;

/// Sea water's mass per cubic metre. One statement for every model that reads
/// the same water: the ocean itself, the hull's hydrostatics, the flooding
/// weight in the ship crate and the drag in ballistics. A second literal would
/// let them disagree about how heavy the sea is.
pub const SEAWATER_DENSITY_KG_PER_M3: f32 = 1025.0;

/// One wave of the shared spectrum.
///
/// `wavelength` is metres, `angular_frequency` is radians per second (the
/// client calls the same number `speed`), and `theta = k·(d·p) + ω·t`. The
/// phase origin is common to the whole spec (`OceanSpec::time_phase`) instead
/// of being a fifth shader uniform per wave.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct OceanWave {
    pub direction_x: f32,
    pub direction_z: f32,
    pub wavelength: f32,
    pub amplitude: f32,
    pub angular_frequency: f32,
}

impl OceanWave {
    /// Normalise the horizontal direction and refuse unusable numbers. A bad
    /// component reads as a harmless flat wave, never as a NaN in the sea.
    pub fn new(
        direction_x: f32,
        direction_z: f32,
        wavelength: f32,
        amplitude: f32,
        angular_frequency: f32,
    ) -> Self {
        let len = direction_x.hypot(direction_z);
        let (direction_x, direction_z) = if len.is_finite() && len > 0.0 {
            (direction_x / len, direction_z / len)
        } else {
            (1.0, 0.0)
        };
        let finite_or = |v: f32, fallback: f32| {
            if v.is_finite() {
                v
            } else {
                fallback
            }
        };
        Self {
            direction_x,
            direction_z,
            wavelength: finite_or(wavelength, 0.0).max(0.0),
            amplitude: finite_or(amplitude, 0.0),
            angular_frequency: finite_or(angular_frequency, 0.0),
        }
    }
}

impl Default for OceanWave {
    fn default() -> Self {
        Self::new(0.0, 0.0, 0.0, 0.0, 0.0)
    }
}

/// The authored sea. `time_phase` is a global shift in seconds; the waves'
/// relative phases come from their directions, wavelengths and frequencies.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct OceanSpec {
    pub waves: [OceanWave; OCEAN_WAVE_COUNT],
    pub time_phase: f32,
}

impl OceanSpec {
    /// Glass. Useful for a calm match and for isolating hull damage from sea
    /// motion in tests.
    pub fn calm() -> Self {
        Self {
            waves: [OceanWave::default(); OCEAN_WAVE_COUNT],
            time_phase: 0.0,
        }
    }
}

impl Default for OceanSpec {
    fn default() -> Self {
        // The four components the client has always drawn, expressed in the
        // shared vocabulary. Amplitudes are the EFFECTIVE heights the client
        // used after its steepness shaping (amplitude * steepness²), so the
        // visible surface is unchanged when the client adopts this spec.
        Self {
            waves: [
                OceanWave::new(1.0, 0.0, std::f32::consts::TAU / 0.0524, 2.56, 0.717),
                OceanWave::new(0.88, 0.48, std::f32::consts::TAU / 0.0967, 1.83456, 0.974),
                OceanWave::new(0.94, -0.34, std::f32::consts::TAU / 0.1653, 1.25732, 1.274),
                OceanWave::new(0.38, 0.925, std::f32::consts::TAU / 0.2618, 0.8505, 1.603),
            ],
            time_phase: 0.0,
        }
    }
}

/// Wrap a clock the same way the water shader does. A non-finite time reads
/// as epoch rather than poisoning the whole surface with NaN.
pub fn ocean_time(seconds: f64) -> f64 {
    if seconds.is_finite() {
        seconds.rem_euclid(OCEAN_TIME_WRAP)
    } else {
        0.0
    }
}

/// Height and its three first derivatives at one point of the local surface.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct OceanSample {
    pub height: f64,
    /// ∂height/∂x, for the surface normal.
    pub slope_x: f64,
    /// ∂height/∂z, for the surface normal.
    pub slope_z: f64,
    /// ∂height/∂t at a fixed place: the water moving under a stationary hull.
    /// The old server heave damper only used the hull's velocity, so a wave
    /// rising under a still ship pushed it down as if it were drowning.
    pub vertical_velocity: f64,
}

impl OceanSample {
    pub fn is_finite(&self) -> bool {
        self.height.is_finite()
            && self.slope_x.is_finite()
            && self.slope_z.is_finite()
            && self.vertical_velocity.is_finite()
    }
}

/// Evaluate the whole spectrum once. This is the single authority for both
/// the server's forces and the client's picture.
pub fn sample(spec: &OceanSpec, time_seconds: f64, x: f64, z: f64) -> OceanSample {
    let mut out = OceanSample::default();
    let time = ocean_time(time_seconds + spec.time_phase as f64);
    for wave in &spec.waves {
        if wave.wavelength <= 0.0 || !wave.wavelength.is_finite() || !wave.amplitude.is_finite() {
            continue;
        }
        let k = std::f64::consts::TAU / wave.wavelength as f64;
        let omega = wave.angular_frequency as f64;
        if !k.is_finite() || !omega.is_finite() {
            continue;
        }
        let dx = wave.direction_x as f64;
        let dz = wave.direction_z as f64;
        let theta = k * (dx * x + dz * z) + omega * time;
        let (s, c) = theta.sin_cos();
        let amplitude = wave.amplitude as f64;
        out.height += amplitude * s;
        out.slope_x += amplitude * k * dx * c;
        out.slope_z += amplitude * k * dz * c;
        out.vertical_velocity += amplitude * omega * c;
    }
    out
}

/// Vertical surface displacement, for the hull's heave target.
pub fn surface_height(spec: &OceanSpec, time_seconds: f64, x: f64, z: f64) -> f64 {
    sample(spec, time_seconds, x, z).height
}

/// Upward-pointing unit normal of the height field.
pub fn surface_normal(spec: &OceanSpec, time_seconds: f64, x: f64, z: f64) -> (f64, f64, f64) {
    let s = sample(spec, time_seconds, x, z);
    let nx = -s.slope_x;
    let ny = 1.0;
    let nz = -s.slope_z;
    let len = (nx * nx + ny * ny + nz * nz).sqrt();
    if len.is_finite() && len > 0.0 {
        (nx / len, ny / len, nz / len)
    } else {
        (0.0, 1.0, 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_authored_sea_is_finite_and_directional() {
        let spec = OceanSpec::default();
        let a = sample(&spec, 0.0, 0.0, 0.0);
        let b = sample(&spec, 0.0, 40.0, 0.0);
        assert!(a.is_finite() && b.is_finite());
        assert!(
            (a.height - b.height).abs() > 1e-3,
            "a wave that ignores position is not a surface"
        );
        assert_eq!(surface_height(&OceanSpec::calm(), 3.0, 1.0, 2.0), 0.0);
    }

    #[test]
    fn time_changes_the_surface_at_a_fixed_place() {
        let spec = OceanSpec::default();
        let now = sample(&spec, 1.0, 12.0, -7.0);
        let later = sample(&spec, 1.5, 12.0, -7.0);
        assert!(
            (now.height - later.height).abs() > 1e-3,
            "the old position-based clock froze a stationary ship's sea"
        );
        assert!(now.is_finite() && later.is_finite());
    }

    #[test]
    fn the_derivatives_match_the_surface_they_come_from() {
        let spec = OceanSpec::default();
        let (time, x, z, eps) = (2.25_f64, 13.0_f64, -5.0_f64, 1e-3_f64);
        let s = sample(&spec, time, x, z);
        let dx = (surface_height(&spec, time, x + eps, z)
            - surface_height(&spec, time, x - eps, z))
            / (2.0 * eps);
        let dz = (surface_height(&spec, time, x, z + eps)
            - surface_height(&spec, time, x, z - eps))
            / (2.0 * eps);
        let dt = (surface_height(&spec, time + eps, x, z)
            - surface_height(&spec, time - eps, x, z))
            / (2.0 * eps);
        assert!((s.slope_x - dx).abs() < 1e-3, "slope x {s:?} vs {dx}");
        assert!((s.slope_z - dz).abs() < 1e-3, "slope z {s:?} vs {dz}");
        assert!(
            (s.vertical_velocity - dt).abs() < 1e-3,
            "vertical velocity {s:?} vs {dt}"
        );
    }

    #[test]
    fn a_non_finite_clock_or_wave_cannot_poison_the_surface() {
        let spec = OceanSpec::default();
        assert!(sample(&spec, f64::NAN, 1.0, 2.0).is_finite());
        let mut broken = OceanSpec::calm();
        broken.waves[0] = OceanWave::new(1.0, 0.0, f32::NAN, f32::INFINITY, 1.0);
        broken.waves[1] = OceanWave::new(1.0, 0.0, 10.0, 1.0, f32::NAN);
        assert!(
            sample(&broken, 1.0, 1.0, 2.0).is_finite(),
            "broken wave parameters leaked NaN into the sea"
        );
        broken.waves[1] = OceanWave::new(1.0, 0.0, 10.0, f32::NAN, 1.0);
        assert_eq!(sample(&broken, 1.0, 1.0, 2.0), OceanSample::default());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "exact float equality after a phase wrap; Miri's libm differs from MSVC by one ulp"
    )]
    fn the_shared_clock_wraps_where_the_shader_wraps() {
        assert_eq!(ocean_time(OCEAN_TIME_WRAP + 2.0), 2.0);
        assert_eq!(ocean_time(f64::INFINITY), 0.0);
        let spec = OceanSpec::default();
        assert_eq!(
            sample(&spec, 0.0, 3.0, 7.0),
            sample(&spec, OCEAN_TIME_WRAP, 3.0, 7.0)
        );
    }
}
