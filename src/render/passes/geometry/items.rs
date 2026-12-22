//! Draw items: the meshes a scene contributes to the geometry pass.

use glam::Mat4;

use crate::render::scene::Scene;

use super::GeometryPass;
use super::SharedState;

/// One drawable mesh: its GPU buffers and the pipeline built for it.
#[derive(Clone)]
pub struct GeometryItem {
    pub name: String,
    pub vertex_buffer: std::sync::Arc<crate::rhi::Buffer>,
    pub index_buffer: std::sync::Arc<crate::rhi::Buffer>,
    pub index_type: crate::render::meshes::IndexType,
    pub index_count: u32,
    pub model: Mat4,
    /// The scene entity this item came from, when it came from one.
    ///
    /// The items are the *meshes*, and they are built once; the transforms
    /// change every frame. This is the link that lets
    /// [`GeometryPass::update_models`] refresh the model matrices without
    /// rebuilding the items — and without rebuilding the uniform buffers and
    /// descriptor sets that go with them.
    ///
    /// `None` for an item the caller built by hand, which is what
    /// `examples/cube.rs` does. Such an item's model is whatever the caller
    /// set, and nothing will change it.
    pub entity_id: Option<crate::render::scene::entity::EntityId>,
}

/// The entities that can be drawn, and the ones that cannot.
///
/// The skipped list is the point of the type. A scene with a hundred entities
/// and one of them missing its buffers should say so once, with a name —
/// not draw ninety-nine entities and leave the caller to guess why the frame
/// is short.
#[derive(Default)]
pub struct SceneItems {
    /// The entities that can be drawn.
    pub items: Vec<GeometryItem>,
    /// The entities that cannot, with the reason.
    pub skipped: Vec<(String, String)>,
}

impl GeometryPass {
    /// Build the draw items for the scene's visible entities.
    ///
    /// This is the bridge between the scene graph and the GPU: an entity's
    /// `Transform` becomes the item's model matrix, and its `MeshComponent`
    /// becomes the vertex and index buffers.
    ///
    /// It did not exist, and that is why the product's `Renderer` presented an
    /// empty frame. `RenderGraph::add_pass` had no caller anywhere in `src/`,
    /// and the only way to obtain a geometry pass was to build the items by
    /// hand — which is what `examples/cube.rs` does. Everything the scene
    /// knows, the entities and their transforms and their meshes, was read by
    /// nothing at all: the scene was a data structure that no pass consulted.
    ///
    /// The model matrix is per item, and each item has its own uniform buffer
    /// (Bug №654), so two entities at different places really do end up in
    /// different places on the screen.
    ///
    /// An entity is skipped when it has no transform, no mesh component, or a
    /// mesh whose GPU buffers were never created. The reasons are collected
    /// rather than printed per entity: a scene with a thousand entities would
    /// flood the log, and a list nobody reads is the same as no list.
    ///
    /// The scene's own frustum cull (`Scene::cull`, №723) gates what is even
    /// considered: an entity the active camera cannot see lands neither in
    /// items nor in skipped — it is not a failure, it is simply not in the
    /// picture. A scene with no active camera is not culled at all, so scenes
    /// that draw through handed-in uniforms behave exactly as before.
    ///
    /// The cull runs where the list is built, once per pass lifetime. The
    /// transforms stay live through [`GeometryPass::update_models`], but the
    /// visible *set* does not follow the camera: an entity culled at start-up
    /// is not drawn when the camera later looks at it, and one visible at
    /// start-up keeps being submitted after the camera turns away.
    pub fn items_for_scene(scene: &Scene) -> SceneItems {
        let mut items = Vec::new();
        let mut skipped = Vec::new();

        let not_culled: std::collections::HashSet<usize> = scene.cull().into_iter().collect();

        for entity in scene.entities() {
            if !entity.is_active() || !entity.is_visible() {
                continue;
            }
            // Transparent renderables belong to the transparent pass: drawing
            // them here as well would blend them twice. The check is the
            // Renderable's own opacity flag, not the material's blend mode, so
            // the water entity (an alpha-blended material but not a
            // transparent renderable) keeps drawing here in the legacy path.
            if !entity.is_opaque() {
                continue;
            }
            if !not_culled.contains(&entity.id()) {
                continue;
            }
            // An entity with no mesh is not a drawable entity — a light or a
            // camera, most likely — so it is not a failure and not worth a
            // line in the skipped list. The list is for entities that *want* to
            // be drawn and cannot be.
            let Some(mesh_component) = entity.mesh() else {
                continue;
            };
            let Some(transform) = entity.transform() else {
                skipped.push((entity.name().to_string(), "no transform".into()));
                continue;
            };
            let mesh = &mesh_component.mesh;
            let (Some(vertex_buffer), Some(index_buffer)) =
                (mesh.vertex_buffer(), mesh.index_buffer())
            else {
                // The mesh exists but its buffers were never created, which
                // means `Mesh::create_buffers` was never called for it.
                skipped.push((
                    entity.name().to_string(),
                    "the mesh has no GPU buffers".into(),
                ));
                continue;
            };
            if mesh.index_count() == 0 {
                skipped.push((entity.name().to_string(), "the mesh is empty".into()));
                continue;
            }
            items.push(GeometryItem {
                name: entity.name().to_string(),
                vertex_buffer: vertex_buffer.clone(),
                index_buffer: index_buffer.clone(),
                index_type: mesh.index_type(),
                index_count: mesh.index_count(),
                model: transform.matrix(),
                entity_id: Some(entity.id()),
            });
        }

        SceneItems { items, skipped }
    }

    /// Refresh the items' model matrices from the scene.
    ///
    /// The items are the *meshes* and they are built once; the transforms move
    /// every frame. Rebuilding the items per frame would mean rebuilding the
    /// uniform buffers and the descriptor sets with them, so instead the
    /// matrices are refreshed in place and the items remember which entity
    /// they came from.
    ///
    /// Returns how many items were updated. An item whose entity has gone, or
    /// that has no transform any more, keeps the matrix it had — the caller
    /// is expected to rebuild the items when the *set* of entities changes,
    /// and this function is for the common case where only the transforms do.
    pub fn update_models(state: &SharedState, scene: &Scene) -> usize {
        let Ok(mut state) = state.lock() else {
            return 0;
        };
        let mut updated = 0;
        for item in state.items.iter_mut() {
            let Some(entity_id) = item.entity_id else {
                continue;
            };
            let Some(entity) = scene.get_entity(entity_id) else {
                continue;
            };
            let Some(transform) = entity.transform() else {
                continue;
            };
            item.model = transform.matrix();
            updated += 1;
        }
        updated
    }
}
