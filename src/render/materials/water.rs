//! Water Material
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Specialized material for rendering water with:
//! - Wave animation
//! - Reflections
//! - Refractions
//! - Foam
//! - Depth-based color changes

use super::material::{BlendMode, CullMode, Material, MaterialType};
use crate::render::textures::Texture;
use std::sync::Arc;

/// Water material
#[derive(Debug, Clone)]
pub struct WaterMaterial {
    /// Base material
    pub base: Material,
    /// Water color (RGB) and opacity (A)
    pub color: [f32; 4],
    /// Deep water color
    pub deep_color: [f32; 4],
    /// Shallow water color
    pub shallow_color: [f32; 4],
    /// Water depth (for color blending)
    pub depth: f32,
    /// Water clarity (0.0 = opaque, 1.0 = clear)
    pub clarity: f32,
    /// Wave speed
    pub wave_speed: f32,
    /// Wave scale
    pub wave_scale: f32,
    /// Wave height
    pub wave_height: f32,
    /// Normal map for waves
    pub normal_map: Option<Arc<Texture>>,
    /// Foam texture
    pub foam_texture: Option<Arc<Texture>>,
    /// Reflection texture
    pub reflection_texture: Option<Arc<Texture>>,
    /// Refraction texture
    pub refraction_texture: Option<Arc<Texture>>,
    /// Foam threshold (depth at which foam appears)
    pub foam_threshold: f32,
    /// Foam intensity
    pub foam_intensity: f32,
    /// Fresnel factor (controls edge reflection intensity)
    pub fresnel_factor: f32,
    /// Fresnel bias
    pub fresnel_bias: f32,
    /// Fresnel power
    pub fresnel_power: f32,
    /// The radius of the wake collar the water shader draws around the hull's
    /// waterline point (`focus_position`). The showcase hull is a 3 m model,
    /// so its collar is 2.6 m; a hull drawn at server scale (a ~100 m
    /// frigate) needs a collar measured in metres of beam, set by whoever
    /// knows the hull it is drawing. `0` is treated as the showcase default
    /// by the geometry pass.
    pub wake_radius: f32,
}

impl WaterMaterial {
    /// Create a new water material
    pub fn new(name: &str) -> Self {
        let mut base = Material::new(name, MaterialType::Water);
        base.blend_mode = BlendMode::Alpha;
        base.cull_mode = CullMode::Back;
        base.depth_test = true;
        base.depth_write = false; // Water doesn't write to depth buffer

        Self {
            base,
            color: [0.0, 0.1, 0.3, 0.7],
            deep_color: [0.0, 0.05, 0.2, 0.7],
            shallow_color: [0.0, 0.2, 0.4, 0.7],
            depth: 100.0,
            clarity: 0.7,
            wave_speed: 0.5,
            wave_scale: 0.1,
            wave_height: 0.2,
            normal_map: None,
            foam_texture: None,
            reflection_texture: None,
            refraction_texture: None,
            foam_threshold: 1.0,
            foam_intensity: 0.5,
            fresnel_factor: 0.02,
            fresnel_bias: 0.1,
            fresnel_power: 5.0,
            wake_radius: 0.0,
        }
    }

    /// Set the wake collar's radius in world metres (see the field's doc).
    pub fn set_wake_radius(&mut self, radius: f32) {
        self.wake_radius = radius.max(0.0);
    }

    /// Set water color
    pub fn set_color(&mut self, color: [f32; 4]) {
        self.color = color;
        self.base.set_color("water_color", color);
    }

    /// Set deep water color
    pub fn set_deep_color(&mut self, color: [f32; 4]) {
        self.deep_color = color;
        self.base.set_color("deep_color", color);
    }

    /// Set shallow water color
    pub fn set_shallow_color(&mut self, color: [f32; 4]) {
        self.shallow_color = color;
        self.base.set_color("shallow_color", color);
    }

    /// Set depth
    pub fn set_depth(&mut self, depth: f32) {
        self.depth = depth;
        self.base.set_float("water_depth", depth);
    }

    /// Set clarity
    pub fn set_clarity(&mut self, clarity: f32) {
        self.clarity = clarity.clamp(0.0, 1.0);
        // Bug №117: the raw argument went into the uniform while the struct
        // kept the clamped one — the shader saw a clarity the struct never
        // agreed to. Send the same value that is stored.
        self.base.set_float("water_clarity", self.clarity);
    }

    /// Set wave speed
    pub fn set_wave_speed(&mut self, speed: f32) {
        self.wave_speed = speed;
        self.base.set_float("wave_speed", speed);
    }

    /// Set wave scale
    pub fn set_wave_scale(&mut self, scale: f32) {
        self.wave_scale = scale;
        self.base.set_float("wave_scale", scale);
    }

    /// Set wave height
    pub fn set_wave_height(&mut self, height: f32) {
        self.wave_height = height;
        self.base.set_float("wave_height", height);
    }

    /// Set normal map
    pub fn set_normal_map(&mut self, texture: Arc<Texture>) {
        self.normal_map = Some(texture.clone());
        self.base.set_texture("normal_map", texture);
    }

    /// Set foam texture
    pub fn set_foam_texture(&mut self, texture: Arc<Texture>) {
        self.foam_texture = Some(texture.clone());
        self.base.set_texture("foam_texture", texture);
    }

    /// Set reflection texture
    pub fn set_reflection_texture(&mut self, texture: Arc<Texture>) {
        self.reflection_texture = Some(texture.clone());
        self.base.set_texture("reflection_texture", texture);
    }

    /// Set refraction texture
    pub fn set_refraction_texture(&mut self, texture: Arc<Texture>) {
        self.refraction_texture = Some(texture.clone());
        self.base.set_texture("refraction_texture", texture);
    }

    /// Set foam threshold
    pub fn set_foam_threshold(&mut self, threshold: f32) {
        self.foam_threshold = threshold;
        self.base.set_float("foam_threshold", threshold);
    }

    /// Set foam intensity
    pub fn set_foam_intensity(&mut self, intensity: f32) {
        self.foam_intensity = intensity.clamp(0.0, 1.0);
        // Same class as bug №117: the uniform must carry the clamped value,
        // not the raw one, so shader and struct agree.
        self.base.set_float("foam_intensity", self.foam_intensity);
    }

    /// Set fresnel parameters
    pub fn set_fresnel(&mut self, factor: f32, bias: f32, power: f32) {
        self.fresnel_factor = factor;
        self.fresnel_bias = bias;
        self.fresnel_power = power;
        self.base
            .set_vector("fresnel_params", [factor, bias, power, 0.0]);
    }

    /// Create pipeline.
    ///
    /// Bug №314: a pipeline cannot be created without the pass it must be
    /// compatible with, so the pass and layouts are threaded through rather
    /// than invented here.
    pub fn create_pipeline(
        &mut self,
        device: &crate::rhi::Device,
        render_pass: &crate::rhi::command::pass::render::RenderPass,
        set_layouts: &[&crate::rhi::descriptor::DescriptorSetLayout],
    ) {
        self.base.create_pipeline(device, render_pass, set_layouts);
    }
}

impl Default for WaterMaterial {
    fn default() -> Self {
        Self::new("water_default")
    }
}

/// Water Material builder
pub struct WaterMaterialBuilder {
    material: WaterMaterial,
}

impl WaterMaterialBuilder {
    pub fn new(name: &str) -> Self {
        Self {
            material: WaterMaterial::new(name),
        }
    }

    pub fn color(mut self, color: [f32; 4]) -> Self {
        self.material.set_color(color);
        self
    }

    pub fn deep_color(mut self, color: [f32; 4]) -> Self {
        self.material.set_deep_color(color);
        self
    }

    pub fn shallow_color(mut self, color: [f32; 4]) -> Self {
        self.material.set_shallow_color(color);
        self
    }

    pub fn depth(mut self, depth: f32) -> Self {
        self.material.set_depth(depth);
        self
    }

    pub fn clarity(mut self, clarity: f32) -> Self {
        self.material.set_clarity(clarity);
        self
    }

    pub fn wave_speed(mut self, speed: f32) -> Self {
        self.material.set_wave_speed(speed);
        self
    }

    pub fn wave_scale(mut self, scale: f32) -> Self {
        self.material.set_wave_scale(scale);
        self
    }

    pub fn wave_height(mut self, height: f32) -> Self {
        self.material.set_wave_height(height);
        self
    }

    pub fn normal_map(mut self, texture: Arc<Texture>) -> Self {
        self.material.set_normal_map(texture);
        self
    }

    pub fn foam_texture(mut self, texture: Arc<Texture>) -> Self {
        self.material.set_foam_texture(texture);
        self
    }

    pub fn reflection_texture(mut self, texture: Arc<Texture>) -> Self {
        self.material.set_reflection_texture(texture);
        self
    }

    pub fn refraction_texture(mut self, texture: Arc<Texture>) -> Self {
        self.material.set_refraction_texture(texture);
        self
    }

    pub fn foam_threshold(mut self, threshold: f32) -> Self {
        self.material.set_foam_threshold(threshold);
        self
    }

    pub fn foam_intensity(mut self, intensity: f32) -> Self {
        self.material.set_foam_intensity(intensity);
        self
    }

    pub fn fresnel(mut self, factor: f32, bias: f32, power: f32) -> Self {
        self.material.set_fresnel(factor, bias, power);
        self
    }

    pub fn build(self) -> WaterMaterial {
        self.material
    }
}

/// Common water material presets
impl WaterMaterial {
    /// Create ocean water material
    pub fn ocean(name: &str) -> Self {
        let mut material = Self::new(name);
        // Linear values: the surface is lit by the water shader, which mixes
        // these with Fresnel sky reflection, sun glitter and crest foam.
        material.set_color([0.008, 0.05, 0.10, 1.0]);
        material.set_deep_color([0.005, 0.034, 0.086, 1.0]);
        material.set_shallow_color([0.016, 0.118, 0.166, 1.0]);
        material.set_depth(1000.0);
        material.set_clarity(0.8);
        material.set_wave_speed(0.3);
        material.set_wave_scale(0.05);
        material.set_wave_height(0.5);
        material.set_foam_intensity(0.90);
        material.set_fresnel(0.02, 0.02, 5.0);
        material
    }

    /// Create lake water material
    pub fn lake(name: &str) -> Self {
        let mut material = Self::new(name);
        material.set_color([0.0, 0.2, 0.3, 0.7]);
        material.set_deep_color([0.0, 0.1, 0.2, 0.7]);
        material.set_shallow_color([0.1, 0.3, 0.4, 0.6]);
        material.set_depth(50.0);
        material.set_clarity(0.9);
        material.set_wave_speed(0.2);
        material.set_wave_scale(0.1);
        material.set_wave_height(0.1);
        material
    }

    /// Create river water material
    pub fn river(name: &str) -> Self {
        let mut material = Self::new(name);
        material.set_color([0.1, 0.3, 0.4, 0.6]);
        material.set_deep_color([0.1, 0.25, 0.35, 0.6]);
        material.set_shallow_color([0.2, 0.4, 0.5, 0.5]);
        material.set_depth(10.0);
        material.set_clarity(0.95);
        material.set_wave_speed(0.5);
        material.set_wave_scale(0.2);
        material.set_wave_height(0.05);
        material
    }
}

#[cfg(test)]
mod bug_117 {
    use super::*;

    // Bug №117: set_clarity sent the raw argument to the uniform while the
    // struct kept the clamped value.
    #[test]
    fn set_clarity_sends_the_clamped_value_to_the_uniform() {
        let mut water = WaterMaterial::new("probe_water");

        water.set_clarity(2.5);
        assert_eq!(water.clarity, 1.0);
        assert_eq!(
            water.base.parameters.floats.get("water_clarity"),
            Some(&1.0),
            "the uniform must carry the clamped value, not the raw one"
        );

        water.set_clarity(-0.7);
        assert_eq!(water.clarity, 0.0);
        assert_eq!(
            water.base.parameters.floats.get("water_clarity"),
            Some(&0.0)
        );

        // A value inside the range is passed through unchanged.
        water.set_clarity(0.4);
        assert_eq!(water.clarity, 0.4);
        assert_eq!(
            water.base.parameters.floats.get("water_clarity"),
            Some(&0.4)
        );
    }

    // Same validation class as #117/#808 residual: foam intensity is clamped
    // in the struct, and the uniform must receive the same clamped value.
    #[test]
    fn set_foam_intensity_sends_the_clamped_value_to_the_uniform() {
        let mut water = WaterMaterial::new("probe_water");

        water.set_foam_intensity(1.5);
        assert_eq!(water.foam_intensity, 1.0);
        assert_eq!(
            water.base.parameters.floats.get("foam_intensity"),
            Some(&1.0),
            "the uniform must carry the clamped value, not the raw one"
        );

        water.set_foam_intensity(-0.2);
        assert_eq!(water.foam_intensity, 0.0);
        assert_eq!(
            water.base.parameters.floats.get("foam_intensity"),
            Some(&0.0)
        );

        water.set_foam_intensity(0.3);
        assert_eq!(water.foam_intensity, 0.3);
        assert_eq!(
            water.base.parameters.floats.get("foam_intensity"),
            Some(&0.3)
        );
    }
}
