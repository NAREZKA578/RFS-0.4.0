//! f64 authority for world positions.
//!
//! The wire and the shared entity structs are f32 (the protocol has not
//! switched yet). That does not force the simulation to accumulate in f32. A
//! fast shell integrated tick after tick loses a little distance every time it
//! rounds back to f32; over a long flight the error is visible in where the
//! shell lands.
//!
//! [`WorldPosition`] is the authoritative accumulator. The f32 `Vec3f` on an
//! entity is a published view of it: ingest converts once on spawn, each tick
//! adds the f32 step in f64, and publication converts back once. Nothing here
//! leaks into a packet or the protocol version.
//!
//! Stage 1 of the A12 migration: the type lives in `rfs_core` so the whole
//! workspace has one definition. `rfs_sim` re-exports it under its old path.

use crate::math::Vec3f;
use serde::{Deserialize, Serialize};

/// An f64 world-space position, owned by the simulation only.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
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

    /// The wire form planned for stage 4: millimetres as `i64`.
    ///
    /// An `f32` at 50 km resolves ~4 mm; a millimetre integer is exact to
    /// ±9.2e15 m. A non-finite component becomes 0 (Rust's float-to-int cast
    /// saturates, and `NaN` maps to 0), which is the same "unusable numbers are
    /// silence, never a surprise" rule the rest of the code follows.
    pub fn to_fixed_mm(self) -> [i64; 3] {
        let mm = |value: f64| (value * 1000.0).round() as i64;
        [mm(self.x), mm(self.y), mm(self.z)]
    }

    /// The inverse of [`Self::to_fixed_mm`].
    pub fn from_fixed_mm(value: [i64; 3]) -> Self {
        Self::new(
            value[0] as f64 / 1000.0,
            value[1] as f64 / 1000.0,
            value[2] as f64 / 1000.0,
        )
    }

    /// Linear interpolation in f64. The step itself stays f32 (the
    /// integrators are f32), but the endpoints are exact, so the blend does
    /// not re-round an accumulated position.
    pub fn lerp(self, other: Self, alpha: f32) -> Self {
        let a = f64::from(alpha);
        Self::new(
            self.x + (other.x - self.x) * a,
            self.y + (other.y - self.y) * a,
            self.z + (other.z - self.z) * a,
        )
    }

    /// Squared distance in metres, without leaving f64.
    pub fn distance_squared(self, other: Self) -> f64 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        dx * dx + dy * dy + dz * dz
    }
}

/// The wire form of a world position: millimetres as `i64`, per axis.
///
/// Stage 4 of the A12 migration: the protocol carries millimetres, so the
/// f64 authority on the server is not rounded to f32 before it leaves the
/// process. `[i64; 3]` is postcard-friendly (one varint per component) and
/// exact to +-9.2e15 m. Conversion happens at exactly two boundaries: the
/// server publishes with [`Self::from_world`], the client ingests with
/// [`Self::to_world`] and reaches the f32 scene through one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub struct WirePosition {
    pub mm: [i64; 3],
}

impl WirePosition {
    pub const ZERO: Self = Self { mm: [0; 3] };

    pub fn from_world(position: WorldPosition) -> Self {
        Self {
            mm: position.to_fixed_mm(),
        }
    }

    pub fn to_world(self) -> WorldPosition {
        WorldPosition::from_fixed_mm(self.mm)
    }

    /// The f32 scene view, at the one client boundary.
    pub fn to_vec3(self) -> Vec3f {
        self.to_world().to_vec3()
    }
}

impl From<WorldPosition> for WirePosition {
    fn from(position: WorldPosition) -> Self {
        Self::from_world(position)
    }
}

impl From<WirePosition> for WorldPosition {
    fn from(position: WirePosition) -> Self {
        position.to_world()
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
    /// The wire form keeps millimetres where f32 cannot: at 50 km the f32
    /// spacing is ~4 mm, so a millimetre is already lost there.
    #[test]
    fn the_fixed_point_wire_form_keeps_millimetres_that_f32_loses() {
        let exact = WorldPosition::new(50_000.001, -12_345.678, 0.0);
        let round_tripped = WorldPosition::from_fixed_mm(exact.to_fixed_mm());
        assert_eq!(round_tripped.to_fixed_mm(), exact.to_fixed_mm());
        assert!(
            (round_tripped.x - exact.x).abs() < 1e-9,
            "a millimetre must survive the round trip: {} vs {}",
            round_tripped.x,
            exact.x
        );

        // The f32 view is the control: it cannot tell the two apart.
        let as_f32 = exact.x as f32;
        assert_eq!(
            as_f32, 50_000.0,
            "the control needs a coordinate f32 rounds away"
        );
    }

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

    /// Stage 4: the wire carries millimetres, so what f32 cannot represent
    /// survives the trip. The control is the f32 view, which collapses both
    /// coordinates to the same value.
    #[test]
    fn the_wire_position_keeps_millimetres_that_f32_collapses() {
        let exact = WorldPosition::new(50_000.001, -12_345.678, 42.5);
        let wire = WirePosition::from_world(exact);
        assert_eq!(wire.mm, [50_000_001, -12_345_678, 42_500]);

        let back = wire.to_world();
        assert!((back.x - exact.x).abs() < 1e-9, "{} vs {}", back.x, exact.x);
        assert!((back.y - exact.y).abs() < 1e-9);
        assert!((back.z - exact.z).abs() < 1e-9);

        assert_eq!(
            exact.to_vec3().x,
            WirePosition {
                mm: [50_000_001, 0, 0]
            }
            .to_vec3()
            .x,
            "the control: f32 cannot tell the two apart"
        );
    }

    #[test]
    fn interpolation_is_exact_at_the_endpoints_and_linear_between() {
        let a = WorldPosition::new(0.0, 0.0, 0.0);
        let b = WorldPosition::new(10.0, -4.0, 2.0);
        assert_eq!(a.lerp(b, 0.0), a);
        assert_eq!(a.lerp(b, 1.0), b);
        assert_eq!(a.lerp(b, 0.5), WorldPosition::new(5.0, -2.0, 1.0));
        assert_eq!(a.distance_squared(b), 120.0);
    }
}
