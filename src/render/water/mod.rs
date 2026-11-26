//! Water Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

pub mod interaction;
pub mod ocean;
pub mod surface;
pub mod waves;

pub use interaction::WaterInteraction;
pub use ocean::{
    Ocean, OceanMesh, OCEAN_CREST_COLOR, OCEAN_DEEP_COLOR, OCEAN_LEVEL, OCEAN_SEGMENTS, OCEAN_SIZE,
};
pub use surface::WaterSurface;
pub use waves::{WaveConfig, WaveMethod, WaveSystem};

/// Reflection quality tier for the water pass.
///
/// Kept as a single shared enum so render/water config and render/passes/water
/// do not maintain parallel type systems (#122).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflectionQuality {
    /// No reflections.
    None,
    /// Low quality (512x512).
    Low,
    /// Medium quality (1024x1024).
    Medium,
    /// High quality (2048x2048).
    High,
    /// Ultra quality (4096x4096 or ray traced).
    Ultra,
}

impl ReflectionQuality {
    /// The size of the reflection image, or zero when there is none.
    pub fn resolution(self) -> u32 {
        match self {
            ReflectionQuality::None => 0,
            ReflectionQuality::Low => 512,
            ReflectionQuality::Medium => 1024,
            ReflectionQuality::High => 2048,
            ReflectionQuality::Ultra => 4096,
        }
    }
}

/// Water configuration
#[derive(Debug, Clone)]
pub struct WaterConfig {
    pub wave_method: WaveMethod,
    /// Overall water quality preset tier (#808). Wired through settings/pass conversion
    /// so preset selection is not ignored.
    pub quality: crate::render::core::settings::WaterQuality,
    pub wave_scale: f32,
    pub wave_speed: f32,
    pub wave_height: f32,
    pub color: [f32; 4],
    pub deep_color: [f32; 4],
    pub shallow_color: [f32; 4],
    pub depth: f32,
    pub clarity: f32,
    pub tessellation_factor: f32,
    pub reflection_enabled: bool,
    pub refraction_enabled: bool,
    pub foam_enabled: bool,
    pub foam_threshold: f32,
    pub foam_intensity: f32,
    pub fresnel_factor: f32,
    pub fresnel_bias: f32,
    pub fresnel_power: f32,
}

impl Default for WaterConfig {
    fn default() -> Self {
        Self {
            wave_method: WaveMethod::Gerstner,
            quality: crate::render::core::settings::WaterQuality::Medium,
            wave_scale: 0.1,
            wave_speed: 0.5,
            wave_height: 0.2,
            color: [0.0, 0.1, 0.3, 0.7],
            deep_color: [0.0, 0.05, 0.2, 0.7],
            shallow_color: [0.0, 0.2, 0.4, 0.6],
            depth: 100.0,
            clarity: 0.7,
            tessellation_factor: 8.0,
            reflection_enabled: true,
            refraction_enabled: true,
            foam_enabled: true,
            foam_threshold: 1.0,
            foam_intensity: 0.5,
            fresnel_factor: 0.02,
            fresnel_bias: 0.1,
            fresnel_power: 5.0,
        }
    }
}

impl WaterConfig {
    /// Reflection quality derived from the canonical water config.
    ///
    /// This keeps a single config type (#122): pass code queries reflection
    /// quality, while settings/presets control `quality` and `reflection_enabled`.
    pub fn reflection_quality(&self) -> ReflectionQuality {
        if !self.reflection_enabled {
            return ReflectionQuality::None;
        }
        match self.quality {
            crate::render::core::settings::WaterQuality::Low => ReflectionQuality::Low,
            crate::render::core::settings::WaterQuality::Medium => ReflectionQuality::Medium,
            crate::render::core::settings::WaterQuality::High => ReflectionQuality::High,
            crate::render::core::settings::WaterQuality::Ultra => ReflectionQuality::Ultra,
        }
    }

    /// Set reflection quality on the canonical config.
    ///
    /// `None` disables reflections; other tiers enable reflections and set the
    /// corresponding water quality preset.
    pub fn set_reflection_quality(&mut self, quality: ReflectionQuality) {
        match quality {
            ReflectionQuality::None => {
                self.reflection_enabled = false;
                self.quality = crate::render::core::settings::WaterQuality::Low;
            }
            ReflectionQuality::Low => {
                self.reflection_enabled = true;
                self.quality = crate::render::core::settings::WaterQuality::Low;
            }
            ReflectionQuality::Medium => {
                self.reflection_enabled = true;
                self.quality = crate::render::core::settings::WaterQuality::Medium;
            }
            ReflectionQuality::High => {
                self.reflection_enabled = true;
                self.quality = crate::render::core::settings::WaterQuality::High;
            }
            ReflectionQuality::Ultra => {
                self.reflection_enabled = true;
                self.quality = crate::render::core::settings::WaterQuality::Ultra;
            }
        }
    }
}

impl From<crate::render::core::settings::WaterSettings> for WaterConfig {
    fn from(value: crate::render::core::settings::WaterSettings) -> Self {
        let mut cfg = Self::default();
        cfg.quality = value.quality;
        cfg.wave_method = value.wave_method.into();
        cfg.reflection_enabled = value.reflections;
        cfg.refraction_enabled = value.refractions;
        cfg.foam_enabled = value.foam;
        cfg.tessellation_factor = if value.tessellation {
            cfg.tessellation_factor
        } else {
            1.0
        };
        cfg
    }
}

/// Water renderer
pub struct WaterRenderer {
    pub config: WaterConfig,
    pub surface: WaterSurface,
    pub waves: WaveSystem,
    pub interaction: WaterInteraction,
}

impl WaterRenderer {
    pub fn new(config: WaterConfig) -> Self {
        let wave_method = config.wave_method;
        Self {
            config,
            surface: WaterSurface::new(),
            waves: WaveSystem::new(wave_method),
            interaction: WaterInteraction::new(),
        }
    }

    pub fn update(&mut self, delta_time: std::time::Duration) {
        self.waves.update(delta_time);
    }

    pub fn render(&self) {
        // Render water
        // This would be called by the water render pass
    }
}

impl Default for WaterRenderer {
    fn default() -> Self {
        Self::new(WaterConfig::default())
    }
}
