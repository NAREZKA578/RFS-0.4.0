//! Regression for BUGS #262: `RenderContext::create_depth_texture` must produce
//! GPU-backed depth texture and view when a device is available.

use std::sync::Arc;

use rfs_client::render::RenderContext;
use rhi::core::device::DeviceDesc;
use rhi::types::Features;
use rhi::RhiConfig;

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

/// Bug #262: depth resources created by RenderContext must be GPU-backed, not
/// CPU-only stand-ins. A CPU-only depth view looks valid but cannot be bound to
/// any render pass/framebuffer.
#[test]
fn render_context_depth_resources_are_gpu_backed() {
    let device = open_device();
    let mut context = RenderContext::headless(device);

    assert!(
        context.depth_texture.is_none(),
        "headless context starts without depth resources"
    );
    assert!(context.depth_view.is_none());

    let validation_active = rhi::validation_layer_active();
    let validation_before = rhi::validation_error_count();

    context.begin_frame(std::time::Duration::from_millis(16));

    let validation_after = rhi::validation_error_count();
    if validation_active {
        assert_eq!(
            validation_after,
            validation_before,
            "depth texture/view creation reported {} Vulkan validation error(s)",
            validation_after - validation_before
        );
    } else {
        eprintln!(
            "skip validation assert: VK_LAYER_KHRONOS_validation not active (before={validation_before}, after={validation_after})"
        );
    }

    let depth_texture = context
        .depth_texture
        .as_ref()
        .expect("begin_frame must create depth texture");
    let depth_view = context
        .depth_view
        .as_ref()
        .expect("begin_frame must create depth view");

    assert!(
        depth_texture.has_gpu_backing(),
        "RenderContext depth texture must have GPU backing (bug #262)"
    );
    assert!(
        depth_view.has_gpu_backing(),
        "RenderContext depth view must have GPU backing (bug #262)"
    );

    // Sanity: dimensions match context resolution.
    assert_eq!(depth_texture.width(), context.resolution.width);
    assert_eq!(depth_texture.height(), context.resolution.height);
}
