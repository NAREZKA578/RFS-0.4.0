//! Scene assembly for the main game loop.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The main loop binary holds the window and the frame pump; the pieces this
//! module owns are the ones tests can exercise without a window: how the
//! initial scene is built (model asset or cube fallback, a camera entity that
//! `Scene::cull` and the renderer's LOD context need), how the controller's
//! camera is mirrored into the scene each frame, and how winit keys map to
//! camera movement.
//!
//! Design note on the camera: the `CameraController` owns its camera as
//! `Box<dyn Camera>` and the scene wants `Arc<dyn Camera>`; an `Arc` cannot be
//! mutated through shared references, so the scene mirror is a small fresh
//! camera rebuilt from the controller's state each frame. The controller is
//! the single writer; the mirror exists so that culling and the renderer's
//! camera-position context always agree with the camera the player moves.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use glam::{EulerRot, Quat, Vec3, Vec4};

use super::camera::controller::CameraKey;
use super::camera::{Camera, CameraController, PerspectiveCamera};
use super::materials::WaterMaterial;
use super::meshes::loader::MeshLoader;
use super::meshes::Mesh;
use super::scene::components::{CameraComponent, MaterialComponent, MeshComponent};
use super::scene::entity::Entity;
use super::scene::{Scene, Transform};
use super::water::ocean::{Ocean, OceanMesh};

// ------------------------------------------------------------------ camera

/// Field of view shared by the controller camera and its scene mirror.
pub const CAMERA_FOV: f32 = std::f32::consts::FRAC_PI_3;
/// Near plane shared by the controller camera and its scene mirror.
pub const CAMERA_NEAR: f32 = 0.1;
/// Far plane shared by the controller camera and its scene mirror.
pub const CAMERA_FAR: f32 = 1000.0;
/// Every loaded model is scaled so its largest extent equals this (metres).
pub const MODEL_TARGET_SIZE: f32 = 3.0;

/// Where the camera starts: a little above the origin, and along -Z.
///
/// `PerspectiveCamera` builds its view as `rotation * Vec3::Z`, so at
/// identity rotation the camera looks down +Z — which means a camera parked
/// on -Z looks straight at an object centred on the origin.
pub fn camera_start() -> Vec3 {
    Vec3::new(0.0, 2.5, -6.0)
}

/// A fresh perspective camera for the given controller state and aspect.
///
/// Rebuilt rather than mutated because the scene holds its camera behind
/// `Arc`: the values are cheap, and one construction site means the fov and
/// the near/far planes cannot drift apart between the controller and the
/// scene mirror.
pub fn mirror_camera(position: Vec3, yaw: f32, pitch: f32, aspect: f32) -> PerspectiveCamera {
    mirror_camera_rotated(
        position,
        Quat::from_euler(EulerRot::YXZ, yaw, pitch, 0.0),
        aspect,
    )
}

/// The same mirror from an explicit rotation.
///
/// The per-frame mirror uses this with the controller camera's *actual*
/// rotation: a mode that orients the camera outside yaw/pitch (orbital) would
/// otherwise leave the scene's camera pointing somewhere else than the one the
/// player sees.
pub fn mirror_camera_rotated(position: Vec3, rotation: Quat, aspect: f32) -> PerspectiveCamera {
    PerspectiveCamera::new(
        position,
        CAMERA_FOV,
        aspect.clamp(0.1, 10.0),
        CAMERA_NEAR,
        CAMERA_FAR,
    )
    .with_rotation(rotation)
}

// -------------------------------------------------------------------- fit

/// How a mesh is placed on the origin at a predictable size.
pub struct ModelFit {
    /// The AABB centre, in the mesh's own coordinates. It is baked into the
    /// mesh (see [`centre_mesh`]), so the entity transform stays at the origin
    /// and the drawn object is centred there regardless of where its author
    /// left it.
    pub center: Vec3,
    /// The uniform scale that brings the largest AABB extent to the target
    /// size. A degenerate mesh (a point, or an empty one) fits at scale 1.
    pub scale: f32,
}

/// Compute the placement of `mesh` so its largest dimension becomes
/// `target_size` metres and its centre sits on the origin.
///
/// The whole point: assets arrive at any size and any origin (the owner's
/// probe asset is nothing like human-scale), and the demo scene needs both to
/// be predictable, or the object is either invisible or swallowed whole.
pub fn model_fit(mesh: &Mesh, target_size: f32) -> ModelFit {
    if mesh.vertices.is_empty() {
        return ModelFit {
            center: Vec3::ZERO,
            scale: 1.0,
        };
    }

    let mut min = mesh.vertices[0].position;
    let mut max = mesh.vertices[0].position;
    for vertex in &mesh.vertices[1..] {
        min = min.min(vertex.position);
        max = max.max(vertex.position);
    }
    let center = (min + max) * 0.5;
    let extent = (max - min).max_element();
    // A degenerate AABB (all vertices in one spot, or a zero-sized mesh) must
    // not divide by zero: it fits at scale 1 instead of NaN-poisoning the
    // model matrix, which would make the object vanish.
    let scale = if extent > 1e-6 {
        target_size / extent
    } else {
        1.0
    };

    ModelFit { center, scale }
}

/// Move `mesh` so its AABB centre lands on the origin.
///
/// The alternative - undoing the centre in the entity's transform - puts the
/// entity somewhere other than the object it draws. Everything that reads the
/// entity position as "where the ship is" (buoyancy's water sample, the wake
/// focus) then works at the authoring origin instead. Baking the offset into
/// the vertices keeps the entity and the picture in one place.
pub fn centre_mesh(mesh: &mut Mesh, center: Vec3) {
    for vertex in &mut mesh.vertices {
        vertex.position -= center;
    }
}

/// Side of the generated foam map, in texels.
const FOAM_SIZE: u32 = 64;
/// Noise lattice period, in cells.
const FOAM_LATTICE: i32 = 8;
/// Texels per lattice cell: the first octave spans exactly [`FOAM_LATTICE`]
/// cells across the image, which is what makes it tile.
const FOAM_TEXELS_PER_CELL: f32 = FOAM_SIZE as f32 / FOAM_LATTICE as f32;
/// Second octave frequency.
///
/// Must be a whole number: the image is sampled with `Repeat`, so an octave
/// only wraps seamlessly when `FOAM_LATTICE * frequency` is a whole number of
/// lattice periods. At 2.17 the period was not whole and the seam was a
/// visible line where the texture repeated.
const FOAM_SECOND_OCTAVE: f32 = 2.0;

fn foam_hash(x: i32, y: i32) -> f32 {
    // Wrap on the lattice so the image tiles.
    let x = x.rem_euclid(FOAM_LATTICE);
    let y = y.rem_euclid(FOAM_LATTICE);
    let mut h = (x.wrapping_mul(374_761_393) ^ y.wrapping_mul(668_265_263)) as u32;
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    ((h ^ (h >> 16)) & 0xFFFF) as f32 / 65_535.0
}

fn foam_noise(p: glam::Vec2) -> f32 {
    let cell = p.floor();
    let f = p - cell;
    let u = f * f * (3.0 - 2.0 * f);
    let (x, y) = (cell.x as i32, cell.y as i32);
    let a = foam_hash(x, y);
    let b = foam_hash(x + 1, y);
    let c = foam_hash(x, y + 1);
    let d = foam_hash(x + 1, y + 1);
    (a + (b - a) * u.x) * (1.0 - u.y) + (c + (d - c) * u.x) * u.y
}

/// One foam texel at `(x, y)`, in texel coordinates. The coordinates wrap at
/// [`FOAM_SIZE`], so `foam_value(0, y) == foam_value(FOAM_SIZE as f32, y)` is
/// the tiling property, not an accident.
fn foam_value(x: f32, y: f32) -> u8 {
    let p = glam::Vec2::new(x, y) / FOAM_TEXELS_PER_CELL;
    let n = foam_noise(p) * 0.65 + foam_noise(p * FOAM_SECOND_OCTAVE) * 0.35;
    (n * 255.0).clamp(0.0, 255.0) as u8
}

/// The foam map's pixels, RGBA8: grey in every colour channel (the shader
/// reads `.r`) and opaque.
fn foam_data() -> Vec<u8> {
    let mut data = Vec::with_capacity((FOAM_SIZE * FOAM_SIZE * 4) as usize);
    for y in 0..FOAM_SIZE {
        for x in 0..FOAM_SIZE {
            let v = foam_value(x as f32, y as f32);
            data.extend_from_slice(&[v, v, v, 255]);
        }
    }
    data
}

/// A small tiling foam map, generated deterministically.
///
/// The repository ships no texture assets, and a foam map is exactly the kind
/// of image that is cheaper to generate than to author: two octaves of value
/// noise on a wrapping lattice. RGBA8, grey in every colour channel (the
/// shader reads `.r`) and opaque.
fn generated_foam_texture(
    device: &Arc<crate::rhi::Device>,
) -> Option<crate::render::textures::Texture> {
    use crate::render::textures::{Texture, TextureFormat, TextureUsage};

    let data = foam_data();
    let texture = Texture::new_2d(
        "foam",
        TextureFormat::RGBA8,
        FOAM_SIZE,
        FOAM_SIZE,
        TextureUsage::Diffuse,
        device,
    )
    .ok()?;
    texture.upload_data(&data, device).then_some(texture)
}

// ------------------------------------------------------------------ scene

/// The scene the main loop owns, plus the bookkeeping the loop needs.
pub struct SceneRig {
    pub scene: Scene,
    /// The entity id of the camera, for the per-frame mirror.
    pub camera_id: usize,
    /// The entity id of the drawn object, if a scene was assembled at all.
    pub ship_id: Option<usize>,
    /// Where the ship's transform started. Buoyancy moves the ship relative to
    /// this, not relative to its previous frame — adding a bob to the current
    /// position every frame is a drift, not a wave.
    pub ship_base_position: Vec3,
    /// The ship's authored rotation, before the water tilts it.
    pub ship_base_rotation: Quat,
    /// The ship's authored scale (the model fit). The server world hides the
    /// showcase ship by collapsing its scale and restores this when the
    /// connection ends — buoyancy owns position and rotation, so scale is
    /// the one axis the takeover touches.
    pub ship_base_scale: f32,
    /// The entity id of the ocean plane, when the water was built.
    pub water_id: Option<usize>,
    /// The two switchable map squares (water and land), when they were built.
    pub map_water_id: Option<usize>,
    pub map_land_id: Option<usize>,
    /// The hull mesh the showcase ship draws, for the server world's hull
    /// slots to share. `None` when the model did not load (the cube fallback
    /// is the showcase ship's mesh then, and the server hulls draw that).
    pub ship_mesh: Option<Arc<Mesh>>,
    /// The wave field and its drawable mesh. `None` only when the GPU buffers
    /// could not be created; the rest of the scene still draws.
    pub ocean: Option<OceanMesh>,
    /// The model path that actually loaded, or `None` for the cube fallback.
    pub used_model_path: Option<PathBuf>,
    /// Everything the assembly decided along the way, for the run log.
    pub notes: Vec<String>,
}

/// Assemble the main loop's scene: one drawn object and one camera.
///
/// `model_path` is tried through `MeshLoader`; anything that fails (missing
/// file, unsupported asset, loader refusal) falls back to a cube with a note,
/// because the loop must start with *something* drawn. The meshes get their
/// GPU buffers here: `items_for_scene` refuses to produce an item "when the
/// mesh has no GPU buffers", so a mesh without them quietly draws nothing.
pub fn build_scene(device: &Arc<crate::rhi::Device>, model_path: Option<&Path>) -> SceneRig {
    let mut notes = Vec::new();
    let mut used_model_path = None;

    let mut mesh = match model_path {
        Some(path) if path.exists() => {
            let mut loader = MeshLoader::new();
            loader.set_device(device.clone());
            match loader.load(path) {
                Some(loaded) => {
                    notes.push(format!(
                        "model loaded from {}: {} vertices, {} indices",
                        path.display(),
                        loaded.vertex_count(),
                        loaded.index_count()
                    ));
                    used_model_path = Some(path.to_path_buf());
                    loaded
                }
                None => {
                    notes.push(format!(
                        "model {} did not load: falling back to the cube",
                        path.display()
                    ));
                    Mesh::cube("fallback cube", 1.0)
                }
            }
        }
        Some(path) => {
            notes.push(format!(
                "model {} is not on disk: falling back to the cube",
                path.display()
            ));
            Mesh::cube("fallback cube", 1.0)
        }
        None => {
            notes.push("no model path given: using the cube".to_string());
            Mesh::cube("fallback cube", 1.0)
        }
    };

    let fit = model_fit(&mesh, MODEL_TARGET_SIZE);
    notes.push(format!(
        "model fit: centre {:?}, scale {}",
        fit.center, fit.scale
    ));
    // Bake the centring into the mesh, not into the entity transform. The
    // entity is the point buoyancy samples the sea at, so it has to sit where
    // the hull is drawn; an offset transform made the water query run at the
    // model's authoring origin, a different place entirely.
    centre_mesh(&mut mesh, fit.center);
    if let Err(e) = mesh.create_buffers(device) {
        notes.push(format!("GPU buffers for the mesh failed: {e}"));
    }
    let mesh = Arc::new(mesh);
    // The showcase ship's mesh is also what the server world's hull slots
    // draw (see `net_world`): one hull model, two consumers, one `Arc`.
    let ship_mesh = Some(mesh.clone());

    let mut scene = Scene::new("main loop");

    // The drawn object sits on the origin at the target size: the origin is
    // the water point the loop samples for buoyancy.
    let ship_base_position = Vec3::ZERO;
    let ship_base_rotation = Quat::IDENTITY;
    let mut ship = Entity::new("ship");
    let mut ship_transform = Transform::new();
    ship_transform.set_position(ship_base_position);
    ship_transform.set_rotation(ship_base_rotation);
    ship_transform.set_scale(Vec3::splat(fit.scale));
    ship.add_component(ship_transform);
    ship.add_component(MeshComponent::new(mesh));
    let ship_id = scene.add_entity(ship);

    // The sea. Its vertices are already in world space, so the entity's
    // transform stays identity and `height_at` answers in the same space the
    // ship's transform uses.
    let (ocean, water_id) = match OceanMesh::new(device, Ocean::default()) {
        Ok(ocean) => {
            let mesh = ocean.mesh();
            notes.push(format!(
                "ocean: {} vertices, {} indices, level {}",
                mesh.vertex_count(),
                mesh.index_count(),
                ocean.ocean().level()
            ));
            let mut water = Entity::new("ocean");
            water.add_component(Transform::new());
            water.add_component(MeshComponent::new(mesh));
            // This component is how the geometry pass recognises the surface
            // and chooses the water pipeline for it. `WaterMaterial::ocean`
            // also carries the deep/shallow colours the shader reads.
            let mut water_material = WaterMaterial::ocean("ocean");
            // The foam map the water shader samples: a small tiling noise
            // image, generated here because the repository ships no textures.
            // No map means the shader's exact identity, so this is the one
            // place the visible foam modulation is switched on.
            if let Some(foam) = generated_foam_texture(device) {
                water_material.set_foam_texture(Arc::new(foam));
            } else {
                notes.push(
                    "foam texture could not be generated; the water keeps its procedural foam"
                        .into(),
                );
            }
            water.add_component(
                MaterialComponent::new(water_material.base.clone()).with_water(water_material),
            );
            let id = scene.add_entity(water);
            (Some(ocean), Some(id))
        }
        Err(e) => {
            notes.push(format!("the ocean could not be built: {e}"));
            (None, None)
        }
    };

    // The two map squares the M key switches between: one water tile and one
    // land tile, both flat quads over the sea. The solid shader is
    // vertex-coloured and has no UV sampler, so they are coloured rather than
    // textured; the sea's own foam map is bound on the water pipeline, which
    // these quads do not use. Hidden at start: the normal sea is what a match
    // shows, and the squares are the switchable demo maps.
    let mut map_water_id = None;
    let mut map_land_id = None;
    for (slot, name, color, y) in [
        (
            &mut map_water_id,
            "map_water",
            Vec4::new(0.05, 0.28, 0.55, 1.0),
            0.2,
        ),
        (
            &mut map_land_id,
            "map_land",
            Vec4::new(0.24, 0.34, 0.12, 1.0),
            0.3,
        ),
    ] {
        let mut mesh = crate::render::meshes::Mesh::plane(name, 600.0, 600.0);
        for vertex in &mut mesh.vertices {
            vertex.color = color;
        }
        if let Err(e) = mesh.create_buffers(device) {
            notes.push(format!("{name}: GPU buffers failed: {e}"));
            continue;
        }
        let mut entity = Entity::new(name);
        let mut transform = Transform::with_position(Vec3::new(0.0, y, 0.0));
        // Visible from the start so the pass item list holds it, collapsed to
        // nothing by scale: the list is built once (`switch_map` explains).
        transform.set_scale(Vec3::ZERO);
        entity.add_component(transform);
        entity.add_component(MeshComponent::new(Arc::new(mesh)));
        *slot = Some(scene.add_entity(entity));
    }

    // The camera. The mirror starts as a copy of this camera; every frame
    // the controller rewrites it (see `sync_camera_mirror`).
    let start = camera_start();
    let mut camera_entity = Entity::new("camera");
    camera_entity.add_component(Transform::with_position(start));
    camera_entity.add_component(CameraComponent::new(Arc::new(mirror_camera(
        start,
        0.0,
        0.0,
        16.0 / 9.0,
    ))));
    let camera_id = scene.add_entity(camera_entity);
    // `Scene::cull` skips frustum testing without an active camera and
    // `items_for_scene` runs that cull, so the camera must be active before
    // the items are built — a silent make with no camera mistake otherwise.
    scene.set_active_camera(camera_id);

    SceneRig {
        scene,
        camera_id,
        ship_id: Some(ship_id),
        ship_base_position,
        ship_base_rotation,
        ship_base_scale: fit.scale,
        water_id,
        map_water_id,
        map_land_id,
        ship_mesh,
        ocean,
        used_model_path,
        notes,
    }
}

/// Show exactly one of the two map squares. `show_land` picks which; a
/// missing id (the mesh failed to build) is simply not shown.
pub fn switch_map(scene: &mut Scene, water: Option<usize>, land: Option<usize>, show_land: bool) {
    show_square(scene, water, !show_land);
    show_square(scene, land, show_land);
}

/// Show or hide one map square.
///
/// Hiding by `set_visible` changed nothing on screen: the passes build their
/// item lists once, so an entity that was visible then keeps drawing. A zero
/// scale makes every triangle degenerate instead - the mechanism the
/// server-world pool already relies on - and `update_models` carries it to
/// the GPU every frame.
fn show_square(scene: &mut Scene, id: Option<usize>, shown: bool) {
    if let Some(entity) = id.and_then(|id| scene.get_entity_mut(id)) {
        if let Some(transform) = entity.transform_mut() {
            transform.set_scale(if shown { Vec3::ONE } else { Vec3::ZERO });
        }
    }
}

// ------------------------------------------------------------------ mirror

/// Rewrite the scene's camera from the controller's state.
///
/// `CameraController::camera()` is the single source of truth for the
/// player's camera; the scene holds a `CameraComponent` whose `Arc<dyn
/// Camera>` cannot be mutated in place (the controller would need shared
/// access, and the camera the controller itself moves is a different value).
/// So each frame the mirror hands the scene a genuinely fresh camera built
/// from the same state, and moves the camera entity's transform to the same
/// position — `Scene::camera_position` reads it for the renderer's LOD and
/// distance-culling context.
pub fn sync_camera_mirror(
    scene: &mut Scene,
    camera_id: usize,
    controller: &CameraController,
    aspect: f32,
) {
    let position = controller.camera().position();
    // The actual rotation, not yaw/pitch: every mode writes the camera's
    // orientation, and the mirror must show what the player sees.
    let mirror: Arc<dyn Camera> = Arc::new(mirror_camera_rotated(
        position,
        controller.camera().rotation(),
        aspect,
    ));

    let mut mirrored = 0usize;
    for entity in scene.entities_mut() {
        if entity.id() != camera_id {
            continue;
        }
        if let Some(transform) = entity.transform_mut() {
            transform.set_position(position);
        }
        if let Some(component) = entity.get_component_mut::<CameraComponent>() {
            component.camera = mirror.clone();
            mirrored += 1;
        }
    }
    // A wrong camera id would leave the scene's camera silently stale —
    // culling, the frustum and LOD would all judge from a dead camera while
    // the picture looks perfectly alive.
    debug_assert_eq!(
        mirrored, 1,
        "the camera mirror must touch exactly one camera entity, touched {mirrored}"
    );
}

// -------------------------------------------------------------------- keys

/// Map a winit physical key to a camera action.
///
/// `PhysicalKey::Code` is what a keyboard delivers on Windows; the logical
/// layer would rebind WASD under non-English layouts — exactly the layout
/// this project's team uses. WASD and Q/E walk, the arrows rotate.
pub fn map_winit_key(key: winit::keyboard::PhysicalKey) -> Option<CameraKey> {
    use winit::keyboard::{KeyCode, PhysicalKey};

    let PhysicalKey::Code(code) = key else {
        return None;
    };
    match code {
        KeyCode::KeyW => Some(CameraKey::Forward),
        KeyCode::KeyS => Some(CameraKey::Backward),
        KeyCode::KeyA => Some(CameraKey::Left),
        KeyCode::KeyD => Some(CameraKey::Right),
        KeyCode::KeyE => Some(CameraKey::Up),
        KeyCode::KeyQ => Some(CameraKey::Down),
        KeyCode::ArrowLeft => Some(CameraKey::RotateLeft),
        KeyCode::ArrowRight => Some(CameraKey::RotateRight),
        KeyCode::ArrowUp => Some(CameraKey::RotateUp),
        KeyCode::ArrowDown => Some(CameraKey::RotateDown),
        _ => None,
    }
}

// ------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::meshes::mesh::{MeshBuilder, Vertex};
    use super::*;
    use winit::keyboard::{KeyCode, NativeKeyCode, PhysicalKey};

    #[test]
    fn a_symmetric_mesh_fits_centered_in_place() {
        let mesh = Mesh::cube("fit", 2.0); // vertices span [-1, 1] on every axis
        let fit = model_fit(&mesh, 4.0);
        assert!(
            fit.center.abs_diff_eq(Vec3::ZERO, 1e-5),
            "an even mesh must be centred, got {:?}",
            fit.center
        );
        assert!(
            (fit.scale - 2.0).abs() < 1e-5,
            "target 4 over extent 2 must scale by 2, got {}",
            fit.scale
        );
    }

    #[test]
    fn an_off_centre_mesh_is_recentred_and_scaled() {
        let mut mesh = MeshBuilder::new("off-centre")
            .with_vertices(vec![
                Vertex::new(Vec3::new(0.0, 0.0, 0.0)),
                Vertex::new(Vec3::new(2.0, 2.0, 0.0)),
                Vertex::new(Vec3::new(0.0, 2.0, 4.0)),
                Vertex::new(Vec3::new(2.0, 0.0, 4.0)),
            ])
            .build();
        // AABB spans (0..2, 0..2, 0..4): centre (1,1,2), largest extent 4.
        let fit = model_fit(&mesh, 8.0);
        assert!(
            fit.center.abs_diff_eq(Vec3::new(1.0, 1.0, 2.0), 1e-5),
            "got {:?}",
            fit.center
        );
        assert!(
            (fit.scale - 2.0).abs() < 1e-5,
            "target 8 over extent 4 must scale by 2, got {}",
            fit.scale
        );
        // What the scene does with these numbers: bake the centre into the
        // mesh, so the entity can stay at the water point (the origin). The
        // refit must report no remaining offset and the same scale.
        centre_mesh(&mut mesh, fit.center);
        let refit = model_fit(&mesh, 8.0);
        assert!(
            refit.center.abs_diff_eq(Vec3::ZERO, 1e-4),
            "the centring must be baked into the mesh, got {:?}",
            refit.center
        );
        assert!(
            (refit.scale - fit.scale).abs() < 1e-5,
            "centring must not change the fit scale: {} vs {}",
            refit.scale,
            fit.scale
        );
    }

    /// The foam map is sampled with `Repeat`: its first and last texels must
    /// meet exactly, or the repeat is a visible seam. This is the RED of the
    /// 2.17-frequency bug: at a non-integer octave the second octave does not
    /// complete a lattice period across the image.
    #[test]
    fn the_foam_map_tiles_without_a_seam() {
        for i in 0..FOAM_SIZE {
            let (x, y) = (i as f32, i as f32);
            assert_eq!(
                foam_value(0.0, y),
                foam_value(FOAM_SIZE as f32, y),
                "horizontal seam at y {y}"
            );
            assert_eq!(
                foam_value(x, 0.0),
                foam_value(x, FOAM_SIZE as f32),
                "vertical seam at x {x}"
            );
        }
        // The data is what the tiling function says (and is opaque).
        let data = foam_data();
        let first = foam_value(0.0, 0.0);
        assert_eq!(&data[0..4], &[first, first, first, 255]);
        assert_eq!(data.len(), (FOAM_SIZE * FOAM_SIZE * 4) as usize);
    }

    #[test]
    fn a_degenerate_mesh_fits_without_dividing_by_zero() {
        let mesh = MeshBuilder::new("point")
            .with_vertices(vec![Vertex::new(Vec3::ZERO), Vertex::new(Vec3::ZERO)])
            .build();
        let fit = model_fit(&mesh, 3.0);
        assert_eq!(
            fit.scale, 1.0,
            "a zero-extent mesh must fit at scale 1, got {}",
            fit.scale
        );
        assert_eq!(fit.center, Vec3::ZERO);
    }

    #[test]
    fn an_empty_mesh_fits_neutrally() {
        let fit = model_fit(&Mesh::new("empty"), 3.0);
        assert_eq!(fit.scale, 1.0);
        assert_eq!(fit.center, Vec3::ZERO);
    }

    #[test]
    fn winit_keys_map_to_camera_keys() {
        let key = |code: KeyCode| map_winit_key(PhysicalKey::Code(code));
        assert_eq!(key(KeyCode::KeyW), Some(CameraKey::Forward));
        assert_eq!(key(KeyCode::KeyS), Some(CameraKey::Backward));
        assert_eq!(key(KeyCode::KeyA), Some(CameraKey::Left));
        assert_eq!(key(KeyCode::KeyD), Some(CameraKey::Right));
        assert_eq!(key(KeyCode::KeyE), Some(CameraKey::Up));
        assert_eq!(key(KeyCode::KeyQ), Some(CameraKey::Down));
        assert_eq!(key(KeyCode::ArrowLeft), Some(CameraKey::RotateLeft));
        assert_eq!(key(KeyCode::ArrowRight), Some(CameraKey::RotateRight));
        assert_eq!(key(KeyCode::ArrowUp), Some(CameraKey::RotateUp));
        assert_eq!(key(KeyCode::ArrowDown), Some(CameraKey::RotateDown));
        assert_eq!(key(KeyCode::F5), None, "unmapped keys must stay unmapped");
    }

    #[test]
    fn a_key_without_a_code_maps_to_nothing() {
        assert_eq!(
            map_winit_key(PhysicalKey::Unidentified(NativeKeyCode::Unidentified)),
            None
        );
    }

    #[test]
    fn the_mirror_carries_the_controller_camera_into_the_scene() {
        let mut controller =
            CameraController::new(Box::new(mirror_camera(camera_start(), 0.0, 0.0, 1.6)));
        // Walk forward for one second: `move_speed` defaults to 5, the yaw is
        // 0, so the camera flies along its forward axis (+Z at rotation
        // identity). This is the position the scene must show afterwards.
        controller.handle_keyboard(CameraKey::Forward, true);
        controller.update_with_mode(Duration::from_secs_f32(1.0));
        let expected_position = controller.camera().position();
        assert!(
            expected_position.abs_diff_eq(Vec3::new(0.0, 2.5, -1.0), 1e-5),
            "the walk must move the controller's own camera, got {:?}",
            expected_position
        );

        let mut scene = Scene::new("mirror test");
        let mut entity = Entity::new("camera");
        entity.add_component(Transform::with_position(camera_start()));
        entity.add_component(CameraComponent::new(Arc::new(mirror_camera(
            camera_start(),
            0.0,
            0.0,
            1.0,
        ))));
        let camera_id = scene.add_entity(entity);
        scene.set_active_camera(camera_id);

        sync_camera_mirror(&mut scene, camera_id, &controller, 1.5);

        let component = scene
            .get_entity(camera_id)
            .and_then(|e| e.get_component::<CameraComponent>())
            .expect("the camera component must survive the mirror");
        assert!(
            component
                .camera
                .position()
                .abs_diff_eq(expected_position, 1e-5),
            "the scene camera must be where the controller flew, got {:?}",
            component.camera.position()
        );
        assert!(
            (component.camera.aspect_ratio() - 1.5).abs() < 1e-5,
            "the mirror must adopt the frame's aspect, got {}",
            component.camera.aspect_ratio()
        );
        let transform = scene
            .get_entity(camera_id)
            .and_then(|e| e.transform())
            .expect("the camera entity keeps its transform");
        assert!(
            transform.position.abs_diff_eq(expected_position, 1e-5),
            "Scene::camera_position reads the transform, so it must follow, got {:?}",
            transform.position
        );
    }

    /// Orbital mode orients the camera itself; the mirror used to rebuild from
    /// yaw/pitch euler angles anyway and showed a different orientation. The
    /// mirror must copy the camera's actual rotation.
    #[test]
    fn the_mirror_copies_the_actual_rotation_of_an_orbital_camera() {
        let mut controller =
            CameraController::new(Box::new(mirror_camera(camera_start(), 0.0, 0.0, 1.6)));
        controller.set_mode(super::super::camera::camera::CameraMode::Orbital);
        controller.set_orbital_target(Vec3::ZERO);
        controller.set_orbital_distance(12.0);
        controller.handle_mouse(140.0, 60.0);
        controller.update_with_mode(Duration::from_millis(16));

        let mut scene = Scene::new("orbital mirror");
        let mut entity = Entity::new("camera");
        entity.add_component(Transform::with_position(camera_start()));
        entity.add_component(CameraComponent::new(Arc::new(mirror_camera(
            camera_start(),
            0.0,
            0.0,
            1.0,
        ))));
        let camera_id = scene.add_entity(entity);
        scene.set_active_camera(camera_id);

        sync_camera_mirror(&mut scene, camera_id, &controller, 1.5);

        let component = scene
            .get_entity(camera_id)
            .and_then(|e| e.get_component::<CameraComponent>())
            .expect("the camera component must survive the mirror");
        assert!(
            component
                .camera
                .rotation()
                .abs_diff_eq(controller.camera().rotation(), 1e-5),
            "mirror {:?} != controller {:?}",
            component.camera.rotation(),
            controller.camera().rotation()
        );
    }
}
