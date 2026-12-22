//! Does the postprocess FXAA effect actually filter?
//!
//! The effect is the manager-level form of the FXAA graph pass: it records into
//! an encoder and writes a caller-supplied output view. It used to be an
//! honest shell that refused to apply; this runs it for real and reads the
//! result back. Only FXAA is enabled: the other effects are unbuilt and would
//! refuse initialization (which is why the manager now initializes only what
//! is enabled).

use std::sync::Arc;

use rfs_client::render::core::RenderContext;
use rfs_client::render::postprocess::PostProcessManager;
use rfs_client::render::scene::Scene;
use rhi::command::buffer::{CommandBuffer, CommandBufferDesc};
use rhi::command::encoder::CommandEncoder;
use rhi::command::pool::{CommandPool, CommandPoolDesc};
use rhi::core::device::DeviceDesc;
use rhi::types::{Extent2D, Features, Format, TextureUsage};
use rhi::RhiConfig;

const EXTENT: u32 = 64;
const EDGE: u32 = 32;

/// One GPU test at a time. The validation error count is process-wide, so
/// tests running in parallel would read each other's errors (and each creates
/// its own device). Serialising is what makes a "no new errors" assertion
/// mean the test's own work.
static GPU: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn gpu_guard() -> std::sync::MutexGuard<'static, ()> {
    GPU.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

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
fn the_fxaa_effect_softens_an_edge() {
    let _serial = gpu_guard();
    let device = open_device();
    let validation_before = rhi::validation_error_count();

    let input = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("input texture");
    device
        .upload_texture(&input, &edge_pattern())
        .expect("upload the edge pattern");
    let input_view = device
        .create_texture_view(&input, input.create_default_view().desc())
        .expect("input view");

    let output = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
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

    let mut manager = PostProcessManager::new(device.clone());
    // Only FXAA: the other effects are unbuilt and would refuse.
    manager.bloom_mut().set_enabled(false);
    manager.motion_blur_mut().set_enabled(false);
    manager.depth_of_field_mut().set_enabled(false);
    manager.hdr_mut().set_enabled(false);
    manager
        .initialize(&context, Format::RGBA8_UNORM)
        .expect("the FXAA effect must initialize");

    let mut buffer = CommandBuffer::new(
        CommandPool::new(CommandPoolDesc::default()),
        CommandBufferDesc::default(),
    );
    buffer.begin().expect("begin");
    let mut encoder = CommandEncoder::new(buffer);
    let scene = Scene::new("fxaa effect");
    manager
        .apply(
            &mut encoder,
            &context,
            &scene,
            &input_view,
            None,
            &output_view,
        )
        .expect("the FXAA effect must record");
    let finished = encoder.finish().expect("finish");
    device.submit_recorded(finished.commands()).expect("submit");
    device.wait_idle().expect("wait idle");

    if rhi::validation_layer_active() {
        assert_eq!(
            rhi::validation_error_count(),
            validation_before,
            "the effect raised validation errors"
        );
    }

    let bytes = device
        .download_texture(&output, 0, 0)
        .expect("download the fxaa output");

    // Flat areas untouched, the edge blended: the same contract as the graph
    // pass's pixel test.
    assert_eq!(pixel(&bytes, 5, 32), 0, "a flat black area was touched");
    assert_eq!(pixel(&bytes, 50, 32), 255, "a flat white area was touched");
    let black_side = pixel(&bytes, EDGE - 1, 32);
    let white_side = pixel(&bytes, EDGE, 32);
    println!("effect edge blend: black side {black_side}, white side {white_side}");
    assert!(
        (40..=90).contains(&black_side),
        "the black side of the edge was not blended: {black_side}"
    );
    assert!(
        (165..=215).contains(&white_side),
        "the white side of the edge was not blended: {white_side}"
    );
}

/// The HDR effect in the same manager: a horizontal gradient in, a
/// monotonic tone-mapped ramp out.
#[test]
fn the_hdr_effect_tonemaps_monotonically() {
    let _serial = gpu_guard();
    let device = open_device();
    let validation_before = rhi::validation_error_count();

    let mut gradient = Vec::with_capacity((EXTENT * EXTENT * 4) as usize);
    for _y in 0..EXTENT {
        for x in 0..EXTENT {
            let value = (x * 255 / (EXTENT - 1)) as u8;
            gradient.extend_from_slice(&[value, value, value, 255]);
        }
    }
    let input = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("input texture");
    device
        .upload_texture(&input, &gradient)
        .expect("upload the gradient");
    let input_view = device
        .create_texture_view(&input, input.create_default_view().desc())
        .expect("input view");
    let output = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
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

    let mut manager = PostProcessManager::new(device.clone());
    manager.bloom_mut().set_enabled(false);
    manager.motion_blur_mut().set_enabled(false);
    manager.depth_of_field_mut().set_enabled(false);
    manager.fxaa_mut().set_enabled(false);
    // HDR keeps its default enabled state.
    manager
        .initialize(&context, Format::RGBA8_UNORM)
        .expect("the HDR effect must initialize");

    let mut buffer = CommandBuffer::new(
        CommandPool::new(CommandPoolDesc::default()),
        CommandBufferDesc::default(),
    );
    buffer.begin().expect("begin");
    let mut encoder = CommandEncoder::new(buffer);
    let scene = Scene::new("hdr effect");
    manager
        .apply(
            &mut encoder,
            &context,
            &scene,
            &input_view,
            None,
            &output_view,
        )
        .expect("the HDR effect must record");
    let finished = encoder.finish().expect("finish");
    device.submit_recorded(finished.commands()).expect("submit");
    device.wait_idle().expect("wait idle");

    if rhi::validation_layer_active() {
        assert_eq!(
            rhi::validation_error_count(),
            validation_before,
            "the effect raised validation errors"
        );
    }

    let bytes = device
        .download_texture(&output, 0, 0)
        .expect("download the hdr output");
    let at = |x: u32| pixel(&bytes, x, 32);
    println!(
        "hdr ramp: 0={} 8={} 16={} 32={} 48={} 63={}",
        at(0),
        at(8),
        at(16),
        at(32),
        at(48),
        at(63)
    );
    assert_eq!(at(0), 0, "black must stay black");
    assert!(at(8) < at(16), "the curve must be monotonic");
    assert!(at(16) < at(32), "the curve must be monotonic");
    assert!(at(32) < at(48), "the curve must be monotonic");
    assert!(at(48) < at(63), "the curve must be monotonic");
    // The curve is not the identity: a mid grey is remapped.
    assert_ne!(at(32), 128, "an ACES tone map must change a mid grey");
}

/// The bloom effect: a bright square bleeds into its dark neighbourhood, and
/// far-away black stays black.
#[test]
fn the_bloom_effect_spreads_brightness_only_near_it() {
    let _serial = gpu_guard();
    let device = open_device();
    let validation_before = rhi::validation_error_count();

    // Black with a white square in the middle.
    let mut pattern = Vec::with_capacity((EXTENT * EXTENT * 4) as usize);
    for y in 0..EXTENT {
        for x in 0..EXTENT {
            let inside = (28..36).contains(&x) && (28..36).contains(&y);
            let value = if inside { 255 } else { 0 };
            pattern.extend_from_slice(&[value, value, value, 255]);
        }
    }
    let input = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("input texture");
    device
        .upload_texture(&input, &pattern)
        .expect("upload the bright square");
    let input_view = device
        .create_texture_view(&input, input.create_default_view().desc())
        .expect("input view");
    let output = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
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

    let mut manager = PostProcessManager::new(device.clone());
    manager.motion_blur_mut().set_enabled(false);
    manager.depth_of_field_mut().set_enabled(false);
    manager.fxaa_mut().set_enabled(false);
    manager.hdr_mut().set_enabled(false);
    // Bloom keeps its default enabled state.
    manager
        .initialize(&context, Format::RGBA8_UNORM)
        .expect("the bloom effect must initialize");

    let mut buffer = CommandBuffer::new(
        CommandPool::new(CommandPoolDesc::default()),
        CommandBufferDesc::default(),
    );
    buffer.begin().expect("begin");
    let mut encoder = CommandEncoder::new(buffer);
    let scene = Scene::new("bloom effect");
    manager
        .apply(
            &mut encoder,
            &context,
            &scene,
            &input_view,
            None,
            &output_view,
        )
        .expect("the bloom effect must record");
    let finished = encoder.finish().expect("finish");
    device.submit_recorded(finished.commands()).expect("submit");
    device.wait_idle().expect("wait idle");

    if rhi::validation_layer_active() {
        assert_eq!(
            rhi::validation_error_count(),
            validation_before,
            "the effect raised validation errors"
        );
    }

    let bytes = device
        .download_texture(&output, 0, 0)
        .expect("download the bloom output");
    let at = |x: u32| pixel(&bytes, x, 32);
    println!(
        "bloom probe: far={} near={} inside={}",
        at(5),
        at(26),
        at(32)
    );
    assert_eq!(at(5), 0, "black far from the square must stay black");
    assert!(
        at(26) > 0,
        "the bright square must bleed into its neighbourhood: {}",
        at(26)
    );
    assert_eq!(at(32), 255, "the square's own pixels stay bright");
}

/// The DoF effect: the same hard edge, once at a depth far from the focal
/// plane (it must blur) and once on it (it must stay sharp).
#[test]
fn the_dof_effect_blurs_only_out_of_focus_pixels() {
    let _serial = gpu_guard();
    let device = open_device();

    let run = |depth_value: f32| -> Vec<u8> {
        let input = device
            .create_texture(
                EXTENT,
                EXTENT,
                1,
                Format::RGBA8_UNORM,
                TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
                1,
            )
            .expect("input texture");
        device
            .upload_texture(&input, &edge_pattern())
            .expect("upload the edge pattern");
        let input_view = device
            .create_texture_view(&input, input.create_default_view().desc())
            .expect("input view");

        // Constant depth: every pixel is at the same distance.
        let depth = device
            .create_texture(
                EXTENT,
                EXTENT,
                1,
                Format::D32_SFLOAT,
                TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
                1,
            )
            .expect("depth texture");
        let depth_data: Vec<u8> = (0..EXTENT * EXTENT)
            .flat_map(|_| depth_value.to_le_bytes())
            .collect();
        device
            .upload_texture(&depth, &depth_data)
            .expect("upload depth");
        let depth_view = device
            .create_texture_view(&depth, depth.create_default_view().desc())
            .expect("depth view");

        let output = device
            .create_texture(
                EXTENT,
                EXTENT,
                1,
                Format::RGBA8_UNORM,
                TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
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

        let mut manager = PostProcessManager::new(device.clone());
        manager.bloom_mut().set_enabled(false);
        manager.motion_blur_mut().set_enabled(false);
        manager.fxaa_mut().set_enabled(false);
        manager.hdr_mut().set_enabled(false);
        manager.depth_of_field_mut().set_enabled(true);
        manager
            .initialize(&context, Format::RGBA8_UNORM)
            .expect("the DoF effect must initialize");

        let mut buffer = CommandBuffer::new(
            CommandPool::new(CommandPoolDesc::default()),
            CommandBufferDesc::default(),
        );
        buffer.begin().expect("begin");
        let mut encoder = CommandEncoder::new(buffer);
        let scene = Scene::new("dof effect");
        manager
            .apply(
                &mut encoder,
                &context,
                &scene,
                &input_view,
                Some(&depth_view),
                &output_view,
            )
            .expect("the DoF effect must record");
        let finished = encoder.finish().expect("finish");
        device.submit_recorded(finished.commands()).expect("submit");
        device.wait_idle().expect("wait idle");
        device
            .download_texture(&output, 0, 0)
            .expect("download the dof output")
    };

    // Depth 0.5 with the default planes (0.1/1000) is a fraction of a metre
    // from the camera: far outside the 5 m focal plane and its 1 m range.
    let blurred = run(0.5);
    assert_eq!(pixel(&blurred, 5, 32), 0, "a flat black area was touched");
    assert_eq!(
        pixel(&blurred, 50, 32),
        255,
        "a flat white area was touched"
    );
    let black_side = pixel(&blurred, EDGE - 1, 32);
    let white_side = pixel(&blurred, EDGE, 32);
    println!("dof edge blend: black side {black_side}, white side {white_side}");
    assert!(
        black_side > 20,
        "the out-of-focus edge must blur: {black_side}"
    );
    assert!(
        white_side < 235,
        "the out-of-focus edge must blur: {white_side}"
    );

    // The same depth that makes the plane focal (~0.98 normalised) keeps the
    // edge exactly where it was.
    let sharp = run(0.98);
    assert_eq!(
        pixel(&sharp, EDGE - 1, 32),
        0,
        "an in-focus edge was blurred"
    );
    assert_eq!(pixel(&sharp, EDGE, 32), 255, "an in-focus edge was blurred");
}

/// The motion blur effect: zero velocity is exactly the identity, and a camera
/// pan between the two matrices smears the edge while flat areas stay put.
#[test]
fn the_motion_blur_effect_uses_the_camera_delta() {
    let _serial = gpu_guard();
    let device = open_device();

    let run = |current: glam::Mat4, previous: glam::Mat4| -> Vec<u8> {
        let input = device
            .create_texture(
                EXTENT,
                EXTENT,
                1,
                Format::RGBA8_UNORM,
                TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
                1,
            )
            .expect("input texture");
        device
            .upload_texture(&input, &edge_pattern())
            .expect("upload the edge pattern");
        let input_view = device
            .create_texture_view(&input, input.create_default_view().desc())
            .expect("input view");
        let depth = device
            .create_texture(
                EXTENT,
                EXTENT,
                1,
                Format::D32_SFLOAT,
                TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST | TextureUsage::TRANSFER_SRC,
                1,
            )
            .expect("depth texture");
        let depth_data: Vec<u8> = (0..EXTENT * EXTENT)
            .flat_map(|_| 0.5f32.to_le_bytes())
            .collect();
        device
            .upload_texture(&depth, &depth_data)
            .expect("upload depth");
        let depth_view = device
            .create_texture_view(&depth, depth.create_default_view().desc())
            .expect("depth view");
        let output = device
            .create_texture(
                EXTENT,
                EXTENT,
                1,
                Format::RGBA8_UNORM,
                TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_SRC,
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

        let mut manager = PostProcessManager::new(device.clone());
        manager.bloom_mut().set_enabled(false);
        manager.depth_of_field_mut().set_enabled(false);
        manager.fxaa_mut().set_enabled(false);
        manager.hdr_mut().set_enabled(false);
        manager.motion_blur_mut().set_enabled(true);
        manager.motion_blur_mut().set_camera(current, previous);
        manager
            .initialize(&context, Format::RGBA8_UNORM)
            .expect("the motion blur effect must initialize");

        let mut buffer = CommandBuffer::new(
            CommandPool::new(CommandPoolDesc::default()),
            CommandBufferDesc::default(),
        );
        buffer.begin().expect("begin");
        let mut encoder = CommandEncoder::new(buffer);
        let scene = Scene::new("motion blur effect");
        manager
            .apply(
                &mut encoder,
                &context,
                &scene,
                &input_view,
                Some(&depth_view),
                &output_view,
            )
            .expect("the motion blur effect must record");
        let finished = encoder.finish().expect("finish");
        device.submit_recorded(finished.commands()).expect("submit");
        device.wait_idle().expect("wait idle");
        device
            .download_texture(&output, 0, 0)
            .expect("download the motion blur output")
    };

    let view = glam::Mat4::look_at_rh(
        glam::Vec3::new(0.0, 0.0, 3.0),
        glam::Vec3::ZERO,
        glam::Vec3::Y,
    );
    let projection = glam::Mat4::perspective_rh(std::f32::consts::FRAC_PI_4, 1.0, 0.1, 100.0);
    let current = projection * view;
    let panned = projection
        * glam::Mat4::look_at_rh(
            glam::Vec3::new(0.6, 0.0, 3.0),
            glam::Vec3::ZERO,
            glam::Vec3::Y,
        );

    // The same matrices twice: the velocity is exactly zero, so the picture
    // must be the input unchanged.
    let still = run(current, current);
    assert_eq!(
        pixel(&still, EDGE - 1, 32),
        0,
        "zero velocity changed a pixel"
    );
    assert_eq!(
        pixel(&still, EDGE, 32),
        255,
        "zero velocity changed a pixel"
    );

    // A pan between the frames: the edge smears, the flat fields do not.
    let smeared = run(current, panned);
    println!(
        "motion blur: edge_b {} -> {}, edge_w {} -> {}",
        pixel(&still, EDGE - 1, 32),
        pixel(&smeared, EDGE - 1, 32),
        pixel(&still, EDGE, 32),
        pixel(&smeared, EDGE, 32)
    );
    assert_eq!(pixel(&smeared, 5, 32), 0, "a flat black area was touched");
    assert_eq!(
        pixel(&smeared, 50, 32),
        255,
        "a flat white area was touched"
    );
    assert!(
        pixel(&smeared, EDGE - 1, 32) != pixel(&still, EDGE - 1, 32)
            || pixel(&smeared, EDGE, 32) != pixel(&still, EDGE, 32),
        "the camera pan produced no blur at the edge"
    );
}
