//! Geometry pass — the first pass in the render layer that recorded real GPU
//! work, at a time when every other pass recorded nothing (#186), so nothing
//! reached the GPU before this one. The transparent, water, lighting and UI
//! passes record real work as well now; the pieces still missing are tracked
//! individually, not by this sentence. This one records the full sequence a
//! real frame needs:
//!
//! ```text
//! BeginRenderPass -> BindGraphicsPipeline -> BindDescriptorSets
//!   -> BindVertexBuffers -> BindIndexBuffer -> SetViewport -> SetScissor
//!   -> DrawIndexed -> EndRenderPass
//! ```
//!
//! All of those variants are already translatable to Vulkan
//! (`backend/vulkan/record.rs`); what was missing was anything that emitted
//! them. With the graph now actually submitting (#209), this is the piece that
//! makes a frame appear.

use std::collections::HashMap;

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::materials::WaterMaterial;
use crate::render::scene::components::MaterialComponent;
use crate::render::scene::Scene;
use crate::render::water::waves::{WaveSystem, GERSTNER_CHOPPINESS};
use crate::rhi::command::commands::Command;
use crate::rhi::command::pass::render::RenderPassBeginInfo;
use crate::rhi::{
    BufferUsage, CommandEncoder, DescriptorBinding, DescriptorInfo, DescriptorSet,
    DescriptorSetLayout, DescriptorSetLayoutDesc, DescriptorType, DescriptorWrite, Extent2D,
    Format, Framebuffer, FramebufferAttachment, FramebufferDesc, GraphicsPipeline, Offset2D,
    Rect2D, ShaderStage, Viewport,
};
use glam::{Mat4, Vec3};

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

/// Everything needed to record the pass, rebuilt when a resource changes.
pub struct GeometryPassState {
    pub pipeline: GraphicsPipeline,
    pub descriptor_layout: DescriptorSetLayout,
    /// One descriptor set per item, in the same order as `items`.
    ///
    /// Bug №654: this was one set for the whole pass, and the uniform behind
    /// it held one MVP for every item. The per-item model matrix had nowhere
    /// to go, so `GeometryItem::model` was a public field that changed
    /// nothing.
    pub descriptor_sets: Vec<DescriptorSet>,
    /// One uniform buffer per item, in the same order as `items`.
    pub uniform_buffers: Vec<crate::rhi::Buffer>,
    pub render_pass: crate::rhi::RenderPass,
    pub items: Vec<GeometryItem>,
    /// The depth image matching the current target size.
    ///
    /// Created on demand and rebuilt when the presentation extent changes. It
    /// has to be a real attachment: a depth test without one is not a "no
    /// depth", it is an invalid pipeline, and leaving it out entirely means a
    /// closed solid renders as an open shell with its far walls drawn over its
    /// near ones.
    pub depth_texture: Option<crate::rhi::Texture>,
    pub depth_view: Option<crate::rhi::TextureView>,
    pub depth_format: Format,
    /// The framebuffer for the swapchain image being rendered into.
    ///
    /// `None` means "the image the renderer acquires this frame", and is what a
    /// windowed run leaves it at. `Some` is the framebuffer currently bound,
    /// whether it was pinned by the caller or cached for the acquired image.
    pub framebuffer: Option<Framebuffer>,
    /// Whether `framebuffer` was chosen by the caller and must not be swapped
    /// out from under them.
    ///
    /// This has to be a separate flag rather than inferred from `framebuffer`
    /// being `Some`: the pass caches a framebuffer for the acquired image, so
    /// after the first frame `framebuffer` is always `Some`, and treating that
    /// as "pinned" leaves every frame drawing into whichever image happened to
    /// be first. The other images are then presented having never been written,
    /// which is a black or flickering window rather than an error.
    pub framebuffer_pinned: bool,
    /// Which swapchain image `framebuffer` was built for, so it is rebuilt when
    /// the renderer acquires a different one or resizes the chain.
    pub framebuffer_image: Option<u32>,
    /// The extent `framebuffer` was built for.
    ///
    /// Part of the cache key, and the reason this field exists. Keying the
    /// rebuild on the image index alone looks sufficient and is not: after a
    /// resize the renderer can acquire the same image number as last frame while
    /// the chain has different dimensions, so the cached framebuffer is returned
    /// with attachments sized for the previous window and nothing renders.
    pub framebuffer_extent: Option<Extent2D>,
    /// Which swapchain generation `framebuffer` was built for. Bug №289.
    ///
    /// The rest of the cache key — image index and extent — is not enough, and the
    /// failure it misses is a use-after-free rather than a stale draw. Destroying a
    /// swapchain destroys its image views, and a rebuild can produce a chain with
    /// the *same* extent and hand back the *same* image index. Every part of the key
    /// then matches while the framebuffer references destroyed views, so it is
    /// served from the cache and the driver reports
    /// `VUID-VkRenderPassBeginInfo-framebuffer-parameter` at the `beginRenderPass`,
    /// with nothing in the message pointing at the resize that caused it.
    pub framebuffer_generation: Option<u64>,
    /// Reused per-frame draw ordering buffer to avoid allocating on every execute.
    pub draw_order: Vec<(usize, bool)>,
    /// Optional graph-resource color target for composed/offscreen rendering.
    /// When set, resolve_target uses this named graph resource instead of swapchain.
    pub offscreen_color_target: Option<String>,
    /// Optional graph-resource depth target for composed/offscreen rendering.
    pub offscreen_depth_target: Option<String>,
    pub offscreen_color_view: Option<crate::rhi::TextureView>,
    pub offscreen_depth_view: Option<crate::rhi::TextureView>,
    /// Bug #802: cluster buffers auto-wired from graph resources on the active
    /// production geometry presentation path. GeometryPass does not yet consume
    /// clusters in its shaders; these handles make producer->consumer wiring real
    /// on this path and allow future consumption without another plumbing pass.
    pub cluster_lights_buffer: Option<crate::rhi::Buffer>,
    pub cluster_indices_buffer: Option<crate::rhi::Buffer>,
    pub cluster_counts_buffer: Option<crate::rhi::Buffer>,
    pub cluster_config: crate::render::passes::cluster::ClusterConfig,
    // There are deliberately no cached width/height fields used as the draw size.
    //
    // They used to exist, initialised to 0 and never assigned again, and the pass
    // fed them to `render_area`, the viewport and the scissor every frame. The
    // result was a pass that never knew what it was drawing into: the render area
    // fell back to the framebuffer's real size (so the clear covered the image)
    // while the viewport and scissor stayed zero-sized, which rasterised only a
    // corner of the swapchain and left the rest as undefined memory.
    //
    // A size captured at creation time is wrong the moment the window is resized
    // or moved to a display with a different scale factor, so the extent is read
    // from the live context instead. Keeping it out of the state also makes the
    // stale-size mistake impossible to reintroduce.
}

/// Uniform block layout.
///
/// The first 112 bytes are exactly what `geometry.wgsl` declares:
/// `mat4 mvp` + `vec4 light_dir` + `vec4 light_color` + `vec4 ambient`.
/// `water_surface.wgsl` declares the same prefix and then the water-only
/// fields, which is why one buffer layout serves both pipelines:
///
/// ```text
///   0  mat4  mvp
///  64  vec4  light_dir        (view space)
///  80  vec4  light_color
///  96  vec4  ambient
/// 112  mat4  model
/// 176  vec4  camera_position
/// 192  vec4  sun_direction    (world space, towards the sun)
/// 208  vec4  water_params     (time, clarity, foam, reserved)
/// 224  vec4  fog_color        (rgb, density)
/// 240  vec4  sky_color        (rgb, reflection strength)
/// 256  vec4  deep_color
/// 272  vec4  shallow_color
/// 288  vec4  water_extra      (fresnel bias, spec exponent, ripple, reserved)
/// 304  vec4  wave0            (direction.x, direction.z, frequency, amplitude)
/// 320  vec4  wave1
/// 336  vec4  wave2
/// 352  vec4  wave3
/// 368  vec4  wave_speeds      (phase speed of each wave)
/// 384  vec4  sky_right        (camera right xyz, aspect)
/// 400  vec4  sky_up           (camera up xyz, tan(half fov))
/// 416  vec4  sky_forward      (camera forward xyz, reserved)
/// 432  vec4  focus_position   (ship xyz, wake radius)
/// 448  vec4  effect_params    (wake strength, spray, wave envelope, reserved)
/// ```
///
/// The four wave entries and their speeds let the fragment shader evaluate the
/// same sine field the CPU grid sampled, so its normal varies smoothly inside a
/// triangle instead of being interpolated between three coarse grid vertices.
/// The camera basis turns the fullscreen sky triangle into a view-dependent
/// skybox, and the focus position lets the water shader draw the hull's wake.
const UNIFORM_SIZE: u64 = 32 * 16;

/// The colours used when a water item has no `WaterMaterial` attached. They
/// match [`WaterMaterial::ocean`], so a scene that forgets the component still
/// gets the intended sea rather than a second, hidden palette.
const DEFAULT_WATER_DEEP: [f32; 4] = [0.005, 0.034, 0.086, 1.0];
const DEFAULT_WATER_SHALLOW: [f32; 4] = [0.016, 0.118, 0.166, 1.0];

/// What the pass clears to. The water shader fades into the same colour at the
/// horizon, so this constant is the one place the sky/sea boundary is decided.
///
/// The value is the horizon *haze*: on this overcast-bright sky the sea must
/// fade into a light grey-blue that matches the sky's own horizon band
/// (`HORIZON` in `sky.wgsl` — the seam rule requires the two to move together).
/// The old near-black navy made the sea darken with distance instead of
/// brightening into the haze, which is what gave the horizon its hard, painted
/// dark strip between the lit clouds and the water.
const CLEAR_COLOR: [f32; 3] = [0.34, 0.40, 0.46];
/// How quickly the sea fades into [`CLEAR_COLOR`] with distance.
const WATER_FOG_DENSITY: f32 = 0.0075;

/// Stage III / 6.4: the distance haze the shader gets. No weather is the 6.3
/// value unchanged; a match weather scales it by the same authoritative storm
/// force the server used for waves, mobility and detection. Keeping this a
/// pure function makes the negative control testable without a GPU.
pub fn water_fog_density(weather: Option<rfs_core::weather::WeatherState>) -> f32 {
    match weather {
        Some(weather) => WATER_FOG_DENSITY * weather.sanitized().fog_density_multiplier(),
        None => WATER_FOG_DENSITY,
    }
}
/// The zenith colour reflected by the water surface at grazing angles. This is
/// the sky's own zenith (`ZENITH` in `sky.wgsl`): the reflected sky is mixed
/// with the haze by the same altitude curve the sky renders with, so the two
/// gradients agree by construction.
const WATER_SKY_COLOR: [f32; 3] = [0.10, 0.17, 0.28];
/// How much of the sky reflection is mixed in by the Fresnel term.
const WATER_REFLECTION_STRENGTH: f32 = 0.82;
/// Direction towards the sun in world space. Lower than a noon sun on purpose:
/// the glitter path then lands inside a level camera's view instead of below
/// the bottom edge. Not normalised here because `const fn` cannot do it.
const WORLD_SUN: [f32; 3] = [0.34, 0.30, 1.0];

/// Shared handle to the pass state.
///
/// The graph owns the pass as a `Box<dyn RenderPass>`, so the caller has no way
/// to reach into it to update the MVP or repoint the framebuffer. Sharing the
/// state is what makes the pass drivable from outside the graph, without a
/// downcast and without a bespoke trait method for each field.
pub type SharedState = std::sync::Arc<std::sync::Mutex<GeometryPassState>>;

impl GeometryPassState {
    /// A state with the GPU objects supplied and every per-frame cache empty.
    ///
    /// Bug №300, requested by AGENT-SBF2. The reason this is a constructor rather
    /// than `#[derive(Default)]`: the five resources it takes deliberately do *not*
    /// implement `Default`, and that is correct. A default `GraphicsPipeline` or
    /// `DescriptorSetLayout` would be a resource with no backend, which is precisely
    /// the trap that already cost two separate incidents in this codebase — a
    /// `RenderPass` built by `Device::create_render_pass` that never reached the
    /// backend, and a blend attachment whose write mask defaulted to empty and so
    /// drew nothing while looking correct. Defaulting the fields would hand out more
    /// of exactly those.
    ///
    /// So the GPU objects stay required and only the caches default. The point is the
    /// one SBF2 asked for: adding a field now updates this one function instead of
    /// breaking every test that enumerates the struct.
    pub fn with_resources(
        pipeline: GraphicsPipeline,
        descriptor_layout: DescriptorSetLayout,
        descriptor_sets: Vec<DescriptorSet>,
        uniform_buffers: Vec<crate::rhi::Buffer>,
        render_pass: crate::rhi::RenderPass,
        items: Vec<GeometryItem>,
    ) -> Self {
        Self {
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            depth_format: GeometryPass::DEPTH_FORMAT,
            render_pass,
            items,
            depth_texture: None,
            depth_view: None,
            framebuffer: None,
            framebuffer_pinned: false,
            framebuffer_image: None,
            framebuffer_extent: None,
            framebuffer_generation: None,
            draw_order: Vec::new(),
            offscreen_color_target: None,
            offscreen_depth_target: None,
            offscreen_color_view: None,
            offscreen_depth_view: None,
            cluster_lights_buffer: None,
            cluster_indices_buffer: None,
            cluster_counts_buffer: None,
            cluster_config: crate::render::passes::cluster::ClusterConfig::default(),
        }
    }
}

pub struct GeometryPass {
    state: Option<SharedState>,
    /// A second pipeline for entities carrying a `MaterialComponent` whose
    /// `WaterMaterial` is set.
    ///
    /// It shares the vertex layout, the render pass and the uniform layout
    /// with `state.pipeline`; only the shader differs. Keeping it on the pass
    /// rather than in `GeometryPassState` leaves the state's public struct
    /// literal (used by tests and examples) unchanged.
    water_pipeline: Option<GraphicsPipeline>,
    /// A fullscreen gradient drawn before the items. Depth test is off, so it
    /// only fills the pixels no item covers: the sky.
    sky_pipeline: Option<GraphicsPipeline>,
    name: String,
    dependencies: Vec<PassDependency>,
    outputs: Vec<String>,
    enabled: bool,
    /// Reused command buffer to avoid per-frame allocation in execute (#813).
    command_scratch: Vec<Command>,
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
    pub fn items_for_scene(scene: &Scene) -> SceneItems {
        let mut items = Vec::new();
        let mut skipped = Vec::new();

        let not_culled: std::collections::HashSet<usize> = scene.cull().into_iter().collect();

        for entity in scene.entities() {
            if !entity.is_active() || !entity.is_visible() {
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
    pub fn new() -> Self {
        let mut dependencies = Vec::new();
        // Bug #802: active production geometry presentation path consumes cluster
        // buffers when shader wiring is complete. Declare cluster dependency so
        // graph ordering is explicit and symmetric with ForwardPass. Current state:
        // buffers are auto-wired/stored; shader consumption remains residual.
        dependencies.push(PassDependency::new(
            "cluster",
            "clusters",
            crate::render::graph::types::ResourceUsage::Storage,
        ));
        Self {
            state: None,
            water_pipeline: None,
            sky_pipeline: None,
            name: "geometry".to_string(),
            dependencies,
            outputs: vec!["swapchain".to_string()],
            enabled: true,
            command_scratch: Vec::new(),
        }
    }

    /// Build a pass around a new shared state and return both.
    ///
    /// The caller keeps the handle; the pass keeps its own copy. The two are
    /// deliberately separate: the pass must not be able to observe itself, and
    /// the caller must not be able to record commands behind the graph's back.
    pub fn with_state(state: GeometryPassState) -> (Self, SharedState) {
        let shared: SharedState = std::sync::Arc::new(std::sync::Mutex::new(state));
        // Bug #802: keep dependency declaration symmetric with new()/ForwardPass.
        let dependencies = vec![PassDependency::new(
            "cluster",
            "clusters",
            crate::render::graph::types::ResourceUsage::Storage,
        )];
        let pass = Self {
            state: Some(shared.clone()),
            water_pipeline: None,
            sky_pipeline: None,
            name: "geometry".to_string(),
            dependencies,
            outputs: vec!["swapchain".to_string()],
            enabled: true,
            command_scratch: Vec::new(),
        };
        (pass, shared)
    }

    /// The depth format this pass renders with. `D32_SFLOAT` is the cheapest
    /// depth format that is guaranteed to be supported as an attachment.
    pub const DEPTH_FORMAT: Format = Format::D32_SFLOAT;

    /// Build a pass with every resource it needs, and return the shared handle.
    ///
    /// The alternative is the sequence `build_uniforms` plus a hand-written
    /// `GraphicsPipelineDesc` plus a render pass, which only the test was doing —
    /// so outside the tests there was no way to obtain a working geometry pass
    /// at all, however much of the RHI was in place.
    ///
    /// `color_format` must match the surface the pass will draw into: a
    /// pipeline declares its colour target format, and using a different one
    /// than the framebuffer's is undefined behaviour rather than a warning. The
    /// caller learns it from the swapchain after attaching presentation, which
    /// is why registration has to come afterwards.
    ///
    /// `spirv` is taken as bytes instead of being read from a path so the
    /// render layer carries no knowledge of where assets live; the embedder
    /// uses `include_bytes!`.
    ///
    /// The framebuffer is left unset, so the pass draws into whatever image the
    /// renderer acquires. `width`/`height` are filled in on first use.
    pub fn create(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        color_format: Format,
        spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        // The presentation render pass, so its final layout is presentable
        // without a separate transition at the end of the frame.
        let render_pass =
            device.presentation_render_pass_with_depth(color_format, Self::DEPTH_FORMAT)?;
        Self::create_with_render_pass(device, items, render_pass, spirv)
    }

    /// As `create`, but with a caller-supplied render pass.
    ///
    /// A render pass fixes both the colour format *and* the final layout, and
    /// the final layout of a presentation pass is presentable rather than
    /// readable. An offscreen target has to end in something copyable, so a
    /// pass that can only present cannot be used to verify that it drew.
    pub fn create_with_render_pass(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        render_pass: crate::rhi::RenderPass,
        spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let (uniform_buffers, descriptor_layout, descriptor_sets) =
            build_uniforms(device, items.len())?;
        let pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            spirv,
            "geometry",
            geometry_shader_vertex_input_state(),
        )?;

        Ok(Self::with_state(GeometryPassState::with_resources(
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            render_pass,
            items,
        )))
    }

    /// As `create`, but also builds the water pipeline from `water_spirv`.
    ///
    /// The two pipelines share the vertex input, the render pass and the
    /// uniform layout. Only the shader differs: the ordinary geometry shader
    /// half-Lambert-shades everything, which turns a broad ocean into a sheet
    /// of uniform cyan, while the water shader adds Fresnel reflection,
    /// procedural ripple normals, sun glitter, crest foam and distance fog.
    pub fn create_with_water_pipeline(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        color_format: Format,
        spirv: &[u8],
        water_spirv: &[u8],
        sky_spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let render_pass =
            device.presentation_render_pass_with_depth(color_format, Self::DEPTH_FORMAT)?;
        Self::create_with_render_pass_water_and_sky(
            device,
            items,
            render_pass,
            spirv,
            water_spirv,
            sky_spirv,
        )
    }

    /// As [`Self::create_with_water_pipeline`], with a caller-supplied render
    /// pass. Also installs the fullscreen sky gradient, which is drawn before
    /// the items with depth testing off.
    pub fn create_with_render_pass_water_and_sky(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        render_pass: crate::rhi::RenderPass,
        spirv: &[u8],
        water_spirv: &[u8],
        sky_spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let (uniform_buffers, descriptor_layout, descriptor_sets) =
            build_uniforms(device, items.len())?;
        let pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            spirv,
            "geometry",
            geometry_shader_vertex_input_state(),
        )?;
        let water_pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            water_spirv,
            "water_surface",
            vertex_input_state(),
        )?;
        let sky_pipeline =
            Self::build_sky_pipeline(device, &render_pass, &descriptor_layout, sky_spirv)?;

        let (mut pass, state) = Self::with_state(GeometryPassState::with_resources(
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            render_pass,
            items,
        ));
        pass.water_pipeline = Some(water_pipeline);
        pass.sky_pipeline = Some(sky_pipeline);
        Ok((pass, state))
    }

    /// The sky has no vertex buffer and no depth state: a fullscreen triangle
    /// whose fragment shader rebuilds a view ray from the camera basis packed
    /// into the shared uniform block. Because that basis lives in the same
    /// buffer as the items, the sky pipeline reuses the geometry descriptor
    /// layout rather than owning a second set of buffers.
    fn build_sky_pipeline(
        device: &crate::rhi::Device,
        render_pass: &crate::rhi::RenderPass,
        descriptor_layout: &DescriptorSetLayout,
        spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<GraphicsPipeline> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, ColorTargetDesc,
            GraphicsPipelineDesc, InputAssemblyState, MultisampleState, PipelineShaderStage,
            RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: spirv.to_vec(),
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some("sky".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the sky shader module: {e}")))?;

        let desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: ShaderStage::FRAGMENT,
                    module,
                    entry_point: "fs_main".into(),
                },
            ],
            vertex_input_state: None,
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            rasterizer_state: Some(RasterizerState::double_sided()),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                    ..ColorTargetDesc::default()
                }],
                ..Default::default()
            }),
            // No depth test and no depth write: the sky must cover the cleared
            // colour, and every item drawn afterwards must cover the sky. When the
            // render pass has a depth attachment, Vulkan still requires a valid
            // pDepthStencilState (VUID-VkGraphicsPipelineCreateInfo-renderPass-09028).
            depth_stencil_state: if Self::render_pass_has_depth(render_pass) {
                Some(crate::rhi::DepthStencilState {
                    depth_test_enable: false,
                    depth_write_enable: false,
                    ..Default::default()
                })
            } else {
                None
            },
            ..Default::default()
        };

        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, render_pass, &[descriptor_layout])?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the sky graphics pipeline was not created on the device".into(),
            ));
        }
        Ok(pipeline)
    }

    /// As [`Self::create_with_water_pipeline`], with a caller-supplied render
    /// pass (needed by offscreen tests).
    pub fn create_with_render_pass_and_water(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        render_pass: crate::rhi::RenderPass,
        spirv: &[u8],
        water_spirv: &[u8],
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let (uniform_buffers, descriptor_layout, descriptor_sets) =
            build_uniforms(device, items.len())?;
        let pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            spirv,
            "geometry",
            geometry_shader_vertex_input_state(),
        )?;
        let water_pipeline = Self::build_pipeline(
            device,
            &render_pass,
            &descriptor_layout,
            water_spirv,
            "water_surface",
            vertex_input_state(),
        )?;

        let (mut pass, state) = Self::with_state(GeometryPassState::with_resources(
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            render_pass,
            items,
        ));
        pass.water_pipeline = Some(water_pipeline);
        Ok((pass, state))
    }

    /// Build one graphics pipeline against a render pass and uniform layout.
    ///
    /// The two pipelines share blend state, depth state, uniforms and render
    /// pass; only the shader and its vertex input differ. `geometry.spv` does
    /// not declare the tangent input, while `water_surface.spv` does, and
    /// validation rejects a strict subset in either direction.
    fn build_pipeline(
        device: &crate::rhi::Device,
        render_pass: &crate::rhi::RenderPass,
        descriptor_layout: &DescriptorSetLayout,
        spirv: &[u8],
        name: &str,
        vertex_input_state: crate::rhi::VertexInputState,
    ) -> crate::rhi::error::RhiResult<GraphicsPipeline> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            ColorBlendAttachment, ColorBlendState, ColorComponentFlags, ColorTargetDesc,
            GraphicsPipelineDesc, InputAssemblyState, MultisampleState, PipelineShaderStage,
            RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: spirv.to_vec(),
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some(name.into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the {name} shader module: {e}")))?;

        let mut desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: ShaderStage::FRAGMENT,
                    module,
                    entry_point: "fs_main".into(),
                },
            ],
            vertex_input_state: Some(vertex_input_state),
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            // Double sided so a mesh with a winding mistake is visible rather
            // than invisible, which looks exactly like "nothing is drawn".
            rasterizer_state: Some(RasterizerState::double_sided()),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
            color_blend_state: Some(ColorBlendState {
                attachments: vec![ColorBlendAttachment {
                    color_write_mask: ColorComponentFlags::R
                        | ColorComponentFlags::G
                        | ColorComponentFlags::B
                        | ColorComponentFlags::A,
                    ..ColorTargetDesc::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        };
        // Depth test and write only when the render pass actually has a depth
        // attachment; the two must agree or the pipeline is invalid.
        desc.depth_stencil_state =
            Self::render_pass_has_depth(render_pass).then(crate::rhi::DepthStencilState::enabled);

        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, render_pass, &[descriptor_layout])?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(format!(
                "the {name} graphics pipeline was not created on the device"
            )));
        }
        Ok(pipeline)
    }

    /// Whether a render pass declares a depth attachment.
    ///
    /// Read from the render pass rather than assumed, because the pipeline's
    /// depth state has to agree with it: a pipeline that declares a depth test
    /// against a render pass with no depth attachment is invalid, and one that
    /// omits the test against a pass that has depth leaves the depth buffer
    /// unwritten and useless.
    fn render_pass_has_depth(render_pass: &crate::rhi::RenderPass) -> bool {
        render_pass
            .desc()
            .subpasses
            .first()
            .is_some_and(|s| s.depth_stencil_attachment.is_some())
    }

    /// The framebuffer this pass should draw into this frame.
    ///
    /// A caller-pinned framebuffer wins: the caller said exactly where to draw,
    /// so there is nothing to resolve. Otherwise the pass draws into the image
    /// the renderer acquired, building a framebuffer for it on first use and
    /// again whenever the acquired index changes.
    ///
    /// The framebuffer is cached per image and reused while the acquired index
    /// does not change. A swapchain alternates between a small fixed set of
    /// images, so building one per frame would be pure cost; a resize is picked
    /// up because the extent it is built from is the presentation extent.
    ///
    /// `None` when there is no surface, or the recorded index is not a live
    /// image — the case where drawing is skipped rather than guessed at.
    fn resolve_target(
        state: &mut GeometryPassState,
        context: &RenderContext,
        resources: &HashMap<String, GraphResource>,
    ) -> Option<Framebuffer> {
        if state.framebuffer_pinned {
            return state.framebuffer.clone();
        }

        // Offscreen graph-resource target path (env-gated composed path).
        if let Some(color_name) = state.offscreen_color_target.clone() {
            let Some(color_res) = resources.get(&color_name) else {
                eprintln!("[geometry] offscreen: resource {color_name:?} not found in graph map");
                return None;
            };
            let Some(color_view) = color_res.view.clone() else {
                eprintln!(
                    "[geometry] offscreen: resource {color_name:?} has no view (texture={}, w={}, h={}, usage={:?})",
                    color_res.texture.is_some(),
                    color_res.width,
                    color_res.height,
                    color_res.usage
                );
                return None;
            };
            let width = color_res.width;
            let height = color_res.height;
            if width == 0 || height == 0 {
                eprintln!(
                    "[geometry] offscreen: resource {color_name:?} has zero size {width}x{height}"
                );
                return None;
            }
            let depth_view = if let Some(depth_name) = state.offscreen_depth_target.as_ref() {
                let depth_res = resources.get(depth_name)?;
                if depth_res.width != width || depth_res.height != height {
                    return None;
                }
                depth_res.view.clone()?
            } else {
                // Fallback to pass-owned depth texture.
                let stale = state
                    .depth_texture
                    .as_ref()
                    .is_none_or(|t| t.width() != width || t.height() != height);
                if stale {
                    let mut batch: Vec<crate::rhi::core::device::Releasable<'_>> = Vec::new();
                    if let Some(old) = state.framebuffer.as_ref() {
                        batch.push(crate::rhi::core::device::Releasable::Framebuffer(old));
                    }
                    if let Some(old) = state.depth_view.as_ref() {
                        batch.push(crate::rhi::core::device::Releasable::TextureView(old));
                    }
                    if let Some(old) = state.depth_texture.as_ref() {
                        batch.push(crate::rhi::core::device::Releasable::Texture(old));
                    }
                    context.device().release_many(&batch);
                    state.framebuffer = None;
                    state.depth_view = None;
                    state.depth_texture = None;
                    state.offscreen_color_view = None;
                    state.offscreen_depth_view = None;
                    let depth = context
                        .device()
                        .create_texture(
                            width,
                            height,
                            1,
                            state.depth_format,
                            crate::rhi::TextureUsage::DEPTH_STENCIL_ATTACHMENT
                                | crate::rhi::TextureUsage::TRANSFER_SRC,
                            1,
                        )
                        .ok()?;
                    let depth_view = context
                        .device()
                        .create_texture_view(
                            &depth,
                            &crate::rhi::TextureViewDesc {
                                texture: depth.clone(),
                                format: None,
                                view_type: crate::rhi::TextureViewType::D2,
                                aspects: crate::rhi::TextureAspectFlags::DEPTH,
                                base_mip_level: 0,
                                mip_level_count: 1,
                                base_array_layer: 0,
                                array_layer_count: 1,
                            },
                        )
                        .ok()?;
                    state.depth_texture = Some(depth);
                    state.depth_view = Some(depth_view);
                }
                state.depth_view.clone()?
            };

            let same = state.framebuffer_extent == Some(Extent2D { width, height })
                && state.offscreen_color_view.as_ref() == Some(&color_view)
                && state.offscreen_depth_view.as_ref() == Some(&depth_view);
            if same {
                if let Some(fb) = state.framebuffer.clone() {
                    return Some(fb);
                }
            }

            let _format = color_res.format;
            let rp = state.render_pass.clone();
            let mut attachments = vec![FramebufferAttachment {
                texture_view: color_view.clone(),
                layer: 0,
                mip_level: 0,
            }];
            if Self::render_pass_has_depth(&rp) {
                attachments.push(FramebufferAttachment {
                    texture_view: depth_view.clone(),
                    layer: 0,
                    mip_level: 0,
                });
            }
            let fb = match context.device().create_gpu_framebuffer(&FramebufferDesc {
                render_pass: rp,
                attachments,
                width,
                height,
                layers: 1,
            }) {
                Ok(fb) => fb,
                Err(e) => {
                    crate::error!("geometry", "offscreen framebuffer failed: {e}");
                    return None;
                }
            };
            // Release old framebuffer if replacing (avoid leak on resize).
            if let Some(old) = state.framebuffer.take() {
                if state.offscreen_color_view.is_some() || state.offscreen_depth_view.is_some() {
                    context.device().release_framebuffer(&old);
                }
            }
            state.framebuffer = Some(fb.clone());
            state.framebuffer_image = None;
            state.framebuffer_extent = Some(Extent2D { width, height });
            state.framebuffer_generation = None;
            state.offscreen_color_view = Some(color_view);
            state.offscreen_depth_view = Some(depth_view);
            return Some(fb);
        }

        // The extent is part of the cache key, not just the image index: see
        // `framebuffer_extent`. Without it, a resize that happens to reacquire
        // the same image number returns a framebuffer whose attachments are still
        // sized for the previous window.
        //
        // The generation is the other half, and unlike the extent it guards against
        // memory that no longer exists: see `framebuffer_generation`. Checked first
        // because it is the only part that can be wrong about *liveness* rather than
        // about sizing.
        let current_extent = context.presentation_extent;
        if state.framebuffer_generation == Some(context.swapchain_generation)
            && state.framebuffer_image == Some(context.swapchain_image_index)
            && state.framebuffer_extent == Some(current_extent)
        {
            return state.framebuffer.clone();
        }
        // Out of range until the renderer publishes presentation state, and
        // after a resize that rebuilt the chain mid-frame.
        let (image, view) = context.acquired_image()?;
        let format = context.presentation_format?;
        let width = context.presentation_extent.width;
        let height = context.presentation_extent.height;

        // The depth image is created on demand and rebuilt when the target size
        // changes, because a framebuffer's attachments must all be the same size
        // as the render area.
        if Self::render_pass_has_depth(&state.render_pass) {
            let stale = state
                .depth_texture
                .as_ref()
                .is_none_or(|t| t.width() != width || t.height() != height);
            if stale {
                // Bug №289: the old depth image is released *before* the new one
                // is created. Dropping the Rust `Texture` used to be enough
                // because the backend tracked nothing — but now every object goes
                // into a teardown list that is only walked at `vkDestroyDevice`,
                // so a depth image replaced on every resize would stay resident
                // in VRAM for the life of the process. A window dragged around for
                // an hour leaks one depth texture per resize step.
                //
                // Order matters more than it looks, and the first attempt at this
                // was wrong. The framebuffer currently cached references *both* the
                // old depth view and the old swapchain image view, so destroying
                // the depth first leaves that framebuffer holding a dead attachment.
                // Vulkan reports it at the next `vkCmdBeginRenderPass` as
                // `VUID-VkRenderPassBeginInfo-framebuffer-parameter` — an
                // invalid `VkImageView`, far from the call that caused it.
                //
                // So: framebuffer first (it references the views), then the depth
                // view (referenced by the framebuffer), then the depth image
                // (referenced by the view). That is the same dependency order the
                // device uses at teardown, applied early.
                // Bug №294: one device wait for the whole batch, not one per object.
                // Three objects are replaced at once, and three waits stall the GPU
                // three times for work that only needed finishing once — visible as
                // stutter on every resize step.
                //
                // Order is dependencies first, and it is not checked for us:
                // framebuffer references both views, the depth view references the
                // depth image. Backwards, the framebuffer is left holding a destroyed
                // attachment and the driver reports
                // `VUID-VkRenderPassBeginInfo-framebuffer-parameter` at the next
                // `beginRenderPass`, with nothing pointing back here.
                let mut batch: Vec<crate::rhi::core::device::Releasable<'_>> = Vec::new();
                if let Some(old) = state.framebuffer.as_ref() {
                    batch.push(crate::rhi::core::device::Releasable::Framebuffer(old));
                }
                if let Some(old) = state.depth_view.as_ref() {
                    batch.push(crate::rhi::core::device::Releasable::TextureView(old));
                }
                if let Some(old) = state.depth_texture.as_ref() {
                    batch.push(crate::rhi::core::device::Releasable::Texture(old));
                }
                context.device().release_many(&batch);

                state.framebuffer = None;
                state.depth_view = None;
                state.depth_texture = None;
                // The cached framebuffer is gone now, so it must not be reused even
                // though its recorded image and extent still match.
                state.framebuffer_image = None;
                state.framebuffer_extent = None;
                state.framebuffer_generation = None;
                let depth = match context.device().create_texture(
                    width,
                    height,
                    1,
                    state.depth_format,
                    // `TRANSFER_SRC` as well: the depth buffer is the one thing
                    // that says where the geometry actually is, and reading it
                    // back is the only way to check that — a depth test that
                    // never fires and a depth test that always fires produce
                    // the same picture. The shadow map's test needs it too.
                    crate::rhi::TextureUsage::DEPTH_STENCIL_ATTACHMENT
                        | crate::rhi::TextureUsage::TRANSFER_SRC,
                    1,
                ) {
                    Ok(texture) => texture,
                    Err(e) => {
                        crate::error!("geometry", "depth texture failed: {e}");
                        return None;
                    }
                };
                // Through the device, not `Texture::create_view`: the latter
                // builds a CPU-side handle with no GPU backing, and a framebuffer
                // attachment without backing is rejected — reported as
                // "framebuffer attachment has no GPU backing" from the frame
                // that tried to use it, with nothing at the point of the mistake.
                let depth_view = match context.device().create_texture_view(
                    &depth,
                    &crate::rhi::TextureViewDesc {
                        texture: depth.clone(),
                        format: None,
                        view_type: crate::rhi::TextureViewType::D2,
                        aspects: crate::rhi::TextureAspectFlags::DEPTH,
                        base_mip_level: 0,
                        mip_level_count: 1,
                        base_array_layer: 0,
                        array_layer_count: 1,
                    },
                ) {
                    Ok(view) => view,
                    Err(e) => {
                        crate::error!("geometry", "depth view failed: {e}");
                        return None;
                    }
                };
                state.depth_texture = Some(depth);
                state.depth_view = Some(depth_view);
            }
        }

        let framebuffer = if Self::render_pass_has_depth(&state.render_pass) {
            let depth_view = state.depth_view.clone()?;
            context.device().swapchain_image_framebuffer_with_depth(
                &state.render_pass,
                image,
                view,
                depth_view,
                format,
                width,
                height,
            )
        } else {
            context.device().swapchain_image_framebuffer(
                &state.render_pass,
                image,
                view,
                format,
                width,
                height,
            )
        };

        match framebuffer {
            Ok(framebuffer) => {
                // Same reason as the depth image above: a framebuffer replaced
                // because the acquired image or the extent changed used to stay in
                // the teardown list forever. Vulkan forbids destroying a framebuffer
                // whose attachments are still in flight, so this waits for the device
                // to go idle first — correct here precisely because the replacement
                // happens a handful of times per second at most, not per frame.
                //
                // Usually `None` already: the depth branch above takes it when the
                // size changed. This covers the case where the depth did not change
                // but the swapchain was rebuilt at the same extent.
                if let Some(old) = state.framebuffer.take() {
                    context.device().release_framebuffer(&old);
                }
                state.framebuffer = Some(framebuffer.clone());
                state.framebuffer_image = Some(context.swapchain_image_index);
                state.framebuffer_extent = Some(current_extent);
                state.framebuffer_generation = Some(context.swapchain_generation);
                Some(framebuffer)
            }
            Err(e) => {
                crate::error!(
                    "geometry",
                    "framebuffer for image {} failed: {e}",
                    context.swapchain_image_index
                );
                None
            }
        }
    }

    pub fn state(&self) -> Option<SharedState> {
        self.state.clone()
    }

    /// Point the pass at a specific framebuffer.
    ///
    /// This is a pin: the pass keeps this framebuffer whatever image the
    /// renderer acquires. Pass `None` to hand control back to the acquired
    /// image, which is what a windowed run wants.
    ///
    /// `width` and `height` are accepted for call-site compatibility but ignored.
    /// The viewport, scissor and render area now come from the live render
    /// context every frame, because a size handed in here goes stale the moment
    /// the window is resized or changes scale factor. Offscreen callers pass the
    /// size of the framebuffer they built, which is what `context.resolution`
    /// already reports.
    pub fn set_framebuffer(
        state: &SharedState,
        framebuffer: Option<Framebuffer>,
        _width: u32,
        _height: u32,
    ) {
        if let Ok(mut state) = state.lock() {
            let pinned = framebuffer.is_some();
            state.framebuffer = framebuffer;
            state.framebuffer_pinned = pinned;
            state.framebuffer_image = None;
        }
    }

    /// Hand the pass back to the image the renderer acquires each frame.
    pub fn clear_framebuffer_pin(state: &SharedState) {
        if let Ok(mut state) = state.lock() {
            state.framebuffer = None;
            state.framebuffer_pinned = false;
            state.framebuffer_image = None;
        }
    }

    /// Configure offscreen graph-resource targets for composed rendering.
    /// When set, resolve_target renders into named graph resources instead of swapchain.
    pub fn set_offscreen_targets(
        state: &SharedState,
        color_target: Option<String>,
        depth_target: Option<String>,
    ) {
        if let Ok(mut state) = state.lock() {
            let changed = state.offscreen_color_target != color_target
                || state.offscreen_depth_target != depth_target;
            state.offscreen_color_target = color_target;
            state.offscreen_depth_target = depth_target;
            if changed {
                state.framebuffer = None;
                state.framebuffer_pinned = false;
                state.framebuffer_image = None;
                state.framebuffer_extent = None;
                state.framebuffer_generation = None;
                state.offscreen_color_view = None;
                state.offscreen_depth_view = None;
            }
        }
    }

    /// Wire cluster buffers into the active production geometry presentation path.
    ///
    /// Bug #802: GeometryPass does not yet consume clusters in shaders, but this
    /// keeps the producer->consumer plumbing explicit and symmetric with ForwardPass.
    /// Auto-wiring from graph resources also occurs during execute.
    pub fn set_cluster_buffers(
        state: &SharedState,
        lights: crate::rhi::Buffer,
        indices: crate::rhi::Buffer,
        counts: Option<crate::rhi::Buffer>,
        config: crate::render::passes::cluster::ClusterConfig,
    ) {
        if let Ok(mut state) = state.lock() {
            state.cluster_lights_buffer = Some(lights);
            state.cluster_indices_buffer = Some(indices);
            state.cluster_counts_buffer = counts;
            state.cluster_config = config;
        }
    }

    /// Update the MVP and lighting uniforms for this frame.
    ///
    /// Takes the device explicitly rather than reading it from the context, so
    /// this is callable from outside a graph execution.
    ///
    /// One uniform buffer is written per item, because the MVP includes the
    /// item's own model matrix: `mvp = projection * view * model`. With a
    /// single buffer for the pass, the last item written would be the one
    /// every draw used, and `GeometryItem::model` would change nothing.
    /// Bug №654.
    ///
    /// Returns whether the GPU now holds this frame's uniforms. A failure on
    /// one item fails the whole frame: a partial update leaves some items
    /// drawn with the previous frame's matrix.
    ///
    /// Water animation time is zero here. The main loop calls
    /// [`Self::update_uniforms_with_water`] so the ripples move; callers that
    /// do not draw water do not need to know that the field exists.
    #[must_use]
    pub fn update_uniforms(
        state: &SharedState,
        device: &crate::rhi::Device,
        view: Mat4,
        projection: Mat4,
    ) -> bool {
        Self::update_uniforms_with_water(state, device, view, projection, 0.0, None, None, None)
    }

    /// As [`Self::update_uniforms`], with the water animation clock, the
    /// scene's water material and the wave field the surface was built from.
    ///
    /// `water` is optional because a scene can contain no water at all: the
    /// defaults then match [`WaterMaterial::ocean`], and the water shader (if
    /// the pass has one) still produces a usable sea.
    ///
    /// `waves` is optional for the same reason. When it is present the water
    /// shader receives the four Gerstner waves and computes the surface normal
    /// per fragment; without it the water still draws, but the normal is the
    /// one interpolated from the mesh vertices.
    ///
    /// `focus` is the world-space point the water should churn around — the
    /// ship's hull at the waterline. It drives the foam ring and the radial
    /// wake ripples; `None` leaves undisturbed open sea.
    #[must_use]
    pub fn update_uniforms_with_water(
        state: &SharedState,
        device: &crate::rhi::Device,
        view: Mat4,
        projection: Mat4,
        water_time: f32,
        water: Option<&WaterMaterial>,
        waves: Option<&WaveSystem>,
        focus: Option<Vec3>,
    ) -> bool {
        Self::update_uniforms_with_weather(
            state, device, view, projection, water_time, water, waves, focus, None,
        )
    }

    /// The 6.4 door: the same uniforms, with the match's weather driving the
    /// water shader's fog density. `None` is exactly the pre-weather picture.
    #[must_use]
    pub fn update_uniforms_with_weather(
        state: &SharedState,
        device: &crate::rhi::Device,
        view: Mat4,
        projection: Mat4,
        water_time: f32,
        water: Option<&WaterMaterial>,
        waves: Option<&WaveSystem>,
        focus: Option<Vec3>,
        weather: Option<rfs_core::weather::WeatherState>,
    ) -> bool {
        let Ok(state) = state.lock() else {
            return false;
        };

        // The geometry light stays in view space, as the geometry shader
        // expects. The water's sun is fixed in world space instead: a glitter
        // path that swung with the camera would read as a spotlight following
        // the player, not as the sun.
        let light = Vec3::new(0.4, 0.7, 1.0).normalize();
        let inverse_view = view.inverse();
        let camera_position = inverse_view.transform_point3(Vec3::ZERO);
        let sun = Vec3::from(WORLD_SUN).normalize();

        // Camera basis for the skybox. The sky shader rebuilds a world-space
        // view ray from these, so the gradient and clouds rotate with the
        // camera instead of being painted onto the screen.
        let camera_right = inverse_view.transform_vector3(Vec3::X).normalize();
        let camera_up = inverse_view.transform_vector3(Vec3::Y).normalize();
        let camera_forward = inverse_view.transform_vector3(-Vec3::Z).normalize();
        let tan_half_fov = 1.0 / projection.y_axis.y.abs().max(1e-6);
        let aspect = (projection.y_axis.y / projection.x_axis.x).abs().max(1e-6);

        // The hull is stationary in this scene, so the wake is only a thin
        // waterline collar. A wide ring reads as a white puddle glued to the
        // ship; once the hull actually moves, scale this by its speed. The
        // radius belongs to the hull being drawn, so it comes from the water
        // material; a material that never set one gets the showcase hull's
        // 2.6 m collar.
        const SHOWCASE_WAKE_RADIUS: f32 = 2.6;
        let (focus_point, wake_strength, wake_radius) = match focus {
            Some(point) => (
                point,
                0.30,
                water.map_or(SHOWCASE_WAKE_RADIUS, |w| {
                    let radius = w.wake_radius;
                    if radius > 1e-3 {
                        radius
                    } else {
                        SHOWCASE_WAKE_RADIUS
                    }
                }),
            ),
            None => (Vec3::ZERO, 0.0, 0.0),
        };

        let (deep, shallow, clarity, foam_intensity, fresnel_bias) = match water {
            Some(water) => (
                water.deep_color,
                water.shallow_color,
                water.clarity.clamp(0.0, 1.0),
                water.foam_intensity.clamp(0.0, 1.0),
                water.fresnel_bias.clamp(0.0, 1.0),
            ),
            None => (DEFAULT_WATER_DEEP, DEFAULT_WATER_SHALLOW, 0.8, 0.4, 0.02),
        };

        // Sin/cos lose their useful precision once the argument is huge; a
        // client left running for hours must not slowly turn the ripples into
        // a staircase.
        let time = water_time.rem_euclid(rfs_core::ocean::OCEAN_TIME_WRAP as f32);
        let (packed_waves, wave_speeds) = match waves {
            Some(waves) => waves.shader_waves(),
            None => ([[0.0; 4]; 4], [0.0; 4]),
        };
        let mut all_ok = true;

        for (index, item) in state.items.iter().enumerate() {
            let Some(buffer) = state.uniform_buffers.get(index) else {
                eprintln!(
                    "[geometry] no uniform buffer for item {:?} ({} of {} have one)",
                    item.name,
                    state.uniform_buffers.len(),
                    state.items.len()
                );
                all_ok = false;
                continue;
            };

            // Column-major, so the 16 floats of the matrix go down unchanged.
            let mvp = projection * view * item.model;
            let mut data = [0.0f32; 128];
            data[..16].copy_from_slice(&mvp.to_cols_array());
            data[16..20].copy_from_slice(&[light.x, light.y, light.z, 0.0]);
            data[20..24].copy_from_slice(&[1.0, 0.96, 0.9, 1.0]);
            data[24..28].copy_from_slice(&[0.18, 0.2, 0.24, 1.0]);

            // Water-only fields. The ordinary geometry shader declares a
            // 112-byte struct and simply never reads past `ambient`.
            data[28..44].copy_from_slice(&item.model.to_cols_array());
            data[44..47].copy_from_slice(&[
                camera_position.x,
                camera_position.y,
                camera_position.z,
            ]);
            data[47] = 1.0;
            data[48..51].copy_from_slice(&[sun.x, sun.y, sun.z]);
            data[51] = 0.0;
            data[52..56].copy_from_slice(&[time, clarity, foam_intensity, 0.0]);
            data[56..60].copy_from_slice(&[
                CLEAR_COLOR[0],
                CLEAR_COLOR[1],
                CLEAR_COLOR[2],
                water_fog_density(weather),
            ]);
            data[60..64].copy_from_slice(&[
                WATER_SKY_COLOR[0],
                WATER_SKY_COLOR[1],
                WATER_SKY_COLOR[2],
                WATER_REFLECTION_STRENGTH,
            ]);
            data[64..68].copy_from_slice(&deep);
            data[68..72].copy_from_slice(&shallow);
            // Fresnel bias, sun specular exponent, ripple strength, Gerstner
            // choppiness. The shader needs the same horizontal-displacement
            // factor the CPU mesh used, or its normals stop matching the
            // surface.
            data[72..76].copy_from_slice(&[fresnel_bias, 220.0, 2.2, GERSTNER_CHOPPINESS]);

            // The wave field the mesh was displaced by, so the fragment
            // shader can differentiate it and place a smooth normal inside a
            // cell. All zeros (no wave system) leaves a flat normal.
            for (slot, wave) in packed_waves.iter().enumerate() {
                let base = 76 + slot * 4;
                data[base..base + 4].copy_from_slice(wave);
            }
            data[92..96].copy_from_slice(&wave_speeds);

            // Camera basis and projection constants, used by `sky.wgsl` to
            // turn screen coordinates into a world-space direction.
            data[96..100].copy_from_slice(&[
                camera_right.x,
                camera_right.y,
                camera_right.z,
                aspect,
            ]);
            data[100..104].copy_from_slice(&[camera_up.x, camera_up.y, camera_up.z, tan_half_fov]);
            data[104..108].copy_from_slice(&[
                camera_forward.x,
                camera_forward.y,
                camera_forward.z,
                0.0,
            ]);
            // The hull's waterline contact point: foam ring and radial ripples.
            data[108..112].copy_from_slice(&[
                focus_point.x,
                focus_point.y,
                focus_point.z,
                wake_radius,
            ]);
            // The wave envelope lets the water shader normalise a per-fragment
            // crest height by the same maximum the CPU mesh used.
            let wave_envelope = waves.map_or(0.0, |waves| waves.max_height());
            data[112..116].copy_from_slice(&[wake_strength, 1.0, wave_envelope, 0.0]);

            // A failed uniform upload leaves the previous frame's MVP on the
            // GPU, which would draw the mesh under the old camera. Report it
            // rather than letting the frame go out with transforms nobody
            // asked for.
            if let Err(e) = device.upload_buffer(buffer, &data) {
                eprintln!("[geometry] uniform upload failed for {}: {e}", item.name);
                all_ok = false;
            }
        }
        all_ok
    }
}

impl Default for GeometryPass {
    fn default() -> Self {
        Self::new()
    }
}

impl RenderPass for GeometryPass {
    fn name(&self) -> &str {
        &self.name
    }

    fn dependencies(&self) -> &[PassDependency] {
        &self.dependencies
    }

    fn outputs(&self) -> &[String] {
        &self.outputs
    }

    fn is_enabled(&self) -> bool {
        self.enabled && self.state.is_some()
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        scene: &mut Scene,
        resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        // Bug №653: the pass reports what it did, so the graph can tell "was
        // called" from "contributed to the frame". Every early exit below
        // names its reason, because a name on the list cannot tell "no items"
        // from "no framebuffer".
        //
        // Held only for the duration of recording: the state is shared with the
        // caller, and holding the lock across the graph's other passes would
        // serialise them behind this one for no reason.
        let Some(shared) = self.state.as_ref() else {
            eprintln!("[geometry] early exit: state is None");
            return PassOutcome::skipped("state is None");
        };
        let Ok(mut state) = shared.lock() else {
            eprintln!("[geometry] early exit: state lock poisoned");
            return PassOutcome::skipped("state lock poisoned");
        };
        if state.items.is_empty() {
            eprintln!("[geometry] early exit: no items");
            return PassOutcome::skipped("no items");
        }
        // Bug #802: auto-wire cluster buffers from graph resources on the active
        // production geometry presentation path. GeometryPass does not yet consume
        // clusters in its shaders, but holding the handles makes producer->consumer
        // wiring real on this path; full end-to-end consumption remains residual.
        if state.cluster_lights_buffer.is_none() || state.cluster_indices_buffer.is_none() {
            let lights = resources
                .get("cluster_lights")
                .and_then(|r| r.buffer.clone());
            let indices = resources
                .get("clusters")
                .or_else(|| resources.get("cluster_indices"))
                .and_then(|r| r.buffer.clone());
            let counts = resources
                .get("cluster_counts")
                .and_then(|r| r.buffer.clone());
            if let (Some(lights), Some(indices)) = (lights, indices) {
                state.cluster_lights_buffer = Some(lights);
                state.cluster_indices_buffer = Some(indices);
                if state.cluster_counts_buffer.is_none() {
                    state.cluster_counts_buffer = counts;
                }
            }
        }
        let Some(framebuffer) = Self::resolve_target(&mut state, context, resources) else {
            eprintln!(
                "[geometry] early exit: resolve_target failed \
                 (image_index={}, presentation_format={:?}, resolution={}x{})",
                context.swapchain_image_index,
                context.presentation_format,
                context.resolution.width,
                context.resolution.height
            );
            return PassOutcome::skipped("no target framebuffer");
        };
        let framebuffer = framebuffer.clone();

        // The target size is read from the live framebuffer every frame, never from
        // state captured at `create`. Three reasons, all learned the hard way:
        //
        //  - A size fixed at creation is wrong as soon as the window resizes or
        //    the window moves to a monitor with another scale factor. The window
        //    is created with a *logical* size while the swapchain holds *physical*
        //    pixels, so at 125% scaling a 1280x720 window yields a 1600x900
        //    swapchain and a frozen 1280x720 viewport covers only the corner.
        //  - The extent has to be the one the framebuffer was built from, or the
        //    viewport and the attachments disagree. The framebuffer's own
        //    descriptor is exactly that size, and it is the same value
        //    `record.rs` falls back to when no render area was recorded, so the
        //    two agree by construction.
        //  - Offscreen rendering has no presentation extent and a headless
        //    context may have no resolution either, so those cannot be the
        //    primary source: a pass that trusted them drew nothing at all.
        let desc = framebuffer.desc();
        let (fb_width, fb_height) = (desc.width, desc.height);
        let extent = context.presentation_extent;
        let (width, height) = if fb_width != 0 && fb_height != 0 {
            (fb_width, fb_height)
        } else if extent.width != 0 && extent.height != 0 {
            (extent.width, extent.height)
        } else {
            (context.resolution.width, context.resolution.height)
        };
        if width == 0 || height == 0 {
            // Nothing to draw into. Recording a zero-sized viewport would be
            // meaningless at best, and a framebuffer whose attachments are
            // zero-sized cannot be created at all.
            eprintln!(
                "[geometry] early exit: no drawable extent (framebuffer {fb_width}x{fb_height}, \
                 presentation {}x{}, resolution {}x{})",
                extent.width, extent.height, context.resolution.width, context.resolution.height
            );
            return PassOutcome::skipped("no drawable extent");
        }

        let mut commands = std::mem::take(&mut self.command_scratch);
        commands.clear();
        // Begin+viewport+scissor+end = 4, sky = 3 when present, per item up to 5
        // (bind pipeline + bind sets + bind VB + bind IB + draw indexed).
        let sky_cmds = if self.sky_pipeline.is_some() { 3 } else { 0 };
        commands.reserve(4 + sky_cmds + state.items.len() * 5 + 1);
        // One clear value per attachment, in attachment order. A depth
        // attachment with a clear load operation but no matching clear value
        // is invalid, so the depth attachment needs one too: far plane, which
        // makes every fragment pass the `Less` test on the first frame.
        let has_depth = Self::render_pass_has_depth(&state.render_pass);
        let mut clear_values = Vec::with_capacity(if has_depth { 2 } else { 1 });
        clear_values.push(crate::rhi::ClearValue::color(
            CLEAR_COLOR[0],
            CLEAR_COLOR[1],
            CLEAR_COLOR[2],
            1.0,
        ));
        if has_depth {
            clear_values.push(crate::rhi::ClearValue::depth_stencil(1.0, 0));
        }
        commands.push(Command::BeginRenderPass(RenderPassBeginInfo {
            render_pass: state.render_pass.clone(),
            framebuffer: framebuffer.clone(),
            render_area: Rect2D {
                offset: Offset2D { x: 0, y: 0 },
                extent: Extent2D { width, height },
            },
            // Mid grey, so an unlit surface is distinguishable from a cleared
            // black one.
            clear_values,
        }));

        commands.push(Command::SetViewport(Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));
        commands.push(Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D { width, height },
        }));

        // The sky is one fullscreen triangle drawn before every item. It has
        // no vertex buffer and no depth state, so the items below simply paint
        // over it; the water is opaque in this slice, so no blending is
        // involved either. It borrows item zero's descriptor set: the sky only
        // reads the camera basis, which every item's uniform buffer carries.
        if let Some(sky) = self.sky_pipeline.as_ref() {
            if let Some(descriptor_set) = state.descriptor_sets.first() {
                commands.push(Command::BindGraphicsPipeline(sky.clone()));
                commands.push(Command::BindDescriptorSets {
                    pipeline: sky.clone(),
                    first_set: 0,
                    sets: vec![descriptor_set.clone()],
                });
                commands.push(Command::Draw {
                    vertex_count: 3,
                    instance_count: 1,
                    first_vertex: 0,
                    first_instance: 0,
                });
            }
        }

        // Water is drawn after every solid, even though this slice writes it
        // as an opaque surface: the submerged part of a hull must be covered
        // by the water in front of it. Sorting here, rather than in
        // `items_for_scene`, keeps one draw order for both the water-aware and
        // the plain geometry constructors. The sort is stable, so two water
        // items keep the scene's order.
        let mut draw_order = std::mem::take(&mut state.draw_order);
        draw_order.clear();
        draw_order.extend(state.items.iter().enumerate().map(|(index, item)| {
            let is_water = item
                .entity_id
                .and_then(|id| scene.get_entity(id))
                .and_then(|entity| entity.get_component::<MaterialComponent>())
                .is_some_and(|material| material.get_water().is_some());
            (index, is_water)
        }));
        draw_order.sort_by_key(|(_, is_water)| *is_water);

        // Bug №654: the descriptor set is bound **per item**, immediately
        // before that item's draw.
        //
        // It used to be bound once for the whole pass, and the set pointed at
        // one uniform buffer holding one MVP — so every item was drawn with
        // the same matrix and `GeometryItem::model` was inert. The model
        // matrix is part of the MVP now, and the MVP lives in the item's own
        // uniform buffer, so the set has to change with the item.
        let mut bound_water: Option<bool> = None;
        for &(index, is_water) in &draw_order {
            let item = &state.items[index];
            let Some(descriptor_set) = state.descriptor_sets.get(index) else {
                crate::error!(
                    "geometry",
                    "no descriptor set for item {:?}: the pass has {} sets for {} items",
                    item.name,
                    state.descriptor_sets.len(),
                    state.items.len()
                );
                continue;
            };

            // A scene can mark water without the pass having a water shader —
            // the plain `create` constructors and the examples do exactly
            // that. Fall back to the geometry pipeline rather than skipping
            // the item.
            let (pipeline, water) = if is_water {
                if let Some(water_pipeline) = self.water_pipeline.as_ref() {
                    (water_pipeline.clone(), true)
                } else {
                    (state.pipeline.clone(), false)
                }
            } else {
                (state.pipeline.clone(), false)
            };
            if bound_water != Some(water) {
                commands.push(Command::BindGraphicsPipeline(pipeline.clone()));
                bound_water = Some(water);
            }

            commands.push(Command::BindDescriptorSets {
                pipeline: pipeline.clone(),
                first_set: 0,
                sets: vec![descriptor_set.clone()],
            });
            commands.push(Command::BindVertexBuffers {
                first_binding: 0,
                buffers: vec![((*item.vertex_buffer).clone(), 0)],
            });
            commands.push(Command::BindIndexBuffer {
                buffer: (*item.index_buffer).clone(),
                offset: 0,
                // The item carries the *render layer's* index type, which
                // includes 8-bit; the RHI has no such type, so such a mesh is
                // skipped rather than bound with the wrong stride — the
                // geometry would be read at the wrong offsets.
                index_type: match item.index_type {
                    crate::render::meshes::IndexType::U16 => crate::rhi::IndexType::U16,
                    crate::render::meshes::IndexType::U32 => crate::rhi::IndexType::U32,
                    crate::render::meshes::IndexType::U8 => {
                        crate::warn!("geometry", "{}: 8-bit indices are not supported", item.name);
                        continue;
                    }
                },
            });
            commands.push(Command::DrawIndexed {
                index_count: item.index_count,
                instance_count: 1,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            });
        }
        state.draw_order = draw_order;

        commands.push(Command::EndRenderPass);

        let mut record_failed = false;
        for command in commands.drain(..) {
            // `record` reports whether the command was kept; a rejected one
            // means the encoder is not recording, which is a programming error
            // rather than something to retry.
            if !encoder.record(command) {
                crate::error!(
                    "geometry",
                    "a command was rejected: the encoder is not recording"
                );
                record_failed = true;
                break;
            }
        }
        if record_failed {
            commands.clear();
            self.command_scratch = commands;
            return PassOutcome::skipped("the encoder rejected a command");
        }
        self.command_scratch = commands;
        PassOutcome::recorded()
    }
}

/// Build the uniform buffer, descriptor layout and set for the geometry shader.
pub fn build_uniforms(
    device: &crate::rhi::Device,
    item_count: usize,
) -> crate::rhi::error::RhiResult<(
    Vec<crate::rhi::Buffer>,
    DescriptorSetLayout,
    Vec<DescriptorSet>,
)> {
    // Bug №642: the layout creation is fallible now, and the backend's
    // refusal travels instead of disappearing behind a stand-in layout.
    let layout = device
        .create_descriptor_set_layout(&DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty: DescriptorType::UniformBuffer,
                count: 1,
                stages: ShaderStage::VERTEX | ShaderStage::FRAGMENT,
                immutable_samplers: None,
            }],
        })
        .map_err(|e| {
            crate::rhi::error::RhiError::BackendError(format!("the geometry uniform layout: {e}"))
        })?;

    // Bug №654: one uniform buffer and one descriptor set **per item**, not
    // per pass.
    //
    // The uniform holds the MVP, and the MVP includes the item's model matrix.
    // With one buffer for the whole pass, the last item written would be the
    // one every draw used — so `GeometryItem::model` could be set to anything
    // and nothing would move. The field was public, documented, and inert.
    //
    // One buffer and one set per item is the fix that needs no new RHI
    // capability. The alternatives both cost more: push constants are not
    // implemented in the Vulkan backend at all (only the descriptor types
    // exist), and a dynamic uniform buffer with a per-draw offset would need
    // a new command and a new descriptor type.
    let mut buffers = Vec::with_capacity(item_count);
    let mut sets = Vec::with_capacity(item_count);
    for _ in 0..item_count {
        let uniform = device
            .create_buffer(UNIFORM_SIZE, BufferUsage::UNIFORM, true)
            .map_err(|e| {
                crate::rhi::error::RhiError::BackendError(format!(
                    "the geometry uniform buffer: {e}"
                ))
            })?;
        let set = device.create_descriptor_set(&layout)?;

        device.write_descriptors(
            &set,
            &[DescriptorWrite {
                dst_set: set.clone(),
                dst_binding: 0,
                dst_array_element: 0,
                descriptors: vec![DescriptorInfo::Buffer(uniform.clone(), 0, UNIFORM_SIZE)],
            }],
        )?;

        buffers.push(uniform);
        sets.push(set);
    }

    Ok((buffers, layout, sets))
}

/// Vertex layout matching the render layer's `Vertex` and `geometry.wgsl`.
///
/// The offsets and the stride are read from the real `Vertex` with
/// `offset_of!`/`size_of!` instead of being summed from format sizes.
/// `Vertex` is `#[repr(C)]` and glam's `Vec4` is 16-byte aligned, so the struct
/// contains padding that the sum of format sizes does not: summing gives a
/// stride of 64 where the struct is 80, and a 0-byte hole before `tangent` and
/// another before `color`. A pipeline declaring those summed offsets is not
/// rejected by the driver — it silently reads each vertex from the wrong
/// address, which shows up as geometry that is not the geometry in the buffer.
///
/// Deriving the layout from the struct means the two cannot drift apart again.
pub fn vertex_input_state() -> crate::rhi::VertexInputState {
    use std::mem::{offset_of, size_of};

    use crate::render::meshes::Vertex;
    use crate::rhi::{VertexAttribute, VertexBinding, VertexInputRate};

    crate::rhi::VertexInputState {
        bindings: vec![VertexBinding {
            binding: 0,
            stride: size_of::<Vertex>() as u32,
            input_rate: VertexInputRate::Vertex,
        }],
        attributes: vec![
            VertexAttribute {
                binding: 0,
                location: 0,
                format: Format::R32G32B32_SFLOAT,
                offset: offset_of!(Vertex, position) as u32,
            },
            VertexAttribute {
                binding: 0,
                location: 1,
                format: Format::R32G32B32_SFLOAT,
                offset: offset_of!(Vertex, normal) as u32,
            },
            VertexAttribute {
                binding: 0,
                location: 2,
                format: Format::RGBA32_SFLOAT,
                offset: offset_of!(Vertex, tangent) as u32,
            },
            VertexAttribute {
                binding: 0,
                location: 3,
                format: Format::R32G32_SFLOAT,
                offset: offset_of!(Vertex, tex_coord) as u32,
            },
            VertexAttribute {
                binding: 0,
                location: 4,
                format: Format::RGBA32_SFLOAT,
                offset: offset_of!(Vertex, color) as u32,
            },
        ],
    }
}

/// Vertex layout for the geometry shader specifically.
///
/// `geometry.wgsl` consumes locations 0, 1, 3 and 4. Location 2 is the mesh's
/// tangent: the other pipelines (shadow, forward, transparent, water) use it,
/// but this shader deliberately does not. Declaring it here anyway makes the
/// Vulkan validation layer report `Shader-OutputNotConsumed` for attribute 2 at
/// every pipeline creation — a real layout/shader disagreement, even though the
/// draw itself is unaffected. Offsets and stride stay derived from `Vertex` so
/// the four consumed attributes cannot drift from the buffer.
pub fn geometry_shader_vertex_input_state() -> crate::rhi::VertexInputState {
    let mut state = vertex_input_state();
    state.attributes.retain(|attribute| attribute.location != 2);
    state
}

#[cfg(test)]
mod weather_fog_tests {
    use super::*;
    use rfs_core::weather::WeatherState;

    #[test]
    fn no_weather_keeps_the_authored_haze() {
        assert_eq!(water_fog_density(None), WATER_FOG_DENSITY);
        assert_eq!(
            water_fog_density(Some(WeatherState::calm())),
            WATER_FOG_DENSITY,
            "an explicit calm roll must not change the 6.3 picture"
        );
    }

    #[test]
    fn a_storm_thickens_the_haze_the_server_also_uses_for_detection() {
        use rfs_core::weather::{WeatherKind, WEATHER_BASE_VISIBILITY};

        let storm = WeatherState {
            kind: WeatherKind::Storm,
            storm_force: 0.9,
            precipitation: 0.9,
            fog: 0.5,
            visibility: WEATHER_BASE_VISIBILITY,
            ..WeatherState::calm()
        }
        .sanitized();
        assert!(water_fog_density(Some(storm)) > WATER_FOG_DENSITY);
        assert_eq!(
            water_fog_density(Some(storm)),
            WATER_FOG_DENSITY * storm.fog_density_multiplier()
        );
        assert!(storm.detection_range(9000.0) < 9000.0);
    }
}
