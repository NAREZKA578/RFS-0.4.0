//! Scene
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::components::{CameraComponent, LightComponent, Renderable};
use super::entity::Entity;
use crate::render::core::RenderContext;
use crate::render::scene::culling::{Aabb, Frustum};
use glam::{Mat4, Vec3};
use std::collections::HashMap;
use std::time::Duration;

/// Scene contains all entities and manages rendering
pub struct Scene {
    /// All entities in the scene
    entities: Vec<Entity>,
    /// Entity map for quick lookup
    entity_map: HashMap<usize, usize>, // entity_id -> index in entities
    /// Next entity ID
    next_entity_id: usize,
    /// Active camera
    active_camera: Option<usize>, // entity_id of active camera
    /// Scene bounding box
    bounding_box: Option<Aabb>,
    /// Scene name
    name: String,
}

impl Scene {
    /// Create a new scene
    pub fn new(name: &str) -> Self {
        Self {
            entities: Vec::new(),
            entity_map: HashMap::new(),
            next_entity_id: 1,
            active_camera: None,
            bounding_box: None,
            name: name.to_string(),
        }
    }

    /// Get scene name
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Add an entity to the scene.
    ///
    /// A requested id (`EntityBuilder::with_id`) is kept when it is free
    /// instead of being silently overwritten; a taken or unset one gets the
    /// scene's next id. The scene is the only writer of a live entity's id, so
    /// `entity_map` and the entities cannot disagree.
    pub fn add_entity(&mut self, mut entity: Entity) -> usize {
        let requested = entity.id();
        let id = if requested != 0 && !self.entity_map.contains_key(&requested) {
            requested
        } else {
            self.next_entity_id
        };
        entity.assign_id(id);
        self.entities.push(entity);
        self.entity_map.insert(id, self.entities.len() - 1);
        self.next_entity_id = self.next_entity_id.max(id.saturating_add(1));
        id
    }

    /// Remove an entity from the scene
    pub fn remove_entity(&mut self, entity_id: usize) -> Option<Entity> {
        if let Some(index) = self.entity_map.remove(&entity_id) {
            let entity = self.entities.remove(index);

            // Update entity_map for entities after the removed one
            for idx in self.entity_map.values_mut() {
                if *idx > index {
                    *idx -= 1;
                }
            }

            // If this was the active camera, clear it
            if self.active_camera == Some(entity_id) {
                self.active_camera = None;
            }

            Some(entity)
        } else {
            None
        }
    }

    /// Get an entity by ID.
    ///
    /// The map's index is resolved with `get`, not `[]`: a stale mapping is a
    /// miss, never a panic in the middle of a frame.
    pub fn get_entity(&self, entity_id: usize) -> Option<&Entity> {
        self.entity_map
            .get(&entity_id)
            .and_then(|&index| self.entities.get(index))
    }

    /// Get a mutable entity by ID
    pub fn get_entity_mut(&mut self, entity_id: usize) -> Option<&mut Entity> {
        self.entity_map
            .get(&entity_id)
            .copied()
            .and_then(|index| self.entities.get_mut(index))
    }

    /// Get all entities
    pub fn entities(&self) -> &[Entity] {
        &self.entities
    }

    /// Get all entities mutably
    pub fn entities_mut(&mut self) -> &mut [Entity] {
        &mut self.entities
    }

    /// Get entity count
    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    /// Set active camera.
    ///
    /// The `CameraComponent::is_active` flag is kept in step with the scene's
    /// active id rather than being a second, unused opinion: exactly one camera
    /// component is active after this, and `get_active_camera` reads the flag
    /// back.
    pub fn set_active_camera(&mut self, entity_id: usize) {
        if !self
            .get_entity(entity_id)
            .is_some_and(|e| e.has_component::<CameraComponent>())
        {
            return;
        }
        for entity in &mut self.entities {
            let is_target = entity.id() == entity_id;
            if let Some(camera) = entity.get_component_mut::<CameraComponent>() {
                camera.set_active(is_target);
            }
        }
        self.active_camera = Some(entity_id);
    }

    /// Get active camera entity ID
    pub fn active_camera(&self) -> Option<usize> {
        self.active_camera
    }

    /// Get active camera
    pub fn get_active_camera(&self) -> Option<&CameraComponent> {
        self.active_camera
            .and_then(|id| self.get_entity(id))
            .and_then(|e| e.camera())
            // The component's own flag is the authority the setter maintains;
            // a stale scene id must not claim a camera that was deactivated.
            .filter(|camera| camera.is_active())
    }

    /// Get camera position
    pub fn camera_position(&self) -> Vec3 {
        if let Some(camera_entity_id) = self.active_camera {
            if let Some(camera_entity) = self.get_entity(camera_entity_id) {
                if let Some(transform) = camera_entity.transform() {
                    return transform.position;
                }
            }
        }
        Vec3::ZERO
    }

    /// Get camera view matrix
    pub fn camera_view_matrix(&self) -> Mat4 {
        if let Some(camera_entity_id) = self.active_camera {
            if let Some(camera_entity) = self.get_entity(camera_entity_id) {
                if let Some(camera) = camera_entity.camera() {
                    return camera.camera.view_matrix();
                }
            }
        }
        Mat4::IDENTITY
    }

    /// Get camera projection matrix
    pub fn camera_projection_matrix(&self) -> Mat4 {
        if let Some(camera_entity_id) = self.active_camera {
            if let Some(camera_entity) = self.get_entity(camera_entity_id) {
                if let Some(camera) = camera_entity.camera() {
                    return camera.camera.projection_matrix();
                }
            }
        }
        Mat4::IDENTITY
    }

    /// Get camera view-projection matrix
    pub fn camera_view_projection_matrix(&self) -> Mat4 {
        let view = self.camera_view_matrix();
        let proj = self.camera_projection_matrix();
        proj * view
    }

    /// Update the scene
    pub fn update(&mut self, _delta_time: Duration, _context: &RenderContext) {
        // Update all entities
        for entity in &mut self.entities {
            if !entity.is_active() {
                continue;
            }

            // Update entity components
            // For now, this is a placeholder
            // In the actual implementation, this would update:
            // - Animations
            // - Particle systems
            // - Physics
            // - etc.
        }

        // Update scene bounding box
        self.update_bounding_box();
    }

    /// Update scene bounding box
    fn update_bounding_box(&mut self) {
        let mut min = Vec3::new(f32::MAX, f32::MAX, f32::MAX);
        let mut max = Vec3::new(f32::MIN, f32::MIN, f32::MIN);

        for entity in &self.entities {
            if let Some(aabb) = entity.bounding_box() {
                min = min.min(aabb.min);
                max = max.max(aabb.max);
            }
        }

        // No entity with a box left means no box: keeping the previous one
        // would keep culling against geometry that no longer exists.
        self.bounding_box = (min.x < f32::MAX).then(|| Aabb::new(min, max));
    }

    /// Perform frustum culling: the entity IDs the active camera can see.
    ///
    /// This is the scene's own gate, and it had no caller until №723 — the
    /// passes built draw items from every entity and the frustum math ran for
    /// nobody. Its rules, each one load-bearing:
    ///
    /// - an inactive or invisible entity is never returned: it cannot be
    ///   drawn either way, with or without a frustum;
    /// - an entity with a bounding box must meet the frustum. An entity with a
    ///   mesh always has one — the mesh's local box transformed by the model
    ///   matrix (`Entity::bounding_box`) — so every drawable entity is tested;
    /// - an entity without a bounding box — a light, a camera — is returned:
    ///   there is no extent to test, and a guessed rejection would silently
    ///   drop the scene's lights;
    /// - **no active camera → nothing is culled.** The view-projection falls
    ///   back to the identity matrix, whose frustum is the unit NDC box;
    ///   culling against it would keep only entities within one unit of the
    ///   origin and silently empty the rest of the scene. Scenes that draw
    ///   through uniforms handed to the passes (no `CameraComponent`) keep
    ///   their previous behavior exactly.
    ///
    /// The consumers are `GeometryPass::items_for_scene` and
    /// `TransparentPass::items_for_scene`: the scene decides what is drawable,
    /// the passes draw it. An entity the cull dropped is not an error and not
    /// a `skipped` entry — it is simply not in the picture.
    pub fn cull(&self) -> Vec<usize> {
        let visible: Vec<usize> = self
            .entities
            .iter()
            .filter(|e| e.is_active() && e.is_visible())
            .map(|e| e.id())
            .collect();

        // No camera, no frustum: the identity fallback above would cull the
        // world outside the unit box, so cull nothing instead.
        if self.active_camera.is_none() {
            return visible;
        }

        let frustum = Frustum::from_matrix(self.camera_view_projection_matrix());
        visible
            .into_iter()
            .filter(|&entity_id| {
                // A lookup, not an index: an entity whose id was changed
                // outside `add_entity` must be skipped, not panic the frame.
                let Some(entity) = self.get_entity(entity_id) else {
                    return false;
                };
                match entity.bounding_box() {
                    Some(aabb) => frustum.is_visible(&aabb),
                    None => true,
                }
            })
            .collect()
    }

    /// Get all lights in the scene
    pub fn lights(&self) -> Vec<&LightComponent> {
        self.entities.iter().filter_map(|e| e.light()).collect()
    }

    /// Get all renderable entities
    pub fn renderable_entities(&self) -> Vec<usize> {
        self.entities
            .iter()
            .filter(|e| e.is_active() && e.is_visible() && e.has_component::<Renderable>())
            .map(|e| e.id())
            .collect()
    }

    /// Get all opaque entities
    pub fn opaque_entities(&self) -> Vec<usize> {
        self.entities
            .iter()
            .filter(|e| e.is_active() && e.is_visible() && e.is_opaque())
            .map(|e| e.id())
            .collect()
    }

    /// Get all transparent entities
    pub fn transparent_entities(&self) -> Vec<usize> {
        self.entities
            .iter()
            .filter(|e| e.is_active() && e.is_visible() && e.is_transparent())
            .map(|e| e.id())
            .collect()
    }

    /// Get all shadow-casting entities
    pub fn shadow_casting_entities(&self) -> Vec<usize> {
        self.entities
            .iter()
            .filter(|e| e.is_active() && e.is_visible() && e.casts_shadows())
            .map(|e| e.id())
            .collect()
    }

    /// Clear the scene
    pub fn clear(&mut self) {
        self.entities.clear();
        self.entity_map.clear();
        self.next_entity_id = 1;
        self.active_camera = None;
        self.bounding_box = None;
    }

    /// Get scene bounding box
    pub fn bounding_box(&self) -> Option<&Aabb> {
        self.bounding_box.as_ref()
    }
}

impl Default for Scene {
    fn default() -> Self {
        Self::new("default")
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use crate::render::camera::PerspectiveCamera;
    use crate::render::scene::entity::EntityBuilder;
    use std::sync::Arc;

    #[test]
    fn a_requested_id_is_kept_and_later_ids_do_not_collide() {
        let mut scene = Scene::new("ids");
        let first = scene.add_entity(EntityBuilder::new().with_id(7).build());
        assert_eq!(first, 7, "with_id must not be overwritten");
        let second = scene.add_entity(Entity::new("next"));
        assert_ne!(second, 7, "the scene must advance past a kept id");
        assert_eq!(second, 8);
        // A duplicate request falls back to a fresh id instead of aliasing.
        let third = scene.add_entity(EntityBuilder::new().with_id(7).build());
        assert_eq!(third, 9);
        assert_eq!(scene.entity_count(), 3);
    }

    #[test]
    fn changing_a_live_id_is_refused_and_cull_does_not_panic() {
        let mut scene = Scene::new("ids");
        let id = scene.add_entity(Entity::new("thing"));
        let entity = scene.entities_mut().first_mut().expect("one entity");
        assert!(
            !entity.set_id(id + 100),
            "a live entity's id is the scene's key"
        );
        assert_eq!(entity.id(), id);
        // No active camera: cull returns the visible list. The point is that
        // it resolves ids through the map instead of indexing it.
        assert_eq!(scene.cull(), vec![id]);
    }

    #[test]
    fn the_active_camera_flag_follows_the_scene() {
        let mut scene = Scene::new("camera");
        let camera = |name: &str| {
            let mut entity = Entity::new(name);
            entity.add_component(CameraComponent::new(Arc::new(PerspectiveCamera::default())));
            entity
        };
        let first = scene.add_entity(camera("first"));
        let second = scene.add_entity(camera("second"));

        scene.set_active_camera(first);
        assert!(scene
            .get_entity(first)
            .and_then(|e| e.camera())
            .expect("camera")
            .is_active());
        assert!(!scene
            .get_entity(second)
            .and_then(|e| e.camera())
            .expect("camera")
            .is_active());

        scene.set_active_camera(second);
        assert!(!scene
            .get_entity(first)
            .and_then(|e| e.camera())
            .expect("camera")
            .is_active());
        assert!(scene.get_active_camera().is_some());
    }
}

/// Scene builder
// The identity tests above were appended before this builder; the lint is
// stylistic and moving them is churn with no behaviour change.
#[allow(clippy::items_after_test_module)]
pub struct SceneBuilder {
    scene: Scene,
}

#[allow(clippy::items_after_test_module)]
impl SceneBuilder {
    pub fn new(name: &str) -> Self {
        Self {
            scene: Scene::new(name),
        }
    }

    pub fn with_entity(mut self, entity: Entity) -> Self {
        self.scene.add_entity(entity);
        self
    }

    pub fn with_camera(mut self, camera_entity: Entity) -> Self {
        let entity_id = self.scene.add_entity(camera_entity);
        self.scene.set_active_camera(entity_id);
        self
    }

    pub fn build(self) -> Scene {
        self.scene
    }
}
