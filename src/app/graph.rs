//! The live frame's render graph.
//!
//! Which passes exist, what they read from each other and which of their
//! state handles the loop drives afterwards. Everything here runs once at
//! startup; the per-frame side lives in `frame.rs`.

use std::sync::{Arc, Mutex};

use glam::Mat4;
use rfs_client::render::game_loop::SceneRig;
use rfs_client::render::graph::node::RenderPassNode;
use rfs_client::render::particles::ParticleSystem;
use rfs_client::render::passes::geometry::GeometryPass;
use rfs_client::render::passes::particles::ParticleConfig;
use rfs_client::render::passes::{
    ForwardPass, FxaaPass, MirrorPass, ParticleCompositePass, ParticlePass, PresentSceneColorPass,
    TransparentPass, WaterPass,
};
use rfs_client::render::scene::components::MaterialComponent;
use rfs_client::render::shaders::stages_for;
use rfs_client::render::ui::{MenuScreen, UiModel};
use rfs_client::render::Renderer;
use rhi::{RhiError, RhiResult};

use super::particles::{impact_emitter, wake_emitter, PARTICLE_CAPACITY};
use super::scene::white_reflection_view;
use super::state::TITLE;

const SHADER: &[u8] = include_bytes!("../../assets/shaders/geometry.spv");
const WATER_SHADER: &[u8] = include_bytes!("../../assets/shaders/water_surface.spv");
/// The standalone water pass's shader: it samples reflection, refraction and
/// the wave normal map, which the geometry path's integrated surface shader
/// does not.
const WATER_PASS_SHADER: &[u8] = include_bytes!("../../assets/shaders/water.spv");
const SKY_SHADER: &[u8] = include_bytes!("../../assets/shaders/sky.spv");
// The D3D12 half (A1): per-stage DXIL, generated from the same WGSL.
const CLUSTER_DXIL: &[u8] = include_bytes!("../../assets/shaders/cluster.comp.dxil");
const GEOMETRY_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/geometry.vert.dxil");
const GEOMETRY_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/geometry.frag.dxil");
const COMPOSITE_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/composite.vert.dxil");
const COMPOSITE_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/composite.frag.dxil");
const FXAA_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/fxaa.vert.dxil");
const FXAA_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/fxaa.frag.dxil");
const WATER_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/water.vert.dxil");
const WATER_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/water.frag.dxil");
const PARTICLE_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/particle.vert.dxil");
const PARTICLE_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/particle.frag.dxil");
const TRANSPARENT_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/transparent.vert.dxil");
const TRANSPARENT_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/transparent.frag.dxil");
const FORWARD_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/forward.vert.dxil");
const FORWARD_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/forward.frag.dxil");
const TRANSPARENT_SHADER: &[u8] = include_bytes!("../../assets/shaders/transparent.spv");
const FORWARD_SHADER: &[u8] = include_bytes!("../../assets/shaders/forward.spv");
const CLUSTER_SHADER: &[u8] = include_bytes!("../../assets/shaders/cluster.spv");
const COMPOSITE_SHADER: &[u8] = include_bytes!("../../assets/shaders/composite.spv");
const FXAA_SHADER: &[u8] = include_bytes!("../../assets/shaders/fxaa.spv");
const PARTICLE_SHADER: &[u8] = include_bytes!("../../assets/shaders/particle.spv");

/// The pass states the per-frame update drives, handed from the wiring to the
/// loop.
pub(super) struct GraphHandles {
    pub(super) geometry_state: rfs_client::render::passes::geometry::SharedState,
    pub(super) forward_state: Option<rfs_client::render::passes::forward::SharedState>,
    pub(super) mirror_state:
        Option<Arc<Mutex<rfs_client::render::passes::mirror::MirrorPassState>>>,
    pub(super) water_state: Option<rfs_client::render::passes::water::SharedState>,
    pub(super) transparent_state: Option<rfs_client::render::passes::transparent::SharedState>,
    pub(super) shadow_state: Option<rfs_client::render::passes::shadow::SharedState>,
    pub(super) cluster_state: Option<rfs_client::render::passes::cluster::SharedState>,
    pub(super) particle_system: Option<Arc<Mutex<ParticleSystem>>>,
    pub(super) particle_pass_state: Option<rfs_client::render::passes::particles::SharedState>,
}

// The wiring needs the whole setup context at once: the two objects it
// builds into, the menu and model it reads, and the switches setup decided.
// Bundling them into a struct would only rename the same list.
#[allow(clippy::too_many_arguments)]
pub(super) fn wire(
    renderer: &mut Renderer,
    rig: &mut SceneRig,
    menu_screen: &MenuScreen,
    ui_model: &Arc<Mutex<UiModel>>,
    window: &winit::window::Window,
    boot: std::time::Instant,
    format: rhi::Format,
    use_dxil: bool,
    forward_mode: bool,
    legacy_geometry_present: bool,
) -> RhiResult<GraphHandles> {
    // The pass is built for the format the surface settled on, from the
    // items the scene produces now that the camera is active.
    let mut built = GeometryPass::items_for_scene(&rig.scene);
    for (name, reason) in &built.skipped {
        eprintln!("[main] {name} cannot be drawn: {reason}");
    }
    if built.items.is_empty() {
        return Err(RhiError::BackendError(
            "the scene produced nothing to draw".into(),
        ));
    }
    // The sea moves to its own pass: water draws over the opaque picture with
    // the shared depth and the mirror's reflection, so geometry must not draw
    // it too. The entity stays in the scene (buoyancy, wake focus, camera
    // anchor all read it); only the draw item leaves this list. Legacy mode
    // keeps the old arrangement: there the water still draws straight into the
    // acquired image with geometry, which the pass's shared render pass (built
    // for a readable offscreen target) does not serve.
    let separate_water = !legacy_geometry_present;
    let water_item = if separate_water {
        rig.water_id.and_then(|id| {
            let entity = rig.scene.get_entity(id)?;
            let mesh = entity
                .get_component::<rfs_client::render::scene::components::MeshComponent>()?
                .mesh
                .clone();
            let model = entity
                .transform()
                .map(|transform| transform.matrix())
                .unwrap_or(Mat4::IDENTITY);
            Some(rfs_client::render::passes::geometry::GeometryItem {
                name: "ocean".into(),
                vertex_buffer: mesh.vertex_buffer().cloned()?,
                index_buffer: mesh.index_buffer().cloned()?,
                index_type: mesh.index_type(),
                index_count: mesh.index_count(),
                model,
                entity_id: Some(id),
            })
        })
    } else {
        None
    };
    if separate_water {
        if let Some(water_id) = rig.water_id {
            built.items.retain(|item| item.entity_id != Some(water_id));
        }
    }
    println!(
        "[main] {} item(s) from the scene, {} skipped",
        built.items.len(),
        built.skipped.len()
    );

    let compose_scene_color_requested = !legacy_geometry_present;
    let present_scene_color = if compose_scene_color_requested {
        match PresentSceneColorPass::create(
            renderer.device(),
            format,
            stages_for(
                use_dxil,
                COMPOSITE_SHADER,
                COMPOSITE_VERT_DXIL,
                COMPOSITE_FRAG_DXIL,
            ),
        ) {
            Ok(pair) => Some(pair),
            Err(e) => {
                eprintln!(
                    "[main] present_scene_color failed, falling back to legacy geometry->swapchain: {e}"
                );
                None
            }
        }
    } else {
        println!("[main] RFS_LEGACY_GEOMETRY_PRESENT: using legacy geometry->swapchain path");
        None
    };
    let compose_scene_color_active = present_scene_color.is_some();

    let geometry_render_pass = if compose_scene_color_active {
        // Composed mode: geometry renders into scene_color (offscreen graph resource).
        // Final layout must be ShaderReadOnlyOptimal so present_scene_color can sample it.
        renderer
            .device()
            .create_gpu_render_pass(&rhi::RenderPassDesc {
                attachments: vec![
                    rhi::AttachmentDescription {
                        format,
                        samples: rhi::SampleCount::X1,
                        load_op: rhi::LoadOp::Clear,
                        store_op: rhi::StoreOp::Store,
                        stencil_load_op: rhi::LoadOp::DontCare,
                        stencil_store_op: rhi::StoreOp::DontCare,
                        initial_layout: rhi::TextureLayout::Undefined,
                        final_layout: rhi::TextureLayout::ShaderReadOnlyOptimal,
                    },
                    rhi::AttachmentDescription {
                        format: GeometryPass::DEPTH_FORMAT,
                        samples: rhi::SampleCount::X1,
                        load_op: rhi::LoadOp::Clear,
                        // Store, not DontCare: the forward pass LOADS this depth
                        // afterwards, and a DontCare store leaves its contents
                        // undefined by the spec - the hull then loses triangles
                        // to a depth test against garbage.
                        store_op: rhi::StoreOp::Store,
                        stencil_load_op: rhi::LoadOp::DontCare,
                        stencil_store_op: rhi::StoreOp::DontCare,
                        initial_layout: rhi::TextureLayout::Undefined,
                        final_layout: rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    },
                ],
                subpasses: vec![rhi::SubpassDescription {
                    pipeline_bind_point: rhi::PipelineBindPoint::Graphics,
                    color_attachments: vec![rhi::AttachmentReference {
                        attachment: 0,
                        layout: rhi::TextureLayout::ColorAttachmentOptimal,
                    }],
                    depth_stencil_attachment: Some(rhi::AttachmentReference {
                        attachment: 1,
                        layout: rhi::TextureLayout::DepthStencilAttachmentOptimal,
                    }),
                    ..Default::default()
                }],
                dependencies: vec![rhi::SubpassDependency {
                    src_subpass: 0,
                    dst_subpass: rhi::SubpassDependency::EXTERNAL,
                    src_stage_mask: rhi::PipelineStage::COLOR_ATTACHMENT_OUTPUT,
                    dst_stage_mask: rhi::PipelineStage::FRAGMENT_SHADER,
                    src_access_mask: rhi::AccessFlags::COLOR_ATTACHMENT_WRITE,
                    dst_access_mask: rhi::AccessFlags::SHADER_READ,
                    dependency_flags: rhi::DependencyFlags::empty(),
                }],
            })?
    } else {
        renderer
            .device()
            .presentation_render_pass_with_depth(format, GeometryPass::DEPTH_FORMAT)?
    };

    // Forward+ is the main scene path: it composes over the frame instead of
    // clearing it, geometry draws only the sky (the sea belongs to the water
    // pass), so its item list is empty. `RFS_GEOMETRY_PATH=1` goes back to the
    // older geometry-owned frame for comparison; both stay tested.
    let forward_items = built.items.clone();
    // The mirror draws the same opaque scene from the reflected camera.
    let mirror_items = built.items.clone();
    let geometry_items = if forward_mode {
        Vec::new()
    } else {
        built.items
    };
    // The water material is the water shader's texture source: its foam map
    // is bound once with the descriptor sets below.
    let water_binding = rig
        .water_id
        .and_then(|id| rig.scene.get_entity(id))
        .and_then(|entity| entity.get_component::<MaterialComponent>())
        .and_then(|component| component.get_water());
    // On D3D12 the geometry shader is the per-stage DXIL (A1); every other
    // backend keeps the one SPIR-V module that carries both entry points.
    let geometry_shader = stages_for(use_dxil, SHADER, GEOMETRY_VERT_DXIL, GEOMETRY_FRAG_DXIL);
    let (pass, geometry_state) = GeometryPass::create_with_render_pass_water_and_sky(
        renderer.device(),
        geometry_items,
        geometry_render_pass,
        geometry_shader,
        WATER_SHADER,
        SKY_SHADER,
        water_binding,
    )?;

    let mut geometry_node = RenderPassNode::new("geometry", Box::new(pass));
    geometry_node.outputs = vec![if compose_scene_color_active {
        "scene_color".into()
    } else {
        "swapchain".into()
    }];
    renderer.render_graph_mut().add_pass(geometry_node);

    // Bug #103/#255/#682/#799/#851/#852/#854: register production graph passes with
    // explicit dependency edges and real GPU-backed shadow/cluster where possible.
    let (shadow_state_handle, cluster_state_handle, bloom_gpu_active) =
        rfs_client::render::graph_setup::register_render_passes(
            renderer, &rig.scene, ui_model,
            // The same choice the other passes get: D3D takes per-stage DXBC/DXIL,
            // Vulkan takes the SPIR-V blob. Passing "D3D12 only" here fed D3D11
            // SPIR-V for shadow/cluster/bloom/UI while its geometry got DXIL.
            use_dxil,
        );

    // ---- Forward+: the main scene path ----
    // The real forward pass draws the lit opaque scene with clustered lights
    // and the shadow map, composing over what the sky and the water passes
    // left in `scene_color`. `RFS_GEOMETRY_PATH=1` restores the older frame
    // where geometry owned the whole picture; both are exercised by the tests
    // and the live sweeps.
    let forward_state = if forward_mode {
        let built = if compose_scene_color_active {
            renderer
                .device()
                .create_gpu_render_pass(&ForwardPass::composition_render_pass_desc(
                    format,
                    GeometryPass::DEPTH_FORMAT,
                ))
                .map_err(|e| e.to_string())
                .and_then(|render_pass| {
                    ForwardPass::create_with_render_pass(
                        renderer.device(),
                        forward_items,
                        format,
                        render_pass,
                        stages_for(
                            use_dxil,
                            FORWARD_SHADER,
                            FORWARD_VERT_DXIL,
                            FORWARD_FRAG_DXIL,
                        ),
                    )
                    .map_err(|e| e.to_string())
                })
        } else {
            Err("forward+ needs the composed presentation path".to_string())
        };
        match built {
            Ok((forward, state)) => {
                if let Some(shadow) = shadow_state_handle.as_ref() {
                    ForwardPass::sync_shadow_maps_from(&state, shadow);
                }
                if let Some(cluster) = cluster_state_handle.as_ref() {
                    if let Ok(cluster) = cluster.lock() {
                        ForwardPass::set_cluster_buffers(
                            &state,
                            cluster.lights_buffer.clone(),
                            cluster.cluster_indices_buffer.clone(),
                            cluster.config,
                        );
                    }
                }
                ForwardPass::set_offscreen_targets(
                    &state,
                    Some("scene_color".into()),
                    Some("scene_depth".into()),
                );
                renderer
                    .render_graph_mut()
                    .add_pass(RenderPassNode::new("forward", Box::new(forward)));
                // Ordering the pass reads its inputs through: the shadow map
                // it samples and the clusters it indexes. The bloom then
                // samples what forward wrote, so it must follow it too.
                let graph = renderer.render_graph_mut();
                graph.add_dependency(
                    "forward",
                    "shadow",
                    "shadow_map",
                    rfs_client::render::graph::ResourceUsage::Sampled,
                );
                graph.add_dependency(
                    "forward",
                    "cluster",
                    "clusters",
                    rfs_client::render::graph::ResourceUsage::Storage,
                );

                graph.add_dependency(
                    "postprocess_bloom",
                    "forward",
                    "scene_color",
                    rfs_client::render::graph::ResourceUsage::Sampled,
                );

                println!(
                    "[main] forward+ owns the scene (RFS_GEOMETRY_PATH=1 for the geometry frame)"
                );
                Some(state)
            }
            Err(e) => {
                eprintln!("[main] forward pass unavailable, using default stub: {e}");
                renderer
                    .render_graph_mut()
                    .add_pass(RenderPassNode::new("forward", Box::new(ForwardPass::new())));
                None
            }
        }
    } else {
        renderer
            .render_graph_mut()
            .add_pass(RenderPassNode::new("forward", Box::new(ForwardPass::new())));
        None
    };

    // ---- the mirror: the reflection the water will sample ----
    // The pass owns its own forward and clustering camera (the reflected one),
    // so it needs no state from the main forward pass: only the scene's items,
    // the shadow maps and the lights. It renders at half the presentation
    // extent: a reflection is a blurry thing by nature and the cost is a full
    // scene draw.
    let mirror_state = {
        let extent = renderer.presentation_extent();
        let level = rig
            .ocean
            .as_ref()
            .map(|ocean| ocean.ocean().level())
            .unwrap_or(0.0);
        let cluster_stages: rhi::ShaderStages = if use_dxil {
            rhi::ShaderStages {
                compute: CLUSTER_DXIL.to_vec(),
                ..Default::default()
            }
        } else {
            CLUSTER_SHADER.into()
        };
        match MirrorPass::create(
            renderer.device(),
            mirror_items,
            rfs_client::render::passes::mirror::MirrorConfig {
                level,
                width: (extent.width / 2).max(1),
                height: (extent.height / 2).max(1),
            },
            format,
            cluster_stages,
            stages_for(
                use_dxil,
                FORWARD_SHADER,
                FORWARD_VERT_DXIL,
                FORWARD_FRAG_DXIL,
            ),
        ) {
            Ok((mirror, state)) => {
                renderer
                    .render_graph_mut()
                    .add_pass(RenderPassNode::new("mirror", Box::new(mirror)));
                Some(state)
            }
            Err(e) => {
                eprintln!("[main] mirror pass unavailable, using default stub: {e}");
                renderer
                    .render_graph_mut()
                    .add_pass(RenderPassNode::new("mirror", Box::new(MirrorPass::new())));
                None
            }
        }
    };

    // ---- the water: its own pass, over the shared depth, with the mirror's reflection ----
    // Geometry no longer draws the sea (its item was removed above). This pass
    // loads the opaque picture, tests against the same depth, samples the
    // reflection and leaves the colour readable for bloom/fxaa.
    let water_state = match (water_item, mirror_state.as_ref()) {
        // RFS_SKIP_WATER: a diagnostic that isolates the sea from the rest of
        // the frame (the `_` arm below registers the honest stub).
        (Some(item), Some(mirror)) if std::env::var_os("RFS_SKIP_WATER").is_none() => {
            match WaterPass::create(
                renderer.device(),
                vec![item],
                rfs_client::render::WaterConfig::default(),
                format,
                stages_for(
                    use_dxil,
                    WATER_PASS_SHADER,
                    WATER_VERT_DXIL,
                    WATER_FRAG_DXIL,
                ),
            ) {
                Ok((pass, state)) => {
                    WaterPass::set_offscreen_targets(
                        &state,
                        renderer.device(),
                        Some("scene_color".into()),
                        Some("scene_depth".into()),
                    );
                    // RFS_WHITE_REFLECTION: a flat white source isolates the
                    // water's own shading from whatever the mirror produced.
                    let reflection = if std::env::var_os("RFS_WHITE_REFLECTION").is_some() {
                        white_reflection_view(renderer.device())
                    } else {
                        MirrorPass::reflection_view(mirror)
                    };
                    if let Some(reflection) = reflection {
                        WaterPass::set_textures(&state, renderer.device(), Some(reflection), None);
                    }
                    renderer
                        .render_graph_mut()
                        .add_pass(RenderPassNode::new("water", Box::new(pass)));
                    Some(state)
                }
                Err(e) => {
                    eprintln!("[main] water pass unavailable, using default stub: {e}");
                    renderer
                        .render_graph_mut()
                        .add_pass(RenderPassNode::new("water", Box::new(WaterPass::default())));
                    None
                }
            }
        }
        _ => {
            renderer
                .render_graph_mut()
                .add_pass(RenderPassNode::new("water", Box::new(WaterPass::default())));
            None
        }
    };

    // The reflection's live view: a resize rebuilds the mirror's target in the
    // middle of a frame, so the water reads the current view from this slot in
    // its own execute instead of keeping a destroyed one.
    let reflection_slot = Arc::new(Mutex::new(None));
    if let Some(mirror) = mirror_state.as_ref() {
        MirrorPass::share_reflection(mirror, reflection_slot.clone());
    }
    if let Some(water) = water_state.as_ref() {
        WaterPass::set_reflection_source(water, reflection_slot);
    }
    {
        let graph = renderer.render_graph_mut();
        graph.add_dependency(
            "water",
            "geometry",
            "scene_color",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        graph.add_dependency(
            "water",
            "geometry",
            "scene_depth",
            rfs_client::render::graph::ResourceUsage::DepthStencil,
        );
        graph.add_dependency(
            "water",
            "mirror",
            "reflection",
            rfs_client::render::graph::ResourceUsage::Sampled,
        );
        // Forward+ must run BEFORE the water, not after it.
        //
        // In forward mode the geometry pass only clears depth; forward is the
        // pass that writes the opaque colour and depth. The water loads that
        // same pair and depth-tests against it, so it has to come second. The
        // reverse edge (forward after water) made the water test against an
        // empty depth buffer and blend *under* the opaque scene, which is
        // exactly what the water pass's shared-depth contract forbids.
        //
        // The water pass's base already declares `forward/shared_depth`; these
        // explicit edges name the real colour and depth so the graph also has
        // a memory dependency, not just ordering.
        if forward_mode {
            graph.add_dependency(
                "water",
                "forward",
                "scene_color",
                rfs_client::render::graph::ResourceUsage::ColorAttachment,
            );
            graph.add_dependency(
                "water",
                "forward",
                "scene_depth",
                rfs_client::render::graph::ResourceUsage::DepthStencil,
            );
        }
        // Bloom reads the composed colour, water included.
        graph.add_dependency(
            "postprocess_bloom",
            "water",
            "scene_color",
            rfs_client::render::graph::ResourceUsage::Sampled,
        );
    }

    // ---- the transparent pass: over the same depth and colour ----
    // The ocean is alpha-blended by material, so the transparent item builder
    // would claim it; it is already drawn by its own pass above, and drawing it
    // twice would double its blend.
    let transparent_items: Vec<rfs_client::render::passes::transparent::TransparentItem> =
        TransparentPass::items_for_scene(&rig.scene)
            .into_iter()
            .filter(|entry| entry.item.entity_id != rig.water_id)
            .collect();
    let transparent_state = match TransparentPass::create(
        renderer.device(),
        transparent_items,
        rfs_client::render::passes::transparent::TransparentConfig::default(),
        format,
        stages_for(
            use_dxil,
            TRANSPARENT_SHADER,
            TRANSPARENT_VERT_DXIL,
            TRANSPARENT_FRAG_DXIL,
        ),
    ) {
        Ok((pass, state)) => {
            TransparentPass::set_offscreen_targets(
                &state,
                Some("scene_color".into()),
                Some("scene_depth".into()),
            );
            renderer
                .render_graph_mut()
                .add_pass(RenderPassNode::new("transparent", Box::new(pass)));
            Some(state)
        }
        Err(e) => {
            eprintln!("[main] transparent pass unavailable, using default stub: {e}");
            renderer.render_graph_mut().add_pass(RenderPassNode::new(
                "transparent",
                Box::new(TransparentPass::new(Default::default())),
            ));
            None
        }
    };
    {
        let graph = renderer.render_graph_mut();
        graph.add_dependency(
            "transparent",
            "geometry",
            "scene_color",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        graph.add_dependency(
            "transparent",
            "geometry",
            "scene_depth",
            rfs_client::render::graph::ResourceUsage::DepthStencil,
        );
        graph.add_dependency(
            "transparent",
            "water",
            "scene_color",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        graph.add_dependency(
            "postprocess_bloom",
            "transparent",
            "scene_color",
            rfs_client::render::graph::ResourceUsage::Sampled,
        );
    }

    // ---- the particle system and its two passes ----
    // The system belongs to the loop: it moves the emitters, ages them and
    // uploads the live particles every frame. The pass only draws the buffer,
    // and the composite lays the pass's own image over the frame the present
    // pass already wrote. Both passes fall back to the graph's stubs together,
    // the same way shadow and cluster do, so a driver that cannot build them
    // costs the particles and not the game.
    struct ParticleWiring {
        system: Arc<Mutex<ParticleSystem>>,
        pass_state: rfs_client::render::passes::particles::SharedState,
    }
    let particle_wiring: Option<ParticleWiring> = 'wiring: {
        let system = Arc::new(Mutex::new(ParticleSystem::new(
            renderer.device().clone(),
            PARTICLE_CAPACITY,
        )));
        {
            let mut locked = system.lock().expect("particle system");
            locked.add_emitter(wake_emitter());
            locked.add_emitter(impact_emitter());
        }
        let extent = renderer.presentation_extent();
        let (pass, pass_state) = match ParticlePass::create(
            renderer.device(),
            system.clone(),
            ParticleConfig {
                width: extent.width.max(1),
                height: extent.height.max(1),
            },
            stages_for(
                use_dxil,
                PARTICLE_SHADER,
                PARTICLE_VERT_DXIL,
                PARTICLE_FRAG_DXIL,
            ),
        ) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("[main] particle pass unavailable, using default stub: {e}");
                renderer.render_graph_mut().add_pass(RenderPassNode::new(
                    "particles",
                    Box::new(ParticlePass::new()),
                ));
                renderer.render_graph_mut().add_pass(RenderPassNode::new(
                    "particles_composite",
                    Box::new(ParticleCompositePass::new()),
                ));
                break 'wiring None;
            }
        };
        let (composite, _composite_state) = match ParticleCompositePass::create(
            renderer.device(),
            pass_state.clone(),
            format,
            stages_for(
                use_dxil,
                COMPOSITE_SHADER,
                COMPOSITE_VERT_DXIL,
                COMPOSITE_FRAG_DXIL,
            ),
        ) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("[main] particle composite unavailable, using default stub: {e}");
                renderer.render_graph_mut().add_pass(RenderPassNode::new(
                    "particles",
                    Box::new(ParticlePass::new()),
                ));
                renderer.render_graph_mut().add_pass(RenderPassNode::new(
                    "particles_composite",
                    Box::new(ParticleCompositePass::new()),
                ));
                break 'wiring None;
            }
        };
        renderer
            .render_graph_mut()
            .add_pass(RenderPassNode::new("particles", Box::new(pass)));
        renderer.render_graph_mut().add_pass(RenderPassNode::new(
            "particles_composite",
            Box::new(composite),
        ));
        renderer.render_graph_mut().add_dependency(
            "particles_composite",
            "particles",
            "particles",
            rfs_client::render::graph::ResourceUsage::Sampled,
        );
        Some(ParticleWiring { system, pass_state })
    };

    if let Some((present_pass, present_state)) = present_scene_color {
        GeometryPass::set_offscreen_targets(
            &geometry_state,
            Some("scene_color".to_string()),
            Some("scene_depth".to_string()),
        );
        if let Some(geometry_node) = renderer.render_graph_mut().get_pass_mut("geometry") {
            geometry_node.outputs = vec!["scene_color".into(), "scene_depth".into()];
        }
        // Bug #852: when bloom GPU pass is active in composed mode, present should
        // sample bloom output so the minimal bloom slice is visible. Fallback to
        // scene_color remains in PresentSceneColorPass for robustness.
        if bloom_gpu_active {
            if let Ok(mut st) = present_state.lock() {
                st.source_resource = "postprocess_bloom".to_string();
            }
        }
        renderer.render_graph_mut().add_pass(RenderPassNode::new(
            "present_scene_color",
            Box::new(present_pass),
        ));
        // FXAA sits between the colour producer and the present pass: it
        // reads the bloom output (or scene_color when bloom did not build)
        // and writes `final`, which present then samples. Built before the
        // graph borrow below; a failed build keeps the old wiring, so
        // anti-aliasing costs the picture nothing but the smoothing.
        let fxaa_pass = match FxaaPass::create(
            renderer.device(),
            format,
            stages_for(use_dxil, FXAA_SHADER, FXAA_VERT_DXIL, FXAA_FRAG_DXIL),
        ) {
            Ok((fxaa, _fxaa_state)) => Some(fxaa),
            Err(e) => {
                eprintln!("[main] fxaa unavailable, presenting without it: {e}");
                None
            }
        };
        let graph = renderer.render_graph_mut();
        // Remove stale geometry->swapchain dependency from scaffold bloom pass;
        // in composed mode bloom should follow scene_color.
        if let Some(bloom_node) = graph.get_pass_mut("postprocess_bloom") {
            bloom_node.dependencies.retain(|d| {
                !(d.pass_name == "geometry"
                    && d.resource_name == "swapchain"
                    && d.usage == rfs_client::render::graph::ResourceUsage::Sampled)
            });
        }
        graph.add_dependency(
            "postprocess_bloom",
            "geometry",
            "scene_color",
            rfs_client::render::graph::ResourceUsage::Sampled,
        );
        if let Some(fxaa) = fxaa_pass {
            graph.add_pass(RenderPassNode::new("fxaa", Box::new(fxaa)));
            if bloom_gpu_active {
                graph.add_dependency(
                    "fxaa",
                    "postprocess_bloom",
                    "postprocess_bloom",
                    rfs_client::render::graph::ResourceUsage::Sampled,
                );
            } else {
                // Without bloom, FXAA reads scene_color straight from the
                // composed path. The last writer is the transparent pass
                // (water and transparent both draw into it), not geometry:
                // depending on geometry let the topological sort put FXAA -
                // and the present after it - before the transparent overlay,
                // which then never reached the image.
                graph.add_dependency(
                    "fxaa",
                    "transparent",
                    "scene_color",
                    rfs_client::render::graph::ResourceUsage::Sampled,
                );
            }
            graph.add_dependency(
                "present_scene_color",
                "fxaa",
                "final",
                rfs_client::render::graph::ResourceUsage::Sampled,
            );
            // A preference, not a promise: the present pass checks whether the
            // graph actually wrote `final` this frame and falls back to
            // bloom/scene_color when FXAA is toggled off (the toggle only
            // flips `enabled`, the graph keeps this edge). Bug №852 (H1).
            if let Ok(mut present) = present_state.lock() {
                present.source_resource = "final".to_string();
            }
        } else if bloom_gpu_active {
            graph.add_dependency(
                "present_scene_color",
                "postprocess_bloom",
                "postprocess_bloom",
                rfs_client::render::graph::ResourceUsage::Sampled,
            );
        } else {
            // Same last-writer rule as the FXAA edge above: present must come
            // after the transparent overlay that finishes scene_color.
            graph.add_dependency(
                "present_scene_color",
                "transparent",
                "scene_color",
                rfs_client::render::graph::ResourceUsage::Sampled,
            );
        }
        // UI overlays after present_scene_color has written the swapchain.
        // Remove stale UI dependency on postprocess_bloom/sampled swapchain-producer
        // ordering that assumes geometry wrote swapchain directly; keep UI after
        // present_scene_color for the actual swapchain color attachment.
        if let Some(ui_node) = graph.get_pass_mut("ui") {
            ui_node.dependencies.retain(|d| {
                !(d.pass_name == "postprocess_bloom"
                    && d.resource_name == "postprocess_bloom"
                    && d.usage == rfs_client::render::graph::ResourceUsage::Sampled)
            });
        }
        graph.add_dependency(
            "ui",
            "present_scene_color",
            "swapchain",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        // The particle composite is an overlay on the presented image: it
        // must record after the present pass, and the UI after it. Both are
        // colour writes to the same acquired image, so the usage is stated.
        graph.add_dependency(
            "particles_composite",
            "present_scene_color",
            "swapchain",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        graph.add_dependency(
            "ui",
            "particles_composite",
            "swapchain",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        println!(
            "[main] composed production path: geometry->scene_color/scene_depth, present_scene_color->swapchain, ui overlay (set RFS_LEGACY_GEOMETRY_PRESENT=1 for legacy)"
        );
    } else {
        // Legacy path: geometry draws straight into the acquired image, so the
        // particle overlay follows it and the UI stays last.
        let graph = renderer.render_graph_mut();
        // The bloom scaffold samples the acquired image. In this path that
        // image is the presented one, and the context exposes no typed
        // texture handle for it, so no barrier can move it to
        // `ShaderReadOnlyOptimal` before the sample: every frame submits a
        // draw reading an image in the wrong layout
        // (VUID-vkCmdDraw-None-09600, caught by validation). Its output is
        // also unconsumed here — the composed path is what presents it. Off.
        if let Some(bloom) = graph.get_pass_mut("postprocess_bloom") {
            bloom.set_enabled(false);
        }
        graph.add_dependency(
            "particles_composite",
            "geometry",
            "swapchain",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
        graph.add_dependency(
            "ui",
            "particles_composite",
            "swapchain",
            rfs_client::render::graph::ResourceUsage::ColorAttachment,
        );
    }

    // A graph that was never initialized records nothing and submits empty
    // frames; initialize makes that failure impossible, as the examples do.
    // The saved video switches reach the passes they name (a stub's flag is
    // harmless: it already records nothing). Bloom stays off in the legacy
    // path whatever the file says: there it would sample the acquired image,
    // which has no typed handle to move out of its presentation layout.
    let graph = renderer.render_graph_mut();
    let _ = super::menu::set_pass_enabled(graph, "fxaa", menu_screen.fxaa_enabled());
    let _ = super::menu::set_pass_enabled(
        graph,
        "postprocess_bloom",
        menu_screen.bloom_enabled() && !legacy_geometry_present,
    );
    renderer.initialize(&mut rig.scene);
    println!(
        "[main] startup: graph {:.0} ms",
        boot.elapsed().as_secs_f64() * 1000.0
    );
    window.set_title("RFS - loading: render graph");
    if let Err(e) = renderer.present_loading(0.9) {
        eprintln!("[main] loading frame failed: {e}");
    }
    window.set_title(TITLE);
    Ok(GraphHandles {
        geometry_state,
        forward_state,
        mirror_state,
        water_state,
        transparent_state,
        shadow_state: shadow_state_handle,
        cluster_state: cluster_state_handle,
        particle_system: particle_wiring.as_ref().map(|w| w.system.clone()),
        particle_pass_state: particle_wiring.map(|w| w.pass_state),
    })
}
