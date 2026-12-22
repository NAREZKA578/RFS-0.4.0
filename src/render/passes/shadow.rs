//! Shadow Render Pass
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The pass renders the scene from the light's point of view into a depth
//! image: the shadow map. It is the first half of shadows, and the half that
//! can exist on its own — the map is a real image with the scene's depth in
//! it, and the test reads that image back and checks the geometry is there.
//!
//! What this pass used to be: a set of CPU-side descriptions with no native
//! handle (`Texture::new`, `RenderPass::new`, `Framebuffer::new` — the
//! translator refuses all three), a pipeline that was `None` with the comment
//! "this would require a shadow shader" — the shader is `shadow.spv` and has
//! been there all along — and an `execute` that opened a render pass and
//! closed it again without drawing anything. It reported itself as having
//! recorded work, because recording an empty pass is recording.
//!
//! The geometry is the scene's, so the pass takes the same items the geometry
//! pass draws, and each item gets its own uniform block: the light's matrix
//! and the item's model matrix. One uniform for the whole pass would draw
//! every item with the last one's matrix, which is the mistake the geometry
//! pass already made once (№654).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use glam::{Mat4, Vec3, Vec4};

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::passes::base::BaseRenderPass;
use crate::render::passes::geometry::GeometryItem;
use crate::render::scene::Scene;
use crate::rhi::{
    AttachmentDescription, AttachmentReference, Command, CommandEncoder, DescriptorInfo,
    DescriptorSet, DescriptorSetLayout, DescriptorWrite, Framebuffer, FramebufferAttachment,
    FramebufferDesc, GraphicsPipeline, Offset2D, Rect2D, RenderPassDesc, SubpassDescription,
};

/// The shadow map's depth format.
///
/// `D32_SFLOAT`: a depth format the RHI can both write as an attachment and
/// read as a sampled image — the second half of that only became possible
/// when the RHI learned to describe a depth view with the depth layout and to
/// refuse a filtering sampler over one (№683).
pub const SHADOW_FORMAT: crate::rhi::Format = crate::rhi::Format::D32_SFLOAT;

/// The uniform block, matching the canonical shadow shader source in `assets/shaders/`:
/// `mat4 light_space_matrix` + `mat4 model` = 128 bytes.
const UNIFORM_SIZE: u64 = 16 * 4 * 2;

/// The name of the graph's resource holding the shadow map.
pub const SHADOW_MAP_RESOURCE: &str = "shadow_map";

/// Shadow map configuration.
///
/// Bug #129: this is the lighting module's [`crate::render::lighting::shadows::ShadowConfig`],
/// re-exported under the path the pass has always used. There is one type, so
/// a caller can hand the pass the config it built for the lighting module and
/// the two cannot disagree. The pass reads `resolution`, `cascade_count`,
/// `cascade_distances`, `bias` and `normal_bias`; `enabled`/`quality` are the
/// lighting module's fields and are ignored here.
pub use crate::render::lighting::shadows::ShadowConfig;

/// The light's view-projection for a point light at `light_position`.
///
/// A point light has no direction, so its shadow map is a perspective frustum
/// from the light towards the target, and the shadow map is that frustum's
/// depth. A directional light has a direction and no position, and its map is
/// an orthographic projection of the same volume — that is the case the
/// cascades belong to, and it is not implemented here.
///
/// The frustum is 90 degrees wide, which is a cube: the map is square, and
/// the projection's aspect is 1, so the texture's texels stay square. A
/// frustum narrower than a cube would waste the map's corners, and wider
/// would push the resolution where it is needed least.
pub fn light_view_projection(light_position: Vec3, target: Vec3, distance: f32) -> Mat4 {
    let projection = Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1, distance.max(1.0));
    // A light directly above (or below) its target makes the Y up vector
    // parallel to the view direction, and glam then normalises a zero cross
    // into a NaN matrix. A degenerate eye/target pair has no direction at all;
    // the projection alone is the honest answer there.
    let to_target = target - light_position;
    if to_target.length_squared() < 1e-8 {
        return projection;
    }
    let direction = to_target.normalize();
    let up = if direction.cross(Vec3::Y).length_squared() < 1e-6 {
        Vec3::Z
    } else {
        Vec3::Y
    };
    let view = Mat4::look_at_rh(light_position, target, up);
    projection * view
}

/// The light's matrices, one per cascade.
///
/// A directional light's shadow is parallel, so one map for the whole scene
/// would spend its resolution on the far plane, where the shadow is a few
/// pixels wide. So the camera's frustum is cut into slices by distance, and
/// each slice gets its own orthographic map: the near slice covers a small
/// volume in great detail, the far one a large volume in less.
///
/// The slices are given by `splits`: the distances at which the frustum is
/// cut. The first slice runs from `near` to `splits[0]`, the second from
/// `splits[0]` to `splits[1]`, and the last to `far`.
///
/// The function is pure and does no GPU work, so the geometry of the slices
/// can be checked without a device.
///
/// Scaffold: the live frame in `main.rs` still hands the pass one manual
/// orthographic matrix. The pass and its per-cascade buffers support more,
/// but nothing calls this yet.
pub fn cascade_matrices(
    view: Mat4,
    projection: Mat4,
    light_direction: Vec3,
    near: f32,
    far: f32,
    splits: &[f32],
) -> Vec<Mat4> {
    let view_projection = projection * view;
    let inverse = view_projection.inverse();
    let direction = light_direction.normalize();
    // The up vector has to be perpendicular to the light's direction, or the
    // light's view is degenerate. A light pointing straight up or down is the
    // case where the obvious up vector fails.
    let up = if direction.dot(Vec3::Y).abs() > 0.99 {
        Vec3::Z
    } else {
        Vec3::Y
    };

    // The depth of a point `d` units away, in the clip space's z.
    //
    // The projection is not linear in the depth, so a slice's ends have to be
    // found in the clip space and not in the view space. Getting this wrong
    // puts the slice's far end in the wrong place, and the shadows in the
    // slice do not line up with the geometry.
    // Vulkan clip space is 0 <= z <= 1, not OpenGL's -1..1: the shaders invert
    // depth with the Vulkan form, so the slice ends have to be found with it.
    // The OpenGL form put a slice's far end in the wrong place, the slices
    // stopped nesting, and shadows in a slice did not line up with geometry.
    let depth_in_clip = |d: f32| far * (d - near) / ((far - near) * d);

    let mut matrices = Vec::new();
    let mut slice_near = near;
    for &slice_far in splits {
        if slice_far <= slice_near {
            // A slice that does not grow is a slice that is not there.
            slice_near = slice_far;
            continue;
        }
        // The slice's corners in the world: the frustum's, at the slice's two
        // depths.
        let mut minimum = Vec3::splat(f32::INFINITY);
        let mut maximum = Vec3::splat(f32::NEG_INFINITY);
        for depth in [slice_near, slice_far] {
            let z = depth_in_clip(depth);
            for x in [-1.0f32, 1.0] {
                for y in [-1.0f32, 1.0] {
                    let clip = inverse * Vec4::new(x, y, z, 1.0);
                    let point = Vec3::new(clip.x, clip.y, clip.z) / clip.w;
                    minimum = minimum.min(point);
                    maximum = maximum.max(point);
                }
            }
        }
        // The slice's bounding sphere: a box would rotate with the light and
        // shimmer as the light moves, while a sphere does not.
        let centre = (minimum + maximum) * 0.5;
        let radius = (maximum - minimum).length() * 0.5;

        // The light's view of that sphere, and the orthographic projection of
        // it. The light is placed far enough back that the whole sphere is in
        // front of it.
        let eye = centre - direction * (radius * 2.0 + 1.0);
        let light_view = Mat4::look_at_rh(eye, centre, up);
        let light_projection =
            Mat4::orthographic_rh(-radius, radius, -radius, radius, 0.1, radius * 4.0 + 2.0);
        matrices.push(light_projection * light_view);
        slice_near = slice_far;
    }
    matrices
}

/// Everything the pass needs to record, shared with the caller.
pub struct ShadowPassState {
    pub pipeline: GraphicsPipeline,
    pub descriptor_layout: DescriptorSetLayout,
    /// One descriptor set per (cascade, item), indexed
    /// `cascade * items.len() + item`.
    pub descriptor_sets: Vec<DescriptorSet>,
    /// One uniform buffer per (cascade, item), indexed
    /// `cascade * items.len() + item`.
    pub uniform_buffers: Vec<crate::rhi::Buffer>,
    pub items: Vec<GeometryItem>,
    pub render_pass: crate::rhi::RenderPass,
    /// The shadow maps, one per cascade.
    ///
    /// A point light gets one; a directional light gets as many as the
    /// frustum is cut into.
    pub shadow_maps: Vec<crate::rhi::Texture>,
    /// The views of the shadow maps, which the framebuffers are built on.
    pub shadow_views: Vec<crate::rhi::TextureView>,
    /// One framebuffer per cascade.
    pub framebuffers: Vec<Framebuffer>,
    pub config: ShadowConfig,
    /// The light's matrix per cascade, kept so the per-item uniforms can be
    /// refreshed without the caller passing them again.
    pub light_view_projections: Vec<Mat4>,
    /// Bug #813: reusable per-frame command buffer.
    command_scratch: Vec<Command>,
}

/// Shared handle to the pass state.
pub type SharedState = Arc<Mutex<ShadowPassState>>;

/// Shadow pass for a single light.
pub struct ShadowPass {
    base: BaseRenderPass,
    state: Option<SharedState>,
}

impl ShadowPass {
    /// Build a pass with no GPU objects yet.
    ///
    /// The GPU objects need a device, and the device is not always available
    /// when the pass is built; [`ShadowPass::create`] is the form that has
    /// one.
    pub fn new() -> Self {
        let mut base = BaseRenderPass::new("shadow");
        base.add_output(SHADOW_MAP_RESOURCE);
        Self { base, state: None }
    }

    /// Build a pass around a new shared state and return both.
    pub fn with_state(state: ShadowPassState) -> (Self, SharedState) {
        let mut base = BaseRenderPass::new("shadow");
        base.add_output(SHADOW_MAP_RESOURCE);
        let shared: SharedState = Arc::new(Mutex::new(state));
        let pass = Self {
            base,
            state: Some(shared.clone()),
        };
        (pass, shared)
    }

    /// Build a shadow pass with real GPU objects.
    ///
    /// `items` are the scene's meshes — the same ones the geometry pass
    /// draws, cloned — because the shadow map has to contain the geometry,
    /// and the geometry is the only thing that knows where it is.
    pub fn create(
        device: &crate::rhi::Device,
        items: Vec<GeometryItem>,
        config: ShadowConfig,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        let stages = spirv.into();
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::graphics::PrimitiveTopology;
        use crate::rhi::{
            DepthStencilState, GraphicsPipelineDesc, InputAssemblyState, MultisampleState,
            PipelineShaderStage, RasterizerState, ShaderFormat, ShaderModuleDesc,
        };

        let resolution = config.resolution.max(1);
        let mut config = config;
        config.resolution = resolution;

        // The shadow maps: depth images that are written as attachments and
        // read as textures. `TRANSFER_SRC` so a test can read them back — the
        // only honest way to check that the pass drew anything is to look at
        // what it drew.
        //
        // One per cascade. A point light gets one; a directional light gets
        // as many as the frustum is cut into.
        let cascade_count = config.cascade_count.max(1);
        config.cascade_count = cascade_count;
        let mut shadow_maps = Vec::with_capacity(cascade_count);
        let mut shadow_views = Vec::with_capacity(cascade_count);
        for _ in 0..cascade_count {
            let shadow_map = device
                .create_texture(
                    resolution,
                    resolution,
                    1,
                    SHADOW_FORMAT,
                    crate::rhi::TextureUsage::DEPTH_STENCIL_ATTACHMENT
                        | crate::rhi::TextureUsage::SAMPLED
                        | crate::rhi::TextureUsage::TRANSFER_SRC,
                    1,
                )
                .map_err(|e| RhiError::BackendError(format!("the shadow map texture: {e}")))?;
            let shadow_view = device
                .create_texture_view(
                    &shadow_map,
                    &crate::rhi::TextureViewDesc {
                        texture: shadow_map.clone(),
                        format: None,
                        view_type: crate::rhi::TextureViewType::D2,
                        aspects: crate::rhi::TextureAspectFlags::DEPTH,
                        base_mip_level: 0,
                        mip_level_count: 1,
                        base_array_layer: 0,
                        array_layer_count: 1,
                    },
                )
                .map_err(|e| RhiError::BackendError(format!("the shadow map view: {e}")))?;
            shadow_maps.push(shadow_map);
            shadow_views.push(shadow_view);
        }

        // The render pass: one depth attachment and no colour at all. A pass
        // that wrote colour as well would need a colour target, and the
        // shadow map is not a colour image.
        let render_pass = device
            .create_gpu_render_pass(&RenderPassDesc {
                attachments: vec![AttachmentDescription {
                    format: SHADOW_FORMAT,
                    samples: crate::rhi::SampleCount::X1,
                    load_op: crate::rhi::LoadOp::Clear,
                    store_op: crate::rhi::StoreOp::Store,
                    stencil_load_op: crate::rhi::LoadOp::DontCare,
                    stencil_store_op: crate::rhi::StoreOp::DontCare,
                    initial_layout: crate::rhi::TextureLayout::Undefined,
                    // Read-only from here on: the lighting shader samples the
                    // map, and the layout it is sampled in is the one the
                    // descriptor names.
                    final_layout: crate::rhi::TextureLayout::DepthStencilReadOnlyOptimal,
                }],
                subpasses: vec![SubpassDescription {
                    pipeline_bind_point: crate::rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![],
                    depth_stencil_attachment: Some(AttachmentReference {
                        attachment: 0,
                        layout: crate::rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    }),
                    ..Default::default()
                }],
                dependencies: vec![],
            })
            .map_err(|e| RhiError::BackendError(format!("the shadow render pass: {e}")))?;

        // One framebuffer per cascade: each map is its own attachment, and a
        // framebuffer names exactly one view per attachment.
        let mut framebuffers = Vec::with_capacity(cascade_count);
        for view in shadow_views.iter() {
            let framebuffer = device
                .create_gpu_framebuffer(&FramebufferDesc {
                    render_pass: render_pass.clone(),
                    attachments: vec![FramebufferAttachment {
                        texture_view: view.clone(),
                        layer: 0,
                        mip_level: 0,
                    }],
                    width: resolution,
                    height: resolution,
                    layers: 1,
                })
                .map_err(|e| RhiError::BackendError(format!("the shadow framebuffer: {e}")))?;
            framebuffers.push(framebuffer);
        }

        // One uniform buffer and one descriptor set per item: the uniform
        // holds the item's model matrix, and one buffer for the whole pass
        // would make every item use the last one's matrix (§654).
        let descriptor_layout = device
            .create_descriptor_set_layout(
                &crate::rhi::descriptor::layout::DescriptorSetLayoutDesc {
                    bindings: vec![crate::rhi::descriptor::layout::DescriptorBinding {
                        binding: 0,
                        ty: crate::rhi::DescriptorType::UniformBuffer,
                        count: 1,
                        stages: crate::rhi::ShaderStage::VERTEX | crate::rhi::ShaderStage::FRAGMENT,
                        immutable_samplers: None,
                    }],
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the shadow descriptor layout: {e}")))?;
        // One uniform buffer and one descriptor set per (cascade, item).
        //
        // Per cascade is load-bearing, not an optimisation: commands are
        // recorded now and executed later, so rewriting one shared buffer
        // between cascades makes EVERY cascade draw with the last cascade's
        // matrix. The old per-item layout did exactly that, and it stayed
        // invisible while the (wrong, OpenGL-style) slice maths made the box
        // large enough to contain the scene by accident.
        let per_cascade = items.len();
        let mut uniform_buffers = Vec::with_capacity(per_cascade * cascade_count);
        let mut descriptor_sets = Vec::with_capacity(per_cascade * cascade_count);
        for _ in 0..(per_cascade * cascade_count) {
            let uniform = device
                .create_buffer(UNIFORM_SIZE, crate::rhi::BufferUsage::UNIFORM, true)
                .map_err(|e| RhiError::BackendError(format!("the shadow uniform buffer: {e}")))?;
            let set = device.create_descriptor_set(&descriptor_layout)?;
            device.write_descriptors(
                &set,
                &[DescriptorWrite {
                    dst_set: set.clone(),
                    dst_binding: 0,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(uniform.clone(), 0, UNIFORM_SIZE)],
                }],
            )?;
            uniform_buffers.push(uniform);
            descriptor_sets.push(set);
        }

        // One module per stage: SPIR-V carries both entry points, DXIL not.
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.vertex.clone(),
                format: ShaderFormat::SpirV,
                entry_point: Some("vs_main".into()),
                name: Some("shadow".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the shadow shader module: {e}")))?;
        let fragment_module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.fragment.clone(),
                format: ShaderFormat::SpirV,
                entry_point: Some("fs_main".into()),
                name: Some("shadow fragment".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the shadow fragment module: {e}")))?;

        let mut desc = GraphicsPipelineDesc {
            shader_stages: vec![
                PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::VERTEX,
                    module: module.clone(),
                    entry_point: "vs_main".into(),
                },
                PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::FRAGMENT,
                    module: fragment_module,
                    entry_point: "fs_main".into(),
                },
            ],
            // The mesh's own layout: the shadow shader reads the same five
            // attributes the geometry shader does.
            vertex_input_state: Some(crate::render::passes::geometry::vertex_input_state()),
            input_assembly_state: InputAssemblyState {
                topology: PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            rasterizer_state: Some(RasterizerState::double_sided()),
            multisample_state: MultisampleState {
                sample_count: crate::rhi::SampleCount::X1,
                ..Default::default()
            },
            // No colour attachments, so no blending either. A blend state with
            // attachments would make the pipeline disagree with the render
            // pass, and Vulkan counts the attachments.
            color_blend_state: None,
            ..Default::default()
        };
        // The depth test and the depth write: the shadow map is the depth.
        desc.depth_stencil_state = Some(DepthStencilState::enabled());

        let pipeline =
            device.create_gpu_graphics_pipeline(&desc, &render_pass, &[&descriptor_layout])?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the shadow graphics pipeline was not created on the device".into(),
            ));
        }

        Ok(Self::with_state(ShadowPassState {
            pipeline,
            descriptor_layout,
            descriptor_sets,
            uniform_buffers,
            items,
            render_pass,
            shadow_maps,
            shadow_views,
            framebuffers,
            config: config.clone(),
            light_view_projections: vec![Mat4::IDENTITY; cascade_count],
            command_scratch: Vec::new(),
        }))
    }

    /// The shadow maps, so a consumer can sample them.
    ///
    /// One per cascade. A consumer picks the cascade the fragment falls into.
    pub fn shadow_maps(state: &SharedState) -> Vec<crate::rhi::Texture> {
        state
            .lock()
            .ok()
            .map(|s| s.shadow_maps.clone())
            .unwrap_or_default()
    }

    /// The first cascade's map, for a consumer that has only one shadow.
    pub fn shadow_map(state: &SharedState) -> Option<crate::rhi::Texture> {
        state.lock().ok()?.shadow_maps.first().cloned()
    }

    /// The shadow map views, one per cascade, for descriptor binding.
    ///
    /// Bug #851/#854: clear API for mirror/forward/other consumers.
    pub fn shadow_views(state: &SharedState) -> Vec<crate::rhi::TextureView> {
        state
            .lock()
            .ok()
            .map(|s| s.shadow_views.clone())
            .unwrap_or_default()
    }

    /// The first cascade's view, for a consumer that has only one shadow.
    pub fn shadow_view(state: &SharedState) -> Option<crate::rhi::TextureView> {
        state.lock().ok()?.shadow_views.first().cloned()
    }

    /// Number of cascades currently produced by this shadow pass.
    pub fn cascade_count(state: &SharedState) -> usize {
        state.lock().ok().map(|s| s.shadow_maps.len()).unwrap_or(0)
    }

    /// The light-space matrices per cascade, matching `shadow_views`/`shadow_maps` order.
    pub fn light_view_projections(state: &SharedState) -> Vec<Mat4> {
        state
            .lock()
            .ok()
            .map(|s| s.light_view_projections.clone())
            .unwrap_or_default()
    }

    fn publish_shadow_resource(
        resource: &mut GraphResource,
        texture: &crate::rhi::Texture,
        view: &crate::rhi::TextureView,
    ) {
        resource.texture = Some(texture.clone());
        resource.view = Some(view.clone());
        let desc = texture.desc();
        resource.width = desc.width;
        resource.height = desc.height;
        resource.format = desc.format;
    }

    fn publish_shadow_resources(
        state: &ShadowPassState,
        resources: &mut HashMap<String, GraphResource>,
    ) {
        if let (Some(texture), Some(view)) = (state.shadow_maps.first(), state.shadow_views.first())
        {
            if let Some(resource) = resources.get_mut(SHADOW_MAP_RESOURCE) {
                Self::publish_shadow_resource(resource, texture, view);
            }
        }
        for (index, (texture, view)) in state
            .shadow_maps
            .iter()
            .zip(state.shadow_views.iter())
            .enumerate()
        {
            let names = [
                format!("shadow_map_{index}"),
                format!("shadow_map_cascade_{index}"),
                format!("shadow_cascade_{index}"),
            ];
            for name in names {
                let resource = resources.entry(name.clone()).or_insert_with(|| {
                    // Bug #851: pass-owned per-cascade shadow resource. Insert catalog metadata
                    // so graph consumers can auto-wire multi-cascade shadows; graph must not create/resize it.
                    let desc = texture.desc();
                    GraphResource::new_texture(
                        name.clone(),
                        desc.width,
                        desc.height,
                        desc.format,
                        crate::render::graph::types::ResourceUsage::DepthStencil
                            | crate::render::graph::types::ResourceUsage::Sampled,
                    )
                });
                Self::publish_shadow_resource(resource, texture, view);
            }
        }
    }

    /// The light's matrices, one per cascade, and the per-item uniforms.
    ///
    /// The matrix is the same for every item; the model matrix is not. Both
    /// live in the item's own uniform block, so the block has to be rewritten
    /// whenever either changes.
    ///
    /// The blocks are rewritten per cascade while the pass records: the scene is
    /// drawn once into each cascade's map, and each draw needs that cascade's
    /// matrix in the uniform.
    pub fn update_light(
        state: &SharedState,
        device: &crate::rhi::Device,
        view_projections: &[Mat4],
    ) -> bool {
        let Ok(mut state) = state.lock() else {
            return false;
        };
        if view_projections.is_empty() {
            return false;
        }
        state.light_view_projections = view_projections.to_vec();
        let mut ok = true;
        let per_cascade = state.items.len();
        for (cascade, matrix) in view_projections.iter().enumerate() {
            for (index, item) in state.items.iter().enumerate() {
                let Some(buffer) = state.uniform_buffers.get(cascade * per_cascade + index) else {
                    continue;
                };
                let mut data = [0f32; 32];
                data[..16].copy_from_slice(&matrix.to_cols_array());
                data[16..].copy_from_slice(&item.model.to_cols_array());
                if device.upload_buffer(buffer, &data).is_err() {
                    ok = false;
                }
            }
        }
        ok
    }

    /// Upload the per-item uniforms for one cascade.
    ///
    /// The scene is drawn once into each cascade's map, and each draw needs
    /// that cascade's matrix in the item's uniform block. So the blocks are
    /// rewritten between the cascades, while the frame is being recorded.
    fn upload_cascade_uniforms(
        state: &ShadowPassState,
        device: &crate::rhi::Device,
        cascade: usize,
    ) -> bool {
        let Some(matrix) = state.light_view_projections.get(cascade) else {
            return false;
        };
        let mut ok = true;
        let per_cascade = state.items.len();
        for (index, item) in state.items.iter().enumerate() {
            let Some(buffer) = state.uniform_buffers.get(cascade * per_cascade + index) else {
                continue;
            };
            let mut data = [0f32; 32];
            data[..16].copy_from_slice(&matrix.to_cols_array());
            data[16..].copy_from_slice(&item.model.to_cols_array());
            if device.upload_buffer(buffer, &data).is_err() {
                ok = false;
            }
        }
        ok
    }

    /// Refresh the item matrices from the scene, and rewrite the uniforms.
    ///
    /// The same bridge the geometry pass uses: the items know which entity
    /// they came from, and the entity's transform is the model matrix.
    pub fn update_models(state: &SharedState, device: &crate::rhi::Device, scene: &Scene) -> usize {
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
        let per_cascade = state.items.len();
        for cascade in 0..state.light_view_projections.len() {
            let view_projection = state.light_view_projections[cascade];
            for (index, item) in state.items.iter().enumerate() {
                let Some(buffer) = state.uniform_buffers.get(cascade * per_cascade + index) else {
                    continue;
                };
                let mut data = [0f32; 32];
                data[..16].copy_from_slice(&view_projection.to_cols_array());
                data[16..].copy_from_slice(&item.model.to_cols_array());
                if let Err(e) = device.upload_buffer(buffer, &data) {
                    crate::error!("shadow", "the cascade uniform upload failed: {e}");
                }
            }
        }
        updated
    }
}

impl RenderPass for ShadowPass {
    fn name(&self) -> &str {
        self.base.name()
    }

    fn dependencies(&self) -> &[PassDependency] {
        self.base.dependencies()
    }

    fn outputs(&self) -> &[String] {
        self.base.outputs()
    }

    fn initialize(
        &mut self,
        _device: &crate::rhi::Device,
        _context: &RenderContext,
        resources: &mut HashMap<String, GraphResource>,
    ) {
        // Everything the pass needs was built with the device in `create`:
        // the map, the view, the framebuffer, the pipeline and the per-item
        // uniforms.
        //
        // Bug №851/#854: publish shadow maps into graph resources so declared
        // shadow outputs are wired to real producer data. The first cascade is
        // exposed as the canonical `shadow_map`; additional cascades are
        // published to per-cascade resource names when present.
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Ok(state) = state.lock() else {
            return;
        };
        Self::publish_shadow_resources(&state, resources);
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        _scene: &mut Scene,
        _resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        if !self.base.is_enabled() {
            return PassOutcome::skipped("disabled");
        }
        let Some(state) = self.state.as_ref() else {
            return PassOutcome::skipped("the pass has no state");
        };
        let Ok(mut state) = state.lock() else {
            return PassOutcome::skipped("the state lock is poisoned");
        };
        if state.framebuffers.is_empty() {
            return PassOutcome::skipped("no framebuffer");
        }

        let resolution = state.config.resolution;
        let device = context.device().clone();
        let mut commands = std::mem::take(&mut state.command_scratch);
        commands.clear();
        commands.reserve(state.framebuffers.len() * (8 + state.items.len() * 4));

        // The scene is drawn once into each cascade's map.
        //
        // The cascade's matrix goes into the items' uniform blocks before its
        // own draw, so the blocks are rewritten between the cascades. The
        // rewrite is a host write and the draw that follows it is recorded
        // after it, so the order is the right one.
        for (cascade, framebuffer) in state.framebuffers.iter().enumerate() {
            let uniforms_ok = Self::upload_cascade_uniforms(&state, device.as_ref(), cascade);
            if !uniforms_ok {
                crate::warn!(
                    "shadow",
                    "cascade {cascade}: uniform upload failed; clearing cascade to far depth and skipping draws"
                );
            }

            commands.push(Command::BeginRenderPass(
                crate::rhi::command::pass::render::RenderPassBeginInfo {
                    render_pass: state.render_pass.clone(),
                    framebuffer: framebuffer.clone(),
                    render_area: Rect2D {
                        offset: Offset2D { x: 0, y: 0 },
                        extent: crate::rhi::Extent2D {
                            width: resolution,
                            height: resolution,
                        },
                    },
                    // The far plane: a fragment that was not drawn has to be
                    // "nothing is in front of it", or the whole map is a wall.
                    clear_values: vec![crate::rhi::ClearValue::depth_stencil(1.0, 0)],
                },
            ));
            if uniforms_ok {
                commands.push(Command::SetViewport(crate::rhi::Viewport {
                    x: 0.0,
                    y: 0.0,
                    width: resolution as f32,
                    height: resolution as f32,
                    min_depth: 0.0,
                    max_depth: 1.0,
                }));
                commands.push(Command::SetScissor(Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: crate::rhi::Extent2D {
                        width: resolution,
                        height: resolution,
                    },
                }));
                commands.push(Command::BindGraphicsPipeline(state.pipeline.clone()));

                for (index, item) in state.items.iter().enumerate() {
                    let Some(descriptor_set) = state
                        .descriptor_sets
                        .get(cascade * state.items.len() + index)
                    else {
                        crate::error!(
                            "shadow",
                            "no descriptor set for item {:?}: the pass has {} sets for {} items",
                            item.name,
                            state.descriptor_sets.len(),
                            state.items.len()
                        );
                        continue;
                    };
                    commands.push(Command::BindDescriptorSets {
                        pipeline: state.pipeline.clone(),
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
                        index_type: match item.index_type {
                            crate::render::meshes::IndexType::U16 => crate::rhi::IndexType::U16,
                            crate::render::meshes::IndexType::U32 => crate::rhi::IndexType::U32,
                            crate::render::meshes::IndexType::U8 => {
                                crate::warn!(
                                    "shadow",
                                    "{}: 8-bit indices are not supported",
                                    item.name
                                );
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
            }

            commands.push(Command::EndRenderPass);
        }

        let mut record_failed = false;
        for command in commands.drain(..) {
            if !record_failed && !encoder.record(command) {
                crate::error!(
                    "shadow",
                    "a command was rejected: the encoder is not recording"
                );
                record_failed = true;
            }
        }
        state.command_scratch = commands;
        if record_failed {
            return PassOutcome::skipped("the encoder rejected a command");
        }
        PassOutcome::recorded()
    }

    fn is_enabled(&self) -> bool {
        self.base.is_enabled()
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.base.set_enabled(enabled);
    }
}
