//! Regression for BUGS #262: the frame's depth target must be GPU-backed when
//! a device is available.
//!
//! The depth used to live on `RenderContext` and was created every frame even
//! though no pass read it. The live depth is now the shared `DepthTarget` that
//! the forward pass writes and the water/transparent passes read, so this
//! checks the object that is actually used.

use std::sync::Arc;

use rfs_client::render::passes::depth_target::DepthTarget;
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

/// Bug #262: depth resources must be GPU-backed, not CPU-only stand-ins. A
/// CPU-only depth view looks valid but cannot be bound to any render
/// pass/framebuffer.
#[test]
fn depth_resources_are_gpu_backed() {
    let device = open_device();
    let target = DepthTarget::new();
    let (width, height) = (320u32, 180u32);

    let validation_active = rhi::validation_layer_active();
    let validation_before = rhi::validation_error_count();

    let view = target
        .view(&device, width, height)
        .expect("the shared depth target must produce a view");
    let texture = target
        .texture()
        .expect("the shared depth target must keep its texture");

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

    assert!(
        texture.has_gpu_backing(),
        "DepthTarget's depth texture must have GPU backing (bug #262)"
    );
    assert!(
        view.has_gpu_backing(),
        "DepthTarget's depth view must have GPU backing (bug #262)"
    );
    assert_eq!(texture.width(), width);
    assert_eq!(texture.height(), height);
    assert!(
        target.generation() > 0,
        "creating the depth must move the generation the framebuffer caches key on"
    );
}
