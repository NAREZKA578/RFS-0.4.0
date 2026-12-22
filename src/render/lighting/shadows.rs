//! Shadows
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! `CascadedShadowMap` is a scaffold: the live frame uses `passes::shadow`
//! with one manual orthographic cascade, and nothing in the renderer consumes
//! these cascade matrices yet.

use crate::rhi::core::Device;
use crate::rhi::resource::{Texture, TextureView, TextureViewDesc, TextureViewType};
use crate::rhi::types::{Format, TextureAspectFlags, TextureUsage};
use glam::{Mat4, Vec3};

/// Shadow configuration for the lighting module.
///
/// Bug #129: this is the ONE `ShadowConfig` for the whole render layer. It
/// used to exist twice under the same name - here and in
/// [`crate::render::passes::shadow`] - with different fields, so "the shadow
/// config" meant two incompatible things depending on the import. The shadow
/// pass re-exports this type, and the cascade fields the lighting module
/// needed live here too.
///
/// The default keeps the values the shadow pass has always run with (a
/// 1024-pixel map, one cascade): this type is now what the pass consumes, and
/// changing its default silently would resize every existing shadow map.
#[derive(Debug, Clone)]
pub struct ShadowConfig {
    pub enabled: bool,
    pub resolution: u32,
    pub bias: f32,
    pub normal_bias: f32,
    pub quality: ShadowQuality,
    /// How many shadow maps a directional light gets.
    pub cascade_count: usize,
    /// The far distance of each cascade, increasing.
    pub cascade_distances: Vec<f32>,
}

impl Default for ShadowConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            resolution: 1024,
            bias: 0.001,
            normal_bias: 0.01,
            quality: ShadowQuality::Medium,
            cascade_count: 1,
            cascade_distances: vec![10.0, 50.0, 100.0, 200.0],
        }
    }
}

/// Shadow quality
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ShadowQuality {
    Off,
    Low,
    #[default]
    Medium,
    High,
    Ultra,
}

/// Cascaded shadow configuration
#[derive(Debug, Clone)]
pub struct CascadedShadowConfig {
    pub cascade_count: usize,
    pub cascade_distances: Vec<f32>,
    pub cascade_resolutions: Vec<u32>,
    pub transition_factor: f32,
}

impl Default for CascadedShadowConfig {
    fn default() -> Self {
        Self {
            cascade_count: 4,
            cascade_distances: vec![10.0, 50.0, 100.0, 200.0],
            cascade_resolutions: vec![2048; 4],
            transition_factor: 0.1,
        }
    }
}

/// The cascade view of a [`ShadowConfig`].
///
/// Bug #129: the lighting module kept two shadow shapes - this cascade config
/// and [`ShadowConfig`] - and a caller had to know which one a given path
/// wanted. The conversion is the bridge: the pass's unified config describes
/// the same cascades (count, distances, one resolution per map), so the
/// cascade builder can be fed from it without a second source of truth.
impl From<ShadowConfig> for CascadedShadowConfig {
    fn from(value: ShadowConfig) -> Self {
        let cascade_count = value.cascade_count.max(1);
        Self {
            cascade_count,
            cascade_distances: if value.cascade_distances.is_empty() {
                vec![10.0, 50.0, 100.0, 200.0]
            } else {
                value.cascade_distances
            },
            cascade_resolutions: vec![value.resolution.max(1); cascade_count],
            transition_factor: 0.1,
        }
    }
}

/// Smallest cascade half-extent. A cascade whose depth range is degenerate
/// would otherwise produce a zero-sized box, and an orthographic projection
/// with left == right yields a singular matrix.
pub const MIN_CASCADE_RADIUS: f32 = 0.5;
/// Largest cascade half-extent, so a bad `cascade_distances` cannot ask for a
/// shadow map covering the whole world and destroy shadow-map resolution.
pub const MAX_CASCADE_RADIUS: f32 = 10_000.0;

/// An up-vector that is never parallel to `direction`.
///
/// Bug №184: `look_at` builds its basis from `forward.cross(up)`. If `up` is
/// parallel to `forward` that cross product is zero, the normalisation divides
/// by zero, and the resulting matrix is all NaN — which propagates into every
/// shaded pixel. This picks the least-aligned world axis instead.
pub fn safe_up(direction: Vec3) -> Vec3 {
    let d = direction.normalize();
    // Absolute components tell us how close we are to each axis.
    let ax = d.x.abs();
    let ay = d.y.abs();
    let az = d.z.abs();
    // Choose the axis we are *least* aligned with.
    if ax <= ay && ax <= az {
        Vec3::X
    } else if ay <= az {
        Vec3::Y
    } else {
        Vec3::Z
    }
}

/// True when every element of the matrix is finite.
fn is_finite_mat4(m: &Mat4) -> bool {
    m.as_ref().iter().all(|v| v.is_finite())
}

/// `look_at_rh` with a finite direction and a safe up vector.
///
/// Returns `None` for a non-finite position or a non-finite result, so a
/// caller keeps its previous matrix instead of storing NaN.
fn stable_look_at(position: Vec3, direction: Vec3, up: Vec3) -> Option<Mat4> {
    if !position.is_finite() {
        return None;
    }
    let direction = if direction.is_finite() && direction.length_squared() > 1e-12 {
        direction.normalize()
    } else {
        Vec3::NEG_Z
    };
    let up = if up.is_finite()
        && up.length_squared() > 1e-12
        && direction.cross(up).length_squared() > 1e-12
    {
        up.normalize()
    } else {
        safe_up(direction)
    };
    let view = Mat4::look_at_rh(position, position + direction, up);
    is_finite_mat4(&view).then_some(view)
}

/// Camera world position and forward axis, recovered from a view matrix.
///
/// A view matrix maps world space into view space, where the camera sits at the
/// origin looking down -Z. Inverting that by hand avoids needing the general
/// matrix inverse: for a rigid view matrix the camera position is
/// `-(R^T * t)`, and the forward axis is the third basis column of `R`.
pub fn camera_basis(view: Mat4) -> (Vec3, Vec3) {
    // A view matrix maps world into view space, where the camera sits at the
    // origin looking down -Z. The inverse of that mapping therefore has the
    // camera position in its translation and the world-space axes in its
    // columns. Going through the inverse avoids depending on the memory
    // layout of the matrix, which is exactly the mistake an earlier hand-rolled
    // version of this made.
    // glam's `inverse` returns a plain Mat4 (it yields NaNs for a singular
    // matrix rather than an Option), so the finiteness check below is the guard.
    let inv = view.inverse();
    if !inv.is_finite() {
        return (Vec3::ZERO, Vec3::NEG_Z);
    }

    // glam exposes the columns; the 4th one is the translation.
    let pos = inv.w_axis.truncate();
    // The camera looks down its own -Z, i.e. against the inverse's Z column.
    let mut forward = -inv.z_axis.truncate().normalize();
    if !forward.is_finite() || forward.length_squared() <= f32::EPSILON {
        forward = Vec3::NEG_Z;
    }
    if !pos.is_finite() {
        return (Vec3::ZERO, forward);
    }
    (pos, forward)
}

/// Aspect ratio (width / height) encoded in a projection matrix.
///
/// For a standard right-handed perspective matrix, `m[0] = 1/(aspect * tan(fovy/2))`
/// and `m[5] = 1/tan(fovy/2)`, so the ratio `m[5] / m[0]` is the aspect. Returns
/// 1.0 for a degenerate or non-finite matrix rather than propagating a bad
/// value into the cascade box.
fn projection_aspect(proj: Mat4) -> f32 {
    let m = proj.to_cols_array();
    let x = m[0];
    let y = m[5];
    if x.abs() <= f32::EPSILON || !x.is_finite() || !y.is_finite() {
        return 1.0;
    }
    let aspect = y / x;
    if !aspect.is_finite() || aspect <= 0.0 {
        1.0
    } else {
        aspect.clamp(0.1, 10.0)
    }
}

/// Cascaded shadow map
pub struct CascadedShadowMap {
    pub config: CascadedShadowConfig,
    /// Light direction
    pub light_direction: Vec3,
    /// Light view matrices (one per cascade)
    pub light_view_matrices: Vec<Mat4>,
    /// Light projection matrices (one per cascade)
    pub light_proj_matrices: Vec<Mat4>,
    /// Light view-projection matrices (one per cascade)
    pub light_view_proj_matrices: Vec<Mat4>,
    /// Shadow map textures (one per cascade)
    pub shadow_maps: Vec<Texture>,
    /// Shadow map views
    pub shadow_views: Vec<TextureView>,
}

impl CascadedShadowMap {
    pub fn new(config: CascadedShadowConfig, light_direction: Vec3) -> Self {
        let mut light_view_matrices = Vec::new();
        let mut light_proj_matrices = Vec::new();
        let mut light_view_proj_matrices = Vec::new();

        for _ in 0..config.cascade_count {
            light_view_matrices.push(Mat4::IDENTITY);
            light_proj_matrices.push(Mat4::IDENTITY);
            light_view_proj_matrices.push(Mat4::IDENTITY);
        }

        let direction = light_direction.normalize();
        let light_direction = if direction.is_finite() && direction.length_squared() > 0.0 {
            direction
        } else {
            // Bug #129/184 guardrail: a zero or non-finite direction cannot form
            // a stable light basis; fall back to a sane default instead of
            // propagating NaN into cascade matrices.
            Vec3::NEG_Y
        };

        Self {
            config,
            light_direction,
            light_view_matrices,
            light_proj_matrices,
            light_view_proj_matrices,
            shadow_maps: Vec::new(),
            shadow_views: Vec::new(),
        }
    }

    pub fn update(&mut self, camera_view: Mat4, camera_proj: Mat4, cascade_distances: &[f32]) {
        // `cascade_count` is public and may have been raised after
        // construction; the per-cascade vectors are the real capacity. Never
        // index past them (the old loop panicked on `light_view_matrices[i]`).
        let count = self
            .config
            .cascade_count
            .min(self.light_view_matrices.len())
            .min(self.light_proj_matrices.len())
            .min(self.light_view_proj_matrices.len());
        // Guard short/unsorted slices (index OOB panic, degenerate near>=far).
        if count == 0 || cascade_distances.len() < count {
            return;
        }

        // Bug №184: the cascades were built around a hardcoded origin with a
        // fixed +/-100 box and never looked at the camera, so a shadow map only
        // covered the 200 m around world zero. Move the ship and its shadows
        // simply stopped existing. Each cascade is now centred on the point the
        // camera frustum reaches halfway through that slice, sized to the
        // slice's radius, so the maps follow the view.
        let (camera_pos, camera_forward) = camera_basis(camera_view);
        // The cascade box follows the view shape, not a square: a 16:9 frustum
        // fitted into a square box wastes shadow-map resolution on the sides.
        let aspect = projection_aspect(camera_proj);

        for i in 0..count {
            let near = if i == 0 {
                0.1
            } else {
                cascade_distances[i - 1]
            };
            let mut far = cascade_distances[i];
            if !near.is_finite() || !far.is_finite() || far <= near {
                far = near + 1.0;
            }

            // Centre of this slice, halfway along the camera's forward axis.
            let mid_depth = (near + far) * 0.5;
            let slice_centre = camera_pos + camera_forward * mid_depth;

            // Radius that covers the slice: half its depth, clamped so a
            // pathological cascade range cannot produce a huge or zero box.
            let half = ((far - near) * 0.5).clamp(MIN_CASCADE_RADIUS, MAX_CASCADE_RADIUS);
            let half_x = (half * aspect).clamp(MIN_CASCADE_RADIUS, MAX_CASCADE_RADIUS);
            let half_y = half;

            // Create orthographic projection around the slice.
            // The near/far range is derived from the box rather than from the
            // cascade's own depth slice: an orthographic light has no frustum
            // corner to fit, so the box itself defines the covered depth, and
            // it must reach past the slice on both sides.
            // Vulkan clip space is 0 <= z <= 1 (the shaders invert depth with
            // that convention), so the orthographic box starts just in front
            // of the light rather than at a negative near plane. The slice
            // spans [half, 3*half] from the light, so 0.1..4*half covers it.
            let proj = Mat4::orthographic_rh(-half_x, half_x, -half_y, half_y, 0.1, half * 4.0);

            // Create view matrix (looking in light direction).
            //
            // Bug №184: the view was always `look_at(ZERO, ZERO + dir, Y)`.
            // If the light direction is parallel to Y the forward and up
            // vectors are parallel, the cross product is zero, and the basis
            // collapses to NaN — which silently poisons every cascade matrix
            // and therefore the whole lighting result. `safe_up` picks a vector
            // that is never parallel to the light direction.
            let light_pos = slice_centre - self.light_direction * half * 2.0;
            let target = slice_centre;
            let up = safe_up(self.light_direction);
            let view = Mat4::look_at_rh(light_pos, target, up);

            let vp = proj * view;
            if !is_finite_mat4(&vp) {
                // A non-finite matrix is worse than a stale one: it propagates
                // NaN into every shaded pixel. Keep the previous value.
                continue;
            }

            if let Some(slot) = self.light_view_matrices.get_mut(i) {
                *slot = view;
            }
            if let Some(slot) = self.light_proj_matrices.get_mut(i) {
                *slot = proj;
            }
            if let Some(slot) = self.light_view_proj_matrices.get_mut(i) {
                *slot = vp;
            }
        }
    }

    pub fn get_cascade_matrix(&self, cascade: usize) -> Mat4 {
        if cascade < self.light_view_proj_matrices.len() {
            self.light_view_proj_matrices[cascade]
        } else {
            Mat4::IDENTITY
        }
    }

    pub fn get_shadow_map(&self, cascade: usize) -> Option<&Texture> {
        self.shadow_maps.get(cascade)
    }

    pub fn get_shadow_view(&self, cascade: usize) -> Option<&TextureView> {
        self.shadow_views.get(cascade)
    }
}

/// Shadow map for point lights (omnidirectional)
pub struct OmnidirectionalShadowMap {
    pub resolution: u32,
    pub near_plane: f32,
    pub far_plane: f32,
    /// Cube map texture (6 faces)
    pub cube_map: Texture,
    /// Cube map views (6 faces)
    pub cube_views: Vec<TextureView>,
    /// View matrices (6 faces)
    pub view_matrices: [Mat4; 6],
    /// Projection matrix
    pub proj_matrix: Mat4,
}

impl OmnidirectionalShadowMap {
    pub fn new(
        device: &Device,
        resolution: u32,
        near: f32,
        far: f32,
    ) -> crate::rhi::error::RhiResult<Self> {
        // Create cube map through device (Bug №262 class: no CPU-only RHI resource stubs).
        //
        // Six layers: a cube map IS a six-layer array. The old single-layer
        // image made every per-face view invalid (a Cube view needs six
        // layers, and layer `face` did not exist past 0), so this
        // constructor could never succeed.
        let cube_map = device.create_texture_from_desc(&crate::rhi::TextureDesc {
            width: resolution,
            height: resolution,
            depth: 1,
            mip_levels: 1,
            array_layers: 6,
            format: Format::D32_SFLOAT,
            usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::SAMPLED,
            sample_count: crate::rhi::SampleCount::X1,
            dimensions: crate::rhi::TextureDimensions::D2,
            sharing_mode: crate::rhi::SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })?;

        // Create views for each face. A D2Array slice, not a Cube view: one
        // face of a cube is exactly one layer, while a Cube view names six.
        let mut cube_views = Vec::with_capacity(6);
        for face in 0..6u32 {
            let view = device.create_texture_view(
                &cube_map,
                &TextureViewDesc {
                    texture: cube_map.clone(),
                    format: None,
                    view_type: TextureViewType::D2Array,
                    aspects: TextureAspectFlags::DEPTH,
                    base_mip_level: 0,
                    mip_level_count: 1,
                    base_array_layer: face,
                    array_layer_count: 1,
                },
            )?;
            cube_views.push(view);
        }

        // Create view matrices for each face
        let view_matrices = [
            Mat4::look_at_rh(Vec3::ZERO, Vec3::X, Vec3::NEG_Y), // +X
            Mat4::look_at_rh(Vec3::ZERO, Vec3::NEG_X, Vec3::NEG_Y), // -X
            Mat4::look_at_rh(Vec3::ZERO, Vec3::Y, Vec3::Z),     // +Y
            Mat4::look_at_rh(Vec3::ZERO, Vec3::NEG_Y, Vec3::NEG_Z), // -Y
            Mat4::look_at_rh(Vec3::ZERO, Vec3::Z, Vec3::NEG_Y), // +Z
            Mat4::look_at_rh(Vec3::ZERO, Vec3::NEG_Z, Vec3::NEG_Y), // -Z
        ];

        // Create projection matrix
        // Vulkan depth convention (0..1), like every other projection here.
        let proj_matrix = Mat4::perspective_rh(
            std::f32::consts::PI / 2.0, // 90 degrees
            1.0,
            near,
            far,
        );

        Ok(Self {
            resolution,
            near_plane: near,
            far_plane: far,
            cube_map,
            cube_views,
            view_matrices,
            proj_matrix,
        })
    }

    pub fn get_view_matrix(&self, face: usize) -> Mat4 {
        // A cube has six faces; anything else has no view and must not
        // index the array.
        self.view_matrices
            .get(face)
            .copied()
            .unwrap_or(Mat4::IDENTITY)
    }

    pub fn get_proj_matrix(&self) -> Mat4 {
        self.proj_matrix
    }

    pub fn get_view_proj_matrix(&self, face: usize) -> Mat4 {
        match self.view_matrices.get(face) {
            Some(view) => self.proj_matrix * *view,
            // No face, no matrix: identity is the documented neutral value,
            // and `proj * identity` would look like a valid face-0-ish view.
            None => Mat4::IDENTITY,
        }
    }

    pub fn get_face_view(&self, face: usize) -> Option<&TextureView> {
        self.cube_views.get(face)
    }
}

/// Shadow map for spot lights
pub struct SpotLightShadowMap {
    pub resolution: u32,
    pub near_plane: f32,
    pub far_plane: f32,
    pub fov: f32,
    pub aspect_ratio: f32,
    /// Shadow map texture
    pub texture: Texture,
    /// Shadow map view
    pub view: TextureView,
    /// View matrix
    pub view_matrix: Mat4,
    /// Projection matrix
    pub proj_matrix: Mat4,
    /// View-projection matrix
    pub view_proj_matrix: Mat4,
}

impl SpotLightShadowMap {
    pub fn new(
        device: &Device,
        resolution: u32,
        fov: f32,
        aspect_ratio: f32,
        near: f32,
        far: f32,
    ) -> crate::rhi::error::RhiResult<Self> {
        let texture = device.create_texture(
            resolution,
            resolution,
            1,
            Format::D32_SFLOAT,
            TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::SAMPLED,
            1,
        )?;

        let view = device.create_texture_view(
            &texture,
            &TextureViewDesc {
                texture: texture.clone(),
                format: None,
                view_type: TextureViewType::D2,
                aspects: TextureAspectFlags::DEPTH,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: 1,
            },
        )?;

        let proj_matrix = Mat4::perspective_rh(fov, aspect_ratio, near, far);

        Ok(Self {
            resolution,
            near_plane: near,
            far_plane: far,
            fov,
            aspect_ratio,
            texture,
            view,
            view_matrix: Mat4::IDENTITY,
            proj_matrix,
            view_proj_matrix: Mat4::IDENTITY,
        })
    }

    pub fn update(&mut self, position: Vec3, direction: Vec3, up: Vec3) {
        // A zero or non-finite direction normalizes to NaN, and an up vector
        // parallel to it collapses the look-at basis to NaN. Guard both: a
        // stale matrix is better than one that poisons every shaded pixel.
        let Some(view) = stable_look_at(position, direction, up) else {
            return;
        };
        let view_proj = self.proj_matrix * view;
        if !is_finite_mat4(&view_proj) {
            return;
        }
        self.view_matrix = view;
        self.view_proj_matrix = view_proj;
    }

    pub fn get_view_proj_matrix(&self) -> Mat4 {
        self.view_proj_matrix
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    /// `cascade_count` is public: raising it past the constructed vectors used
    /// to index out of bounds inside `update`.
    #[test]
    fn a_public_cascade_count_past_the_vectors_does_not_panic() {
        let mut csm =
            CascadedShadowMap::new(CascadedShadowConfig::default(), Vec3::new(0.3, -1.0, 0.2));
        csm.config.cascade_count = usize::MAX;
        csm.update(
            Mat4::look_at_rh(Vec3::new(5.0, 5.0, 5.0), Vec3::ZERO, Vec3::Y),
            Mat4::perspective_rh(std::f32::consts::FRAC_PI_4, 1.0, 0.1, 500.0),
            &[10.0, 50.0, 100.0, 200.0],
        );
        // The four real cascades still updated; a missing one is identity.
        assert!(csm.get_cascade_matrix(0).is_finite());
        assert_eq!(csm.get_cascade_matrix(999), Mat4::IDENTITY);
    }

    /// A degenerate direction or an up parallel to it must not produce NaN.
    #[test]
    fn a_degenerate_look_at_stays_finite() {
        for (direction, up) in [
            (Vec3::ZERO, Vec3::Y),
            (Vec3::Y, Vec3::Y),
            (Vec3::new(f32::NAN, 0.0, 1.0), Vec3::Y),
        ] {
            let view = stable_look_at(Vec3::ZERO, direction, up).expect("a finite view");
            assert!(is_finite_mat4(&view), "{direction:?} / {up:?} -> {view:?}");
        }
        assert!(
            stable_look_at(Vec3::splat(f32::NAN), Vec3::NEG_Z, Vec3::Y).is_none(),
            "a non-finite position has no view"
        );
    }
}
