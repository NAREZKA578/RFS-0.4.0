//! Camera Controller
//!
//! **CLIENT-SIDE; THE MOVEMENT SNAPSHOT IS WHAT THE SERVER SIMULATES**
//!
//! Handles camera movement and control. The controller itself never touches
//! the wire: the game loop reads [`CameraController::movement`] every frame
//! and feeds it to the net bridge's input packet, so the ship moves on the
//! server the way the camera moves here.

use super::camera::{Camera, CameraMode, OrthographicCamera, PerspectiveCamera};
use glam::{Quat, Vec3};
use std::time::Duration;

/// Camera controller
pub struct CameraController {
    /// Camera being controlled
    camera: Box<dyn Camera>,
    /// Movement speed
    pub move_speed: f32,
    /// Rotation speed
    pub rotate_speed: f32,
    /// Zoom speed (for orthographic cameras)
    pub zoom_speed: f32,
    /// Current rotation (for FPS-style control)
    pub yaw: f32,
    pub pitch: f32,
    /// Mouse sensitivity, in radians per raw mouse count (not per pixel)
    pub mouse_sensitivity: f32,
    /// Invert Y axis
    pub invert_y: bool,
    /// Movement state
    movement: CameraMovement,
    /// Is the camera being controlled
    pub enabled: bool,
    /// Camera control mode
    pub mode: CameraMode,
    /// Orbital target (for orbital mode)
    pub orbital_target: Vec3,
    /// Orbital distance (for orbital mode)
    pub orbital_distance: f32,
}

/// Camera movement state
#[derive(Debug, Clone, Default)]
pub struct CameraMovement {
    pub forward: bool,
    pub backward: bool,
    pub left: bool,
    pub right: bool,
    pub up: bool,
    pub down: bool,
    pub rotate_left: bool,
    pub rotate_right: bool,
    pub rotate_up: bool,
    pub rotate_down: bool,
}

impl CameraController {
    pub fn new(camera: Box<dyn Camera>) -> Self {
        Self {
            camera,
            move_speed: 5.0,
            rotate_speed: 1.5,
            zoom_speed: 1.0,
            yaw: 0.0,
            pitch: 0.0,
            // Raw counts, not cursor pixels: 0.0012 rad/count is roughly
            // 5 inches per full turn on a 1000 DPI mouse. The old 0.003 was
            // tuned for pixel deltas and spins far too fast for raw input.
            mouse_sensitivity: 0.0012,
            invert_y: false,
            movement: CameraMovement::default(),
            enabled: true,
            mode: CameraMode::FirstPerson,
            orbital_target: Vec3::ZERO,
            orbital_distance: 10.0,
        }
    }

    pub fn with_camera(mut self, camera: Box<dyn Camera>) -> Self {
        self.camera = camera;
        self
    }

    pub fn with_move_speed(mut self, speed: f32) -> Self {
        self.move_speed = speed;
        self
    }

    pub fn with_rotate_speed(mut self, speed: f32) -> Self {
        self.rotate_speed = speed;
        self
    }

    pub fn with_zoom_speed(mut self, speed: f32) -> Self {
        self.zoom_speed = speed;
        self
    }

    pub fn with_mouse_sensitivity(mut self, sensitivity: f32) -> Self {
        self.mouse_sensitivity = sensitivity;
        self
    }

    pub fn with_invert_y(mut self, invert: bool) -> Self {
        self.invert_y = invert;
        self
    }

    /// Get the camera
    pub fn camera(&self) -> &dyn Camera {
        &*self.camera
    }

    /// Get mutable camera
    pub fn camera_mut(&mut self) -> &mut Box<dyn Camera> {
        &mut self.camera
    }

    /// A snapshot of the held movement keys.
    ///
    /// The server input packet has to mirror what the player sees the camera
    /// do — the same flags this controller integrates — so the loop reads
    /// them here instead of tracking a second, drifting set.
    pub fn movement(&self) -> CameraMovement {
        self.movement.clone()
    }

    /// Integrate the rotation keys into `yaw`/`pitch`, clamped.
    ///
    /// Shared by every mode: looking around is the same gesture whether the
    /// camera itself or a focus point moves.
    fn integrate_look(&mut self, delta_seconds: f32) {
        // The signs match `handle_mouse`: positive yaw looks left and positive
        // pitch looks down, so turning right is -yaw and looking up is -pitch.
        // Before this the arrow keys turned the opposite way to the mouse they
        // sit next to.
        if self.movement.rotate_left {
            self.yaw += self.rotate_speed * delta_seconds;
        }
        if self.movement.rotate_right {
            self.yaw -= self.rotate_speed * delta_seconds;
        }
        if self.movement.rotate_up {
            self.pitch -=
                self.rotate_speed * delta_seconds * if self.invert_y { -1.0 } else { 1.0 };
        }
        if self.movement.rotate_down {
            self.pitch +=
                self.rotate_speed * delta_seconds * if self.invert_y { -1.0 } else { 1.0 };
        }

        // Clamp pitch
        self.pitch = self.pitch.clamp(-1.5, 1.5); // ~86 degrees up/down
    }

    /// The orientation `yaw`/`pitch` describe, in the cameras' convention
    /// (`forward = rotation * Vec3::Z`).
    fn look_rotation(&self) -> Quat {
        Quat::from_euler(glam::EulerRot::YXZ, self.yaw, self.pitch, 0.0)
    }

    /// Update the camera based on input and time
    pub fn update(&mut self, delta_time: Duration) {
        if !self.enabled {
            return;
        }

        let delta_seconds = delta_time.as_secs_f32();
        self.integrate_look(delta_seconds);
        self.camera.set_rotation(self.look_rotation());

        // Handle movement
        let forward = self.camera.forward();
        let right = self.camera.right();
        let up = self.camera.up();

        let mut move_dir = Vec3::ZERO;

        if self.movement.forward {
            move_dir += forward;
        }
        if self.movement.backward {
            move_dir -= forward;
        }
        if self.movement.left {
            move_dir -= right;
        }
        if self.movement.right {
            move_dir += right;
        }
        if self.movement.up {
            move_dir += up;
        }
        if self.movement.down {
            move_dir -= up;
        }

        // Normalize and scale
        if move_dir != Vec3::ZERO {
            move_dir = move_dir.normalize();
            let position = self.camera.position();
            self.camera
                .set_position(position + move_dir * self.move_speed * delta_seconds);
        }
    }

    /// Handle mouse input
    pub fn handle_mouse(&mut self, dx: f32, dy: f32) {
        if !self.enabled {
            return;
        }

        self.yaw -= dx * self.mouse_sensitivity;
        self.pitch += dy * self.mouse_sensitivity * if self.invert_y { -1.0 } else { 1.0 };

        // Clamp pitch
        self.pitch = self.pitch.clamp(-1.5, 1.5);

        // Apply rotation
        let rotation = Quat::from_euler(glam::EulerRot::YXZ, self.yaw, self.pitch, 0.0);
        self.camera.set_rotation(rotation);
    }

    /// Handle keyboard input
    pub fn handle_keyboard(&mut self, key: CameraKey, pressed: bool) {
        if !self.enabled {
            return;
        }

        match key {
            CameraKey::Forward => self.movement.forward = pressed,
            CameraKey::Backward => self.movement.backward = pressed,
            CameraKey::Left => self.movement.left = pressed,
            CameraKey::Right => self.movement.right = pressed,
            CameraKey::Up => self.movement.up = pressed,
            CameraKey::Down => self.movement.down = pressed,
            CameraKey::RotateLeft => self.movement.rotate_left = pressed,
            CameraKey::RotateRight => self.movement.rotate_right = pressed,
            CameraKey::RotateUp => self.movement.rotate_up = pressed,
            CameraKey::RotateDown => self.movement.rotate_down = pressed,
        }
    }

    /// Handle mouse wheel (for zoom)
    pub fn handle_mouse_wheel(&mut self, delta: f32) {
        if !self.enabled {
            return;
        }

        // For orthographic cameras, adjust the viewport
        if let Some(camera) = self
            .camera
            .as_any_mut()
            .downcast_mut::<OrthographicCamera>()
        {
            let current_size = camera.right - camera.left;
            let new_size = (current_size - delta * self.zoom_speed * 0.1).max(0.1);
            let center = (camera.left + camera.right) / 2.0;
            camera.left = center - new_size / 2.0;
            camera.right = center + new_size / 2.0;

            let current_height = camera.top - camera.bottom;
            let new_height = (current_height - delta * self.zoom_speed * 0.1).max(0.1);
            let center_y = (camera.bottom + camera.top) / 2.0;
            camera.bottom = center_y - new_height / 2.0;
            camera.top = center_y + new_height / 2.0;
            // Keep the projection-bounds viewport in sync (#107).
            camera.viewport = (
                camera.left,
                camera.bottom,
                camera.right - camera.left,
                camera.top - camera.bottom,
            );
        }
    }

    /// Enable the controller
    pub fn enable(&mut self) {
        self.enabled = true;
    }

    /// Disable the controller
    pub fn disable(&mut self) {
        self.enabled = false;
    }

    /// Reset the controller
    pub fn reset(&mut self) {
        self.yaw = 0.0;
        self.pitch = 0.0;
        self.movement = CameraMovement::default();
    }

    /// Set camera mode
    pub fn set_mode(&mut self, mode: CameraMode) {
        self.mode = mode;
    }

    /// Get camera mode
    pub fn mode(&self) -> CameraMode {
        self.mode
    }

    /// Set orbital target
    pub fn set_orbital_target(&mut self, target: Vec3) {
        self.orbital_target = target;
    }

    /// Set orbital distance
    pub fn set_orbital_distance(&mut self, distance: f32) {
        self.orbital_distance = distance.max(0.1);
    }

    /// Update camera based on mode
    pub fn update_with_mode(&mut self, delta_time: Duration) {
        match self.mode {
            CameraMode::FirstPerson => self.update(delta_time),
            CameraMode::ThirdPerson => self.update_third_person(delta_time),
            CameraMode::Orbital => self.update_orbital(delta_time),
        }
    }

    /// Third person: the camera trails a focus point at `orbital_distance`.
    ///
    /// Unlike first person, the movement keys move the focus, not the camera:
    /// the camera stays behind it along the look direction. That is the whole
    /// difference between the two modes, and calling `update` here made them
    /// literally the same mode.
    fn update_third_person(&mut self, delta_time: Duration) {
        if !self.enabled {
            return;
        }
        let delta_seconds = delta_time.as_secs_f32();
        self.integrate_look(delta_seconds);
        let rotation = self.look_rotation();
        let forward = rotation * Vec3::Z;
        let right = rotation * Vec3::X;

        let mut move_dir = Vec3::ZERO;
        if self.movement.forward {
            move_dir += forward;
        }
        if self.movement.backward {
            move_dir -= forward;
        }
        if self.movement.left {
            move_dir -= right;
        }
        if self.movement.right {
            move_dir += right;
        }
        if self.movement.up {
            move_dir += Vec3::Y;
        }
        if self.movement.down {
            move_dir -= Vec3::Y;
        }
        if move_dir != Vec3::ZERO {
            self.orbital_target += move_dir.normalize() * self.move_speed * delta_seconds;
        }

        let distance = self.orbital_distance.max(0.1);
        self.camera
            .set_position(self.orbital_target - forward * distance);
        self.camera.set_rotation(rotation);
    }

    /// Orbital: the camera circles `orbital_target` at `orbital_distance`.
    ///
    /// The rotation is the same yaw/pitch orientation the mirror builds, so
    /// the scene's camera and this one cannot drift apart. The old
    /// `from_rotation_arc` had an arbitrary roll and ignored pitch's sign
    /// convention.
    fn update_orbital(&mut self, delta_time: Duration) {
        if !self.enabled {
            return;
        }
        self.integrate_look(delta_time.as_secs_f32());
        let rotation = self.look_rotation();
        let forward = rotation * Vec3::Z;
        let distance = self.orbital_distance.max(0.1);
        self.camera
            .set_position(self.orbital_target - forward * distance);
        self.camera.set_rotation(rotation);
    }
}

impl Default for CameraController {
    fn default() -> Self {
        Self::new(Box::new(PerspectiveCamera::default()))
    }
}

/// Camera keys
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraKey {
    Forward,
    Backward,
    Left,
    Right,
    Up,
    Down,
    RotateLeft,
    RotateRight,
    RotateUp,
    RotateDown,
}

/// Camera controller builder
pub struct CameraControllerBuilder {
    controller: CameraController,
}

#[cfg(test)]
mod mode_tests {
    use super::*;
    use crate::render::camera::camera::CameraMode;
    use crate::render::camera::PerspectiveCamera;

    fn controller() -> CameraController {
        CameraController::new(Box::new(PerspectiveCamera::new(
            Vec3::ZERO,
            std::f32::consts::FRAC_PI_3,
            1.0,
            0.1,
            100.0,
        )))
    }

    /// Third person used to call first person's update: the two modes were
    /// one. In third person the camera trails the focus instead of being the
    /// moved object.
    #[test]
    fn third_person_trails_the_moved_focus_instead_of_moving_the_camera() {
        let mut first = controller();
        first.handle_keyboard(CameraKey::Forward, true);
        first.update_with_mode(Duration::from_millis(100));
        let first_position = first.camera().position();

        let mut third = controller();
        third.set_mode(CameraMode::ThirdPerson);
        third.set_orbital_distance(5.0);
        third.handle_keyboard(CameraKey::Forward, true);
        third.update_with_mode(Duration::from_millis(100));
        let third_position = third.camera().position();

        assert!(
            !third_position.abs_diff_eq(first_position, 1e-5),
            "third person must not be first person: both moved the camera to {first_position:?}"
        );
        // The focus moved 0.5 forward (+Z at identity) and the camera sits
        // five behind it.
        assert!(
            third_position.abs_diff_eq(Vec3::new(0.0, 0.0, -4.5), 1e-4),
            "got {third_position:?}"
        );
    }

    /// Orbital's rotation used to come from `from_rotation_arc`, which is not
    /// the yaw/pitch orientation the scene mirror rebuilds. It is now the same
    /// euler rotation.
    #[test]
    fn orbital_rotation_is_the_yaw_pitch_orientation() {
        let mut orbital = controller();
        orbital.set_mode(CameraMode::Orbital);
        orbital.handle_mouse(120.0, 40.0);
        orbital.update_with_mode(Duration::from_millis(16));
        let expected = Quat::from_euler(glam::EulerRot::YXZ, orbital.yaw, orbital.pitch, 0.0);
        assert!(
            orbital.camera().rotation().abs_diff_eq(expected, 1e-5),
            "orbital rotation {:?} != yaw/pitch {:?}",
            orbital.camera().rotation(),
            expected
        );
        // It looks at the target: the forward axis points from the camera to it.
        let toward = (orbital.orbital_target - orbital.camera().position()).normalize();
        assert!(
            orbital.camera().forward().abs_diff_eq(toward, 1e-4),
            "the orbital camera must face its target"
        );
    }
}

// The mode tests above predate this builder; they are a test module followed
// by an impl only because of where they were appended. The lint is stylistic,
// and moving the whole module is churn with no behaviour change.
#[allow(clippy::items_after_test_module)]
impl CameraControllerBuilder {
    pub fn new(camera: Box<dyn Camera>) -> Self {
        Self {
            controller: CameraController::new(camera),
        }
    }

    pub fn with_move_speed(mut self, speed: f32) -> Self {
        self.controller.move_speed = speed;
        self
    }

    pub fn with_rotate_speed(mut self, speed: f32) -> Self {
        self.controller.rotate_speed = speed;
        self
    }

    pub fn with_zoom_speed(mut self, speed: f32) -> Self {
        self.controller.zoom_speed = speed;
        self
    }

    pub fn with_mouse_sensitivity(mut self, sensitivity: f32) -> Self {
        self.controller.mouse_sensitivity = sensitivity;
        self
    }

    pub fn with_invert_y(mut self, invert: bool) -> Self {
        self.controller.invert_y = invert;
        self
    }

    pub fn enabled(mut self, enabled: bool) -> Self {
        self.controller.enabled = enabled;
        self
    }

    pub fn build(self) -> CameraController {
        self.controller
    }
}
