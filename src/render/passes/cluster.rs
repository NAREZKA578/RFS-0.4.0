//! Cluster Pass
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! The light clustering of Forward+: the screen is divided into tiles, each
//! tile into depth slices, and each of those cells — a *cluster* — is filled
//! with the indices of the lights that reach into it. A pixel then asks only
//! its own cluster which lights it has to look at, instead of the whole list.
//!
//! It is a compute pass: the work is independent per light, and the GPU is the
//! right place for it. The RHI has compute pipelines and a dispatch, so
//! nothing had to be invented for it — only used.
//!
//! The cluster's shape in the world is the frustum slab under one tile
//! between two depths, and a light's sphere is tested against that slab's
//! box. The culling here tests every light against every cluster: that is
//! slower than the usual screen-space bound on the tiles a light can reach,
//! and it gives the same answer. The bound is an optimisation that comes
//! later, not the difference between right and wrong.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use glam::{Mat4, Vec3};

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::passes::base::BaseRenderPass;
use crate::render::scene::Scene;
use crate::rhi::{
    BufferUsage, Command, CommandEncoder, DescriptorInfo, DescriptorSet, DescriptorSetLayout,
    DescriptorWrite,
};

/// The uniform block, matching `cluster.wgsl`:
/// `mat4 view_projection` + `mat4 inverse_view_projection` + two `vec4` = 160 bytes.
const UNIFORM_SIZE: u64 = 16 * 4 * 2 + 4 * 4 * 2;

/// The maximum number of lights one cluster may hold.
///
/// The same number the shader uses. It is in two places because one of them is
/// the shader's and the other is the size of the buffer, and a buffer that is
/// smaller than the shader's bound is a shader reading past the end of it.
pub const MAX_LIGHTS_PER_CLUSTER: u32 = 32;

/// The light, in the layout the scene's light buffer uses.
///
/// `vec3` is 16-aligned inside a struct, so the stride is 48: the same buffer
/// is read by the lighting shader, and the two have to agree exactly.
///
/// The layout itself is written down once, in
/// [`crate::render::lighting::light_buffer`], and every writer and every
/// reader uses it. It used to be written down in three places, and two of
/// them disagreed with the third by four bytes — which is enough for the
/// shader to read a light's intensity out of the padding and find a zero
/// there. A light with an intensity of zero is a light that is present in the
/// file and contributes nothing to the picture.
pub use crate::render::lighting::light_buffer::LIGHT_STRIDE_BYTES as LIGHT_STRIDE;

/// How the screen is divided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClusterConfig {
    /// The tiles across the screen.
    pub tiles_x: u32,
    /// The tiles down the screen.
    pub tiles_y: u32,
    /// The depth slices a tile is divided into.
    pub depth_slices: u32,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        Self {
            // 16x9 tiles of a 1920x1080 screen are 120x120 pixels, which is
            // about the size of a point light's influence at a normal
            // distance. The slices are the view space's depth, divided
            // linearly: the depth buffer is not linear, but a cluster's depth
            // range has to be, or the boxes would not nest.
            tiles_x: 16,
            tiles_y: 9,
            depth_slices: 24,
        }
    }
}

impl ClusterConfig {
    /// The number of clusters: one per tile and slice.
    pub fn cluster_count(&self) -> u32 {
        self.tiles_x * self.tiles_y * self.depth_slices
    }
}

/// Everything the pass needs to record, shared with the caller.
pub struct ClusterPassState {
    pub pipeline: crate::rhi::pipeline::compute::ComputePipeline,
    pub descriptor_layout: DescriptorSetLayout,
    pub descriptor_set: Option<DescriptorSet>,
    /// The uniforms: the two matrices and the two vectors.
    pub uniform_buffer: crate::rhi::Buffer,
    /// The lights, in the scene's layout. The caller fills it.
    pub lights_buffer: crate::rhi::Buffer,
    /// The light indices, cluster after cluster.
    pub cluster_indices_buffer: crate::rhi::Buffer,
    /// How many lights each cluster holds.
    pub cluster_counts_buffer: crate::rhi::Buffer,
    pub config: ClusterConfig,
    /// How many lights are in the buffer.
    pub light_count: u32,
    /// Bug #802: last uploaded uniform payload for dirty tracking.
    uniform_staging: [f32; 40],
    uniform_uploaded: bool,
    /// Bug #802/#813: reusable packed-lights staging buffer (1024 lights).
    lights_staging: Vec<f32>,
    lights_uploaded: bool,
    /// True when the last successful light upload came from scene sync.
    scene_lights_synced: bool,
    /// Bug #813: reusable per-frame command buffer.
    command_scratch: Vec<Command>,
}

/// Shared handle to the pass state.
pub type SharedState = Arc<Mutex<ClusterPassState>>;

/// The light clustering pass.
pub struct ClusterPass {
    base: BaseRenderPass,
    state: Option<SharedState>,
}

impl ClusterPass {
    /// Build a pass with no GPU objects yet.
    pub fn new() -> Self {
        let mut base = BaseRenderPass::new("cluster");
        // The clusters are read by the forward pass, so the forward pass has to
        // come after this one.
        base.add_output("clusters");
        Self { base, state: None }
    }

    /// Build a pass around a new shared state and return both.
    pub fn with_state(state: ClusterPassState) -> (Self, SharedState) {
        let mut base = BaseRenderPass::new("cluster");
        base.add_output("clusters");
        let shared: SharedState = Arc::new(Mutex::new(state));
        let pass = Self {
            base,
            state: Some(shared.clone()),
        };
        (pass, shared)
    }

    /// Build a clustering pass with real GPU objects.
    pub fn create(
        device: &crate::rhi::Device,
        config: ClusterConfig,
        spirv: impl Into<crate::rhi::ShaderStages>,
    ) -> crate::rhi::error::RhiResult<(Self, SharedState)> {
        use crate::rhi::error::RhiError;
        use crate::rhi::pipeline::compute::ComputePipelineDesc;
        use crate::rhi::shader::module::{ShaderFormat, ShaderModuleDesc};

        let clusters = config.cluster_count();
        let indices_size = u64::from(clusters) * u64::from(MAX_LIGHTS_PER_CLUSTER) * 4;
        let counts_size = u64::from(clusters) * 4;

        let uniform_buffer = device
            .create_buffer(UNIFORM_SIZE, BufferUsage::UNIFORM, true)
            .map_err(|e| RhiError::BackendError(format!("the cluster uniform buffer: {e}")))?;
        // The lights' buffer is host visible, because the scene's lights are
        // written into it every frame.
        let lights_buffer = device
            .create_buffer(1024 * LIGHT_STRIDE, BufferUsage::STORAGE, true)
            .map_err(|e| RhiError::BackendError(format!("the cluster lights buffer: {e}")))?;
        let cluster_indices_buffer = device
            .create_buffer(
                indices_size,
                BufferUsage::STORAGE | BufferUsage::TRANSFER_SRC,
                false,
            )
            .map_err(|e| RhiError::BackendError(format!("the cluster indices buffer: {e}")))?;
        let cluster_counts_buffer = device
            .create_buffer(
                counts_size,
                BufferUsage::STORAGE | BufferUsage::TRANSFER_SRC,
                false,
            )
            .map_err(|e| RhiError::BackendError(format!("the cluster counts buffer: {e}")))?;

        let descriptor_layout = device
            .create_descriptor_set_layout(
                &crate::rhi::descriptor::layout::DescriptorSetLayoutDesc {
                    bindings: vec![
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 0,
                            ty: crate::rhi::DescriptorType::UniformBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::COMPUTE,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 1,
                            ty: crate::rhi::DescriptorType::StorageBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::COMPUTE,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 2,
                            ty: crate::rhi::DescriptorType::StorageBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::COMPUTE,
                            immutable_samplers: None,
                        },
                        crate::rhi::descriptor::layout::DescriptorBinding {
                            binding: 3,
                            ty: crate::rhi::DescriptorType::StorageBuffer,
                            count: 1,
                            stages: crate::rhi::ShaderStage::COMPUTE,
                            immutable_samplers: None,
                        },
                    ],
                },
            )
            .map_err(|e| RhiError::BackendError(format!("the cluster descriptor layout: {e}")))?;
        let descriptor_set = device.create_descriptor_set(&descriptor_layout)?;
        device.write_descriptors(
            &descriptor_set,
            &[
                DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 0,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(
                        uniform_buffer.clone(),
                        0,
                        UNIFORM_SIZE,
                    )],
                },
                DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 1,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(
                        lights_buffer.clone(),
                        0,
                        1024 * LIGHT_STRIDE,
                    )],
                },
                DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 2,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(
                        cluster_indices_buffer.clone(),
                        0,
                        indices_size,
                    )],
                },
                DescriptorWrite {
                    dst_set: descriptor_set.clone(),
                    dst_binding: 3,
                    dst_array_element: 0,
                    descriptors: vec![DescriptorInfo::Buffer(
                        cluster_counts_buffer.clone(),
                        0,
                        counts_size,
                    )],
                },
            ],
        )?;

        // The compute stage's own bytes: SPIR-V carries them in one module,
        // DXIL does not.
        let stages: crate::rhi::ShaderStages = spirv.into();
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code: stages.compute,
                format: ShaderFormat::SpirV,
                entry_point: Some("cs_main".into()),
                name: Some("cluster".into()),
            })
            .map_err(|e| RhiError::BackendError(format!("the cluster shader module: {e}")))?;
        // One pipeline: the shader does the clearing and the binning in a
        // single dispatch.
        //
        // It used to be two — one to zero the counters and mark the slots
        // empty, and one to bin the lights — with a barrier between them. The
        // split was there because the binning pass worked per *light* and every
        // light had to claim a slot in every cluster it reached, which needs a
        // counter that several lights write at once, and a counter that several
        // invocations write at once has to be atomic.
        //
        // The shader now works per *cluster*: one invocation owns one cluster
        // and writes that cluster's list, so nothing can collide and there is
        // no counter to protect. The barrier between the two dispatches is
        // gone with it, and so is the atomics — which the SPIR-V validator
        // rejected, because the compiler emitted them with a memory order
        // that does not exist.
        let pipeline = device.create_compute_pipeline(
            &ComputePipelineDesc {
                shader: crate::rhi::pipeline::graphics::PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::COMPUTE,
                    module,
                    entry_point: "cs_main".into(),
                },
            },
            &descriptor_layout,
        )?;
        if !pipeline.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the cluster compute pipeline was not created on the device".into(),
            ));
        }

        Ok(Self::with_state(ClusterPassState {
            pipeline,
            descriptor_layout,
            descriptor_set: Some(descriptor_set),
            uniform_buffer,
            lights_buffer,
            cluster_indices_buffer,
            cluster_counts_buffer,
            config,
            light_count: 0,
            uniform_staging: [0.0; 40],
            uniform_uploaded: false,
            lights_staging: crate::render::lighting::light_buffer::buffer_for(1024),
            lights_uploaded: false,
            scene_lights_synced: false,
            command_scratch: Vec::new(),
        }))
    }

    /// The buffers the clusters are in, so a caller can read them back.
    pub fn cluster_buffers(
        state: &SharedState,
    ) -> Option<(crate::rhi::Buffer, crate::rhi::Buffer)> {
        let state = state.lock().ok()?;
        Some((
            state.cluster_indices_buffer.clone(),
            state.cluster_counts_buffer.clone(),
        ))
    }

    fn publish_cluster_resource(
        resource: &mut GraphResource,
        buffer: &crate::rhi::Buffer,
        name: &str,
    ) {
        resource.name = name.to_string();
        resource.resource_type = crate::render::graph::resource::ResourceType::Buffer;
        resource.usage = crate::render::graph::types::ResourceUsage::STORAGE;
        resource.size = buffer.size();
        resource.buffer = Some(buffer.clone());
        resource.texture = None;
        resource.view = None;
    }

    /// Publish pass-owned cluster buffers into graph resources for consumer discovery.
    ///
    /// Bug #802: the cluster pass computes indices/lights but production consumers
    /// had no graph-resource wiring. Publishing stable buffer handles allows
    /// auto-wiring in consumers without changing buffer ownership.
    fn publish_cluster_resources(
        state: &ClusterPassState,
        resources: &mut HashMap<String, GraphResource>,
    ) {
        let entries = [
            ("clusters", &state.cluster_indices_buffer),
            ("cluster_indices", &state.cluster_indices_buffer),
            ("cluster_lights", &state.lights_buffer),
            ("cluster_counts", &state.cluster_counts_buffer),
        ];
        for (name, buffer) in entries {
            if let Some(resource) = resources.get_mut(name) {
                Self::publish_cluster_resource(resource, buffer, name);
            } else {
                let mut resource = GraphResource::new_buffer(
                    name.to_string(),
                    buffer.size(),
                    crate::render::graph::types::ResourceUsage::STORAGE,
                );
                resource.buffer = Some(buffer.clone());
                resources.insert(name.to_string(), resource);
            }
        }
    }

    /// The camera matrices and how many lights there are.
    pub fn update_uniforms(
        state: &SharedState,
        device: &crate::rhi::Device,
        view: Mat4,
        projection: Mat4,
        light_count: u32,
        near: f32,
        far: f32,
        screen_width: u32,
        screen_height: u32,
    ) -> bool {
        let Ok(mut state) = state.lock() else {
            return false;
        };
        // Bug №802: the lights buffer has fixed capacity (1024). Clamp the count
        // so the shader never indexes past the uploaded/stored light data.
        let light_count = light_count.min(1024);
        let view_projection = projection * view;
        let mut data = [0f32; 40];
        data[..16].copy_from_slice(&view_projection.to_cols_array());
        // The inverse is what turns a cluster's screen position and depth back
        // into the world, and a cluster's box is in the world. Without it the
        // shader could only cull in the screen's space, which is not what a
        // light's sphere is.
        let inverse = view_projection.inverse();
        data[16..32].copy_from_slice(&inverse.to_cols_array());
        data[32] = screen_width as f32;
        data[33] = screen_height as f32;
        data[34] = state.config.tiles_x as f32;
        data[35] = state.config.tiles_y as f32;
        data[36] = state.config.depth_slices as f32;
        data[37] = near;
        data[38] = far;
        data[39] = light_count as f32;
        // Bug #802: dirty tracking - skip GPU upload when uniforms unchanged.
        if state.uniform_uploaded && state.uniform_staging == data {
            return true;
        }
        let ok = device.upload_buffer(&state.uniform_buffer, &data).is_ok();
        if ok {
            state.uniform_staging = data;
            state.uniform_uploaded = true;
            // Bug №362: the count is committed only after the bytes landed.
            // It used to be written before the upload, so a failed upload left
            // the CPU believing a light count the GPU never saw - the shader
            // then indexed lights that were not in the buffer.
            state.light_count = light_count;
        }
        ok
    }

    /// Upload packed light data into the cluster lights SSBO.
    ///
    /// Bug №802 residual wiring: the buffer existed but was never written.
    /// Data is packed with the canonical WGSL layout from `light_buffer::pack_light`.
    /// Count is clamped to 1024 to match buffer capacity.
    pub fn update_lights(
        state: &SharedState,
        device: &crate::rhi::Device,
        lights: &[(Vec3, Vec3, f32, f32)], // (position, color, intensity, radius)
    ) -> bool {
        let Ok(mut state) = state.lock() else {
            return false;
        };
        let count = lights.len().min(1024);
        let count_u32 = count as u32;
        state.scene_lights_synced = false;

        // Bug #802/#813: dirty tracking - compare against staging before uploading.
        // The shader bounds by light_count, but we keep the full buffer canonical.
        let mut changed = !state.lights_uploaded || state.light_count != count_u32;
        if !changed {
            for (i, (position, color, intensity, radius)) in lights.iter().take(count).enumerate() {
                let (position, color, intensity, radius) =
                    Self::sanitize_light(*position, *color, *intensity, *radius);
                let base = i * crate::render::lighting::light_buffer::LIGHT_STRIDE_FLOATS;
                let s = &state.lights_staging
                    [base..base + crate::render::lighting::light_buffer::LIGHT_STRIDE_FLOATS];
                if s[crate::render::lighting::light_buffer::offsets::POSITION] != position.x
                    || s[crate::render::lighting::light_buffer::offsets::POSITION + 1] != position.y
                    || s[crate::render::lighting::light_buffer::offsets::POSITION + 2] != position.z
                    || s[crate::render::lighting::light_buffer::offsets::COLOR] != color.x
                    || s[crate::render::lighting::light_buffer::offsets::COLOR + 1] != color.y
                    || s[crate::render::lighting::light_buffer::offsets::COLOR + 2] != color.z
                    || s[crate::render::lighting::light_buffer::offsets::INTENSITY] != intensity
                    || s[crate::render::lighting::light_buffer::offsets::RADIUS] != radius
                {
                    changed = true;
                    break;
                }
            }
        }

        // Bug #802: keep the uniform's light_count in sync with the uploaded lights.
        // The shader reads light_count from uniforms; a stale value can skip lights
        // or read past the effective light set.
        //
        // Patched whatever `uniform_uploaded` says: a later `update_uniforms`
        // re-uploads the same value, while a stale count here can never be
        // repaired if the uniforms were already uploaded this frame. The
        // state is committed only when the patch landed, or the CPU would
        // believe a count the GPU never saw.
        let mut uniform_ok = true;
        if state.uniform_staging[39] != count_u32 as f32 {
            let previous = state.uniform_staging[39];
            state.uniform_staging[39] = count_u32 as f32;
            uniform_ok = device
                .upload_buffer(&state.uniform_buffer, &state.uniform_staging)
                .is_ok();
            if !uniform_ok {
                // The GPU still holds `previous`: leave staging there so the
                // next attempt sees a difference and retries (Bug №362).
                state.uniform_staging[39] = previous;
            }
        }
        if uniform_ok {
            state.light_count = count_u32;
        }

        if !changed {
            return uniform_ok;
        }

        state.lights_staging.fill(0.0);
        for (i, (position, color, intensity, radius)) in lights.iter().take(count).enumerate() {
            let (position, color, intensity, radius) =
                Self::sanitize_light(*position, *color, *intensity, *radius);
            if !crate::render::lighting::light_buffer::pack_light(
                &mut state.lights_staging,
                i,
                position,
                color,
                intensity,
                radius,
            ) {
                crate::warn!("cluster", "light {i} does not fit the staging buffer");
            }
        }
        let lights_ok = device
            .upload_buffer(&state.lights_buffer, &state.lights_staging)
            .is_ok();
        if lights_ok {
            state.lights_uploaded = true;
        }
        uniform_ok && lights_ok
    }

    fn sanitize_light(
        position: Vec3,
        color: Vec3,
        intensity: f32,
        radius: f32,
    ) -> (Vec3, Vec3, f32, f32) {
        let finite3 = |v: Vec3| {
            Vec3::new(
                if v.x.is_finite() { v.x } else { 0.0 },
                if v.y.is_finite() { v.y } else { 0.0 },
                if v.z.is_finite() { v.z } else { 0.0 },
            )
        };
        let position = finite3(position);
        let color = finite3(color).max(Vec3::ZERO);
        let intensity = if intensity.is_finite() && intensity >= 0.0 {
            intensity
        } else {
            0.0
        };
        let radius = if radius.is_finite() && radius > 0.0 {
            radius
        } else {
            0.1
        };
        (position, color, intensity, radius)
    }

    /// Collect lights from the scene in the format ClusterPass expects.
    ///
    /// Bug #802: production path can call this when scene lights are available.
    /// Position comes from entity transform when present, otherwise falls back to
    /// the light's own position. Non-finite/invalid values are sanitized so GPU
    /// uploads and cluster culling never see NaN/Inf.
    pub fn lights_from_scene(scene: &Scene) -> Vec<(Vec3, Vec3, f32, f32)> {
        let mut out = Vec::new();
        for entity in scene.entities() {
            let Some(light_component) = entity.light() else {
                continue;
            };
            let light = light_component.get_light();
            if !light.enabled {
                continue;
            }
            let position = entity
                .transform()
                .map(|t| t.position())
                .unwrap_or_else(|| light.position());
            let radius = if light.radius.is_finite() && light.radius > 0.0 {
                light.radius
            } else {
                light.range().max(0.1)
            };
            out.push(Self::sanitize_light(
                position,
                light.color,
                light.intensity,
                radius,
            ));
            if out.len() >= 1024 {
                break;
            }
        }
        out
    }

    /// Upload lights from scene into the cluster lights SSBO.
    ///
    /// Bug #802: call path for production/main loop when scene is available.
    pub fn update_lights_from_scene(
        state: &SharedState,
        device: &crate::rhi::Device,
        scene: &Scene,
    ) -> bool {
        let Ok(mut state) = state.lock() else {
            return false;
        };
        // Bug #802/#813: dirty tracking without extra allocations; pack directly on change.
        let mut count = 0u32;
        let mut changed = !state.lights_uploaded;
        for entity in scene.entities() {
            let Some(light_component) = entity.light() else {
                continue;
            };
            let light = light_component.get_light();
            if !light.enabled {
                continue;
            }
            let position = entity
                .transform()
                .map(|t| t.position())
                .unwrap_or_else(|| light.position());
            let radius = if light.radius.is_finite() && light.radius > 0.0 {
                light.radius
            } else {
                light.range().max(0.1)
            };
            let (position, color, intensity, radius) =
                Self::sanitize_light(position, light.color, light.intensity, radius);
            if !changed {
                let base =
                    count as usize * crate::render::lighting::light_buffer::LIGHT_STRIDE_FLOATS;
                let s = &state.lights_staging
                    [base..base + crate::render::lighting::light_buffer::LIGHT_STRIDE_FLOATS];
                if s[crate::render::lighting::light_buffer::offsets::POSITION] != position.x
                    || s[crate::render::lighting::light_buffer::offsets::POSITION + 1] != position.y
                    || s[crate::render::lighting::light_buffer::offsets::POSITION + 2] != position.z
                    || s[crate::render::lighting::light_buffer::offsets::COLOR] != color.x
                    || s[crate::render::lighting::light_buffer::offsets::COLOR + 1] != color.y
                    || s[crate::render::lighting::light_buffer::offsets::COLOR + 2] != color.z
                    || s[crate::render::lighting::light_buffer::offsets::INTENSITY] != intensity
                    || s[crate::render::lighting::light_buffer::offsets::RADIUS] != radius
                {
                    changed = true;
                }
            }
            count += 1;
            if count >= 1024 {
                break;
            }
        }
        if !changed && state.light_count != count {
            changed = true;
        }
        // Bug #802: keep the uniform's light_count in sync with the uploaded lights.
        // The shader reads light_count from uniforms; execute() syncs lights from
        // scene but does not rebuild uniforms, so the count can go stale.
        // Same rule as `update_lights`: patch regardless of `uniform_uploaded`,
        // and never claim the scene is synced before the upload landed.
        let mut uniform_ok = true;
        if state.uniform_staging[39] != count as f32 {
            let previous = state.uniform_staging[39];
            state.uniform_staging[39] = count as f32;
            uniform_ok = device
                .upload_buffer(&state.uniform_buffer, &state.uniform_staging)
                .is_ok();
            if !uniform_ok {
                // The GPU still holds `previous`; leave staging there so the
                // next frame sees a difference and retries the upload.
                state.uniform_staging[39] = previous;
            }
        }
        if !changed {
            // Committed only once the count's uniform landed.
            if uniform_ok {
                state.light_count = count;
            }
            state.scene_lights_synced = uniform_ok;
            return uniform_ok;
        }

        // Repack staging on change.
        let mut pack_index = 0usize;
        for entity in scene.entities() {
            let Some(light_component) = entity.light() else {
                continue;
            };
            let light = light_component.get_light();
            if !light.enabled {
                continue;
            }
            let position = entity
                .transform()
                .map(|t| t.position())
                .unwrap_or_else(|| light.position());
            let radius = if light.radius.is_finite() && light.radius > 0.0 {
                light.radius
            } else {
                light.range().max(0.1)
            };
            let (position, color, intensity, radius) =
                Self::sanitize_light(position, light.color, light.intensity, radius);
            if !crate::render::lighting::light_buffer::pack_light(
                &mut state.lights_staging,
                pack_index,
                position,
                color,
                intensity,
                radius,
            ) {
                crate::warn!(
                    "cluster",
                    "light {pack_index} does not fit the staging buffer"
                );
            }
            pack_index += 1;
            if pack_index >= 1024 {
                break;
            }
        }
        let tail_start = pack_index * crate::render::lighting::light_buffer::LIGHT_STRIDE_FLOATS;
        if tail_start < state.lights_staging.len() {
            state.lights_staging[tail_start..].fill(0.0);
        }
        let ok = device
            .upload_buffer(&state.lights_buffer, &state.lights_staging)
            .is_ok();
        if ok {
            state.lights_uploaded = true;
        }
        if ok && uniform_ok {
            // The count describes the data that actually landed.
            state.light_count = count;
        }
        // Only a fully landed sync may be remembered as one.
        state.scene_lights_synced = uniform_ok && ok;
        uniform_ok && ok
    }
}

impl RenderPass for ClusterPass {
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
        device: &crate::rhi::Device,
        _context: &RenderContext,
        resources: &mut HashMap<String, GraphResource>,
    ) {
        // Everything the pass needs was built with the device in `create`.
        // Bug #802: publish cluster buffers into graph resources so declared
        // dependencies/consumers can discover producer-owned handles. This is a
        // wiring improvement; active production geometry presentation still may
        // not consume clusters end-to-end.
        if let Some(state_handle) = self.state.as_ref() {
            if let Ok(state) = state_handle.lock() {
                Self::publish_cluster_resources(&state, resources);
                // Bug #1014: publish cluster config so forward auto-wire can
                // keep grid config in sync (not just buffers).
                let config_words = [
                    state.config.tiles_x,
                    state.config.tiles_y,
                    state.config.depth_slices,
                    0u32,
                ];
                let mut bytes = Vec::with_capacity(16);
                for w in config_words {
                    bytes.extend_from_slice(&w.to_le_bytes());
                }
                let config_buffer = device
                    .create_buffer(16, BufferUsage::STORAGE | BufferUsage::UNIFORM, true)
                    .ok();
                if let Some(buf) = config_buffer {
                    if let Err(e) = device.upload_buffer(&buf, &bytes) {
                        crate::error!("cluster", "the cluster config upload failed: {e}");
                    }
                    let name = "cluster_config";
                    let mut resource = GraphResource::new_buffer(
                        name.to_string(),
                        buf.size(),
                        crate::render::graph::types::ResourceUsage::STORAGE,
                    );
                    resource.buffer = Some(buf);
                    resource.width = state.config.tiles_x;
                    resource.height = state.config.tiles_y;
                    resource.depth = state.config.depth_slices;
                    resources.insert(name.to_string(), resource);
                } else {
                    // Fallback: publish config in resource dimensions even without buffer.
                    let name = "cluster_config";
                    let mut resource = GraphResource::new_buffer(
                        name.to_string(),
                        16,
                        crate::render::graph::types::ResourceUsage::STORAGE,
                    );
                    resource.width = state.config.tiles_x;
                    resource.height = state.config.tiles_y;
                    resource.depth = state.config.depth_slices;
                    resources.insert(name.to_string(), resource);
                }
            }
        }
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        scene: &mut Scene,
        _resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        if !self.base.is_enabled() {
            return PassOutcome::skipped("disabled");
        }
        let Some(state_handle) = self.state.as_ref() else {
            return PassOutcome::skipped("the pass has no state");
        };
        // Bug #802: production wiring - pull lights/camera inputs from scene context.
        // Sync from scene when scene provides lights. Avoid overwriting manually
        // uploaded lights (tests/direct API) when scene has no light entities.
        let has_scene_lights = scene
            .entities()
            .iter()
            .any(|e| e.light().map(|l| l.get_light().enabled).unwrap_or(false));
        let scene_lights_synced = state_handle
            .lock()
            .map(|s| s.scene_lights_synced)
            .unwrap_or(false);
        let device = context.device().clone();
        if (has_scene_lights || scene_lights_synced)
            && !Self::update_lights_from_scene(state_handle, device.as_ref(), scene)
        {
            crate::warn!(
                "cluster",
                "the scene's lights could not be uploaded; the last buffer is reused"
            );
        }
        let Ok(mut state) = state_handle.lock() else {
            return PassOutcome::skipped("the state lock is poisoned");
        };
        if state.light_count == 0 {
            return PassOutcome::skipped("no lights to cluster");
        }
        let Some(descriptor_set) = state.descriptor_set.clone() else {
            return PassOutcome::skipped("no descriptor set");
        };
        let pipeline = state.pipeline.clone();
        let groups = state.config.cluster_count().div_ceil(64);

        let mut commands = std::mem::take(&mut state.command_scratch);
        commands.clear();
        commands.reserve(3);
        commands.push(Command::BindComputePipeline(pipeline.clone()));
        commands.push(Command::BindComputeDescriptorSets {
            pipeline,
            first_set: 0,
            sets: vec![descriptor_set],
        });
        commands.push(Command::Dispatch {
            x: groups,
            y: 1,
            z: 1,
        });

        let mut record_failed = false;
        for command in commands.drain(..) {
            if !record_failed && !encoder.record(command) {
                crate::error!(
                    "cluster",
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::lighting::light::{Light, LightType};
    use crate::render::scene::components::{LightComponent, Transform};
    use crate::render::scene::Entity;

    #[test]
    fn lights_from_scene_clamps_to_capacity_and_skips_disabled() {
        let mut scene = Scene::new("cluster-cap");
        for i in 0..1100 {
            let mut e = Entity::new(&format!("l{i}"));
            let mut light = Light::new("p", LightType::Point);
            light.enabled = i != 5;
            light.color = Vec3::new(1.0, 0.0, 0.0);
            light.intensity = 2.0;
            light.radius = 3.0;
            e.add_component(Transform::with_position(Vec3::new(i as f32, 0.0, 0.0)));
            e.add_component(LightComponent::new(light));
            scene.add_entity(e);
        }

        let lights = ClusterPass::lights_from_scene(&scene);
        assert_eq!(
            lights.len(),
            1024,
            "Bug #802: cluster lights must be clamped to buffer capacity"
        );
        // i==5 was disabled, so first light is i==0, sixth collected is i==6
        assert_eq!(lights[5].0.x, 6.0);
        assert_eq!(lights[0].2, 2.0);
        assert_eq!(lights[0].3, 3.0);
    }

    #[test]
    fn lights_from_scene_uses_transform_position_and_sanitizes_radius() {
        let mut scene = Scene::new("cluster-pos");
        let mut e = Entity::new("l");
        let mut light = Light::new("p", LightType::Point);
        light.radius = f32::NAN;
        light.intensity = 1.0;
        light.color = Vec3::ONE;
        e.add_component(Transform::with_position(Vec3::new(7.0, 8.0, 9.0)));
        e.add_component(LightComponent::new(light));
        scene.add_entity(e);

        let lights = ClusterPass::lights_from_scene(&scene);
        assert_eq!(lights.len(), 1);
        assert_eq!(lights[0].0, Vec3::new(7.0, 8.0, 9.0));
        assert!(
            lights[0].3.is_finite() && lights[0].3 > 0.0,
            "Bug #802: radius must be sanitized"
        );
    }

    #[test]
    fn sanitize_light_replaces_non_finite_values() {
        let (p, c, i, r) = ClusterPass::sanitize_light(
            Vec3::new(f32::NAN, 1.0, f32::INFINITY),
            Vec3::new(-1.0, f32::NAN, 2.0),
            f32::NAN,
            -5.0,
        );
        assert_eq!(p, Vec3::new(0.0, 1.0, 0.0));
        assert_eq!(c, Vec3::new(0.0, 0.0, 2.0));
        assert_eq!(i, 0.0);
        assert_eq!(r, 0.1);
    }

    /// A backend with no GPU: its `upload_buffer` is the trait's default, which
    /// refuses with `NotSupported` - exactly the failed-upload case Bug №362 is
    /// about.
    struct CpuBackend;

    impl crate::rhi::backend::common::BackendResource for CpuBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> crate::rhi::GraphicsApi {
            crate::rhi::GraphicsApi::Vulkan
        }
    }

    fn cpu_device() -> Arc<crate::rhi::Device> {
        Arc::new(crate::rhi::Device::from_parts(
            crate::rhi::PhysicalDevice {
                name: "cluster uniform test".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: crate::rhi::PhysicalDeviceType::Cpu,
                features: Default::default(),
                limits: Default::default(),
                memory_properties: Default::default(),
                queue_families: Vec::new(),
            },
            vec![crate::rhi::Queue {
                family_index: 0,
                index: 0,
                flags: crate::rhi::QueueFlags::GRAPHICS,
            }],
            Box::new(CpuBackend),
        ))
    }

    fn state_for_uniforms() -> ClusterPassState {
        let buffer = |size: u64| {
            crate::rhi::Buffer::from_desc(crate::rhi::BufferDesc {
                size,
                usage: BufferUsage::UNIFORM | BufferUsage::STORAGE,
                ..Default::default()
            })
        };
        ClusterPassState {
            pipeline: crate::rhi::pipeline::compute::ComputePipeline::new(Default::default()),
            descriptor_layout: DescriptorSetLayout::new(Default::default()),
            descriptor_set: None,
            uniform_buffer: buffer(UNIFORM_SIZE),
            lights_buffer: buffer(1024 * LIGHT_STRIDE),
            cluster_indices_buffer: buffer(64),
            cluster_counts_buffer: buffer(64),
            config: ClusterConfig::default(),
            light_count: 2,
            uniform_staging: [0.0; 40],
            uniform_uploaded: false,
            lights_staging: crate::render::lighting::light_buffer::buffer_for(1024),
            lights_uploaded: false,
            scene_lights_synced: false,
            command_scratch: Vec::new(),
        }
    }

    /// Bug №362: the count is committed only after the bytes land. The old
    /// order set `light_count` first, so a refused upload told the shader
    /// there were lights that were never written to its buffer.
    #[test]
    fn a_failed_uniform_upload_does_not_commit_the_light_count() {
        let device = cpu_device();
        let shared: SharedState = Arc::new(Mutex::new(state_for_uniforms()));
        let uploaded = ClusterPass::update_uniforms(
            &shared,
            device.as_ref(),
            Mat4::IDENTITY,
            Mat4::IDENTITY,
            7,
            0.1,
            100.0,
            1920,
            1080,
        );
        assert!(!uploaded, "the CPU backend refuses the upload");
        let state = shared.lock().expect("the state lock");
        assert_eq!(
            state.light_count, 2,
            "the count must stay at the last value the GPU actually holds"
        );
        assert!(!state.uniform_uploaded);
        assert_eq!(
            state.uniform_staging[39], 0.0,
            "the staging must not claim bytes that never landed"
        );
    }
}
