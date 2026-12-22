//! The forward+ main path, tested as a whole.
//!
//! `forward_pixels` proves the pass lights and reads shadows; `forward_clusters`
//! proves the clustering junction. This file covers what "forward+ as the main
//! path" adds on top:
//!
//! * it **composes** over the frame (colour and depth are loaded, not cleared),
//!   so the sky and the sea drawn before it survive where nothing is drawn;
//! * it respects the depth already in the buffer: a nearer object occludes a
//!   farther one even though the depth was written by someone else;
//! * the geometry pass still records its sky with an empty item list;
//! * the item models follow the scene, and a vanished entity is left alone
//!   instead of panicking.
//!
//! Every test opens a real device; the pure descriptor test needs none.

use std::sync::Arc;

use glam::{Mat4, Vec3};
use rfs_client::render::graph::node::RenderPassNode;
use rfs_client::render::graph::RenderGraph;
use rfs_client::render::lighting::light_buffer::{pack_light, LIGHT_STRIDE_FLOATS};
use rfs_client::render::meshes::Mesh;
use rfs_client::render::passes::cluster::{ClusterConfig, ClusterPass};
use rfs_client::render::passes::forward::ForwardPass;
use rfs_client::render::passes::geometry::{GeometryItem, GeometryPass};
use rfs_client::render::passes::shadow::{light_view_projection, ShadowConfig, ShadowPass};
use rfs_client::render::scene::components::MeshComponent;
use rfs_client::render::scene::{Entity, Scene, Transform};
use rfs_client::render::RenderContext;
use rhi::core::device::DeviceDesc;
use rhi::types::{Extent2D, Features, Format, TextureUsage};
use rhi::RhiConfig;

const EXTENT: u32 = 128;

/// One GPU test at a time: the validation error count is process-wide, so
/// parallel tests would read each other's errors into their before/after
/// window.
static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gpu_guard() -> std::sync::MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}
const FORWARD_SHADER: &[u8] = include_bytes!("../../../assets/shaders/forward.spv");
const SHADOW_SHADER: &[u8] = include_bytes!("../../../assets/shaders/shadow.spv");
const CLUSTER_SHADER: &[u8] = include_bytes!("../../../assets/shaders/cluster.spv");
const GEOMETRY_SHADER: &[u8] = include_bytes!("../../../assets/shaders/geometry.spv");
const WATER_SHADER: &[u8] = include_bytes!("../../../assets/shaders/water_surface.spv");
/// The standalone water pass's shader (the one the main loop gives `WaterPass`).
const WATER_PASS_SHADER: &[u8] = include_bytes!("../../../assets/shaders/water.spv");
const SKY_SHADER: &[u8] = include_bytes!("../../../assets/shaders/sky.spv");

fn open_device() -> Arc<rhi::Device> {
    let backend = rhi::backend::create_backend(&RhiConfig {
        validation: true,
        ..RhiConfig::default()
    })
    .expect("backend");
    let devices = backend.enumerate_physical_devices().expect("enumerate");
    assert!(!devices.is_empty(), "no Vulkan device available");
    Arc::new(
        backend
            .create_device(
                &devices[0],
                &DeviceDesc {
                    features: Features::default(),
                    ..Default::default()
                },
            )
            .expect("create device"),
    )
}

/// A cube with a flat vertex colour, so a pixel's colour says which cube won.
fn coloured_cube(device: &rhi::Device, name: &str, colour: [f32; 4]) -> Mesh {
    let mut mesh = Mesh::cube(name, 1.0);
    for vertex in &mut mesh.vertices {
        vertex.color = glam::Vec4::from(colour);
    }
    mesh.create_buffers(device).expect("cube buffers");
    mesh
}

fn item(mesh: &Mesh, model: Mat4) -> GeometryItem {
    GeometryItem {
        name: "cube".into(),
        vertex_buffer: mesh.vertex_buffer().cloned().expect("vertex buffer"),
        index_buffer: mesh.index_buffer().cloned().expect("index buffer"),
        index_type: mesh.index_type(),
        index_count: mesh.index_count(),
        model,
        entity_id: None,
    }
}

/// Produce the frame a composing pass is supposed to find: a solid colour and
/// a cleared depth, written by a real render pass so the images end in exactly
/// the layouts the composition pass declares (colour readable, depth
/// attachment). Uploading them instead would leave the depth in
/// `TRANSFER_DST_OPTIMAL` and the composition pass would transition from a
/// layout the image is not in.
fn produce_frame(
    device: &rhi::Device,
    clear: [f32; 4],
) -> (
    rhi::Texture,
    rhi::TextureView,
    rhi::Texture,
    rhi::TextureView,
) {
    let colour = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("colour texture");
    let colour_view = device
        .create_texture_view(&colour, colour.create_default_view().desc())
        .expect("colour view");
    let depth = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::D32_SFLOAT,
            TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::SAMPLED,
            1,
        )
        .expect("depth texture");
    let depth_view = device
        .create_texture_view(&depth, depth.create_default_view().desc())
        .expect("depth view");

    let render_pass = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![
                rhi::AttachmentDescription {
                    format: Format::RGBA8_UNORM,
                    samples: rhi::SampleCount::X1,
                    load_op: rhi::LoadOp::Clear,
                    store_op: rhi::StoreOp::Store,
                    stencil_load_op: rhi::LoadOp::DontCare,
                    stencil_store_op: rhi::StoreOp::DontCare,
                    initial_layout: rhi::TextureLayout::Undefined,
                    final_layout: rhi::TextureLayout::ShaderReadOnlyOptimal,
                },
                rhi::AttachmentDescription {
                    format: Format::D32_SFLOAT,
                    samples: rhi::SampleCount::X1,
                    load_op: rhi::LoadOp::Clear,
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
            dependencies: vec![],
        })
        .expect("producer render pass");
    let framebuffer = device
        .create_gpu_framebuffer(&rhi::FramebufferDesc {
            render_pass: render_pass.clone(),
            attachments: vec![
                rhi::FramebufferAttachment {
                    texture_view: colour_view.clone(),
                    layer: 0,
                    mip_level: 0,
                },
                rhi::FramebufferAttachment {
                    texture_view: depth_view.clone(),
                    layer: 0,
                    mip_level: 0,
                },
            ],
            width: EXTENT,
            height: EXTENT,
            layers: 1,
        })
        .expect("producer framebuffer");
    let commands = [
        rhi::Command::BeginRenderPass(rhi::command::pass::render::RenderPassBeginInfo {
            render_pass,
            framebuffer,
            render_area: rhi::Rect2D {
                offset: rhi::Offset2D { x: 0, y: 0 },
                extent: rhi::Extent2D {
                    width: EXTENT,
                    height: EXTENT,
                },
            },
            clear_values: vec![
                rhi::ClearValue::color(clear[0], clear[1], clear[2], clear[3]),
                // Not the far plane: a fragment genuinely behind this depth
                // must be rejected, which a 1.0 clear can never show.
                rhi::ClearValue::depth_stencil(0.995, 0),
            ],
        }),
        rhi::Command::EndRenderPass,
    ];
    device
        .submit_recorded(&commands)
        .expect("the producer frame must submit");
    device.wait_idle().expect("the producer frame must finish");
    (colour, colour_view, depth, depth_view)
}

/// Run the forward pass over a pre-filled frame and read the colour back.
///
/// Takes the device: the items' buffers were created on it, and binding a
/// buffer from one device to a command buffer of another is invalid.
fn render_composed(
    device: &Arc<rhi::Device>,
    items: Vec<GeometryItem>,
    enabled: bool,
    light_count: usize,
    light_distance: f32,
) -> (Vec<u8>, u64) {
    let device = device.clone();
    let (colour, colour_view, depth, depth_view) = produce_frame(&device, [0.0, 1.0, 0.0, 1.0]);

    let config = ClusterConfig {
        tiles_x: 4,
        tiles_y: 4,
        depth_slices: 8,
    };
    let (cluster, cluster_state) =
        ClusterPass::create(&device, config, CLUSTER_SHADER).expect("cluster pass");
    {
        let state = cluster_state.lock().expect("cluster state");
        // Every light sits in front of the cube; a caller asking for two gets
        // two, so the accumulation is what is measured.
        let mut data = vec![0.0f32; LIGHT_STRIDE_FLOATS * light_count.max(1)];
        // The radius scales with the distance, the way a sun's does: a light
        // far away is wide, and the attenuation must stay meaningful there.
        let radius = (light_distance.abs() * 10.0).max(50.0);
        for index in 0..light_count.max(1) {
            pack_light(
                &mut data,
                index,
                Vec3::new(0.0, 0.0, light_distance),
                Vec3::ONE,
                0.3,
                radius,
            );
        }
        device
            .upload_buffer(&state.lights_buffer, &data)
            .expect("light upload");
    }
    let (shadow, shadow_state) = ShadowPass::create(
        &device,
        items.clone(),
        ShadowConfig {
            resolution: 256,
            cascade_count: 1,
            ..Default::default()
        },
        SHADOW_SHADER,
    )
    .expect("shadow pass");
    // The shadow map must be rendered from the light the shader is told about,
    // or the fragment is tested against a cascade from somewhere else.
    let light_space = light_view_projection(
        Vec3::new(0.0, 0.0, light_distance),
        Vec3::ZERO,
        (light_distance.abs() * 2.0).max(50.0),
    );
    assert!(
        ShadowPass::update_light(&shadow_state, &device, &[light_space]),
        "the light's uniform upload must succeed"
    );

    let render_pass = device
        .create_gpu_render_pass(&ForwardPass::composition_render_pass_desc(
            Format::RGBA8_UNORM,
            GeometryPass::DEPTH_FORMAT,
        ))
        .expect("composition render pass");
    let (forward, forward_state) = ForwardPass::create_with_render_pass(
        &device,
        items,
        Format::RGBA8_UNORM,
        render_pass,
        FORWARD_SHADER,
    )
    .expect("forward pass");

    let shadow_map = ShadowPass::shadow_map(&shadow_state).expect("shadow map");
    let shadow_view = device
        .create_texture_view(
            &shadow_map,
            &rhi::TextureViewDesc {
                texture: shadow_map.clone(),
                format: None,
                view_type: rhi::TextureViewType::D2,
                aspects: rhi::TextureAspectFlags::DEPTH,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: 1,
            },
        )
        .expect("shadow view");
    ForwardPass::set_shadow_maps(&forward_state, vec![shadow_view]);
    {
        let state = cluster_state.lock().expect("cluster state");
        ForwardPass::set_cluster_buffers(
            &forward_state,
            state.lights_buffer.clone(),
            state.cluster_indices_buffer.clone(),
            config,
        );
    }

    let framebuffer = device
        .create_gpu_framebuffer(&rhi::FramebufferDesc {
            render_pass: forward_state.lock().expect("state").render_pass.clone(),
            attachments: vec![
                rhi::FramebufferAttachment {
                    texture_view: colour_view,
                    layer: 0,
                    mip_level: 0,
                },
                rhi::FramebufferAttachment {
                    texture_view: depth_view,
                    layer: 0,
                    mip_level: 0,
                },
            ],
            width: EXTENT,
            height: EXTENT,
            layers: 1,
        })
        .expect("framebuffer");
    ForwardPass::set_framebuffer(&forward_state, Some(framebuffer));

    let view = Mat4::look_at_rh(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
    let projection = Mat4::perspective_rh(std::f32::consts::FRAC_PI_4, 1.0, 0.1, 100.0);
    assert!(
        ForwardPass::update_uniforms(
            &forward_state,
            &device,
            view,
            projection,
            &[light_space],
            &[100.0],
            1,
            0,
            0.1,
            100.0,
            Vec3::new(0.1, 0.1, 0.1),
        ),
        "the uniform upload must succeed"
    );
    assert!(
        ClusterPass::update_uniforms(
            &cluster_state,
            &device,
            view,
            projection,
            light_count.max(1) as u32,
            0.1,
            100.0,
            EXTENT,
            EXTENT,
        ),
        "the cluster uniform upload must succeed"
    );

    let mut graph = RenderGraph::new();
    graph.add_pass(RenderPassNode::new("cluster", Box::new(cluster)));
    graph.add_pass(RenderPassNode::new("shadow", Box::new(shadow)));
    graph.add_pass(RenderPassNode::new("forward", Box::new(forward)));
    if !enabled {
        graph
            .get_pass_mut("forward")
            .expect("forward")
            .set_enabled(false);
    }
    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(EXTENT, EXTENT);
    let mut scene = Scene::new("forward+");
    let validation_before = rhi::validation_error_count();
    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait for the frame");
    if rhi::validation_layer_active() {
        assert_eq!(
            rhi::validation_error_count(),
            validation_before,
            "the composed forward frame raised validation errors"
        );
    }
    let _ = depth;
    // A second frame over the same state: every cache must be reused, so the
    // backend's tracked object count cannot grow (the №289 class, measured
    // directly instead of trusted).
    let objects = device.tracked_object_count();
    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait for the second frame");
    assert_eq!(
        device.tracked_object_count(),
        objects,
        "the second frame allocated GPU objects without releasing them"
    );
    let recorded = graph
        .recorded_counts()
        .into_iter()
        .find(|(name, _)| name == "forward")
        .map(|(_, count)| count)
        .unwrap_or(0);
    (
        device.download_texture(&colour, 0, 0).expect("read back"),
        recorded,
    )
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> [u8; 3] {
    let i = ((y * EXTENT + x) * 4) as usize;
    [bytes[i], bytes[i + 1], bytes[i + 2]]
}

/// The composition pass loads the frame: what was drawn before it survives
/// where forward draws nothing.
#[test]
fn the_composition_pass_keeps_the_frame_it_finds() {
    let _serial = gpu_guard();
    let device = open_device();
    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    let items = vec![item(&mesh, Mat4::IDENTITY)];
    let (bytes, recorded) = render_composed(&device, items, true, 1, 5.0);
    assert!(
        recorded > 0,
        "the composed frame must record the forward draw"
    );

    // The cube is at the centre; a corner of the image is untouched and must
    // still be the green the frame was filled with.
    let corner = pixel(&bytes, 4, 4);
    assert_eq!(
        corner,
        [0, 255, 0],
        "the pre-existing frame was cleared instead of loaded: {corner:?}"
    );
}

/// A disabled pass records nothing and leaves the frame exactly as it found it.
#[test]
fn a_disabled_forward_records_nothing_and_keeps_the_frame() {
    let _serial = gpu_guard();
    let device = open_device();
    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    let (bytes, recorded) =
        render_composed(&device, vec![item(&mesh, Mat4::IDENTITY)], false, 1, 5.0);

    assert_eq!(recorded, 0, "a disabled pass must record nothing");
    // Nothing drawn: the frame is the green it was produced with, centre too.
    assert_eq!(
        pixel(&bytes, EXTENT / 2, EXTENT / 2),
        [0, 255, 0],
        "a disabled pass changed the frame"
    );
}

/// The depth already in the buffer is respected: the nearer cube wins.
#[test]
fn a_nearer_object_occludes_a_farther_one() {
    let _serial = gpu_guard();
    let device = open_device();
    // Deliberately not the frame's clear colour (green): an assertion that the
    // near cube's channel dominates would also pass on an untouched frame if
    // the cube were green. Blue cannot be confused with the clear.
    let near = coloured_cube(&device, "near", [0.0, 0.0, 1.0, 1.0]);
    let far = coloured_cube(&device, "far", [1.0, 0.0, 0.0, 1.0]);
    // The camera is on +Z looking at the origin, so +Z is nearer.
    let items = vec![
        item(&far, Mat4::from_translation(Vec3::new(0.0, 0.0, -2.0))),
        item(&near, Mat4::from_translation(Vec3::new(0.0, 0.0, 1.0))),
    ];
    let (bytes, recorded) = render_composed(&device, items, true, 1, 5.0);
    assert!(
        recorded > 0,
        "the forward pass recorded no draw, so the pixel says nothing about depth"
    );

    let centre = pixel(&bytes, EXTENT / 2, EXTENT / 2);
    assert!(
        centre[2] > centre[0] && centre[2] > centre[1],
        "the farther red cube (or the green clear) won the centre pixel {centre:?}: \
         the loaded depth was not tested"
    );
}

/// The geometry pass still records its sky when the item list is empty (the
/// forward+ frame gives it no items at all). It runs in the offscreen
/// composition the main loop uses, not the windowed presentation path.
#[test]
fn the_sky_records_with_an_empty_item_list() {
    use rfs_client::render::graph::resource::GraphResource;
    use rfs_client::render::graph::types::ResourceUsage;

    let _serial = gpu_guard();
    let device = open_device();
    let colour = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("target");
    let colour_view = device
        .create_texture_view(&colour, colour.create_default_view().desc())
        .expect("target view");
    let depth = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            GeometryPass::DEPTH_FORMAT,
            TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::SAMPLED,
            1,
        )
        .expect("depth");
    let depth_view = device
        .create_texture_view(&depth, depth.create_default_view().desc())
        .expect("depth view");
    let render_pass = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![
                rhi::AttachmentDescription {
                    format: Format::RGBA8_UNORM,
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
            dependencies: vec![],
        })
        .expect("render pass");
    let (geometry, state) = GeometryPass::create_with_render_pass_water_and_sky(
        &device,
        Vec::new(),
        render_pass,
        GEOMETRY_SHADER,
        WATER_SHADER,
        SKY_SHADER,
        None,
    )
    .expect("geometry with sky");
    GeometryPass::set_offscreen_targets(
        &state,
        Some("scene_color".into()),
        Some("scene_depth".into()),
    );

    let mut graph = RenderGraph::new();
    graph.add_pass(RenderPassNode::new("geometry", Box::new(geometry)));
    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(EXTENT, EXTENT);
    context.presentation_extent = Extent2D::new(EXTENT, EXTENT);
    let mut scene = Scene::new("sky");
    graph.initialize(&device, &context, &mut scene);
    // This test owns the targets; the catalog defaults are replaced before
    // the first execute (the same seam the FXAA pixel test uses).
    let mut colour_res = GraphResource::new_texture(
        "scene_color".into(),
        EXTENT,
        EXTENT,
        Format::RGBA8_UNORM,
        ResourceUsage::ColorAttachment,
    );
    colour_res.texture = Some(colour);
    colour_res.view = Some(colour_view);
    graph.add_resource("scene_color", colour_res);
    let mut depth_res = GraphResource::new_texture(
        "scene_depth".into(),
        EXTENT,
        EXTENT,
        GeometryPass::DEPTH_FORMAT,
        ResourceUsage::DepthStencil,
    );
    depth_res.texture = Some(depth);
    depth_res.view = Some(depth_view);
    graph.add_resource("scene_depth", depth_res);

    graph.execute(&device, &mut context, &mut scene);
    let recorded: u64 = graph
        .recorded_counts()
        .into_iter()
        .find(|(name, _)| name == "geometry")
        .map(|(_, count)| count)
        .unwrap_or(0);
    assert!(
        recorded > 0,
        "the sky is not an item, so an empty item list must still record"
    );
}

/// Two lights in one cluster add up: the same surface is brighter than under
/// one of them.
#[test]
fn two_lights_in_one_cluster_add_up() {
    let _serial = gpu_guard();
    let device = open_device();
    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    let (one, _) = render_composed(&device, vec![item(&mesh, Mat4::IDENTITY)], true, 1, 5.0);
    let (two, _) = render_composed(&device, vec![item(&mesh, Mat4::IDENTITY)], true, 2, 5.0);
    let single = pixel(&one, EXTENT / 2, EXTENT / 2);
    let double = pixel(&two, EXTENT / 2, EXTENT / 2);
    assert!(
        double[0] > single[0] && double[1] > single[1] && double[2] > single[2],
        "two lights must add up: one {single:?}, two {double:?}"
    );
}

/// The attenuation is relative to the light's own reach: a wide light far
/// away still lights the surface. The old absolute inverse-square made it
/// contribute ~0.0045 at 60 m and it lit almost nothing.
#[test]
fn a_wide_light_still_lights_from_far_away() {
    let _serial = gpu_guard();
    let device = open_device();
    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    // The light sits beyond the cube, so the face the camera sees is turned to
    // face it.
    let model = Mat4::from_rotation_y(std::f32::consts::PI);
    let (near, _) = render_composed(&device, vec![item(&mesh, model)], true, 1, -5.0);
    let (far, _) = render_composed(&device, vec![item(&mesh, model)], true, 1, -60.0);
    let near = pixel(&near, EXTENT / 2, EXTENT / 2);
    let far = pixel(&far, EXTENT / 2, EXTENT / 2);
    let brightness = |p: [u8; 3]| p[0] as f32 + p[1] as f32 + p[2] as f32;
    assert!(
        brightness(far) > brightness(near) * 0.5,
        "a wide light at 60 m lit almost nothing: near {near:?}, far {far:?}"
    );
}

/// A fragment behind the depth already in the buffer is rejected.
#[test]
fn a_fragment_behind_the_loaded_depth_is_rejected() {
    let _serial = gpu_guard();
    let device = open_device();
    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    // The frame's depth is 0.995; at ~65 m a fragment is at ~0.9995.
    let (bytes, recorded) = render_composed(
        &device,
        vec![item(
            &mesh,
            Mat4::from_translation(Vec3::new(0.0, 0.0, -60.0)),
        )],
        true,
        1,
        5.0,
    );
    assert!(
        recorded > 0,
        "the forward pass recorded no draw: the untouched clear would pass this test"
    );
    assert_eq!(
        pixel(&bytes, EXTENT / 2, EXTENT / 2),
        [0, 255, 0],
        "a fragment behind the loaded depth drew over it"
    );
}

/// The whole main path in one graph: the sky (geometry), the sea (water), then
/// forward over both, all sharing `scene_color`/`scene_depth`.
///
/// Each pass is checked for having recorded, and the cube's red must reach the
/// centre pixel: forward draws over what the two producers left.
#[test]
fn the_sky_water_forward_chain_composes_in_one_graph() {
    use rfs_client::render::graph::types::ResourceUsage;
    use rfs_client::render::passes::WaterPass;
    use rfs_client::render::WaterConfig;

    let _serial = gpu_guard();
    let device = open_device();
    let cube = coloured_cube(&device, "cube", [1.0, 0.0, 0.0, 1.0]);
    let mut plane = Mesh::plane("water", 800.0, 800.0);
    plane.create_buffers(&device).expect("plane buffers");

    let view = Mat4::look_at_rh(Vec3::new(0.0, 20.0, 60.0), Vec3::ZERO, Vec3::Y);
    let projection = Mat4::perspective_rh(std::f32::consts::FRAC_PI_4, 1.0, 0.1, 200.0);

    // The composed colour+depth the three passes share: readable colour out,
    // depth attachment at the end.
    let composed = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![
                rhi::AttachmentDescription {
                    format: Format::RGBA8_UNORM,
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
            dependencies: vec![],
        })
        .expect("composed render pass");

    // 1. The sky.
    let (geometry, geometry_state) = GeometryPass::create_with_render_pass_water_and_sky(
        &device,
        Vec::new(),
        composed,
        GEOMETRY_SHADER,
        WATER_SHADER,
        SKY_SHADER,
        None,
    )
    .expect("geometry");
    GeometryPass::set_offscreen_targets(
        &geometry_state,
        Some("scene_color".into()),
        Some("scene_depth".into()),
    );
    assert!(GeometryPass::update_uniforms(
        &geometry_state,
        &device,
        view,
        projection
    ));

    // 2. The sea, with a flat reflection.
    let reflection_texture = device
        .create_texture(
            16,
            16,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST,
            1,
        )
        .expect("reflection texture");
    device
        .upload_texture(&reflection_texture, &[40u8, 80, 140, 255].repeat(256))
        .expect("reflection upload");
    let reflection_view = device
        .create_texture_view(
            &reflection_texture,
            reflection_texture.create_default_view().desc(),
        )
        .expect("reflection view");
    let (water_pass, water_state) = WaterPass::create(
        &device,
        vec![item(&plane, Mat4::IDENTITY)],
        WaterConfig::default(),
        Format::RGBA8_UNORM,
        WATER_PASS_SHADER,
    )
    .expect("water pass");
    WaterPass::set_offscreen_targets(
        &water_state,
        &device,
        Some("scene_color".into()),
        Some("scene_depth".into()),
    );
    WaterPass::set_textures(&water_state, &device, Some(reflection_view), None);
    assert!(WaterPass::update_uniforms(
        &water_state,
        &device,
        view,
        projection,
        0.0
    ));

    // 3. Forward over both.
    let config = ClusterConfig {
        tiles_x: 4,
        tiles_y: 4,
        depth_slices: 8,
    };
    let (cluster, cluster_state) =
        ClusterPass::create(&device, config, CLUSTER_SHADER).expect("cluster pass");
    {
        let state = cluster_state.lock().expect("cluster state");
        let mut data = vec![0.0f32; LIGHT_STRIDE_FLOATS];
        pack_light(
            &mut data,
            0,
            Vec3::new(0.0, 40.0, 0.0),
            Vec3::ONE,
            4.0,
            200.0,
        );
        device
            .upload_buffer(&state.lights_buffer, &data)
            .expect("light upload");
    }
    let cube_items = vec![item(&cube, Mat4::IDENTITY)];
    let (shadow, shadow_state) = ShadowPass::create(
        &device,
        cube_items.clone(),
        ShadowConfig {
            resolution: 256,
            cascade_count: 1,
            ..Default::default()
        },
        SHADOW_SHADER,
    )
    .expect("shadow pass");
    let light_space = light_view_projection(Vec3::new(0.0, 40.0, 0.0), Vec3::ZERO, 100.0);
    assert!(ShadowPass::update_light(
        &shadow_state,
        &device,
        &[light_space]
    ));
    let forward_rp = device
        .create_gpu_render_pass(&ForwardPass::composition_render_pass_desc(
            Format::RGBA8_UNORM,
            GeometryPass::DEPTH_FORMAT,
        ))
        .expect("forward render pass");
    let (forward, forward_state) = ForwardPass::create_with_render_pass(
        &device,
        cube_items,
        Format::RGBA8_UNORM,
        forward_rp,
        FORWARD_SHADER,
    )
    .expect("forward pass");
    let shadow_map = ShadowPass::shadow_map(&shadow_state).expect("shadow map");
    let shadow_view = device
        .create_texture_view(
            &shadow_map,
            &rhi::TextureViewDesc {
                texture: shadow_map.clone(),
                format: None,
                view_type: rhi::TextureViewType::D2,
                aspects: rhi::TextureAspectFlags::DEPTH,
                base_mip_level: 0,
                mip_level_count: 1,
                base_array_layer: 0,
                array_layer_count: 1,
            },
        )
        .expect("shadow view");
    ForwardPass::set_shadow_maps(&forward_state, vec![shadow_view]);
    {
        let state = cluster_state.lock().expect("cluster state");
        ForwardPass::set_cluster_buffers(
            &forward_state,
            state.lights_buffer.clone(),
            state.cluster_indices_buffer.clone(),
            config,
        );
    }
    ForwardPass::set_offscreen_targets(
        &forward_state,
        Some("scene_color".into()),
        Some("scene_depth".into()),
    );
    assert!(ForwardPass::update_uniforms(
        &forward_state,
        &device,
        view,
        projection,
        &[light_space],
        &[100.0],
        1,
        0,
        0.1,
        200.0,
        Vec3::new(0.1, 0.1, 0.1),
    ));
    assert!(ClusterPass::update_uniforms(
        &cluster_state,
        &device,
        view,
        projection,
        1,
        0.1,
        200.0,
        EXTENT,
        EXTENT,
    ));

    let mut graph = RenderGraph::new();
    graph.add_pass(RenderPassNode::new("geometry", Box::new(geometry)));
    graph.add_pass(RenderPassNode::new("water", Box::new(water_pass)));
    graph.add_pass(RenderPassNode::new("cluster", Box::new(cluster)));
    graph.add_pass(RenderPassNode::new("shadow", Box::new(shadow)));
    graph.add_pass(RenderPassNode::new("forward", Box::new(forward)));
    if let Some(node) = graph.get_pass_mut("water") {
        // The water pass's base declares it after forward; in this composition
        // forward composes over the sea instead (the main loop's arrangement).
        node.dependencies.retain(|d| d.pass_name != "forward");
    }
    graph.add_dependency(
        "water",
        "geometry",
        "scene_color",
        ResourceUsage::ColorAttachment,
    );
    graph.add_dependency(
        "water",
        "geometry",
        "scene_depth",
        ResourceUsage::DepthStencil,
    );
    graph.add_dependency(
        "forward",
        "water",
        "scene_color",
        ResourceUsage::ColorAttachment,
    );
    graph.add_dependency(
        "forward",
        "water",
        "scene_depth",
        ResourceUsage::DepthStencil,
    );

    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(EXTENT, EXTENT);
    context.presentation_extent = Extent2D::new(EXTENT, EXTENT);
    context.presentation_format = Some(Format::RGBA8_UNORM);
    let mut scene = Scene::new("main path");
    // The graph must be initialized before it can create the shared resources;
    // without it the map is empty and every pass reports its target missing.
    graph.initialize(&device, &context, &mut scene);
    let validation_before = rhi::validation_error_count();
    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait for the frame");
    if rhi::validation_layer_active() {
        assert_eq!(
            rhi::validation_error_count(),
            validation_before,
            "the joint frame raised validation errors"
        );
    }

    let counts = graph.recorded_counts();
    for name in ["geometry", "water", "forward"] {
        let recorded = counts
            .iter()
            .find(|(pass, _)| pass == name)
            .map(|(_, count)| *count)
            .unwrap_or(0);
        assert!(recorded > 0, "the {name} pass recorded nothing");
    }

    let target = graph
        .get_resource("scene_color")
        .and_then(|resource| resource.texture.clone())
        .expect("the composed colour");
    let bytes = device
        .download_texture(&target, 0, 0)
        .expect("read the composed colour back");
    let centre = pixel(&bytes, EXTENT / 2, EXTENT / 2);
    assert!(
        centre[0] > centre[1] && centre[0] > centre[2],
        "the forward cube did not land over the sea: centre {centre:?}"
    );
}

/// The shadow views the pass auto-wires from graph resources: the canonical
/// name and the per-cascade names are read in order, a duplicate is dropped,
/// and a non-depth resource stops the walk instead of becoming a shadow map.
#[test]
fn the_shadow_views_are_collected_from_the_graph_resources() {
    use rfs_client::render::graph::resource::GraphResource;
    use rfs_client::render::graph::types::ResourceUsage;
    use std::collections::HashMap;

    let _serial = gpu_guard();
    let device = open_device();
    let depth_view = |name: &str| {
        let texture = device
            .create_texture(
                8,
                8,
                1,
                Format::D32_SFLOAT,
                TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::SAMPLED,
                1,
            )
            .unwrap_or_else(|e| panic!("{name} texture: {e}"));
        device
            .create_texture_view(&texture, texture.create_default_view().desc())
            .unwrap_or_else(|e| panic!("{name} view: {e}"))
    };
    let cascade0 = depth_view("cascade 0");
    let cascade1 = depth_view("cascade 1");

    let mut resources = HashMap::new();
    let mut canonical = GraphResource::new_texture(
        "shadow_map".into(),
        8,
        8,
        Format::D32_SFLOAT,
        ResourceUsage::DepthStencil,
    );
    canonical.view = Some(cascade0.clone());
    resources.insert("shadow_map".to_string(), canonical);
    let mut second = GraphResource::new_texture(
        "shadow_map_1".into(),
        8,
        8,
        Format::D32_SFLOAT,
        ResourceUsage::DepthStencil,
    );
    second.view = Some(cascade1.clone());
    resources.insert("shadow_map_1".to_string(), second);
    // A colour resource under a cascade name must stop the walk.
    let mut colour = GraphResource::new_texture(
        "shadow_map_2".into(),
        8,
        8,
        Format::RGBA8_UNORM,
        ResourceUsage::Sampled,
    );
    colour.view = Some(cascade0.clone());
    resources.insert("shadow_map_2".to_string(), colour);

    let views = ForwardPass::collect_shadow_views_from_resources(&resources);
    assert_eq!(
        views,
        vec![cascade0, cascade1],
        "the depth views are taken in cascade order and the colour one is refused"
    );
}

/// The composition render pass is a load pass that leaves the colour readable.
#[test]
fn the_composition_render_pass_loads_and_leaves_the_colour_readable() {
    let desc =
        ForwardPass::composition_render_pass_desc(Format::RGBA8_UNORM, GeometryPass::DEPTH_FORMAT);
    assert_eq!(desc.attachments.len(), 2, "colour and depth");
    assert_eq!(
        desc.attachments[1].format,
        GeometryPass::DEPTH_FORMAT,
        "the depth attachment is the frame's own format"
    );
    let subpass = &desc.subpasses[0];
    assert_eq!(subpass.color_attachments.len(), 1, "one colour attachment");
    assert!(
        subpass.depth_stencil_attachment.is_some(),
        "the opaque depth is an attachment of this subpass"
    );
    assert_eq!(
        desc.attachments[0].load_op,
        rhi::LoadOp::Load,
        "the colour is composed over, not cleared"
    );
    assert_eq!(
        desc.attachments[1].load_op,
        rhi::LoadOp::Load,
        "the depth is the opaque picture's, not a fresh one"
    );
    assert_eq!(
        desc.attachments[0].final_layout,
        rhi::TextureLayout::ShaderReadOnlyOptimal,
        "the post chain samples the colour afterwards"
    );
}

/// The models follow every live entity, and a vanished one is skipped (the
/// model keeps its last value, no panic).
#[test]
fn the_item_models_follow_the_live_entities() {
    let _serial = gpu_guard();
    let device = open_device();
    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    let shared = Arc::new(mesh);
    let mut scene = Scene::new("movers");
    let mut ids = Vec::new();
    for position in [Vec3::new(1.0, 2.0, 3.0), Vec3::new(-4.0, 5.0, -6.0)] {
        let mut entity = Entity::new("mover");
        entity.add_component(Transform::with_position(position));
        entity.add_component(MeshComponent::new(shared.clone()));
        ids.push(scene.add_entity(entity));
    }
    let mut items: Vec<GeometryItem> = ids
        .iter()
        .map(|id| {
            let mut entry = item(&shared, Mat4::IDENTITY);
            entry.entity_id = Some(*id);
            entry
        })
        .collect();
    // An item that names no entity is not the scene's business: it keeps the
    // matrix the caller gave it.
    let orphan_position = Vec3::new(7.0, 7.0, 7.0);
    let mut orphan = item(&shared, Mat4::from_translation(orphan_position));
    orphan.entity_id = None;
    items.push(orphan);
    let (forward, state) = ForwardPass::create(&device, items, Format::RGBA8_UNORM, FORWARD_SHADER)
        .expect("forward pass");
    let _ = forward;

    assert_eq!(
        ForwardPass::update_models(&state, &scene),
        2,
        "every live entity with a transform is refreshed, and only those"
    );
    assert_eq!(
        state.lock().expect("state").items[2]
            .model
            .w_axis
            .truncate(),
        orphan_position,
        "an item with no entity was moved"
    );

    // A shadow map can be (re)supplied after the pass exists: the setter is
    // the production wiring point.
    let shadow = device
        .create_texture(
            8,
            8,
            1,
            Format::D32_SFLOAT,
            TextureUsage::DEPTH_STENCIL_ATTACHMENT | TextureUsage::SAMPLED,
            1,
        )
        .expect("shadow texture");
    let shadow_view = device
        .create_texture_view(&shadow, shadow.create_default_view().desc())
        .expect("shadow view");
    ForwardPass::set_shadow_maps(&state, vec![shadow_view.clone()]);
    assert_eq!(
        state.lock().expect("state").shadow_views,
        vec![shadow_view],
        "the shadow map set after creation did not reach the pass"
    );
    {
        let state = state.lock().expect("state");
        assert_eq!(
            state.items[1].model.w_axis.truncate(),
            Vec3::new(-4.0, 5.0, -6.0),
            "the second item did not follow its entity"
        );
    }

    scene.remove_entity(ids[0]);
    assert_eq!(
        ForwardPass::update_models(&state, &scene),
        1,
        "a vanished entity has no transform to read"
    );
}
