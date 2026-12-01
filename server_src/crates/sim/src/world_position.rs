//! Stage II: sim-local f64 authority for world positions.
//!
//! The wire and the shared entity structs are f32 (A12 is still an owner
//! decision, and `PROTOCOL_VERSION` is unchanged). That does not force the
//! simulation to accumulate in f32. A fast shell integrated tick after tick
//! loses a little distance every time it rounds back to f32; over a long
//! flight the error is visible in where the shell lands.
//!
//! [`WorldPosition`] is the authoritative accumulator. The f32 `Vec3f` on a
//! projectile is a published view of it: ingest converts once on spawn, each
//! tick adds the f32 step in f64, and publication converts back once. Nothing
//! here leaks into `rfs_core`, a packet, or the protocol version.

use rfs_core::math::Vec3f;

/// An f64 world-space position, owned by the simulation only.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorldPosition {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl WorldPosition {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub const fn new(x: f64, y: f64, z: f64) -> Self {
        Self { x, y, z }
    }

    /// The single ingestion boundary: an f32 arrived from data or from a
    /// caller, and from now on the simulation accumulates in f64.
    pub fn from_vec3(value: Vec3f) -> Self {
        Self::new(value.x as f64, value.y as f64, value.z as f64)
    }

    /// The single publication boundary: callers and wire types see f32.
    pub fn to_vec3(self) -> Vec3f {
        Vec3f::new(self.x as f32, self.y as f32, self.z as f32)
    }

    /// Add one simulation step without rounding the accumulated position to
    /// f32. The step itself is f32 because the integrators are f32; keeping the
    /// sum in f64 is precisely what stops the per-tick rounding from piling up.
    pub fn plus(self, delta: Vec3f) -> Self {
        Self::new(
            self.x + delta.x as f64,
            self.y + delta.y as f64,
            self.z + delta.z as f64,
        )
    }

    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

impl From<Vec3f> for WorldPosition {
    fn from(value: Vec3f) -> Self {
        Self::from_vec3(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ingestion_and_publication_are_exact_for_ordinary_positions() {
        let original = Vec3f::new(123.5, -4.25, 0.0);
        assert_eq!(WorldPosition::from_vec3(original).to_vec3(), original);
    }

    /// The negative control for the whole f64 seam: repeated f32 steps must
    /// not be the accumulator. `0.01` added 10_000 times is 100.0 in f64 and
    /// drifts in f32.
    #[test]
    fn ten_thousand_small_steps_do_not_lose_their_distance() {
        let mut exact = WorldPosition::ZERO;
        let mut rounded = Vec3f::ZERO;
        for _ in 0..10_000 {
            exact = exact.plus(Vec3f::new(0.01, 0.0, 0.0));
            rounded += Vec3f::new(0.01, 0.0, 0.0);
        }
        // 0.01f32 is not exactly a hundredth; ten thousand identical steps are
        // summed EXACTLY in f64, while the f32 path rounds after every step.
        let expected = 10_000.0_f64 * f64::from(0.01_f32);
        assert_eq!(exact.x, expected, "the accumulator is not f64");
        assert_eq!(exact.to_vec3().x, expected as f32);
        assert_ne!(
            f64::from(rounded.x),
            expected,
            "this control needs a step size that actually drifts in f32"
        );
    }
}
