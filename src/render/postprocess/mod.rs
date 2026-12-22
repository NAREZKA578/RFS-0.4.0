//! Post-Processing Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The effects are real fullscreen passes: FXAA, HDR tone mapping, bloom, depth
//! of field and motion blur each read their inputs, run their committed shader
//! and write the output view. A disabled effect is an honest no-op; one that is
//! enabled without the inputs it needs (depth for DoF and motion blur, camera
//! matrices for motion blur) refuses with the reason instead of pretending.
//!
//! What is deliberately not here: the multi-pass bloom mip chain (the shader's
//! fixed kernel is the whole blur today), and per-effect shader hot reload.
//!
//! Honest history (Bug №204): the effects used to be shells that "processed"
//! frames through the silent encoder stubs. They no longer imitate work.

pub mod bloom;
pub mod dof;
pub mod fxaa;
pub mod hdr;
pub mod manager;
pub mod motion_blur;

pub use bloom::BloomEffect;
pub use dof::DepthOfFieldEffect;
pub use fxaa::FXAAEffect;
pub use hdr::HDREffect;
pub use manager::PostProcessManager;
pub use motion_blur::MotionBlurEffect;

/// Whether two views name the same image.
///
/// The policy the manager's overwrite guard introduced (Bug #989): with GPU
/// backing the texture's own identity (handle + generation) decides; without
/// it (CPU-only tests) equal descriptors would conflate two unrelated
/// textures, so the wrapper's address is the only identity there is. Every
/// effect's target cache compares its stored views through this, not through
/// `TextureView`'s derived equality: a recreated view of the same texture is a
/// different object with identical fields, and the cache must notice.
pub(crate) fn same_image(a: &crate::rhi::TextureView, b: &crate::rhi::TextureView) -> bool {
    if a.texture().has_gpu_backing() && b.texture().has_gpu_backing() {
        a.texture() == b.texture()
    } else {
        std::ptr::eq(a, b)
    }
}

/// Whether two views name the same view object.
///
/// The caches key on the exact view their descriptor set and framebuffer were
/// built from, so this is stricter than [`same_image`] on purpose: derived
/// equality includes the backend view handle, which means a recreated view of
/// the same texture (new handle, identical fields) is detected while a clone of
/// the same view compares equal. On a CPU-only device there are no handles and
/// equal descriptions are the whole identity - a recreated view is
/// indistinguishable and functionally equivalent, so reuse is correct.
pub(crate) fn same_view(a: &crate::rhi::TextureView, b: &crate::rhi::TextureView) -> bool {
    a == b
}

// Re-export config types for convenience
pub use self::DepthOfFieldConfig as DofConfig;
pub use self::HDRConfig as HdrConfig;

/// Post-process configuration
#[derive(Debug, Clone)]
pub struct PostProcessConfig {
    pub bloom: bool,
    pub motion_blur: bool,
    pub depth_of_field: bool,
    pub hdr: bool,
    pub fxaa: bool,
    pub bloom_config: BloomConfig,
    pub motion_blur_config: MotionBlurConfig,
    pub dof_config: DepthOfFieldConfig,
    pub hdr_config: HDRConfig,
}

impl Default for PostProcessConfig {
    fn default() -> Self {
        Self {
            bloom: true,
            // RHI-06: approved decision — motion blur is off by default until
            // there is a real velocity buffer to feed it. A shell with no pass
            // must not advertise itself as enabled.
            motion_blur: false,
            depth_of_field: false,
            hdr: true,
            fxaa: true,
            bloom_config: BloomConfig::default(),
            motion_blur_config: MotionBlurConfig::default(),
            dof_config: DepthOfFieldConfig::default(),
            hdr_config: HDRConfig::default(),
        }
    }
}

/// Bloom configuration
#[derive(Debug, Clone)]
pub struct BloomConfig {
    pub threshold: f32,
    pub intensity: f32,
    pub blur_passes: u32,
    pub blur_radius: f32,
}

impl Default for BloomConfig {
    fn default() -> Self {
        Self {
            threshold: 0.8,
            intensity: 0.5,
            blur_passes: 4,
            blur_radius: 2.0,
        }
    }
}

/// Motion blur configuration
#[derive(Debug, Clone)]
pub struct MotionBlurConfig {
    pub intensity: f32,
    pub max_velocity: f32,
    pub sample_count: u32,
}

impl Default for MotionBlurConfig {
    fn default() -> Self {
        Self {
            intensity: 0.5,
            max_velocity: 10.0,
            sample_count: 8,
        }
    }
}

/// Depth of field configuration
#[derive(Debug, Clone)]
pub struct DepthOfFieldConfig {
    pub focus_distance: f32,
    pub focus_range: f32,
    pub blur_radius: f32,
    pub sample_count: u32,
}

impl Default for DepthOfFieldConfig {
    fn default() -> Self {
        Self {
            focus_distance: 5.0,
            focus_range: 1.0,
            blur_radius: 2.0,
            sample_count: 8,
        }
    }
}

/// HDR configuration
#[derive(Debug, Clone)]
pub struct HDRConfig {
    pub exposure: f32,
    pub gamma: f32,
    pub tone_mapping: ToneMapping,
}

impl Default for HDRConfig {
    fn default() -> Self {
        Self {
            exposure: 1.0,
            gamma: 2.2,
            tone_mapping: ToneMapping::ACES,
        }
    }
}

/// Tone mapping methods
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ToneMapping {
    Linear,
    Reinhard,
    #[default]
    ACES,
    Filmic,
}
