//! Wave System
//!
//! The drawable sea now samples the same [`OceanSpec`] the server integrates
//! against. The old wall-clock-only wave clock remains for the menu and for
//! callers that never install a spec; a connected match stamps this clock from
//! the server's simulation time instead.

use glam::{Vec2, Vec3};
use rfs_core::ocean::{ocean_time, OceanSpec};
use rfs_core::weather::WeatherState;
use std::time::Duration;

/// How far a Gerstner wave pushes water sideways, in units of its effective
/// amplitude. A pure sine is `0`; `1.8` gives the narrow crests and broad
/// troughs of a real swell. The per-wave horizontal steepness is capped below
/// one so the surface cannot fold over itself at the maximum height setting.
pub const GERSTNER_CHOPPINESS: f32 = 1.8;

/// Per-wave cap on `choppiness * k * amplitude`, the factor that controls how
/// much a crest is compressed. Four waves each capped at 0.22 keep the sum
/// under one, which is the fold-over limit.
const MAX_HORIZONTAL_STEEPNESS: f32 = 0.22;

/// Wave method
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum WaveMethod {
    Flat,
    Simple,
    #[default]
    Gerstner,
    FFT,
}

impl WaveMethod {
    /// Canonical index for cross-module interchange (#122 migration).
    pub const fn as_index(self) -> u32 {
        match self {
            Self::Flat => 0,
            Self::Simple => 1,
            Self::Gerstner => 2,
            Self::FFT => 3,
        }
    }

    /// Parse from legacy/index representation (#122 migration).
    pub const fn from_index(v: u32) -> Self {
        match v {
            0 => Self::Flat,
            1 => Self::Simple,
            3 => Self::FFT,
            _ => Self::Gerstner,
        }
    }
}

// WaveMethod conversions to/from `render::passes::water::WaveMethod` are not needed:
// passes re-exports the canonical type from this module (#122).
impl From<WaveMethod> for u32 {
    fn from(value: WaveMethod) -> Self {
        value.as_index()
    }
}

impl From<crate::render::core::settings::WaveMethod> for WaveMethod {
    fn from(value: crate::render::core::settings::WaveMethod) -> Self {
        match value {
            crate::render::core::settings::WaveMethod::Flat => Self::Flat,
            crate::render::core::settings::WaveMethod::Simple => Self::Simple,
            crate::render::core::settings::WaveMethod::Gerstner => Self::Gerstner,
            crate::render::core::settings::WaveMethod::FFT => Self::FFT,
        }
    }
}

impl From<WaveMethod> for crate::render::core::settings::WaveMethod {
    fn from(value: WaveMethod) -> Self {
        match value {
            WaveMethod::Flat => Self::Flat,
            WaveMethod::Simple => Self::Simple,
            WaveMethod::Gerstner => Self::Gerstner,
            WaveMethod::FFT => Self::FFT,
        }
    }
}

/// Wave configuration
#[derive(Debug, Clone)]
pub struct WaveConfig {
    pub method: WaveMethod,
    pub scale: f32,
    pub speed: f32,
    pub height: f32,
    pub wave_count: usize,
    pub direction: Vec3,
}

impl Default for WaveConfig {
    fn default() -> Self {
        Self {
            method: WaveMethod::Gerstner,
            scale: 0.1,
            speed: 0.5,
            height: 0.2,
            wave_count: 4,
            direction: Vec3::new(1.0, 0.0, 0.0),
        }
    }
}

/// Precomputed per-wave Gerstner parameters, rebuilt when waves or height
/// scale change. Avoids repeating amplitude/steepness/qa math for every
/// vertex sample in the hot ocean fill path.
#[derive(Clone, Copy, Debug)]
struct GerstnerDerived {
    dx: f32,
    dz: f32,
    k: f32,
    speed: f32,
    amplitude: f32,
    qa: f32,
}

/// Wave system
pub struct WaveSystem {
    config: WaveConfig,
    time: f32,
    waves: Vec<Wave>,
    /// Multiplier applied to every wave's amplitude and slope. `1.0` is the
    /// authored sea; `0.0` is glass. Added for the settings slider, which must
    /// change the water the ship floats on and the water that is drawn with
    /// one value — two independent knobs would drift apart immediately.
    height_scale: f32,
    derived: Vec<GerstnerDerived>,
    /// The shared spectrum this system was built from, when it is drawing the
    /// authoritative sea. `None` is the menu's local, hand-authored wave set.
    spec: Option<OceanSpec>,
    /// Common phase shift from the shared spec, in seconds. Applying it once
    /// here keeps every wave — CPU and shader — on the same clock.
    phase_offset: f32,
    /// Stage III / 6.4: the match's authoritative weather. `None` is the 6.3
    /// path (and the menu): waves stay exactly as the authored spec drew them.
    weather: Option<WeatherState>,
}

impl WaveSystem {
    pub fn new(method: WaveMethod) -> Self {
        // FFT is declared but not implemented: an empty wave list is a flat
        // sea, which is not what the setting promises. Fall back to the
        // implemented spectrum and say so.
        let method = if method == WaveMethod::FFT {
            crate::warn!("water", "FFT waves are not implemented; using Gerstner");
            WaveMethod::Gerstner
        } else {
            method
        };
        let mut waves = Vec::new();

        // Create default waves
        match method {
            WaveMethod::Simple => {
                waves.push(Wave::new(1.0, 0.5, 0.1, Vec3::new(1.0, 0.0, 0.0)));
                waves.push(Wave::new(0.8, 0.6, 0.15, Vec3::new(0.7, 0.0, 0.7)));
                waves.push(Wave::new(0.6, 0.7, 0.2, Vec3::new(0.0, 0.0, 1.0)));
            }
            WaveMethod::Gerstner => {
                // A sea is a spectrum, not four equal ripples. The old set put
                // every wave at 8-13 m with nearly the same amplitude, so the
                // surface read as one repeating chop. These follow deep-water
                // dispersion (`speed = sqrt(g * k)`) and split the energy over
                // a long swell and three shorter seas:
                //
                //   k = 0.052 -> 120 m, 8.8 s period, the dominant swell
                //   k = 0.097 ->  65 m, 6.5 s
                //   k = 0.165 ->  38 m, 4.9 s
                //   k = 0.262 ->  24 m, 3.9 s
                //
                // Directions fan out by roughly 0-75 degrees, so the crests
                // cross instead of running as parallel ridges. The shorter
                // waves are what make the sea read as water rather than as a
                // slowly breathing plane: at 24 m the 224-segment grid still
                // has nine samples per wavelength.
                //
                // The steepness values are deliberately above the old uniform
                // 0.65. Effective height is `A * steepness^2`, so this is the
                // knob that turns a gentle swell into a sea with sharp crests;
                // the per-wave horizontal displacement is capped separately in
                // `get_horizontal_displacement`, which keeps the mesh from
                // folding over.
                waves.push(
                    Wave::new(4.00, 0.0524, 0.717, Vec3::new(1.0, 0.0, 0.0)).with_steepness(0.80),
                );
                waves.push(
                    Wave::new(2.60, 0.0967, 0.974, Vec3::new(0.88, 0.0, 0.48)).with_steepness(0.84),
                );
                waves.push(
                    Wave::new(1.70, 0.1653, 1.274, Vec3::new(0.94, 0.0, -0.34))
                        .with_steepness(0.86),
                );
                waves.push(
                    Wave::new(1.05, 0.2618, 1.603, Vec3::new(0.38, 0.0, 0.925))
                        .with_steepness(0.90),
                );
            }
            _ => {}
        }

        let mut system = Self {
            config: WaveConfig {
                method,
                ..Default::default()
            },
            time: 0.0,
            waves,
            height_scale: 1.0,
            derived: Vec::new(),
            spec: None,
            phase_offset: 0.0,
            weather: None,
        };
        system.recompute_derived();
        system
    }

    /// Build the visible surface from the server's authored spectrum.
    ///
    /// The shared `amplitude` is the effective height after Gerstner
    /// steepness shaping, so the client wave carries steepness `1.0`: the
    /// silhouette and the shader normals stay exactly where they were while
    /// the phase, direction, frequency and speed all come from one spec.
    pub fn from_spec(spec: &OceanSpec) -> Self {
        Self::from_spec_with_weather(spec, None)
    }

    /// The same sea under the match's one weather roll. `None` keeps the
    /// authored spectrum byte-for-byte — a connected client with no weather
    /// packet still draws exactly the 6.3 surface.
    pub fn from_spec_with_weather(spec: &OceanSpec, weather: Option<WeatherState>) -> Self {
        let mut system = Self {
            config: WaveConfig {
                method: WaveMethod::Gerstner,
                ..Default::default()
            },
            time: 0.0,
            waves: Vec::new(),
            height_scale: 1.0,
            derived: Vec::new(),
            spec: Some(spec.clone()),
            phase_offset: spec.time_phase,
            weather: weather.map(WeatherState::sanitized),
        };
        system.rebuild_from_spec();
        system
    }

    /// Change the match weather on a live sea. The authored spectrum is kept
    /// intact; only the effective waves are rebuilt. Equal states are a no-op
    /// so a frame loop can offer the weather every frame without churning the
    /// grid or resetting the clock.
    pub fn set_weather(&mut self, weather: Option<WeatherState>) {
        let weather = weather.map(WeatherState::sanitized);
        if self.weather == weather {
            return;
        }
        self.weather = weather;
        self.rebuild_from_spec();
    }

    /// The weather this sea is drawn under.
    pub fn weather(&self) -> Option<WeatherState> {
        self.weather
    }

    /// The spectrum that actually reaches the GPU and the CPU sampler. The
    /// authored spec stays in `spec` for inspection and for re-deriving when
    /// the weather changes.
    pub fn effective_spec(&self) -> Option<OceanSpec> {
        let authored = self.spec.clone()?;
        Some(match self.weather {
            Some(weather) => weather.ocean(&authored),
            None => authored,
        })
    }

    fn rebuild_from_spec(&mut self) {
        let Some(effective) = self.effective_spec() else {
            return;
        };
        self.waves = effective
            .waves
            .iter()
            .map(|wave| {
                let frequency = if wave.wavelength.is_finite() && wave.wavelength > 0.0 {
                    std::f32::consts::TAU / wave.wavelength
                } else {
                    0.0
                };
                Wave::new(
                    wave.amplitude,
                    frequency,
                    wave.angular_frequency,
                    Vec3::new(wave.direction_x, 0.0, wave.direction_z),
                )
                .with_steepness(1.0)
            })
            .collect();
        self.phase_offset = effective.time_phase;
        self.recompute_derived();
    }

    /// The shared spectrum, when this is the authoritative sea.
    pub fn spec(&self) -> Option<&OceanSpec> {
        self.spec.as_ref()
    }

    pub fn config(&self) -> &WaveConfig {
        &self.config
    }

    pub fn config_mut(&mut self) -> &mut WaveConfig {
        &mut self.config
    }

    /// Change wave method and rebuild default waves for that method.
    /// Preserves simulation time and height scale.
    pub fn set_method(&mut self, method: WaveMethod) {
        if self.config.method == method {
            return;
        }
        let time = self.time;
        let height_scale = self.height_scale;
        let spec = self.spec.clone();
        let phase_offset = self.phase_offset;
        let weather = self.weather;
        *self = Self::new(method);
        self.time = time;
        self.spec = spec;
        self.phase_offset = phase_offset;
        // A method change must not silently drop the storm the server chose.
        self.weather = weather;
        // When a spec exists it is the authoritative sea (the weather is
        // folded into `effective_spec`), so the local table must be rebuilt
        // from it whatever the weather is; before this it was rebuilt only
        // under a storm, leaving waves and spec disagreeing on a calm sea.
        if self.spec.is_some() {
            self.rebuild_from_spec();
        }
        self.set_height_scale(height_scale);
    }

    /// The multiplier that turns the authored waves into the current sea.
    pub fn height_scale(&self) -> f32 {
        self.height_scale
    }

    /// Set the amplitude multiplier. Negative values would flip the sea
    /// upside down for no useful effect, so they clamp to flat.
    pub fn set_height_scale(&mut self, scale: f32) {
        self.height_scale = if scale.is_finite() {
            scale.clamp(0.0, 8.0)
        } else {
            0.0
        };
        self.recompute_derived();
    }

    /// Put the sea on an external clock (a connected client uses the server's
    /// simulation time). Wrapping with the shader's constant keeps CPU samples
    /// and the GPU normals from drifting apart in a long session.
    pub fn set_time(&mut self, seconds: f64) {
        self.time = ocean_time(seconds) as f32;
    }

    /// One clock door for the frame loop: a connected client stamps the
    /// server's time, an offline scene advances by the frame's dt. Returning
    /// through `set_time` on both paths prevents a second, hidden advance.
    pub fn advance_or_stamp(&mut self, delta_time: Duration, server_time: Option<f64>) {
        match server_time {
            Some(time) => self.set_time(time),
            None => self.update(delta_time),
        }
    }

    /// The effective wave clock, including the shared phase shift. This is the
    /// value the shader must receive: applying `time_phase` only on the CPU
    /// would put the visible crests somewhere else.
    pub fn time(&self) -> f32 {
        ocean_time(self.time as f64 + self.phase_offset as f64) as f32
    }

    /// One clock for every wave getter, the mesh and the shader.
    fn wave_clock(&self) -> f32 {
        self.time()
    }

    fn recompute_derived(&mut self) {
        self.derived.clear();
        self.derived.reserve(self.waves.len());
        for wave in &self.waves {
            let k = wave.frequency;
            let amplitude = wave.amplitude * wave.steepness.powi(2) * self.height_scale;
            let qa = (amplitude * GERSTNER_CHOPPINESS).min(MAX_HORIZONTAL_STEEPNESS / k.max(1e-4));
            self.derived.push(GerstnerDerived {
                dx: wave.direction.x,
                dz: wave.direction.z,
                k,
                speed: wave.speed,
                amplitude,
                qa,
            });
        }
    }

    /// The largest absolute height the current sea can reach, for colouring
    /// crests and for sanity checks. `Flat` and the still-unimplemented FFT
    /// path are zero.
    pub fn max_height(&self) -> f32 {
        let base = match self.config.method {
            WaveMethod::Flat | WaveMethod::FFT => 0.0,
            WaveMethod::Simple => self.waves.iter().map(|wave| wave.amplitude).sum(),
            WaveMethod::Gerstner => self
                .waves
                .iter()
                .map(|wave| wave.amplitude * wave.steepness.powi(2))
                .sum(),
        };
        base * self.height_scale
    }

    /// The first four waves packed for the water shader's per-fragment normal.
    ///
    /// Each entry is `(direction.x, direction.z, frequency, amplitude)` and
    /// `amplitude` already includes the method's shaping and the current
    /// [`Self::height_scale`], so evaluating
    ///
    /// ```text
    /// theta = dot(direction, position.xz) * frequency + time * speed
    /// height = amplitude * sin(theta)
    /// ```
    ///
    /// in the shader reproduces exactly what [`Self::get_height`] samples on
    /// the CPU. `speeds` is separate because four more floats do not fit in the
    /// same four vec4s. Missing waves are zeroed, and `Flat`/`FFT` return an
    /// all-zero field — a flat sea.
    ///
    /// Four is the shader's limit. The drawn ocean has four waves; a scene that
    /// adds more keeps the correct mesh silhouette but gets its normals from
    /// the first four.
    pub fn shader_waves(&self) -> ([[f32; 4]; 4], [f32; 4]) {
        let mut packed = [[0.0; 4]; 4];
        let mut speeds = [0.0; 4];

        if matches!(self.config.method, WaveMethod::Flat | WaveMethod::FFT) {
            return (packed, speeds);
        }

        for (slot, wave) in self.waves.iter().take(4).enumerate() {
            let amplitude = match self.config.method {
                WaveMethod::Gerstner => wave.amplitude * wave.steepness.powi(2),
                WaveMethod::Simple => wave.amplitude,
                WaveMethod::Flat | WaveMethod::FFT => 0.0,
            } * self.height_scale;

            packed[slot] = [
                wave.direction.x,
                wave.direction.z,
                wave.frequency,
                amplitude,
            ];
            speeds[slot] = wave.speed;
        }

        (packed, speeds)
    }

    pub fn update(&mut self, delta_time: Duration) {
        let advanced = self.time as f64 + delta_time.as_secs_f64();
        self.set_time(advanced);

        // Update waves
        for wave in &mut self.waves {
            wave.update(delta_time);
        }
    }

    /// Get wave height at a position
    pub fn get_height(&self, position: Vec3) -> f32 {
        match self.config.method {
            WaveMethod::Flat => 0.0,
            WaveMethod::Simple => self.get_simple_height(position),
            WaveMethod::Gerstner => self.get_gerstner_height(position),
            WaveMethod::FFT => self.get_fft_height(position),
        }
    }

    /// Get normal at a position
    pub fn get_normal(&self, position: Vec3) -> Vec3 {
        match self.config.method {
            WaveMethod::Flat => Vec3::Y,
            WaveMethod::Simple => self.get_simple_normal(position),
            WaveMethod::Gerstner => self.get_gerstner_normal(position),
            WaveMethod::FFT => self.get_fft_normal(position),
        }
    }

    /// Sample height, surface normal and horizontal displacement at a position
    /// in one pass.
    ///
    /// For Gerstner waves this shares the per-wave trigonometry that the three
    /// separate getters would recompute, which matters because the ocean grid
    /// samples every vertex every frame. The returned tuple is `(height,
    /// normal, horizontal_displacement)`.
    pub fn sample(&self, position: Vec3) -> (f32, Vec3, Vec2) {
        match self.config.method {
            WaveMethod::Flat => (0.0, Vec3::Y, Vec2::ZERO),
            WaveMethod::Simple => (
                self.get_simple_height(position),
                self.get_simple_normal(position),
                Vec2::ZERO,
            ),
            WaveMethod::Gerstner => self.sample_gerstner(position),
            WaveMethod::FFT => (0.0, Vec3::Y, Vec2::ZERO),
        }
    }

    fn get_simple_height(&self, position: Vec3) -> f32 {
        let mut height = 0.0;
        for wave in &self.waves {
            let dir = Vec2::new(wave.direction.x, wave.direction.z);
            let pos = Vec2::new(position.x, position.z);
            height += wave.amplitude
                * (dir.dot(pos) * wave.frequency + self.wave_clock() * wave.speed).sin()
                * self.height_scale;
        }
        height
    }

    fn get_simple_normal(&self, position: Vec3) -> Vec3 {
        // Finite-difference normal with correct Y and NaN-safe normalize
        // (flat water gives a zero gradient — normalize would yield NaN).
        let epsilon = 0.1;
        let h = self.get_simple_height(position);
        let hx = self.get_simple_height(position + Vec3::new(epsilon, 0.0, 0.0));
        let hz = self.get_simple_height(position + Vec3::new(0.0, 0.0, epsilon));

        let n = Vec3::new(-(hx - h) / epsilon, 1.0, -(hz - h) / epsilon);
        if n.length_squared() < 1e-12 || !n.is_finite() {
            Vec3::Y
        } else {
            n.normalize()
        }
    }

    fn get_gerstner_height(&self, position: Vec3) -> f32 {
        let pos = Vec2::new(position.x, position.z);
        let mut height = 0.0;
        for wave in &self.derived {
            let theta =
                (wave.dx * pos.x + wave.dz * pos.y) * wave.k + self.wave_clock() * wave.speed;
            height += wave.amplitude * theta.sin();
        }
        height
    }

    /// Horizontal displacement of the surface point whose undisplaced grid
    /// position is `position`.
    ///
    /// A height field alone describes a wavy plane. A Gerstner wave also moves
    /// water sideways: `offset = -Q * A * direction * cos(theta)`. That
    /// compression sharpens crests and broadens troughs, and it is why the
    /// mesh stores the source XZ for the fragment shader: the displaced vertex
    /// no longer maps one-to-one to the wave phase.
    pub fn get_horizontal_displacement(&self, position: Vec3) -> Vec2 {
        if !matches!(self.config.method, WaveMethod::Gerstner) {
            return Vec2::ZERO;
        }

        let pos = Vec2::new(position.x, position.z);
        let mut offset = Vec2::ZERO;
        for wave in &self.derived {
            let theta =
                (wave.dx * pos.x + wave.dz * pos.y) * wave.k + self.wave_clock() * wave.speed;
            offset.x -= wave.dx * (wave.qa * theta.cos());
            offset.y -= wave.dz * (wave.qa * theta.cos());
        }
        offset
    }

    fn get_gerstner_normal(&self, position: Vec3) -> Vec3 {
        // The normal of the *displaced* surface, not of the height field.
        // With horizontal displacement the parameter tangents are no longer
        // (1,0,0) and (0,0,1): a crest is compressed sideways, so the cross
        // product of the true tangents is the only correct normal.
        let mut tangent_x = Vec3::X;
        let mut tangent_z = Vec3::Z;
        let pos = Vec2::new(position.x, position.z);

        for wave in &self.derived {
            let theta =
                (wave.dx * pos.x + wave.dz * pos.y) * wave.k + self.wave_clock() * wave.speed;
            let (s, c) = theta.sin_cos();
            let amplitude = wave.amplitude;
            let qa = wave.qa;
            let dx = wave.dx;
            let dz = wave.dz;
            let k = wave.k;

            // dP/dx0 and dP/dz0 for
            //   P = (x0 - qa*dx*cos(theta), A*sin(theta),
            //        z0 - qa*dz*cos(theta)).
            //
            // The derivative of the displacement is POSITIVE: d/dx0 of
            // `-qa*dx*cos(theta)` is `+qa*dx^2*k*sin(theta)`, because the
            // inner derivative of `cos` is `-sin` and the outer minus
            // cancels it. The old negative sign described the opposite
            // displacement, so the normal belonged to a sea whose crests
            // spread instead of sharpening.
            tangent_x += Vec3::new(
                qa * dx * dx * k * s,
                amplitude * k * dx * c,
                qa * dx * dz * k * s,
            );
            tangent_z += Vec3::new(
                qa * dx * dz * k * s,
                amplitude * k * dz * c,
                qa * dz * dz * k * s,
            );
        }

        let normal = tangent_z.cross(tangent_x);
        // A flat sea has a zero gradient; `normalize` would answer NaN and the
        // NaN would reach the vertex buffer. This is not hypothetical — the
        // settings slider can set the scale to exactly zero.
        if normal.length_squared() < 1e-12 || !normal.is_finite() {
            Vec3::Y
        } else {
            normal.normalize()
        }
    }

    fn sample_gerstner(&self, position: Vec3) -> (f32, Vec3, Vec2) {
        let mut height = 0.0;
        let mut offset = Vec2::ZERO;
        let mut tangent_x = Vec3::X;
        let mut tangent_z = Vec3::Z;
        let pos = Vec2::new(position.x, position.z);

        for wave in &self.derived {
            let theta =
                (wave.dx * pos.x + wave.dz * pos.y) * wave.k + self.wave_clock() * wave.speed;
            let (s, c) = theta.sin_cos();
            let amplitude = wave.amplitude;
            let qa = wave.qa;
            let dx = wave.dx;
            let dz = wave.dz;
            let k = wave.k;

            height += amplitude * s;
            offset.x -= dx * (qa * c);
            offset.y -= dz * (qa * c);

            // dP/dx0 and dP/dz0 for
            //   P = (x0 - qa*dx*cos(theta), A*sin(theta),
            //        z0 - qa*dz*cos(theta)).
            //
            // Positive, as above: the derivative of `-qa*dx*cos(theta)` is
            // `+qa*dx^2*k*sin(theta)`.
            tangent_x += Vec3::new(
                qa * dx * dx * k * s,
                amplitude * k * dx * c,
                qa * dx * dz * k * s,
            );
            tangent_z += Vec3::new(
                qa * dx * dz * k * s,
                amplitude * k * dz * c,
                qa * dz * dz * k * s,
            );
        }

        let normal = tangent_z.cross(tangent_x);
        // A flat sea has a zero gradient; `normalize` would answer NaN and the
        // NaN would reach the vertex buffer. This is not hypothetical — the
        // settings slider can set the scale to exactly zero.
        let normal = if normal.length_squared() < 1e-12 || !normal.is_finite() {
            Vec3::Y
        } else {
            normal.normalize()
        };

        (height, normal, offset)
    }

    fn get_fft_height(&self, _position: Vec3) -> f32 {
        // FFT-based wave simulation would go here
        0.0
    }

    fn get_fft_normal(&self, _position: Vec3) -> Vec3 {
        // FFT-based normal calculation would go here
        Vec3::Y
    }

    pub fn add_wave(&mut self, wave: Wave) {
        self.waves.push(wave);
        self.recompute_derived();
    }

    pub fn clear_waves(&mut self) {
        self.waves.clear();
        self.recompute_derived();
    }
}

impl Default for WaveSystem {
    fn default() -> Self {
        Self::new(WaveMethod::Gerstner)
    }
}

/// Wave
#[derive(Debug, Clone)]
pub struct Wave {
    pub amplitude: f32,
    pub frequency: f32,
    pub speed: f32,
    pub direction: Vec3,
    pub steepness: f32,
}

impl Wave {
    pub fn new(amplitude: f32, frequency: f32, speed: f32, direction: Vec3) -> Self {
        // A zero (or non-finite) direction has no unit vector; `normalize`
        // would answer NaN and poison every height, normal and vertex. Zero is
        // the honest unit-or-zero answer: the wave keeps its vertical motion
        // and contributes no horizontal phase.
        Self {
            amplitude,
            frequency,
            speed,
            direction: direction.normalize_or_zero(),
            steepness: 0.65,
        }
    }

    /// Set how sharply this component compresses its crests. `1.0` is the
    /// fold-over limit for a single wave; the system caps the horizontal
    /// displacement below that even at the maximum height slider.
    pub fn with_steepness(mut self, steepness: f32) -> Self {
        self.steepness = steepness.clamp(0.0, 1.0);
        self
    }

    pub fn update(&mut self, _delta_time: Duration) {
        // Wave parameters can be updated over time if needed
    }
}

impl Default for Wave {
    fn default() -> Self {
        Self::new(1.0, 0.5, 0.1, Vec3::X)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_height_scale_multiplies_both_height_and_slope() {
        let mut waves = WaveSystem::new(WaveMethod::Gerstner);
        let point = Vec3::new(3.0, 0.0, 7.0);
        let height = waves.get_height(point);
        let max_height = waves.max_height();
        let normal = waves.get_normal(point);
        assert!(height.abs() > 1e-4, "the sample point must be on a slope");

        waves.set_height_scale(2.0);
        assert!((waves.get_height(point) - height * 2.0).abs() < 1e-5);
        assert!((waves.max_height() - max_height * 2.0).abs() < 1e-5);
        assert!(normal.is_finite() && normal.y > 0.0);
    }

    /// The normal must be the derivative of the surface that is actually
    /// displaced. Checked by finite differences over the displaced position
    /// (the height and the horizontal offset), not against a second copy of
    /// the tangent formula: a tangent with the opposite sign from the offset
    /// passes a formula-vs-formula test and fails this one.
    #[test]
    fn the_gerstner_normal_is_the_derivative_of_the_displaced_surface() {
        let mut waves = WaveSystem::new(WaveMethod::Gerstner);
        waves.update(Duration::from_secs_f32(1.0));
        let point = Vec3::new(3.0, 0.0, 7.0);
        let start = waves.time();

        let displaced = |x: f32, z: f32| {
            let mut height = 0.0;
            let mut offset = Vec2::ZERO;
            for (wave, speed) in waves
                .shader_waves()
                .0
                .iter()
                .zip(waves.shader_waves().1.iter())
            {
                let theta = (wave[0] * x + wave[1] * z) * wave[2] + start * speed;
                let k = wave[2];
                let amplitude = wave[3];
                let qa =
                    (amplitude * GERSTNER_CHOPPINESS).min(MAX_HORIZONTAL_STEEPNESS / k.max(1e-4));
                height += amplitude * theta.sin();
                // Exactly the vertex stage's displacement.
                offset.x -= wave[0] * qa * theta.cos();
                offset.y -= wave[1] * qa * theta.cos();
            }
            Vec3::new(x + offset.x, height, z + offset.y)
        };
        let epsilon = 1e-3;
        let tangent_x = (displaced(point.x + epsilon, point.z)
            - displaced(point.x - epsilon, point.z))
            / (2.0 * epsilon);
        let tangent_z = (displaced(point.x, point.z + epsilon)
            - displaced(point.x, point.z - epsilon))
            / (2.0 * epsilon);
        let finite_difference = tangent_z.cross(tangent_x).normalize();

        let normal = waves.get_normal(point);
        assert!(
            (finite_difference - normal).length() < 1e-2,
            "the normal is not the derivative of the displaced surface: \
             finite difference {finite_difference:?} != normal {normal:?}"
        );
    }

    #[test]
    fn the_horizontal_displacement_cannot_fold_the_surface() {
        let mut waves = WaveSystem::new(WaveMethod::Gerstner);
        // The steepest legal slider value: the sum of the per-wave horizontal
        // steepness must stay below one or the mesh turns inside out.
        waves.set_height_scale(8.0);
        for x in [-40.0, -7.0, 0.0, 3.0, 19.0] {
            for z in [-31.0, -2.0, 0.0, 11.0, 47.0] {
                let normal = waves.get_normal(Vec3::new(x, 0.0, z));
                assert!(normal.is_finite() && normal.y > 0.0);
            }
        }
    }

    /// A wave with no direction has no unit vector to normalize to; it must
    /// stay a finite wave, not a NaN that reaches the vertex buffer.
    #[test]
    fn a_wave_with_no_direction_stays_finite() {
        let wave = Wave::new(1.0, 0.5, 0.1, Vec3::ZERO);
        assert_eq!(wave.direction, Vec3::ZERO);
        assert!(wave.direction.is_finite());

        let mut system = WaveSystem::new(WaveMethod::Gerstner);
        system.clear_waves();
        system.add_wave(wave);
        let (height, normal, offset) = system.sample(Vec3::new(3.0, 0.0, 7.0));
        assert!(height.is_finite(), "height {height}");
        assert!(normal.is_finite(), "normal {normal}");
        assert!(offset.is_finite(), "offset {offset}");
    }

    #[test]
    fn a_zero_scale_is_flat_and_has_an_up_normal() {
        let mut waves = WaveSystem::new(WaveMethod::Gerstner);
        waves.set_height_scale(0.0);
        assert_eq!(waves.get_height(Vec3::new(1.0, 0.0, 1.0)), 0.0);
        assert_eq!(waves.get_normal(Vec3::new(1.0, 0.0, 1.0)), Vec3::Y);
        assert_eq!(waves.max_height(), 0.0);
    }

    #[test]
    fn a_non_finite_scale_becomes_flat_instead_of_poisoning_the_grid() {
        let mut waves = WaveSystem::new(WaveMethod::Simple);
        waves.set_height_scale(f32::NAN);
        assert_eq!(waves.height_scale(), 0.0);
        assert!(waves.get_height(Vec3::new(1.0, 0.0, 1.0)).is_finite());
    }

    /// Stage III / 6.3: the drawn surface is the server's surface. A hand-built
    /// local spectrum is the negative control — it must not agree with a
    /// custom shared spec that has a different phase.
    #[test]
    fn the_client_height_is_the_shared_surface_height() {
        let mut spec = OceanSpec::default();
        spec.time_phase = 1.25;
        let mut waves = WaveSystem::from_spec(&spec);
        let mut local = WaveSystem::new(WaveMethod::Gerstner);
        let point = Vec3::new(3.0, 0.0, 7.0);

        for time in [2.0_f64, 5.5, 31.25] {
            waves.set_time(time);
            local.set_time(time);
            let shared = rfs_core::ocean::surface_height(&spec, time, 3.0, 7.0);
            assert!(
                (waves.get_height(point) as f64 - shared).abs() < 2e-3,
                "client {} != shared {shared} at t={time}",
                waves.get_height(point)
            );
            assert!(
                (local.get_height(point) as f64 - shared).abs() > 1e-2,
                "a local wave table without the shared phase looked authoritative"
            );
        }
    }

    /// Stage III / 6.3: the shader gets the shared direction, k, effective
    /// amplitude and speed verbatim. Its one clock includes the shared phase.
    #[test]
    fn the_shader_waves_are_the_shared_spec() {
        let mut spec = OceanSpec::default();
        spec.time_phase = -0.5;
        spec.waves[2] = rfs_core::ocean::OceanWave::new(0.6, -0.8, 42.0, 1.5, 1.1);
        let waves = WaveSystem::from_spec(&spec);
        let (packed, speeds) = waves.shader_waves();

        assert_eq!(waves.spec(), Some(&spec));
        assert!((waves.time() - ocean_time(spec.time_phase as f64) as f32).abs() < 1e-6);
        for (slot, wave) in spec.waves.iter().enumerate() {
            assert!((packed[slot][0] - wave.direction_x).abs() < 1e-6);
            assert!((packed[slot][1] - wave.direction_z).abs() < 1e-6);
            assert!((packed[slot][2] - std::f32::consts::TAU / wave.wavelength).abs() < 1e-5);
            assert!((packed[slot][3] - wave.amplitude).abs() < 1e-6);
            assert_eq!(speeds[slot], wave.angular_frequency);
        }
        assert_ne!(
            (packed, speeds),
            WaveSystem::new(WaveMethod::Gerstner).shader_waves(),
            "the local table leaked into an authoritative sea"
        );
    }

    /// Stage III / 6.3: a connected client takes the server's clock; a menu
    /// advances locally. Both paths end at the same door, so a frame cannot
    /// contain a stamp and an extra dt step.
    #[test]
    fn the_server_stamp_replaces_the_frame_step() {
        let mut spec = OceanSpec::default();
        spec.time_phase = 0.25;
        let mut connected = WaveSystem::from_spec(&spec);
        let mut offline = WaveSystem::from_spec(&spec);

        connected.advance_or_stamp(Duration::from_secs(10), Some(2.0));
        offline.advance_or_stamp(Duration::from_secs(2), None);

        let expected = ocean_time(2.0 + spec.time_phase as f64) as f32;
        assert!((connected.time() - expected).abs() < 1e-6);
        assert!((offline.time() - expected).abs() < 1e-6);
        assert!(
            (connected.time() - ocean_time(12.0 + spec.time_phase as f64) as f32).abs() > 1e-3,
            "the frame dt was added on top of the server stamp"
        );
    }

    /// Stage III / 6.3: the CPU and shader clocks wrap at the same hour. A
    /// long-running client must not drift out of phase with its own normals.
    #[test]
    fn the_wave_clock_wraps_where_the_shader_wraps() {
        let point = Vec3::new(-11.0, 0.0, 19.0);
        let mut first = WaveSystem::from_spec(&OceanSpec::default());
        let mut later = WaveSystem::from_spec(&OceanSpec::default());
        first.set_time(1.25);
        later.set_time(rfs_core::ocean::OCEAN_TIME_WRAP + 1.25);
        assert!((later.time() - first.time()).abs() < 1e-5);
        assert!(
            (later.get_height(point) - first.get_height(point)).abs() < 1e-3,
            "the same wrapped instant drew two different surfaces"
        );
        assert!(later.time() < rfs_core::ocean::OCEAN_TIME_WRAP as f32);
    }

    /// Stage III / 6.4: the storm the server drew reshapes the visible sea —
    /// height AND phase speed — while an explicit calm roll and no weather at
    /// all must both leave the 6.3 surface untouched.
    #[test]
    fn the_weather_reaches_the_visible_spectrum() {
        use rfs_core::weather::WeatherState;

        let spec = OceanSpec::default();
        let plain = WaveSystem::from_spec(&spec);
        let calm = WaveSystem::from_spec_with_weather(&spec, Some(WeatherState::calm()));
        let storm = WaveSystem::from_spec_with_weather(
            &spec,
            Some(WeatherState {
                storm_force: 0.9,
                ..WeatherState::calm()
            }),
        );

        assert_eq!(plain.shader_waves(), calm.shader_waves());
        assert_eq!(plain.spec(), Some(&spec));
        let (plain_packed, plain_speeds) = plain.shader_waves();
        let (storm_packed, storm_speeds) = storm.shader_waves();
        for slot in 0..spec.waves.len() {
            assert!(storm_packed[slot][3] > plain_packed[slot][3]);
            assert!(storm_speeds[slot] > plain_speeds[slot]);
            assert!(
                (storm_packed[slot][2] - plain_packed[slot][2]).abs() < 1e-6,
                "weather changed the authored wavelength"
            );
        }
        assert!(storm.max_height() > plain.max_height());
    }

    /// Stage III / 6.4: the negative control. Installing weather and then
    /// removing it must return to the exact authored sea, and the frame loop's
    /// repeated offer of an unchanged state must do nothing.
    #[test]
    fn removing_weather_restores_the_authored_sea() {
        use rfs_core::weather::WeatherState;

        let spec = OceanSpec::default();
        let point = Vec3::new(11.0, 0.0, -6.0);
        let mut waves = WaveSystem::from_spec(&spec);
        waves.set_time(4.0);
        let before = waves.get_height(point);
        let before_max = waves.max_height();
        let before_shader = waves.shader_waves();

        let storm = WeatherState {
            storm_force: 0.9,
            ..WeatherState::calm()
        }
        .sanitized();
        waves.set_weather(Some(storm));
        assert_eq!(waves.weather(), Some(storm));
        assert!(
            waves.max_height() > before_max,
            "the storm did not raise the sea"
        );

        // Same state again: the frame loop offers it every tick.
        let raised = waves.get_height(point);
        let raised_shader = waves.shader_waves();
        waves.set_weather(Some(storm));
        assert_eq!(waves.get_height(point), raised);
        assert_eq!(waves.shader_waves(), raised_shader);

        waves.set_weather(None);
        assert_eq!(waves.weather(), None);
        assert_eq!(waves.spec(), Some(&spec));
        assert!((waves.get_height(point) - before).abs() < 1e-5);
        assert_eq!(waves.shader_waves(), before_shader);
    }
}
