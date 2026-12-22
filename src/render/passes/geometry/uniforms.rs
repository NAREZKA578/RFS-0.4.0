//! The uniform block layout, the per-item buffers and the per-frame upload.

use glam::{Mat4, Vec3};

use crate::render::materials::WaterMaterial;
use crate::render::water::waves::{WaveSystem, GERSTNER_CHOPPINESS};
use crate::rhi::{
    BufferUsage, DescriptorBinding, DescriptorInfo, DescriptorSet, DescriptorSetLayout,
    DescriptorSetLayoutDesc, DescriptorType, DescriptorWrite, ShaderStage,
};

use super::GeometryPass;
use super::SharedState;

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
/// 208  vec4  water_params     (time, clarity, foam, foam-map strength)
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
pub(super) const CLEAR_COLOR: [f32; 3] = [0.34, 0.40, 0.46];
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

impl GeometryPass {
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

        // One slot per item, and at least slot zero when the list is empty:
        // that slot exists for the sky alone (forward+ leaves geometry no
        // items), and it carries the camera basis the sky shader reads. Its
        // model matrix is the identity because there is no item to place.
        let slot_count = state.items.len().max(1);
        for index in 0..slot_count {
            let Some(buffer) = state.uniform_buffers.get(index) else {
                eprintln!(
                    "[geometry] no uniform buffer for slot {index} ({} of {} have one)",
                    state.uniform_buffers.len(),
                    slot_count
                );
                all_ok = false;
                continue;
            };
            let (name, model) = state
                .items
                .get(index)
                .map(|item| (item.name.as_str(), item.model))
                .unwrap_or(("sky", Mat4::IDENTITY));

            // Column-major, so the 16 floats of the matrix go down unchanged.
            let mvp = projection * view * model;
            let mut data = [0.0f32; 128];
            data[..16].copy_from_slice(&mvp.to_cols_array());
            data[16..20].copy_from_slice(&[light.x, light.y, light.z, 0.0]);
            data[20..24].copy_from_slice(&[1.0, 0.96, 0.9, 1.0]);
            data[24..28].copy_from_slice(&[0.18, 0.2, 0.24, 1.0]);

            // Water-only fields. The ordinary geometry shader declares a
            // 112-byte struct and simply never reads past `ambient`.
            data[28..44].copy_from_slice(&model.to_cols_array());
            data[44..47].copy_from_slice(&[
                camera_position.x,
                camera_position.y,
                camera_position.z,
            ]);
            data[47] = 1.0;
            data[48..51].copy_from_slice(&[sun.x, sun.y, sun.z]);
            data[51] = 0.0;
            // w = the foam map's strength. It follows the material, not the
            // binding: the stand-in is white, and strength 1 over it would
            // double every foam patch.
            let foam_strength = water
                .and_then(|water| water.foam_texture.as_ref())
                .map_or(0.0, |_| 1.0);
            data[52..56].copy_from_slice(&[time, clarity, foam_intensity, foam_strength]);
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
                eprintln!("[geometry] uniform upload failed for {name}: {e}");
                all_ok = false;
            }
        }
        all_ok
    }
}

/// Build the uniform buffer, descriptor layout and set for the geometry shader.
///
/// `foam` is the water shader's foam map and its sampler. When it is present
/// the layout grows bindings 1 (the map) and 2 (the sampler); the ordinary
/// geometry shader does not declare them, which is legal — a pipeline layout
/// may offer more than a shader uses, never less. Callers without a water
/// shader pass `None` and get exactly the old layout.
pub fn build_uniforms(
    device: &crate::rhi::Device,
    item_count: usize,
    foam: Option<(crate::rhi::TextureView, crate::rhi::Sampler)>,
) -> crate::rhi::error::RhiResult<(
    Vec<crate::rhi::Buffer>,
    DescriptorSetLayout,
    Vec<DescriptorSet>,
)> {
    // Bug №642: the layout creation is fallible now, and the backend's
    // refusal travels instead of disappearing behind a stand-in layout.
    let mut bindings = vec![DescriptorBinding {
        binding: 0,
        ty: DescriptorType::UniformBuffer,
        count: 1,
        stages: ShaderStage::VERTEX | ShaderStage::FRAGMENT,
        immutable_samplers: None,
    }];
    if foam.is_some() {
        bindings.push(DescriptorBinding {
            binding: 1,
            ty: DescriptorType::SampledTexture,
            count: 1,
            stages: ShaderStage::FRAGMENT,
            immutable_samplers: None,
        });
        bindings.push(DescriptorBinding {
            binding: 2,
            ty: DescriptorType::Sampler,
            count: 1,
            stages: ShaderStage::FRAGMENT,
            immutable_samplers: None,
        });
    }
    let layout = device
        .create_descriptor_set_layout(&DescriptorSetLayoutDesc { bindings })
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

        let mut writes = vec![DescriptorWrite {
            dst_set: set.clone(),
            dst_binding: 0,
            dst_array_element: 0,
            descriptors: vec![DescriptorInfo::Buffer(uniform.clone(), 0, UNIFORM_SIZE)],
        }];
        if let Some((view, sampler)) = &foam {
            writes.push(DescriptorWrite {
                dst_set: set.clone(),
                dst_binding: 1,
                dst_array_element: 0,
                descriptors: vec![DescriptorInfo::Texture(view.clone(), None)],
            });
            writes.push(DescriptorWrite {
                dst_set: set.clone(),
                dst_binding: 2,
                dst_array_element: 0,
                descriptors: vec![DescriptorInfo::Sampler(sampler.clone())],
            });
        }
        device.write_descriptors(&set, &writes)?;

        buffers.push(uniform);
        sets.push(set);
    }

    Ok((buffers, layout, sets))
}

/// Vertex layout matching the render layer's `Vertex` and `geometry.wgsl`.
///
/// The one definition lives on [`crate::render::meshes::Vertex::input_state`]:
/// the offsets and the stride must be read from the real struct, and every
/// consumer sharing that derivation is what keeps them from drifting apart.
pub fn vertex_input_state() -> crate::rhi::VertexInputState {
    crate::render::meshes::Vertex::input_state()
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
