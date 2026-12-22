//! Light
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use glam::Vec3;

/// A unit direction, or `fallback` when the input cannot form one.
///
/// `Vec3::normalize` of a zero (or non-finite) vector is NaN, and a NaN
/// direction poisons every matrix and light buffer it reaches.
fn normalized_or(direction: Vec3, fallback: Vec3) -> Vec3 {
    if direction.is_finite() && direction.length_squared() > 1e-12 {
        direction.normalize()
    } else {
        fallback
    }
}

/// Light type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LightType {
    #[default]
    Directional,
    Point,
    Spot,
    Area,
}

/// The reduced light the forward pass writes into the cluster buffer.
///
/// Bug #129: this used to be a second, pass-local type declared in
/// `passes/forward.rs` while the canonical [`Light`] lived here - two
/// representations of one light under two names. It is declared here once and
/// re-exported by the forward pass, so the conversion is between two types that
/// both have exactly one definition.
///
/// The fields are the ones the GPU light buffer holds (see
/// [`super::light_buffer`]): a position, a colour, an intensity and a radius.
/// Everything [`Light`] carries beyond that - type, name, enabled/shadow flags -
/// has no place in the buffer and is dropped by [`Light::to_forward_light`].
#[derive(Debug, Clone, Copy)]
pub struct ForwardLight {
    pub position: Vec3,
    pub color: Vec3,
    pub intensity: f32,
    pub radius: f32,
}

impl Default for ForwardLight {
    fn default() -> Self {
        Self {
            position: Vec3::new(0.0, 5.0, 5.0),
            color: Vec3::ONE,
            intensity: 1.0,
            radius: 50.0,
        }
    }
}

/// Base light struct
#[derive(Debug, Clone)]
pub struct Light {
    pub name: String,
    pub light_type: LightType,
    /// World position, for the positional light types. Directional and area
    /// lights have no point and keep this at the origin; the concrete
    /// `PointLight`/`SpotLight` constructors fill it from their own position.
    pub position: Vec3,
    pub color: Vec3,
    pub intensity: f32,
    pub enabled: bool,
    pub casts_shadows: bool,
    pub shadow_resolution: u32,
    /// How far the light reaches.
    ///
    /// The lighting shader's light model is positional: a light is a point with
    /// a colour, an intensity and a radius, and the falloff is
    /// `1 - distance / radius`. A directional light has no position and no
    /// radius, so until the shader grows a light-type field, a directional
    /// light has to be expressed as a point far enough away that the falloff
    /// across the scene is negligible — and a light *without* a radius would
    /// divide by zero, so the default is not zero.
    pub radius: f32,
}

impl Light {
    pub fn new(name: &str, light_type: LightType) -> Self {
        Self {
            name: name.to_string(),
            light_type,
            position: Vec3::ZERO,
            color: Vec3::ONE,
            intensity: 1.0,
            enabled: true,
            casts_shadows: true,
            shadow_resolution: 1024,
            // Far enough to cover a scene, and not zero: the shader's falloff
            // divides by the radius.
            radius: 100.0,
        }
    }

    /// How far the light reaches.
    pub fn with_radius(mut self, radius: f32) -> Self {
        self.radius = if radius.is_finite() {
            radius.max(1e-3)
        } else {
            1e-3
        };
        self
    }

    /// Move the light. Positional types read this; a directional light has no
    /// position, and the cluster still prefers an entity transform for it.
    pub fn with_position(mut self, position: Vec3) -> Self {
        self.position = position;
        self
    }

    pub fn with_color(mut self, color: Vec3) -> Self {
        self.color = color;
        self
    }

    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    pub fn with_shadows(mut self, casts_shadows: bool) -> Self {
        self.casts_shadows = casts_shadows;
        self
    }

    pub fn with_shadow_resolution(mut self, resolution: u32) -> Self {
        self.shadow_resolution = resolution;
        self
    }

    /// Direction this light points in.
    ///
    /// Bug №185: this used to call `as_directional()`, which reinterpreted a
    /// `&Light` as a `&DirectionalLight`. That is undefined behaviour twice
    /// over: it violates strict aliasing, and the two types do not even have
    /// the same layout — `Light` starts with `name: String`, while
    /// `DirectionalLight` starts with `base: Light`. Reading `direction` out of
    /// it returned whatever bytes happened to follow the `Light` fields.
    ///
    /// A bare `Light` simply has no direction, so this reports the documented
    /// default and callers that need the real value hold the concrete type,
    /// which has its own accessor.
    pub fn direction(&self) -> Vec3 {
        match self.light_type {
            LightType::Directional | LightType::Spot => Vec3::NEG_Z,
            LightType::Point | LightType::Area => Vec3::ZERO,
        }
    }

    /// World position of this light.
    ///
    /// Bug №185 removed the unsafe cast that made this read another type's
    /// bytes. The position is a real field now: `PointLight`/`SpotLight`
    /// constructors fill it, `with_position` moves it, and a directional light
    /// honestly reports the origin (it has no point; its direction is the
    /// light).
    pub fn position(&self) -> Vec3 {
        self.position
    }

    /// Attenuation range of this light.
    ///
    /// This used to answer a hardcoded 10 for every positional light while
    /// the shader's falloff divides by `radius`. A directional light has no
    /// finite reach; everything else reports its radius (never zero, so the
    /// shader cannot divide by it).
    pub fn range(&self) -> f32 {
        match self.light_type {
            LightType::Directional => f32::INFINITY,
            _ => self.radius.max(1e-3),
        }
    }
}

impl Default for Light {
    fn default() -> Self {
        Self::new("default", LightType::Directional)
    }
}

impl Light {
    /// Convert this canonical light to the forward-pass light representation.
    ///
    /// Bug #129 migration aid: this is a lossy mapping, not unified wiring. The
    /// forward pass currently uses its own light representation; this conversion
    /// only preserves `position`, `color`, `intensity`, and `radius`. It drops
    /// light type, name, enabled/shadow flags, shadow resolution, direction,
    /// range, and attenuation semantics.
    pub fn to_forward_light(&self, position: Vec3) -> ForwardLight {
        ForwardLight {
            position,
            color: self.color,
            intensity: self.intensity,
            radius: self.radius,
        }
    }
}

// Bug #129 migration aid: lossy conversion from the reduced GPU light.
// It cannot recover light type/name/enabled/shadow metadata; it defaults to a
// point light named "forward_light" with shadows disabled.
impl From<ForwardLight> for Light {
    fn from(value: ForwardLight) -> Self {
        Self {
            name: "forward_light".to_string(),
            light_type: LightType::Point,
            position: value.position,
            color: value.color,
            intensity: value.intensity,
            enabled: true,
            casts_shadows: false,
            shadow_resolution: 1024,
            radius: value.radius,
        }
    }
}

/// Directional light (e.g., sun, moon)
#[derive(Debug, Clone)]
pub struct DirectionalLight {
    pub base: Light,
    pub direction: Vec3,
}

impl DirectionalLight {
    pub fn new(name: &str, direction: Vec3) -> Self {
        Self {
            base: Light::new(name, LightType::Directional),
            direction: normalized_or(direction, Vec3::NEG_Z),
        }
    }

    pub fn with_direction(mut self, direction: Vec3) -> Self {
        self.direction = normalized_or(direction, Vec3::NEG_Z);
        self
    }

    pub fn with_color(mut self, color: Vec3) -> Self {
        self.base.color = color;
        self
    }

    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.base.intensity = intensity;
        self
    }

    /// Real direction of this light.
    ///
    /// Bug №185: this is the accessor that `Light::direction` used to fake
    /// through an undefined-behaviour cast. Callers holding a
    /// `DirectionalLight` get the actual value from here.
    pub fn direction(&self) -> Vec3 {
        self.direction
    }
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self::new("directional", Vec3::NEG_Z)
    }
}

/// Point light (e.g., light bulb, explosion)
#[derive(Debug, Clone)]
pub struct PointLight {
    pub base: Light,
    pub position: Vec3,
    pub range: f32,
    pub attenuation: Vec3, // (constant, linear, quadratic)
}

impl PointLight {
    pub fn new(name: &str, position: Vec3) -> Self {
        let mut light = Self {
            base: Light::new(name, LightType::Point),
            position,
            range: 10.0,
            attenuation: Vec3::new(1.0, 0.0, 0.0),
        };
        light.sync_base();
        light
    }

    pub fn with_position(mut self, position: Vec3) -> Self {
        self.position = position;
        self.sync_base();
        self
    }

    pub fn with_range(mut self, range: f32) -> Self {
        self.range = if range.is_finite() {
            range.max(1e-3)
        } else {
            1e-3
        };
        self.sync_base();
        self
    }

    /// The base light is what `LightComponent` stores, so the concrete
    /// type's position and range have to be visible there too.
    fn sync_base(&mut self) {
        self.base.position = self.position;
        self.base.radius = self.range;
    }

    pub fn with_attenuation(mut self, constant: f32, linear: f32, quadratic: f32) -> Self {
        self.attenuation = Vec3::new(constant, linear, quadratic);
        self
    }

    pub fn with_color(mut self, color: Vec3) -> Self {
        self.base.color = color;
        self
    }

    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.base.intensity = intensity;
        self
    }
}

impl Default for PointLight {
    fn default() -> Self {
        Self::new("point", Vec3::ZERO)
    }
}

/// Spot light (e.g., flashlight, searchlight)
#[derive(Debug, Clone)]
pub struct SpotLight {
    pub base: Light,
    pub position: Vec3,
    pub direction: Vec3,
    pub range: f32,
    pub inner_angle: f32,  // in radians
    pub outer_angle: f32,  // in radians
    pub attenuation: Vec3, // (constant, linear, quadratic)
}

impl SpotLight {
    pub fn new(name: &str, position: Vec3, direction: Vec3) -> Self {
        let mut light = Self {
            base: Light::new(name, LightType::Spot),
            position,
            direction: normalized_or(direction, Vec3::NEG_Z),
            range: 10.0,
            inner_angle: 0.3, // ~17 degrees
            outer_angle: 0.5, // ~28 degrees
            attenuation: Vec3::new(1.0, 0.0, 0.0),
        };
        light.sync_base();
        light
    }

    pub fn with_position(mut self, position: Vec3) -> Self {
        self.position = position;
        self.sync_base();
        self
    }

    pub fn with_direction(mut self, direction: Vec3) -> Self {
        self.direction = normalized_or(direction, Vec3::NEG_Z);
        self
    }

    pub fn with_range(mut self, range: f32) -> Self {
        self.range = if range.is_finite() {
            range.max(1e-3)
        } else {
            1e-3
        };
        self.sync_base();
        self
    }

    fn sync_base(&mut self) {
        self.base.position = self.position;
        self.base.radius = self.range;
    }

    pub fn with_angles(mut self, inner: f32, outer: f32) -> Self {
        self.inner_angle = inner;
        self.outer_angle = outer;
        self
    }

    pub fn with_attenuation(mut self, constant: f32, linear: f32, quadratic: f32) -> Self {
        self.attenuation = Vec3::new(constant, linear, quadratic);
        self
    }

    pub fn with_color(mut self, color: Vec3) -> Self {
        self.base.color = color;
        self
    }

    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.base.intensity = intensity;
        self
    }
}

impl Default for SpotLight {
    fn default() -> Self {
        Self::new("spot", Vec3::ZERO, Vec3::NEG_Z)
    }
}

/// Light configuration
#[derive(Debug, Clone)]
pub struct LightConfig {
    pub max_direction_lights: usize,
    pub max_point_lights: usize,
    pub max_spot_lights: usize,
    pub max_area_lights: usize,
    pub shadow_enabled: bool,
    pub shadow_resolution: u32,
    pub cascade_count: usize,
}

impl Default for LightConfig {
    fn default() -> Self {
        Self {
            max_direction_lights: 4,
            max_point_lights: 16,
            max_spot_lights: 16,
            max_area_lights: 4,
            shadow_enabled: true,
            shadow_resolution: 2048,
            cascade_count: 4,
        }
    }
}

/// Light builder
pub struct LightBuilder {
    light: Light,
}

impl LightBuilder {
    pub fn new(name: &str, light_type: LightType) -> Self {
        Self {
            light: Light::new(name, light_type),
        }
    }

    pub fn with_color(mut self, color: Vec3) -> Self {
        self.light.color = color;
        self
    }

    pub fn with_intensity(mut self, intensity: f32) -> Self {
        self.light.intensity = intensity;
        self
    }

    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.light.enabled = enabled;
        self
    }

    pub fn with_shadows(mut self, casts_shadows: bool) -> Self {
        self.light.casts_shadows = casts_shadows;
        self
    }

    pub fn with_shadow_resolution(mut self, resolution: u32) -> Self {
        self.light.shadow_resolution = resolution;
        self
    }

    pub fn build(self) -> Light {
        self.light
    }

    pub fn build_directional(self, direction: Vec3) -> DirectionalLight {
        let mut l = DirectionalLight::new(&self.light.name, direction)
            .with_color(self.light.color)
            .with_intensity(self.light.intensity);
        l.base.enabled = self.light.enabled;
        l.base.casts_shadows = self.light.casts_shadows;
        l.base.shadow_resolution = self.light.shadow_resolution;
        l.base.radius = self.light.radius;
        l
    }

    pub fn build_point(self, position: Vec3) -> PointLight {
        let mut l = PointLight::new(&self.light.name, position)
            .with_color(self.light.color)
            .with_intensity(self.light.intensity)
            // The builder's radius is the light's reach: keep the concrete
            // range and the base radius one value.
            .with_range(self.light.radius);
        l.base.enabled = self.light.enabled;
        l.base.casts_shadows = self.light.casts_shadows;
        l.base.shadow_resolution = self.light.shadow_resolution;
        l
    }

    pub fn build_spot(self, position: Vec3, direction: Vec3) -> SpotLight {
        let mut l = SpotLight::new(&self.light.name, position, direction)
            .with_color(self.light.color)
            .with_intensity(self.light.intensity)
            .with_range(self.light.radius);
        l.base.enabled = self.light.enabled;
        l.base.casts_shadows = self.light.casts_shadows;
        l.base.shadow_resolution = self.light.shadow_resolution;
        l
    }
}

#[cfg(test)]
mod descriptive_tests {
    use super::*;

    /// A zero direction used to normalize to NaN and poison the light.
    #[test]
    fn degenerate_directions_fall_back_to_a_finite_unit_vector() {
        for direction in [
            Vec3::ZERO,
            Vec3::new(f32::NAN, 0.0, 1.0),
            Vec3::splat(f32::INFINITY),
        ] {
            let directional = DirectionalLight::new("sun", direction);
            assert!(directional.direction().is_finite());
            assert!((directional.direction().length() - 1.0).abs() < 1e-5);

            let spot = SpotLight::new("lamp", Vec3::ZERO, direction);
            assert!(spot.direction.is_finite());
            assert!((spot.direction.length() - 1.0).abs() < 1e-5);
        }
        // The builders take the same guard.
        let spot = SpotLight::default().with_direction(Vec3::ZERO);
        assert!(spot.direction.is_finite());
    }

    /// `range()` answered a hardcoded 10 and `position()` always zero, so a
    /// light could not describe itself.
    #[test]
    fn a_light_reports_its_own_radius_and_position() {
        let light = Light::new("p", LightType::Point)
            .with_radius(42.0)
            .with_position(Vec3::new(3.0, 4.0, 5.0));
        assert!((light.range() - 42.0).abs() < 1e-5, "{}", light.range());
        assert_eq!(light.position(), Vec3::new(3.0, 4.0, 5.0));

        // The concrete positional types carry their fields into the base the
        // scene stores.
        let point = PointLight::new("bulb", Vec3::new(1.0, 2.0, 3.0)).with_range(7.0);
        assert_eq!(point.base.position(), Vec3::new(1.0, 2.0, 3.0));
        assert!((point.base.range() - 7.0).abs() < 1e-5);

        let spot = SpotLight::new("lamp", Vec3::new(-1.0, 0.0, 2.0), Vec3::Y).with_range(9.0);
        assert_eq!(spot.base.position(), Vec3::new(-1.0, 0.0, 2.0));
        assert!((spot.base.range() - 9.0).abs() < 1e-5);

        // A directional light has no finite reach.
        assert_eq!(
            Light::new("sun", LightType::Directional).range(),
            f32::INFINITY
        );
    }
}
