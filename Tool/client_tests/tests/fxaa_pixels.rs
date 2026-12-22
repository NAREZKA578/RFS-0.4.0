//! Does the FXAA pass actually smooth an edge, and only an edge?
//!
//! A pass can be registered, record commands and still filter nothing; the
//! only proof is pixels. The input is a hard vertical edge between black and
//! white. After the pass:
//!
//! * pixels far from the edge keep their exact value (no global blur);
//! * the two pixels adjacent to the edge are blended (the staircase is what
//!   the pass exists to remove);
//! * the blend never overshoots the local range (no halo brighter than white).

use std::sync::Arc;

use rfs_client::render::graph::node::RenderPassNode;
use rfs_client::render::graph::resource::GraphResource;
use rfs_client::render::graph::types::ResourceUsage;
use rfs_client::render::graph::RenderGraph;
use rfs_client::render::passes::FxaaPass;
use rfs_client::render::scene::Scene;
use rfs_client::render::RenderContext;
use rhi::core::device::DeviceDesc;
use rhi::types::{Extent2D, Features};
use rhi::{Format, RhiConfig, TextureUsage};

const EXTENT: u32 = 64;
/// The edge sits between x = EDGE - 1 and x = EDGE.
const EDGE: u32 = 32;
const FXAA_SHADER: &[u8] = include_bytes!("../../../assets/shaders/fxaa.spv");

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

/// The hard edge: black left of EDGE, white from EDGE on, opaque.
fn edge_pattern() -> Vec<u8> {
    let mut data = Vec::with_capacity((EXTENT * EXTENT * 4) as usize);
    for _y in 0..EXTENT {
        for x in 0..EXTENT {
            let value = if x < EDGE { 0 } else { 255 };
            data.extend_from_slice(&[value, value, value, 255]);
        }
    }
    data
}

fn pixel(bytes: &[u8], x: u32, y: u32) -> u8 {
    bytes[((y * EXTENT + x) * 4) as usize]
}

#[test]
fn the_pass_smooths_the_edge_and_leaves_flat_areas_alone() {
    let device = open_device();

    let source = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("source texture");
    device
        .upload_texture(&source, &edge_pattern())
        .expect("upload the edge pattern");
    let source_view = device
        .create_texture_view(&source, source.create_default_view().desc())
        .expect("source view");

    let target = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT
                | TextureUsage::SAMPLED
                | TextureUsage::TRANSFER_SRC
                | TextureUsage::TRANSFER_DST,
            1,
        )
        .expect("target texture");
    // Pre-fill with magenta: after the pass, magenta means nothing was drawn,
    // black means the draw ran but sampled black, anything else is real output.
    let magenta = [255u8, 0, 255, 255].repeat((EXTENT * EXTENT) as usize);
    device
        .upload_texture(&target, &magenta)
        .expect("upload the target marker");
    let target_view = device
        .create_texture_view(&target, target.create_default_view().desc())
        .expect("target view");

    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(EXTENT, EXTENT);
    context.presentation_extent = Extent2D::new(EXTENT, EXTENT);
    context.presentation_format = Some(Format::RGBA8_UNORM);

    let (fxaa, _state) =
        FxaaPass::create(&device, Format::RGBA8_UNORM, FXAA_SHADER).expect("fxaa pass");
    let mut graph = RenderGraph::new();
    graph.add_pass(RenderPassNode::new("fxaa", Box::new(fxaa)));
    let mut scene = Scene::new("fxaa pixels");
    graph.initialize(&device, &context, &mut scene);

    // Put the known images where the pass looks for them. The graph created
    // catalog defaults during initialize; replacing them here (before the
    // first execute) is what the graph's demand-driven creation allows: it
    // never replaces a resource that already has a texture.
    // The pass prefers `postprocess_bloom` when present, and the graph always
    // creates that catalog entry, so the known image goes there.
    let mut source_resource = GraphResource::new_texture(
        "postprocess_bloom".into(),
        EXTENT,
        EXTENT,
        Format::RGBA8_UNORM,
        ResourceUsage::Sampled,
    );
    source_resource.texture = Some(source.clone());
    source_resource.view = Some(source_view);
    graph.add_resource("postprocess_bloom", source_resource);
    let mut target_resource = GraphResource::new_texture(
        "final".into(),
        EXTENT,
        EXTENT,
        Format::RGBA8_UNORM,
        ResourceUsage::RenderTarget,
    );
    target_resource.texture = Some(target.clone());
    target_resource.view = Some(target_view);
    graph.add_resource("final", target_resource);

    let validation_active = rhi::validation_layer_active();
    let validation_before = rhi::validation_error_count();
    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait idle");
    if validation_active {
        assert_eq!(
            rhi::validation_error_count(),
            validation_before,
            "the fxaa pass raised Vulkan validation errors"
        );
    }

    let bytes = device
        .download_texture(&target, 0, 0)
        .expect("download the fxaa target");

    // Flat areas are bit-identical: no global blur.
    assert_eq!(pixel(&bytes, 5, 32), 0, "a flat black area was touched");
    assert_eq!(pixel(&bytes, 50, 32), 255, "a flat white area was touched");
    // One texel away from the edge, the contrast is already zero.
    assert_eq!(pixel(&bytes, EDGE - 2, 32), 0, "the blur reaches too far");

    // The edge itself is blended: 0.25 on the black side, 0.75 on the white.
    let black_side = pixel(&bytes, EDGE - 1, 32);
    let white_side = pixel(&bytes, EDGE, 32);
    println!("edge blend: black side {black_side}, white side {white_side}");
    assert!(
        (40..=90).contains(&black_side),
        "the black side of the edge was not blended: {black_side}"
    );
    assert!(
        (165..=215).contains(&white_side),
        "the white side of the edge was not blended: {white_side}"
    );
    // No halo: the blend stays strictly inside the two source values.
    assert!(black_side < white_side);
    assert!(black_side > 0 && white_side < 255);
}
