//! Public data types of the collision API.

use rfs_core::entity::EntityId;
use rfs_core::math::{Transform, Vec3f};
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionConfig {
    pub max_collision_depth: f32,
    pub restitution: f32,
    pub friction: f32,
    pub max_penetration_correction: f32,
    pub collision_margin: f32,
}

impl Default for CollisionConfig {
    fn default() -> Self {
        Self {
            max_collision_depth: 10.0,
            restitution: 0.3,
            friction: 0.6,
            max_penetration_correction: 1.0,
            collision_margin: 0.05,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionShape {
    pub shape_type: CollisionShapeType,
    pub half_extents: Vec3f,
    pub radius: f32,
    pub height: f32,
    pub local_transform: Transform,
}

/// Bug №726: the shapes the narrow phase and the raycast actually solve.
///
/// The enum used to also list `Cylinder = 3`, `ConvexHull = 4` and
/// `TriangleMesh = 5`. No narrow-phase pairing matched them, no raycast
/// handled them, and nothing anywhere in server_src constructed a shape with
/// them — so a constructor, if anyone had called one, would have quietly
/// produced an object that never collides and never gets hit, which is the
/// worst failure mode a collision type has. Listed-but-unhandled is not an
/// extension point, it is a trap: they are removed until an implementation
/// exists.
///
/// The discriminants `3..=5` stay retired, deliberately not reused: these
/// values have existed on the wire, and an old serialized shape with one of
/// them must now fail deserialization — the honest answer — rather than
/// reattach silently to whatever gets added next. New variants continue the
/// sequence when they are actually implemented.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CollisionShapeType {
    Box = 0,
    Sphere = 1,
    Capsule = 2,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionObject {
    pub entity_id: EntityId,
    pub shapes: Vec<CollisionShape>,
    pub transform: Transform,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub mass: f32,
    pub is_static: bool,
    pub collision_layers: u32,
    pub collision_mask: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContactPoint {
    pub point_a: Vec3f,
    pub point_b: Vec3f,
    pub normal: Vec3f,
    pub penetration: f32,
    pub shape_a: usize,
    pub shape_b: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollisionResult {
    pub object_a: EntityId,
    pub object_b: EntityId,
    pub contacts: SmallVec<[ContactPoint; 4]>,
    pub normal: Vec3f,
    pub penetration: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaycastHit {
    pub entity_id: EntityId,
    pub shape_index: usize,
    pub distance: f32,
    pub point: Vec3f,
    pub normal: Vec3f,
}
