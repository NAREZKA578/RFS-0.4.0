//! Does the bloom pass actually spread brightness, and only brightness?
//!
//! The pass can be registered, record two render passes and still composite
//! nothing; the only proof is pixels. A bright square is put on black, the
//! separable horizontal+vertical chain runs, and the output is read back:
//!
//! * the square itself stays bright;
//! * pixels just outside it are lit (the blur reached them);
//! * a far corner stays exactly black (the blur did not smear the frame);
//! * with the composite intensity at zero the outside pixels are black again,
//!   which is what proves the spread came from the bloom and not the source.

use std::sync::Arc;

use rfs_client::render::graph::node::RenderPassNode;
use rfs_client::render::graph::resource::GraphResource;
use rfs_client::render::graph::types::ResourceUsage;
use rfs_client::render::graph::RenderGraph;
use rfs_client::render::passes::PostProcessBloomPass;
use rfs_client::render::scene::Scene;
use rfs_client::render::RenderContext;
use rhi::core::device::DeviceDesc;
use rhi::types::{Extent2D, Features};
use rhi::{Format, RhiConfig, TextureUsage};

const EXTENT: u32 = 128;
/// The bright square: SOLID texels from SQUARE_MIN to SQUARE_MAX on both axes.
const SQUARE_MIN: u32 = 52;
const SQUARE_MAX: u32 = 76;
const BLOOM_SHADER: &[u8] = include_bytes!("../../../assets/shaders/bloom.spv");

fn open_device() -> Arc<rhi::Device> {
    let backend = rhi::backend::create_backend(&RhiConfig::default()).expect("backend");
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

/// A white square on black, opaque.
fn square_pattern() -> Vec<u8> {
    let mut data = Vec::with_capacity((EXTENT * EXTENT * 4) as usize);
    for y in 0..EXTENT {
        for x in 0..EXTENT {
            let inside =
                (SQUARE_MIN..SQUARE_MAX).contains(&x) && (SQUARE_MIN..SQUARE_MAX).contains(&y);
            let value = if inside { 255 } else { 0 };
            data.extend_from_slice(&[value, value, value, 255]);
        }
    }
    data
}

fn red(bytes: &[u8], x: u32, y: u32) -> u8 {
    bytes[((y * EXTENT + x) * 4) as usize]
}

#[test]
fn the_bloom_chain_spreads_the_square_but_not_the_frame() {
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
        .upload_texture(&source, &square_pattern())
        .expect("upload the square");
    let source_view = device
        .create_texture_view(&source, source.create_default_view().desc())
        .expect("source view");

    let output = device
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
        .expect("output texture");
    let output_view = device
        .create_texture_view(&output, output.create_default_view().desc())
        .expect("output view");

    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(EXTENT, EXTENT);
    context.presentation_extent = Extent2D::new(EXTENT, EXTENT);
    context.presentation_format = Some(Format::RGBA8_UNORM);

    let (bloom, state) = PostProcessBloomPass::create(&device, Format::RGBA8_UNORM, BLOOM_SHADER)
        .expect("bloom pass");
    let mut graph = RenderGraph::new();
    graph.add_pass(RenderPassNode::new("postprocess_bloom", Box::new(bloom)));
    let mut scene = Scene::new("bloom pixels");
    graph.initialize(&device, &context, &mut scene);

    // Put the known images where the pass looks for them. The graph created
    // catalog defaults during initialize; replacing them here (before the
    // first execute) is what its demand-driven creation allows.
    let mut source_resource = GraphResource::new_texture(
        "scene_color".into(),
        EXTENT,
        EXTENT,
        Format::RGBA8_UNORM,
        ResourceUsage::Sampled,
    );
    source_resource.texture = Some(source.clone());
    source_resource.view = Some(source_view);
    graph.add_resource("scene_color", source_resource);
    let mut output_resource = GraphResource::new_texture(
        "postprocess_bloom".into(),
        EXTENT,
        EXTENT,
        Format::RGBA8_UNORM,
        ResourceUsage::ColorAttachment | ResourceUsage::Sampled,
    );
    output_resource.texture = Some(output.clone());
    output_resource.view = Some(output_view);
    graph.add_resource("postprocess_bloom", output_resource);
    {
        let mut state = state.lock().expect("the bloom state lock");
        // initialize() saw the catalog view; the replacement above must win.
        state.output_dirty = true;
        // The default 0.15 leaves the outer blur taps below one 8-bit step;
        // the pixel proof wants the effect, not its default strength.
        state.config.intensity = 1.0;
    }

    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait idle");

    let bytes = device
        .download_texture(&output, 0, 0)
        .expect("download the bloom output");

    let centre = red(
        &bytes,
        (SQUARE_MIN + SQUARE_MAX) / 2,
        (SQUARE_MAX + SQUARE_MIN) / 2,
    );
    // Two texels outside the square: within the 9-tap reach of the blur.
    let near = red(&bytes, SQUARE_MIN - 2, (SQUARE_MIN + SQUARE_MAX) / 2);
    let far = red(&bytes, 4, 4);
    let lit_outside: u64 = (0..EXTENT)
        .flat_map(|y| (0..EXTENT).map(move |x| (x, y)))
        .filter(|(x, y)| {
            !((SQUARE_MIN..SQUARE_MAX).contains(x) && (SQUARE_MIN..SQUARE_MAX).contains(y))
        })
        .map(|(x, y)| u64::from(red(&bytes, x, y)))
        .sum();
    println!("bloom probe: centre={centre} near={near} far={far} lit_outside={lit_outside}");
    assert!(centre > 200, "the square itself must stay bright: {centre}");
    assert!(
        near > 0,
        "the blur did not reach a texel next to the square: {near}"
    );
    assert!(
        lit_outside > 0,
        "nothing outside the square was lit: the bloom contributed nothing"
    );
    assert_eq!(far, 0, "the blur smeared across the whole frame: {far}");

    // Negative control: with no composite intensity the spread disappears,
    // so the lit neighbours above came from the bloom, not from the source.
    state.lock().expect("the bloom state lock").config.intensity = 0.0;
    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait idle");
    let bytes = device
        .download_texture(&output, 0, 0)
        .expect("download the bloom output");
    let near_without_bloom = red(&bytes, SQUARE_MIN - 2, (SQUARE_MIN + SQUARE_MAX) / 2);
    assert_eq!(
        near_without_bloom, 0,
        "a texel outside the square is lit with intensity 0: the probe does not isolate bloom"
    );
}
