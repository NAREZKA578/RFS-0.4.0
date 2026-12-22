//! Render-graph registration of the passes that need a device.
//!
//! Bug #799: this lived in `main.rs` as a two-hundred-line function with a
//! dozen shader constants around it. The wiring of the render graph is render
//! code, not application orchestration, so it belongs next to the graph it
//! builds. `main.rs` keeps the parts that are genuinely application policy -
//! which passes to register, with which scene, in which order - by calling
//! this function and then adding the passes that depend on its returned state.

use std::sync::{Arc, Mutex};

use crate::render::core::Renderer;
use crate::render::graph::node::RenderPassNode;
use crate::render::passes::cluster::ClusterPass;
use crate::render::passes::shadow::ShadowPass;
use crate::render::passes::ui::{UIConfig, UIPass};
use crate::render::passes::GeometryPass;
use crate::render::passes::PostProcessBloomPass;
use crate::render::scene::Scene;
use crate::render::ui::UiModel;

use super::shaders::{
    stages_for, BLOOM_FRAG_DXIL, BLOOM_SHADER, BLOOM_VERT_DXIL, CLUSTER_DXIL, CLUSTER_SHADER,
    SHADOW_FRAG_DXIL, SHADOW_SHADER, SHADOW_VERT_DXIL,
};

/// Register the shadow, cluster, bloom and UI passes and their dependency
/// edges.
///
/// Returns the shadow and cluster states (the passes that later need to be
/// driven from the frame loop) and whether the GPU bloom slice was built.
pub fn register_render_passes(
    renderer: &mut Renderer,
    scene: &Scene,
    ui_model: &Arc<Mutex<UiModel>>,
    use_dxil: bool,
) -> (
    Option<crate::render::passes::shadow::SharedState>,
    Option<crate::render::passes::cluster::SharedState>,
    bool,
) {
    let mut shadow_state_handle = None;
    let mut cluster_state_handle = None;
    let mut bloom_gpu_active = false;

    // `casts_shadows` is the entity's answer: an item whose entity says no
    // must not be a shadow caster (the field was dead before this filter).
    let shadow_items: Vec<_> = GeometryPass::items_for_scene(scene)
        .items
        .into_iter()
        .filter(|item| {
            item.entity_id
                .and_then(|id| scene.get_entity(id))
                .map(|entity| entity.casts_shadows())
                .unwrap_or(true)
        })
        .collect();
    let shadow_stages: crate::rhi::ShaderStages = if use_dxil {
        crate::rhi::ShaderStages {
            vertex: SHADOW_VERT_DXIL.to_vec(),
            fragment: SHADOW_FRAG_DXIL.to_vec(),
            compute: Vec::new(),
        }
    } else {
        SHADOW_SHADER.into()
    };
    match ShadowPass::create(
        renderer.device(),
        shadow_items,
        crate::render::passes::shadow::ShadowConfig::default(),
        shadow_stages,
    ) {
        Ok((shadow_pass, shadow_state)) => {
            shadow_state_handle = Some(shadow_state);
            renderer
                .render_graph_mut()
                .add_pass(RenderPassNode::new("shadow", Box::new(shadow_pass)));
        }
        Err(e) => {
            eprintln!("[main] shadow pass unavailable, using default stub: {e}");
            renderer
                .render_graph_mut()
                .add_pass(RenderPassNode::new("shadow", Box::new(ShadowPass::new())));
        }
    }

    let cluster_stages: crate::rhi::ShaderStages = if use_dxil {
        crate::rhi::ShaderStages {
            compute: CLUSTER_DXIL.to_vec(),
            ..Default::default()
        }
    } else {
        CLUSTER_SHADER.into()
    };
    match ClusterPass::create(
        renderer.device(),
        crate::render::passes::cluster::ClusterConfig::default(),
        cluster_stages,
    ) {
        Ok((cluster_pass, cluster_state)) => {
            cluster_state_handle = Some(cluster_state);
            renderer
                .render_graph_mut()
                .add_pass(RenderPassNode::new("cluster", Box::new(cluster_pass)));
        }
        Err(e) => {
            eprintln!("[main] cluster pass unavailable, using default stub: {e}");
            renderer
                .render_graph_mut()
                .add_pass(RenderPassNode::new("cluster", Box::new(ClusterPass::new())));
        }
    }

    // Forward, mirror and water are registered by the caller, not here: their
    // real forms are built from the live scene and the shadow/cluster states
    // this function produces, which only exist after it returns. The main path
    // adds the stubs in that case.
    // Mirror and transparent are registered by the caller: their real forms
    // are built from the live scene and the shadow state this function
    // produces.
    // Bug #852: separable bloom (two passes over one intermediate image,
    // bloom.spv) wired into graph. Still not a mip-chain/HDR-tuned bloom.
    let bloom_pass: Box<dyn crate::render::graph::node::RenderPass> =
        match PostProcessBloomPass::create(
            renderer.device(),
            crate::rhi::Format::RGBA8_UNORM,
            stages_for(use_dxil, BLOOM_SHADER, BLOOM_VERT_DXIL, BLOOM_FRAG_DXIL),
        ) {
            Ok((pass, _state)) => {
                bloom_gpu_active = true;
                Box::new(pass)
            }
            Err(e) => {
                eprintln!("[main] postprocess_bloom GPU bloom unavailable, using stub: {e}");
                Box::new(PostProcessBloomPass::new())
            }
        };
    renderer
        .render_graph_mut()
        .add_pass(RenderPassNode::new("postprocess_bloom", bloom_pass));

    // Explicit dependency edges (#851/#854). Passes may already declare some; add_dependency
    // deduplicates. Unknown passes/resources are ignored safely by the graph.
    let graph = renderer.render_graph_mut();
    graph.add_dependency(
        "geometry",
        "cluster",
        "clusters",
        crate::render::graph::ResourceUsage::Storage,
    );
    // forward's and mirror's own edges (shadow map, clusters) are declared by
    // their base passes and added where the passes are registered: a pass that
    // is only a stub has no state to order.
    // water's own edges are added where the water pass is registered.
    // The particles -> particles_composite edge is added by the particle
    // wiring itself, after both passes are registered: an edge declared before
    // its passes exist is dropped with a warning, which is exactly the kind of
    // "declared but not wired" the reachability tests exist to catch.
    graph.add_dependency(
        "postprocess_bloom",
        "geometry",
        "swapchain",
        crate::render::graph::ResourceUsage::Sampled,
    );

    // UI pass: preserve pass-declared deps/outputs through RenderPassNode::new.
    let ui_pass = UIPass::new(UIConfig {
        debug_marker: false,
        ..Default::default()
    })
    .with_dxil(use_dxil)
    .with_model(ui_model.clone());
    renderer
        .render_graph_mut()
        .add_pass(RenderPassNode::new("ui", Box::new(ui_pass)));

    // UI should run after scene/postprocess producers when present.
    let graph = renderer.render_graph_mut();
    graph.add_dependency(
        "ui",
        "postprocess_bloom",
        "postprocess_bloom",
        crate::render::graph::ResourceUsage::Sampled,
    );
    graph.add_dependency(
        "ui",
        "transparent",
        "final",
        crate::render::graph::ResourceUsage::Sampled,
    );
    graph.add_dependency(
        "ui",
        "water",
        "water",
        crate::render::graph::ResourceUsage::Sampled,
    );

    (shadow_state_handle, cluster_state_handle, bloom_gpu_active)
}
