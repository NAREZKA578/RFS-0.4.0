//! Light Probe
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Light probes store precomputed lighting information for static objects.
//! They are used for Image-Based Lighting (IBL) and global illumination.

use glam::Vec3;
use std::sync::Arc;

/// Light probe type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LightProbeType {
    /// Spherical harmonic probe (for diffuse lighting)
    #[default]
    SphericalHarmonics,
    /// Cube map probe (for reflections)
    CubeMap,
    /// Combined probe (both SH and cube map)
    Combined,
}

/// Light probe
pub struct LightProbe {
    pub name: String,
    pub probe_type: LightProbeType,
    pub position: Vec3,
    pub range: f32,
    pub enabled: bool,
    /// Spherical harmonic coefficients (9 coefficients for 3 bands)
    pub sh_coefficients: Vec<Vec3>,
    /// Cube map for reflections
    pub cube_map: Option<Arc<crate::rhi::resource::Texture>>,
    /// Probe influence volume
    pub volume: LightProbeVolume,
}

/// The nine real spherical-harmonic basis functions up to L2, evaluated at a
/// unit direction.
///
/// Index order is the conventional L1/L2 one: `[Y00, Y1-1, Y10, Y11, Y2-2,
/// Y2-1, Y20, Y21, Y22]`. The same order is used by the bake and the lookup, so
/// the two cannot disagree.
fn sh_basis(direction: Vec3) -> [f32; 9] {
    let Vec3 { x, y, z } = direction;
    [
        0.282_095 * 1.0,
        0.488_603 * y,
        0.488_603 * z,
        0.488_603 * x,
        1.092_548 * x * y,
        1.092_548 * y * z,
        0.315_392 * (3.0 * z * z - 1.0),
        1.092_548 * x * z,
        0.546_274 * (x * x - y * y),
    ]
}

impl LightProbe {
    pub fn new(name: &str, probe_type: LightProbeType, position: Vec3) -> Self {
        Self {
            name: name.to_string(),
            probe_type,
            position,
            range: 10.0,
            enabled: true,
            sh_coefficients: vec![Vec3::ZERO; 9],
            cube_map: None,
            volume: LightProbeVolume::Sphere { radius: 5.0 },
        }
    }

    pub fn with_range(mut self, range: f32) -> Self {
        self.range = range;
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_volume(mut self, volume: LightProbeVolume) -> Self {
        self.volume = volume;
        self
    }

    /// Bake lighting into the probe from an environment sampler.
    ///
    /// Bug #129: this used to be an empty function, so every probe stayed at
    /// zero and [`Self::get_light`] answered a constant instead of reading
    /// anything. The sampler is the environment radiance arriving from a
    /// direction (the sky, a captured cube map, a test's analytic function); it
    /// is projected onto the nine L1/L2 SH coefficients with a deterministic
    /// Fibonacci sphere, so the same sampler always bakes the same coefficients.
    pub fn bake(&mut self, environment: impl Fn(Vec3) -> Vec3) {
        // The Fibonacci sphere: an even, deterministic set of directions with
        // no clustering at the poles (a naive latitude/longitude loop would
        // over-weight them).
        const SAMPLES: usize = 256;
        let golden_angle = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
        let mut coefficients = [Vec3::ZERO; 9];
        for i in 0..SAMPLES {
            let z = 1.0 - 2.0 * (i as f32 + 0.5) / SAMPLES as f32;
            let radius = (1.0 - z * z).max(0.0).sqrt();
            let phi = i as f32 * golden_angle;
            let direction = Vec3::new(radius * phi.cos(), z, radius * phi.sin());
            let radiance = environment(direction);
            let basis = sh_basis(direction);
            for (coefficient, value) in coefficients.iter_mut().zip(basis.iter()) {
                *coefficient += radiance * *value;
            }
        }
        // dOmega of each sample is 4*pi/SAMPLES.
        let weight = 4.0 * std::f32::consts::PI / SAMPLES as f32;
        for coefficient in &mut coefficients {
            *coefficient *= weight;
        }
        self.sh_coefficients = coefficients.to_vec();
    }

    /// Get lighting at a position.
    ///
    /// Bug #129: this used to return `Vec3::ONE` unconditionally, which made
    /// every probe a white light source. It now evaluates the baked SH
    /// coefficients with the Lambert convolution (so a probe baked from a
    /// uniform environment returns exactly that environment), respects
    /// `enabled` and the probe's volume, and clamps the result to non-negative.
    pub fn get_light(&self, position: Vec3, normal: Vec3) -> Vec3 {
        if !self.enabled || !self.contains(position) {
            return Vec3::ZERO;
        }
        // A cube-map probe holds reflection radiance, not diffuse
        // irradiance: the SH path below cannot sample it, so it contributes
        // nothing rather than pretending its (unbaked) coefficients are light.
        // `Combined` carries both and does light.
        if self.probe_type == LightProbeType::CubeMap {
            return Vec3::ZERO;
        }
        let normal = if normal.is_finite() && normal.length_squared() > 1e-12 {
            normal.normalize()
        } else {
            Vec3::Y
        };
        let basis = sh_basis(normal);
        // Per-band Lambert convolution factors for the radiance SH: A0 = pi,
        // A1 = 2pi/3, A2 = pi/4. Dividing by pi turns irradiance into the
        // diffuse albedo-weighted colour, so a constant environment L comes
        // back as L rather than pi*L.
        const BAND: [f32; 3] = [
            std::f32::consts::PI,
            2.0 * std::f32::consts::PI / 3.0,
            std::f32::consts::PI / 4.0,
        ];
        let mut color = Vec3::ZERO;
        for (index, (coefficient, value)) in
            self.sh_coefficients.iter().zip(basis.iter()).enumerate()
        {
            let band = if index == 0 {
                0
            } else if index < 4 {
                1
            } else {
                2
            };
            color += *coefficient * *value * BAND[band];
        }
        (color / std::f32::consts::PI).max(Vec3::ZERO)
    }

    /// Check if position is inside the probe's influence: its volume, and no
    /// farther than `range` from the probe.
    pub fn contains(&self, position: Vec3) -> bool {
        if !position.is_finite() {
            return false;
        }
        let offset = position - self.position;
        // `range` used to be stored and never read. It is the influence
        // distance; a non-positive or non-finite range imposes no extra limit
        // (the volume alone decides).
        if self.range.is_finite() && self.range > 0.0 && offset.length() > self.range {
            return false;
        }
        match self.volume {
            LightProbeVolume::Sphere { radius } => offset.length() <= radius,
            LightProbeVolume::Box { min, max } => {
                position.x >= min.x
                    && position.x <= max.x
                    && position.y >= min.y
                    && position.y <= max.y
                    && position.z >= min.z
                    && position.z <= max.z
            }
        }
    }
}

impl Default for LightProbe {
    fn default() -> Self {
        Self::new("default", LightProbeType::SphericalHarmonics, Vec3::ZERO)
    }
}

/// Light probe volume type
#[derive(Debug, Clone, Copy)]
pub enum LightProbeVolume {
    /// Spherical volume
    Sphere { radius: f32 },
    /// Box volume
    Box { min: Vec3, max: Vec3 },
}

impl Default for LightProbeVolume {
    fn default() -> Self {
        Self::Sphere { radius: 5.0 }
    }
}

/// Light probe configuration
#[derive(Debug, Clone)]
pub struct LightProbeConfig {
    pub max_probes: usize,
    pub probe_type: LightProbeType,
    pub bake_resolution: u32,
    pub update_frequency: LightProbeUpdateFrequency,
}

impl Default for LightProbeConfig {
    fn default() -> Self {
        Self {
            max_probes: 64,
            probe_type: LightProbeType::SphericalHarmonics,
            bake_resolution: 128,
            update_frequency: LightProbeUpdateFrequency::OnDemand,
        }
    }
}

/// Light probe update frequency
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LightProbeUpdateFrequency {
    /// Update every frame
    EveryFrame,
    /// Update when static objects change
    OnStaticChange,
    /// Update on demand
    #[default]
    OnDemand,
    /// Never update (baked at level load)
    Never,
}

/// Bug №183: an upper bound on the probe count. The grid allocates
/// `grid_size.x * y * z` probes, so a large or nonsensical grid is an
/// allocation bomb rather than an error.
pub const MAX_PROBE_COUNT: usize = 1 << 20;

/// Bug №183: the probe count for `grid_size`, or `None` when the three axes
/// do not fit in a `usize` at all. The axes are finite and at least 1 by the
/// callers' checks; the multiply is checked so release builds (where the
/// product would silently wrap) reject an absurd grid instead of allocating
/// it.
fn probe_count(grid_size: Vec3) -> Option<usize> {
    (grid_size.x as usize)
        .checked_mul(grid_size.y as usize)?
        .checked_mul(grid_size.z as usize)
}

/// Light probe grid (for large environments)
pub struct LightProbeGrid {
    pub config: LightProbeConfig,
    pub probes: Vec<LightProbe>,
    pub grid_size: Vec3,
    pub cell_size: Vec3,
}

impl LightProbeGrid {
    /// Bug №183: `grid_size` with a zero or negative component made the
    /// constructor's `0..grid_size.x as usize` loop either empty or enormous,
    /// and `cell_size` with a zero component made `get_probe` divide by zero
    /// on every call. Both are now rejected at construction, where the mistake
    /// is still attributable, instead of surfacing as a panic or a silent
    /// empty grid much later.
    pub fn try_new(config: LightProbeConfig, grid_size: Vec3, cell_size: Vec3) -> Option<Self> {
        if !(grid_size.x.is_finite()
            && grid_size.y.is_finite()
            && grid_size.z.is_finite()
            && grid_size.x >= 1.0
            && grid_size.y >= 1.0
            && grid_size.z >= 1.0)
        {
            return None;
        }
        if !(cell_size.x.is_finite()
            && cell_size.y.is_finite()
            && cell_size.z.is_finite()
            && cell_size.x > 0.0
            && cell_size.y > 0.0
            && cell_size.z > 0.0)
        {
            return None;
        }
        // Bug №183: the probe count is a product of three usizes. With
        // overflow checks off (release), a wrapping product can land below
        // `MAX_PROBE_COUNT` and let an absurd grid through to an allocation
        // bomb. Compute it checked instead of trusting the wrapped value.
        // `max_probes` is the caller's own budget on top of the hard cap; it
        // was declared and never consulted, so a config asking for 4 probes
        // still allocated 1000.
        let budget = config.max_probes.clamp(1, MAX_PROBE_COUNT);
        if probe_count(grid_size).is_none_or(|total| total > MAX_PROBE_COUNT || total > budget) {
            return None;
        }
        Some(Self::new_unchecked(config, grid_size, cell_size))
    }

    fn new_unchecked(config: LightProbeConfig, grid_size: Vec3, cell_size: Vec3) -> Self {
        let mut probes = Vec::new();

        // Create probes for each cell
        for x in 0..grid_size.x as usize {
            for y in 0..grid_size.y as usize {
                for z in 0..grid_size.z as usize {
                    let position = Vec3::new(
                        x as f32 * cell_size.x,
                        y as f32 * cell_size.y,
                        z as f32 * cell_size.z,
                    );
                    let name = format!("probe_{}_{}_{}", x, y, z);
                    probes.push(LightProbe::new(&name, config.probe_type, position));
                }
            }
        }

        Self {
            config,
            probes,
            grid_size,
            cell_size,
        }
    }

    pub fn new(config: LightProbeConfig, grid_size: Vec3, cell_size: Vec3) -> Self {
        let sanitize = |v: Vec3, min: f32| {
            Vec3::new(
                if v.x.is_finite() { v.x.max(min) } else { min },
                if v.y.is_finite() { v.y.max(min) } else { min },
                if v.z.is_finite() { v.z.max(min) } else { min },
            )
        };
        let mut gs = sanitize(grid_size, 1.0);
        let cs = sanitize(cell_size, 0.001);
        // The caller's budget, never below one cell: same checked product as
        // `try_new`, and `max_probes` is enforced rather than ignored.
        let budget = config.max_probes.clamp(1, MAX_PROBE_COUNT);
        // Bug №183: wrapping here let a huge grid skip the `while` and hang
        // `new_unchecked`.
        while probe_count(gs).is_none_or(|total| total > budget) {
            if gs == Vec3::ONE {
                break;
            }
            gs = (gs * 0.5).max(Vec3::ONE);
        }
        Self::new_unchecked(config, gs, cs)
    }

    /// Get the probe at a position.
    ///
    /// Bug №183: the cell index used to be `(position.x / cell_size.x).floor()
    /// as usize`. A negative coordinate makes `floor()` negative, and `as usize`
    /// on a negative float wraps to an enormous index (saturating in Rust, so
    /// `usize::MAX`), so the lookup silently returned `None` for the entire
    /// negative half-space. The `x/y/z` values were also never clamped to
    /// `grid_size`, so a position past the last cell produced an index that
    /// happened to alias a different cell or, after the wrap, a wildly out of
    /// range one.
    ///
    /// The cell is now derived with explicit bounds, and an out-of-grid
    /// position returns `None` instead of aliasing.
    pub fn get_probe(&self, position: Vec3) -> Option<&LightProbe> {
        // A non-finite position has no cell.
        if !position.x.is_finite() || !position.y.is_finite() || !position.z.is_finite() {
            return None;
        }
        if !(self.cell_size.x > 0.0 && self.cell_size.y > 0.0 && self.cell_size.z > 0.0) {
            return None;
        }

        let coord = |value: f32, cell: f32, size: f32| -> Option<usize> {
            // Negative positions are outside the grid: the grid starts at the
            // origin and only spans +x/+y/+z.
            if value < 0.0 {
                return None;
            }
            let cell_index = (value / cell).floor();
            if cell_index < 0.0 {
                return None;
            }
            let index = cell_index as usize;
            if index >= size as usize {
                return None;
            }
            Some(index)
        };

        let x = coord(position.x, self.cell_size.x, self.grid_size.x)?;
        let y = coord(position.y, self.cell_size.y, self.grid_size.y)?;
        let z = coord(position.z, self.cell_size.z, self.grid_size.z)?;

        // The storage order is the one `new_unchecked` fills: x outer, then y,
        // then z. The old formula was z-major and returned another cell's probe.
        let (gy, gz) = (self.grid_size.y as usize, self.grid_size.z as usize);
        let index = x * (gy * gz) + y * gz + z;
        self.probes.get(index)
    }

    /// Bake all probes from one environment sampler.
    pub fn bake_all(&mut self, environment: impl Fn(Vec3) -> Vec3 + Copy) {
        for probe in &mut self.probes {
            probe.bake(environment);
        }
    }
}

#[cfg(test)]
mod lookup_tests {
    use super::*;

    /// The lookup must use the order the grid is stored in (x outer, then y,
    /// then z); the old z-major formula returned another cell's probe.
    #[test]
    fn the_probe_lookup_matches_the_storage_order() {
        let grid = LightProbeGrid::new(
            LightProbeConfig::default(),
            Vec3::new(2.0, 2.0, 2.0),
            Vec3::ONE,
        );
        // The centre of a cell, so the floor is unambiguous.
        let centre = |x: f32, y: f32, z: f32| Vec3::new(x + 0.5, y + 0.5, z + 0.5);

        let probe = grid
            .get_probe(centre(0.0, 0.0, 1.0))
            .expect("the z=1 cell exists");
        assert_eq!(
            probe.position,
            Vec3::new(0.0, 0.0, 1.0),
            "cell (0,0,1) must map to the probe stored at (0,0,1)"
        );
        let probe = grid
            .get_probe(centre(1.0, 1.0, 0.0))
            .expect("the (1,1,0) cell exists");
        assert_eq!(probe.position, Vec3::new(1.0, 1.0, 0.0));
    }

    /// Bug #129: `get_light` used to return `Vec3::ONE` no matter what was
    /// baked. A probe baked from a uniform environment must return exactly
    /// that environment - this is the round trip bake -> evaluate -> same
    /// colour, and it fails on the old constant answer for any colour that is
    /// not white.
    #[test]
    fn a_uniform_environment_bakes_to_its_own_colour() {
        let mut probe = LightProbe::new("p", LightProbeType::SphericalHarmonics, Vec3::ZERO);
        let environment = Vec3::new(0.2, 0.4, 0.6);
        probe.bake(|_| environment);
        for normal in [Vec3::Y, Vec3::X, Vec3::NEG_Z, Vec3::new(0.3, -0.8, 0.5)] {
            let light = probe.get_light(Vec3::ZERO, normal);
            assert!(
                (light - environment).length() < 2e-3,
                "uniform environment {environment:?} came back as {light:?} for normal {normal:?}"
            );
        }
    }

    /// Bug #129: the bake has to carry direction, not only brightness. A
    /// hemisphere-lit environment must light the normal that faces it more
    /// than the opposite one.
    #[test]
    fn a_directional_environment_reaches_the_facing_normal() {
        let mut probe = LightProbe::new("p", LightProbeType::SphericalHarmonics, Vec3::ZERO);
        probe.bake(|direction| {
            if direction.y > 0.0 {
                Vec3::X
            } else {
                Vec3::ZERO
            }
        });
        let up = probe.get_light(Vec3::ZERO, Vec3::Y).x;
        let down = probe.get_light(Vec3::ZERO, Vec3::NEG_Y).x;
        assert!(
            up > down,
            "up {up} must beat down {down} under a sky lit from above"
        );
        assert!(up > 0.0);
    }

    /// `max_probes` was a dead knob: the grid allocated its full product
    /// regardless. It is now a budget: `try_new` refuses a grid over it and
    /// `new` shrinks one.
    #[test]
    fn the_probe_budget_is_enforced() {
        let config = LightProbeConfig {
            max_probes: 4,
            ..Default::default()
        };
        assert!(
            LightProbeGrid::try_new(config.clone(), Vec3::new(3.0, 2.0, 2.0), Vec3::ONE).is_none(),
            "12 probes over a budget of 4 must be refused"
        );
        let grid = LightProbeGrid::new(config, Vec3::new(3.0, 2.0, 2.0), Vec3::ONE);
        assert!(
            grid.probes.len() <= 4,
            "the grid must shrink to the budget, got {}",
            grid.probes.len()
        );
    }

    /// `range` used to be stored and never read, and a cube-map probe used
    /// the diffuse SH path as if it held irradiance.
    #[test]
    fn range_and_probe_type_limit_the_lookup() {
        let mut probe = LightProbe::new("p", LightProbeType::SphericalHarmonics, Vec3::ZERO);
        probe.bake(|_| Vec3::ONE);
        // The volume alone would cover 4 m; the range cuts it at 2 m.
        probe = probe
            .with_range(2.0)
            .with_volume(LightProbeVolume::Sphere { radius: 4.0 });
        assert!(probe.contains(Vec3::new(1.0, 0.0, 0.0)));
        assert!(!probe.contains(Vec3::new(3.0, 0.0, 0.0)));

        let mut cube = LightProbe::new("cube", LightProbeType::CubeMap, Vec3::ZERO);
        cube.bake(|_| Vec3::ONE);
        assert_eq!(
            cube.get_light(Vec3::ZERO, Vec3::Y),
            Vec3::ZERO,
            "a cube-map probe has no diffuse irradiance path"
        );
        let combined = LightProbe::new("both", LightProbeType::Combined, Vec3::ZERO);
        assert!(combined.contains(Vec3::ZERO));
    }

    /// Bug #129: the volume and the enabled flag are part of the lookup. A
    /// probe that does not cover the position - or is switched off - must
    /// contribute nothing instead of a constant light.
    #[test]
    fn an_out_of_volume_or_disabled_probe_contributes_nothing() {
        let mut probe = LightProbe::new("p", LightProbeType::SphericalHarmonics, Vec3::ZERO);
        probe.bake(|_| Vec3::ONE);
        assert_eq!(
            probe.get_light(Vec3::new(100.0, 0.0, 0.0), Vec3::Y),
            Vec3::ZERO
        );
        probe.enabled = false;
        assert_eq!(probe.get_light(Vec3::ZERO, Vec3::Y), Vec3::ZERO);
    }
}
