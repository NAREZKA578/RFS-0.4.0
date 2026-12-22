//! Camera
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use glam::{Mat3, Mat4, Quat, Vec3};
use std::any::Any;
use std::fmt::Debug;

/// The rotation that looks from `position` to `target`, with the caller's
/// `up` fixing the roll.
///
/// Bug №212: both cameras used to compute the orthogonalised `up` and then
/// throw it away (`let _ = up_safe;`, `_up`), so the roll was always the
/// minimal turn from +Z and a camera facing straight down produced the same
/// picture whatever up the caller asked for. The basis here is the real
/// orthonormal triad: local +Z along `forward`, local +Y along the caller's
/// up projected onto the plane orthogonal to the look direction, local +X
/// completing the right-handed set (`up × forward`). Degenerate directions
/// fall back instead of producing NaN.
fn look_rotation(position: Vec3, target: Vec3, up: Vec3) -> Quat {
    let dir = target - position;
    let forward = if !dir.is_finite() || dir.length_squared() < 1e-12 {
        Vec3::NEG_Z
    } else {
        dir.normalize()
    };
    let up_n = if !up.is_finite() || up.length_squared() < 1e-12 {
        Vec3::Y
    } else {
        up.normalize()
    };
    let up_picked = if forward.cross(up_n).length_squared() < 1e-12 {
        // `up` is (anti)parallel to the look direction: any axis not parallel
        // to it fixes the roll instead.
        if forward.y.abs() < 0.99 {
            Vec3::Y
        } else {
            Vec3::X
        }
    } else {
        up_n
    };
    // Gram–Schmidt: the caller's up projected onto the plane ⊥ forward.
    let true_up = (up_picked - forward * up_picked.dot(forward)).normalize();
    let right = true_up.cross(forward);
    Quat::from_mat3(&Mat3::from_cols(right, true_up, forward))
}

/// Camera trait
pub trait Camera: Send + Sync + Debug {
    /// Get view matrix
    fn view_matrix(&self) -> Mat4;

    /// Get projection matrix
    fn projection_matrix(&self) -> Mat4;

    /// Get view-projection matrix
    fn view_projection_matrix(&self) -> Mat4 {
        self.projection_matrix() * self.view_matrix()
    }

    /// Get position
    fn position(&self) -> Vec3;

    /// Get forward direction
    fn forward(&self) -> Vec3;

    /// Get up direction
    fn up(&self) -> Vec3;

    /// Get right direction (NaN-safe: parallel forward/up yields fallback axis).
    fn right(&self) -> Vec3 {
        let c = self.forward().cross(self.up());
        if c.length_squared() < 1e-12 || !c.is_finite() {
            Vec3::X
        } else {
            c.normalize()
        }
    }

    /// The camera's orientation, reconstructed from its basis by default.
    ///
    /// The mirror that copies this camera into the scene has to copy the
    /// *actual* rotation, not the controller's yaw/pitch: modes that orient the
    /// camera another way (orbital) would otherwise desynchronise. Concrete
    /// cameras with a stored rotation override this with the exact value.
    fn rotation(&self) -> Quat {
        let forward = self.forward();
        let up = self.up();
        if !forward.is_finite()
            || !up.is_finite()
            || forward.length_squared() < 1e-12
            || up.length_squared() < 1e-12
        {
            return Quat::IDENTITY;
        }
        let forward = forward.normalize();
        let right = up.cross(forward);
        if right.length_squared() < 1e-12 {
            return Quat::IDENTITY;
        }
        let right = right.normalize();
        let up = forward.cross(right).normalize();
        Quat::from_mat3(&Mat3::from_cols(right, up, forward))
    }

    /// Cast to `Any` (for downcasting)
    fn as_any(&self) -> &dyn Any;

    /// Cast to `Any` mutably (for downcasting)
    fn as_any_mut(&mut self) -> &mut dyn Any;

    /// Get near plane
    fn near_plane(&self) -> f32;

    /// Get far plane
    fn far_plane(&self) -> f32;

    /// Get aspect ratio
    fn aspect_ratio(&self) -> f32;

    /// Get field of view (in radians)
    fn fov(&self) -> f32;

    /// Set position
    fn set_position(&mut self, position: Vec3);

    /// Set rotation
    fn set_rotation(&mut self, rotation: Quat);

    /// Get frustum planes in scene-culling format.
    fn frustum_planes(&self) -> [crate::render::scene::culling::FrustumPlane; 6] {
        self.frustum().planes
    }

    /// Frustum in the scene-culling format.
    fn frustum(&self) -> crate::render::scene::culling::Frustum {
        crate::render::scene::culling::Frustum::from_matrix(self.view_projection_matrix())
    }

    /// Viewport rectangle as `(x, y, width, height)` in render-target units.
    ///
    /// Contract (#107):
    /// - Perspective cameras: pixel/logical render-target rect. `(0, 0, 0, 0)` means
    ///   "full target" (use camera aspect/target size).
    /// - Orthographic cameras: projection bounds origin/size in world units.
    /// - `normalized_viewport` is the canonical normalized form for render-target mapping.
    fn viewport_rect(&self) -> (f32, f32, f32, f32) {
        (0.0, 0.0, 0.0, 0.0)
    }

    /// Viewport in normalized [0,1] coordinates relative to a render target of `target_width` x `target_height`.
    /// Returns full viewport when target size is invalid or the camera reports a full-target viewport.
    fn normalized_viewport(&self, target_width: f32, target_height: f32) -> (f32, f32, f32, f32) {
        let (x, y, w, h) = self.viewport_rect();
        if target_width <= 1e-6
            || target_height <= 1e-6
            || !target_width.is_finite()
            || !target_height.is_finite()
            || !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
        {
            return (0.0, 0.0, 1.0, 1.0);
        }
        // (0,0,0,0) is the full-target sentinel for perspective cameras.
        if w <= 1e-6 || h <= 1e-6 {
            return (0.0, 0.0, 1.0, 1.0);
        }
        // Clamp the interval, not each coordinate on its own: x and width are
        // one range, and clamping them independently let x + w exceed 1 (a
        // viewport starting at 700 of 800 px with width 400 became 0.875 +
        // 0.5), which maps outside the render target.
        let x = (x / target_width).clamp(0.0, 1.0);
        let y = (y / target_height).clamp(0.0, 1.0);
        let w = (w / target_width).clamp(0.0, 1.0 - x);
        let h = (h / target_height).clamp(0.0, 1.0 - y);
        (x, y, w, h)
    }
}

/// Perspective camera
#[derive(Debug, Clone)]
pub struct PerspectiveCamera {
    pub position: Vec3,
    pub rotation: Quat,
    pub fov: f32,
    pub aspect_ratio: f32,
    pub near_plane: f32,
    pub far_plane: f32,
    /// Viewport rectangle as (x, y, width, height) in render-target units.
    ///
    /// `(0, 0, 0, 0)` means full render target (#107 contract). Projection uses
    /// `aspect_ratio`; `with_viewport` updates aspect from width/height.
    pub viewport: (f32, f32, f32, f32),
}

impl PerspectiveCamera {
    pub fn new(position: Vec3, fov: f32, aspect_ratio: f32, near: f32, far: f32) -> Self {
        Self {
            position,
            rotation: Quat::IDENTITY,
            fov,
            aspect_ratio,
            near_plane: near,
            far_plane: far,
            // Full-target sentinel; normalized_viewport() maps this to (0,0,1,1).
            viewport: (0.0, 0.0, 0.0, 0.0),
        }
    }

    pub fn look_at(
        position: Vec3,
        target: Vec3,
        up: Vec3,
        fov: f32,
        aspect_ratio: f32,
        near: f32,
        far: f32,
    ) -> Self {
        Self::new(position, fov, aspect_ratio, near, far)
            .with_rotation(look_rotation(position, target, up))
    }

    pub fn with_position(mut self, position: Vec3) -> Self {
        self.position = position;
        self
    }

    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    pub fn with_fov(mut self, fov: f32) -> Self {
        self.fov = fov;
        self
    }

    pub fn with_aspect_ratio(mut self, aspect_ratio: f32) -> Self {
        self.aspect_ratio = aspect_ratio;
        self
    }

    pub fn with_near_plane(mut self, near: f32) -> Self {
        self.near_plane = near;
        self
    }

    pub fn with_far_plane(mut self, far: f32) -> Self {
        self.far_plane = far;
        self
    }

    pub fn with_viewport(mut self, x: f32, y: f32, width: f32, height: f32) -> Self {
        self.viewport = (x, y, width, height);
        // Guard divide-by-zero: degenerate height must not produce inf aspect.
        self.aspect_ratio = if height.abs() > 1e-6 && width.is_finite() && height.is_finite() {
            (width / height).clamp(0.1, 10.0)
        } else {
            16.0 / 9.0
        };
        self
    }
}

impl Camera for PerspectiveCamera {
    fn view_matrix(&self) -> Mat4 {
        let forward = self.rotation * Vec3::Z;
        let up = self.rotation * Vec3::Y;
        Mat4::look_at_rh(self.position, self.position + forward, up)
    }

    fn projection_matrix(&self) -> Mat4 {
        // Vulkan clip space (0..1 depth), not the OpenGL one: every depth
        // consumer in the renderer (cluster slices, cascades, forward
        // linear_depth) inverts depth with the Vulkan convention, and a GL
        // projection put fragments in the wrong slice near the camera.
        Mat4::perspective_rh(self.fov, self.aspect_ratio, self.near_plane, self.far_plane)
    }

    fn position(&self) -> Vec3 {
        self.position
    }

    fn forward(&self) -> Vec3 {
        self.rotation * Vec3::Z
    }

    fn up(&self) -> Vec3 {
        self.rotation * Vec3::Y
    }

    fn rotation(&self) -> Quat {
        self.rotation
    }

    fn near_plane(&self) -> f32 {
        self.near_plane
    }

    fn far_plane(&self) -> f32 {
        self.far_plane
    }

    fn aspect_ratio(&self) -> f32 {
        self.aspect_ratio
    }

    fn fov(&self) -> f32 {
        self.fov
    }

    fn set_position(&mut self, position: Vec3) {
        self.position = position;
    }

    fn set_rotation(&mut self, rotation: Quat) {
        self.rotation = rotation;
    }

    fn frustum_planes(&self) -> [crate::render::scene::culling::FrustumPlane; 6] {
        self.frustum().planes
    }

    fn viewport_rect(&self) -> (f32, f32, f32, f32) {
        self.viewport
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Default for PerspectiveCamera {
    fn default() -> Self {
        Self::new(
            Vec3::new(0.0, 0.0, 5.0),
            std::f32::consts::PI / 3.0, // 60 degrees
            16.0 / 9.0,
            0.1,
            1000.0,
        )
    }
}

/// Orthographic camera
#[derive(Debug, Clone)]
pub struct OrthographicCamera {
    pub position: Vec3,
    pub rotation: Quat,
    pub left: f32,
    pub right: f32,
    pub bottom: f32,
    pub top: f32,
    pub near_plane: f32,
    pub far_plane: f32,
    /// Viewport/projection rectangle as (x, y, width, height).
    ///
    /// For orthographic cameras this maps to projection bounds: left=x, bottom=y, right=x+width, top=y+height.
    pub viewport: (f32, f32, f32, f32),
}

impl OrthographicCamera {
    pub fn new(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Self {
        Self {
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            left,
            right,
            bottom,
            top,
            near_plane: near,
            far_plane: far,
            viewport: (left, bottom, right - left, top - bottom),
        }
    }

    pub fn look_at(position: Vec3, target: Vec3, up: Vec3, size: f32, near: f32, far: f32) -> Self {
        Self::new(-size, size, -size, size, near, far)
            .with_position(position)
            .with_rotation(look_rotation(position, target, up))
    }

    pub fn with_position(mut self, position: Vec3) -> Self {
        self.position = position;
        self
    }

    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    pub fn with_viewport(mut self, x: f32, y: f32, width: f32, height: f32) -> Self {
        self.viewport = (x, y, width, height);
        self.left = x;
        self.right = x + width;
        self.bottom = y;
        self.top = y + height;
        self
    }

    pub fn set_viewport(&mut self, x: f32, width: f32, height: f32, y: f32) {
        self.left = x;
        self.right = x + width;
        self.bottom = y;
        self.top = y + height;
        self.viewport = (x, y, width, height);
    }
}

impl Camera for OrthographicCamera {
    fn view_matrix(&self) -> Mat4 {
        let forward = self.rotation * Vec3::Z;
        let up = self.rotation * Vec3::Y;
        Mat4::look_at_rh(self.position, self.position + forward, up)
    }

    fn projection_matrix(&self) -> Mat4 {
        Mat4::orthographic_rh(
            self.left,
            self.right,
            self.bottom,
            self.top,
            self.near_plane,
            self.far_plane,
        )
    }

    fn position(&self) -> Vec3 {
        self.position
    }

    fn forward(&self) -> Vec3 {
        self.rotation * Vec3::Z
    }

    fn up(&self) -> Vec3 {
        self.rotation * Vec3::Y
    }

    fn rotation(&self) -> Quat {
        self.rotation
    }

    fn near_plane(&self) -> f32 {
        self.near_plane
    }

    fn far_plane(&self) -> f32 {
        self.far_plane
    }

    fn aspect_ratio(&self) -> f32 {
        (self.right - self.left) / (self.top - self.bottom)
    }

    fn fov(&self) -> f32 {
        0.0 // Orthographic cameras don't have a FOV
    }

    fn set_position(&mut self, position: Vec3) {
        self.position = position;
    }

    fn set_rotation(&mut self, rotation: Quat) {
        self.rotation = rotation;
    }

    fn frustum_planes(&self) -> [crate::render::scene::culling::FrustumPlane; 6] {
        self.frustum().planes
    }

    fn viewport_rect(&self) -> (f32, f32, f32, f32) {
        self.viewport
    }

    fn normalized_viewport(&self, _target_width: f32, _target_height: f32) -> (f32, f32, f32, f32) {
        // Orthographic `viewport` stores projection bounds in world units
        // (left,bottom,width,height), not a render-target subrect (#107).
        // Normalizing world bounds by pixel target size is meaningless, so
        // report the full render target.
        (0.0, 0.0, 1.0, 1.0)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

impl Default for OrthographicCamera {
    fn default() -> Self {
        Self::new(-10.0, 10.0, -10.0, 10.0, 0.1, 1000.0)
    }
}

/// Camera builder
pub struct CameraBuilder {
    camera_type: CameraType,
    position: Vec3,
    rotation: Quat,
    fov: f32,
    aspect_ratio: f32,
    near: f32,
    far: f32,
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
}

/// Camera type
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraType {
    Perspective,
    Orthographic,
}

/// Camera control mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CameraMode {
    #[default]
    FirstPerson,
    ThirdPerson,
    Orbital,
}

impl CameraBuilder {
    pub fn new(camera_type: CameraType) -> Self {
        Self {
            camera_type,
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            fov: std::f32::consts::PI / 3.0,
            aspect_ratio: 16.0 / 9.0,
            near: 0.1,
            far: 1000.0,
            left: -10.0,
            right: 10.0,
            bottom: -10.0,
            top: 10.0,
        }
    }

    pub fn with_position(mut self, position: Vec3) -> Self {
        self.position = position;
        self
    }

    pub fn with_rotation(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    pub fn with_fov(mut self, fov: f32) -> Self {
        self.fov = fov;
        self
    }

    pub fn with_aspect_ratio(mut self, aspect_ratio: f32) -> Self {
        self.aspect_ratio = aspect_ratio;
        self
    }

    pub fn with_near(mut self, near: f32) -> Self {
        self.near = near;
        self
    }

    pub fn with_far(mut self, far: f32) -> Self {
        self.far = far;
        self
    }

    pub fn with_viewport(mut self, left: f32, right: f32, bottom: f32, top: f32) -> Self {
        self.left = left;
        self.right = right;
        self.bottom = bottom;
        self.top = top;
        self
    }

    pub fn build(self) -> Box<dyn Camera> {
        match self.camera_type {
            CameraType::Perspective => Box::new(
                PerspectiveCamera::new(
                    self.position,
                    self.fov,
                    self.aspect_ratio,
                    self.near,
                    self.far,
                )
                .with_rotation(self.rotation),
            ),
            CameraType::Orthographic => Box::new(
                OrthographicCamera::new(
                    self.left,
                    self.right,
                    self.bottom,
                    self.top,
                    self.near,
                    self.far,
                )
                .with_position(self.position)
                .with_rotation(self.rotation),
            ),
        }
    }
}

#[cfg(test)]
mod bug_212 {
    use super::*;

    // Bug №212: the caller's up used to be computed and thrown away
    // (`let _ = up_safe;` / `_up`), so the roll never followed it.

    #[test]
    fn look_at_rolls_with_the_callers_up() {
        // Facing straight down (forward = -Y) with up = +X: the camera's
        // local up must point along +X, not fall back to the world's Y.
        let cam = PerspectiveCamera::look_at(
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::ZERO,
            Vec3::X,
            1.0,
            1.0,
            0.1,
            100.0,
        );
        assert!((cam.forward() - Vec3::NEG_Y).length() < 1e-4);
        assert!((cam.up() - Vec3::X).length() < 1e-3);
    }

    #[test]
    fn look_at_horizon_look_keeps_the_worlds_y_up() {
        let cam = PerspectiveCamera::look_at(
            Vec3::new(0.0, 0.0, 5.0),
            Vec3::ZERO,
            Vec3::Y,
            1.0,
            1.0,
            0.1,
            100.0,
        );
        assert!((cam.forward() - Vec3::NEG_Z).length() < 1e-4);
        assert!((cam.up() - Vec3::Y).length() < 1e-3);
    }

    #[test]
    fn look_at_up_parallel_to_forward_degrades_to_a_pickable_axis() {
        // Looking straight down with up = Y — the degenerate case. The roll
        // axis falls back (X here), but stays finite and orthogonal, and
        // forward is exact.
        let cam = PerspectiveCamera::look_at(
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::ZERO,
            Vec3::Y,
            1.0,
            1.0,
            0.1,
            100.0,
        );
        assert!((cam.forward() - Vec3::NEG_Y).length() < 1e-4);
        let up = cam.up();
        assert!(up.is_finite() && (up.length() - 1.0).abs() < 1e-3);
        assert!(up.cross(cam.forward()).length() > 0.99);
    }

    #[test]
    fn ortho_look_at_honours_the_callers_up_too() {
        let cam = OrthographicCamera::look_at(
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::ZERO,
            Vec3::X,
            10.0,
            0.1,
            100.0,
        );
        assert!((cam.forward() - Vec3::NEG_Y).length() < 1e-4);
        assert!((cam.up() - Vec3::X).length() < 1e-3);
    }

    #[test]
    fn look_at_degenerate_directions_do_not_produce_nan() {
        let cam = PerspectiveCamera::look_at(
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::new(0.0, 10.0, 0.0),
            Vec3::Y,
            1.0,
            1.0,
            0.1,
            100.0,
        );
        assert!(cam.position.is_finite());
        assert!(cam.forward().is_finite() && cam.up().is_finite());
        assert!((cam.forward().length() - 1.0).abs() < 1e-3);
    }
}

#[cfg(test)]
mod bug_107_contract {
    use super::*;
    use glam::Vec3;

    /// The frustum against an independent oracle, not against the code it is
    /// built from (`frustum()` itself calls `Frustum::from_matrix`, so the old
    /// test compared that call with itself). The oracle is the camera's own
    /// view volume, computed from its basis and half-angles.
    #[test]
    fn camera_frustum_agrees_with_an_analytic_view_volume() {
        let cam = PerspectiveCamera::new(
            Vec3::new(0.0, 2.0, 5.0),
            std::f32::consts::PI / 3.0,
            16.0 / 9.0,
            0.1,
            500.0,
        )
        .with_rotation(Quat::from_euler(glam::EulerRot::YXZ, 0.3, -0.1, 0.0));
        let frustum = cam.frustum();

        let forward = cam.forward();
        let up = cam.up();
        let right = up.cross(forward);
        let tan_half = (cam.fov() * 0.5).tan();
        let inside = |point: Vec3| {
            let relative = point - cam.position();
            let depth = relative.dot(forward);
            if depth < cam.near_plane() || depth > cam.far_plane() {
                return false;
            }
            let half_height = depth * tan_half;
            let half_width = half_height * cam.aspect_ratio();
            relative.dot(right).abs() <= half_width && relative.dot(up).abs() <= half_height
        };

        let mut checked = 0;
        for depth in [0.05_f32, 0.2, 1.0, 5.0, 50.0, 120.0, 400.0] {
            // Kept away from exactly 1.0: the box has its own extent, and a
            // point on the boundary is legitimately both answers.
            for x in [0.0_f32, 0.5, 0.9, 1.1, 1.5] {
                for y in [0.0_f32, 0.5, 0.9, 1.1, 1.5] {
                    let half_height = depth * tan_half;
                    let half_width = half_height * cam.aspect_ratio();
                    let point = cam.position()
                        + forward * depth
                        + right * (x * half_width)
                        + up * (y * half_height);
                    let boxed = crate::render::scene::culling::Aabb::new(
                        point - Vec3::splat(1e-4),
                        point + Vec3::splat(1e-4),
                    );
                    assert_eq!(
                        frustum.is_visible(&boxed),
                        inside(point),
                        "disagreement at depth {depth}, offsets ({x}, {y}), point {point:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 100);
    }

    #[test]
    fn camera_frustum_culls_like_scene_culling() {
        let cam = PerspectiveCamera::look_at(
            Vec3::new(0.0, 0.0, 10.0),
            Vec3::ZERO,
            Vec3::Y,
            std::f32::consts::PI / 3.0,
            1.0,
            0.1,
            100.0,
        );
        let frustum = cam.frustum();
        let inside = crate::render::scene::culling::Aabb::new(
            Vec3::new(-1.0, -1.0, -1.0),
            Vec3::new(1.0, 1.0, 1.0),
        );
        let behind = crate::render::scene::culling::Aabb::new(
            Vec3::new(-1.0, -1.0, 20.0),
            Vec3::new(1.0, 1.0, 22.0),
        );
        assert!(frustum.is_visible(&inside));
        assert!(!frustum.is_visible(&behind));
    }

    #[test]
    fn perspective_normalized_viewport_contract() {
        let cam = PerspectiveCamera::default();
        assert_eq!(
            cam.normalized_viewport(1920.0, 1080.0),
            (0.0, 0.0, 1.0, 1.0)
        );

        let cam = PerspectiveCamera::default().with_viewport(100.0, 50.0, 400.0, 200.0);
        let (x, y, w, h) = cam.normalized_viewport(800.0, 400.0);
        assert!((x - 0.125).abs() < 1e-6);
        assert!((y - 0.125).abs() < 1e-6);
        assert!((w - 0.5).abs() < 1e-6);
        assert!((h - 0.5).abs() < 1e-6);
    }

    /// The viewport is an interval: a sub-rect starting near the right edge
    /// must be clipped so `x + w` stays inside the target. Clamping x and w
    /// separately let it run past 1.
    #[test]
    fn normalized_viewport_clamps_the_interval_not_each_coordinate() {
        let cam = PerspectiveCamera::default().with_viewport(700.0, 900.0, 400.0, 400.0);
        let (x, y, w, h) = cam.normalized_viewport(800.0, 1000.0);
        assert!((x - 0.875).abs() < 1e-6, "x {x}");
        assert!((w - 0.125).abs() < 1e-6, "w {w}");
        assert!(x + w <= 1.0 + 1e-6, "x + w = {}", x + w);
        assert!((y - 0.9).abs() < 1e-6, "y {y}");
        assert!((h - 0.1).abs() < 1e-6, "h {h}");
        assert!(y + h <= 1.0 + 1e-6, "y + h = {}", y + h);
    }

    #[test]
    fn orthographic_normalized_viewport_is_full_target() {
        // Ortho viewport stores projection bounds in world units, not a render-target
        // subrect, so normalized_viewport must not divide world units by pixels (#107).
        let cam = OrthographicCamera::new(-10.0, 10.0, -5.0, 5.0, 0.1, 100.0);
        assert_eq!(
            cam.normalized_viewport(1920.0, 1080.0),
            (0.0, 0.0, 1.0, 1.0)
        );
        assert_eq!(cam.viewport_rect(), (-10.0, -5.0, 20.0, 10.0));
    }

    #[test]
    fn orthographic_zoom_keeps_viewport_in_sync() {
        use crate::render::camera::CameraController;

        let mut ctrl = CameraController::new(Box::new(OrthographicCamera::new(
            -10.0, 10.0, -10.0, 10.0, 0.1, 100.0,
        )));
        ctrl.handle_mouse_wheel(1.0);

        let cam = ctrl
            .camera()
            .as_any()
            .downcast_ref::<OrthographicCamera>()
            .expect("orthographic camera");
        let (vx, vy, vw, vh) = cam.viewport_rect();
        assert!((vx - cam.left).abs() < 1e-6, "viewport x desynced");
        assert!((vy - cam.bottom).abs() < 1e-6, "viewport y desynced");
        assert!(
            (vw - (cam.right - cam.left)).abs() < 1e-6,
            "viewport w desynced"
        );
        assert!(
            (vh - (cam.top - cam.bottom)).abs() < 1e-6,
            "viewport h desynced"
        );
        // Zoom changed bounds, so viewport must not be the original default.
        assert!(vw < 20.0, "zoom should have reduced width, got {vw}");
    }
}
