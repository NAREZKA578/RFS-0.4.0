//! The collision system: object registry, broadphase wiring and the step loop.

use rfs_core::entity::EntityId;
use rfs_core::math::{Transform, Vec3f};
use smallvec::SmallVec;

use super::broadphase::Broadphase;
use super::geometry::object_bounds;
use super::types::{CollisionConfig, CollisionObject, CollisionResult};

pub struct CollisionSystem {
    pub(super) config: CollisionConfig,
    pub(super) objects: Vec<CollisionObject>,
    pub(super) broadphase: Broadphase,
    pub(super) contacts: Vec<CollisionResult>,
}

impl CollisionSystem {
    pub fn new(config: CollisionConfig) -> Self {
        Self {
            config,
            objects: Vec::new(),
            broadphase: Broadphase::new(),
            contacts: Vec::new(),
        }
    }

    pub fn add_object(&mut self, object: CollisionObject) {
        let id = object.entity_id;
        let bounds = object_bounds(object.transform, &object.shapes);
        self.objects.push(object);
        self.broadphase.add_object(id, bounds);
    }

    pub fn remove_object(&mut self, entity_id: EntityId) {
        self.objects.retain(|o| o.entity_id != entity_id);
        self.broadphase.remove_object(entity_id);
    }

    pub fn update_object(
        &mut self,
        entity_id: EntityId,
        transform: Transform,
        velocity: Vec3f,
        angular_velocity: Vec3f,
    ) {
        if let Some(obj) = self.objects.iter_mut().find(|o| o.entity_id == entity_id) {
            obj.transform = transform;
            obj.velocity = velocity;
            obj.angular_velocity = angular_velocity;
            let bounds = object_bounds(transform, &obj.shapes);
            self.broadphase.update_object(entity_id, bounds);
        }
    }

    pub fn step(&mut self) -> Vec<CollisionResult> {
        self.contacts.clear();

        let pairs = self.broadphase.get_pairs(&self.objects);

        for (idx_a, idx_b) in pairs {
            let obj_a = &self.objects[idx_a];
            let obj_b = &self.objects[idx_b];

            if !self.should_collide(obj_a, obj_b) {
                continue;
            }

            if let Some(result) = self.narrow_phase(obj_a, obj_b) {
                self.contacts.push(result);
            }
        }

        self.resolve_contacts();
        self.contacts.clone()
    }

    fn should_collide(&self, a: &CollisionObject, b: &CollisionObject) -> bool {
        (a.collision_layers & b.collision_mask) != 0 && (b.collision_layers & a.collision_mask) != 0
    }

    fn narrow_phase(&self, a: &CollisionObject, b: &CollisionObject) -> Option<CollisionResult> {
        let mut contacts = SmallVec::new();
        let mut max_penetration: f32 = 0.0;
        let mut avg_normal = Vec3f::ZERO;

        for (i, shape_a) in a.shapes.iter().enumerate() {
            for (j, shape_b) in b.shapes.iter().enumerate() {
                if let Some(contact) = self.shape_vs_shape(a, shape_a, i, b, shape_b, j) {
                    max_penetration = max_penetration.max(contact.penetration);
                    avg_normal += contact.normal;
                    contacts.push(contact);
                }
            }
        }

        if contacts.is_empty() {
            return None;
        }

        avg_normal = avg_normal.normalize();

        Some(CollisionResult {
            object_a: a.entity_id,
            object_b: b.entity_id,
            contacts,
            normal: avg_normal,
            penetration: max_penetration,
        })
    }
}
