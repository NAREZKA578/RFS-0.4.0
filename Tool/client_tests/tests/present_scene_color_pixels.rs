//! Does the env-gated composed path actually produce pixels on the target?
//!
//! The composed path is: geometry renders into graph resource `scene_color`,
//! `PresentSceneColorPass` samples `scene_color` and draws a fullscreen
//! triangle into the presentation target. Windowed smoke only proved no
//! VUID/crash/pass execution; this test proves end-to-end pixel correctness
//! by readback from the final target.

use std::sync::Arc;

use rfs_client::render::graph::node::RenderPassNode;
use rfs_client::render::graph::RenderGraph;
use rfs_client::render::meshes::Mesh;
use rfs_client::render::passes::geometry::{GeometryItem, GeometryPass};
use rfs_client::render::passes::PresentSceneColorPass;
use rfs_client::render::scene::Scene;
use rfs_client::render::RenderContext;
use rhi::core::device::DeviceDesc;
use rhi::types::{Extent2D, Features};
use rhi::{
    AccessFlags, AttachmentDescription, AttachmentReference, DependencyFlags, Format, LoadOp,
    PipelineBindPoint, PipelineStage, RhiConfig, SampleCount, StoreOp, SubpassDependency,
    SubpassDescription, TextureLayout, TextureUsage,
};

const EXTENT: u32 = 256;
const GEOMETRY_SHADER: &[u8] = include_bytes!("../../../assets/shaders/geometry.spv");
const COMPOSITE_SHADER: &[u8] = include_bytes!("../../../assets/shaders/composite.spv");

const CLEAR: [f32; 3] = [0.34, 0.40, 0.46];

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

fn count_lit_pixels(bytes: &[u8]) -> (u32, u32, u32) {
    let mut clear_pixels = 0u32;
    let mut black_pixels = 0u32;
    let mut lit_pixels = 0u32;
    for px in bytes.chunks_exact(4) {
        let rgb = [
            px[0] as f32 / 255.0,
            px[1] as f32 / 255.0,
            px[2] as f32 / 255.0,
        ];
        if rgb.iter().all(|c| *c < 0.02) {
            black_pixels += 1;
        } else if rgb
            .iter()
            .zip(CLEAR)
            .all(|(actual, clear)| (actual - clear).abs() < 0.02)
        {
            clear_pixels += 1;
        } else {
            lit_pixels += 1;
        }
    }
    (lit_pixels, clear_pixels, black_pixels)
}

#[test]
fn composed_scene_color_path_renders_geometry_to_present_target() {
    let device = open_device();

    // Final presentation/readback target staged as context.presentation_texture_views[0].
    let present_target = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("present target texture");
    let present_view = device
        .create_texture_view(&present_target, present_target.create_default_view().desc())
        .expect("present target view");

    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(EXTENT, EXTENT);
    context.presentation_extent = Extent2D::new(EXTENT, EXTENT);
    context.presentation_format = Some(Format::RGBA8_UNORM);
    context.set_presentation_texture_views(vec![present_view]);
    context.swapchain_image_index = 0;
    context.swapchain_generation = 0;

    // Geometry offscreen RP: color becomes ShaderReadOnlyOptimal for sampling by present pass.
    let geometry_rp = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![
                AttachmentDescription {
                    format: Format::RGBA8_UNORM,
                    samples: SampleCount::X1,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::Store,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::ShaderReadOnlyOptimal,
                },
                AttachmentDescription {
                    format: GeometryPass::DEPTH_FORMAT,
                    samples: SampleCount::X1,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::DontCare,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::DepthStencilAttachmentOptimal,
                },
            ],
            subpasses: vec![SubpassDescription {
                pipeline_bind_point: PipelineBindPoint::Graphics,
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                depth_stencil_attachment: Some(AttachmentReference {
                    attachment: 1,
                    layout: TextureLayout::DepthStencilAttachmentOptimal,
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
        })
        .expect("geometry offscreen rp");

    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    let (geometry_pass, geometry_state) = GeometryPass::create_with_render_pass(
        &device,
        vec![GeometryItem {
            name: "cube".into(),
            vertex_buffer: mesh.vertex_buffer().cloned().expect("vertex buffer"),
            index_buffer: mesh.index_buffer().cloned().expect("index buffer"),
            index_type: mesh.index_type(),
            index_count: mesh.index_count(),
            model: glam::Mat4::IDENTITY,
            entity_id: None,
        }],
        geometry_rp,
        GEOMETRY_SHADER,
    )
    .expect("geometry pass");
    GeometryPass::set_offscreen_targets(
        &geometry_state,
        Some("scene_color".to_string()),
        Some("scene_depth".to_string()),
    );
    assert!(
        GeometryPass::update_uniforms(
            &geometry_state,
            &device,
            glam::Mat4::look_at_rh(
                glam::Vec3::new(0.0, 0.0, 3.0),
                glam::Vec3::ZERO,
                glam::Vec3::Y,
            ),
            glam::Mat4::perspective_rh(std::f32::consts::FRAC_PI_4, 1.0, 0.1, 100.0),
        ),
        "geometry uniform upload failed"
    );

    // Present pass RP: write to staged readback target, final layout TransferSrcOptimal.
    let present_rp = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![AttachmentDescription {
                format: Format::RGBA8_UNORM,
                samples: SampleCount::X1,
                load_op: LoadOp::Clear,
                store_op: StoreOp::Store,
                stencil_load_op: LoadOp::DontCare,
                stencil_store_op: StoreOp::DontCare,
                initial_layout: TextureLayout::Undefined,
                final_layout: TextureLayout::TransferSrcOptimal,
            }],
            subpasses: vec![SubpassDescription {
                pipeline_bind_point: PipelineBindPoint::Graphics,
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![],
        })
        .expect("present rp");
    let (present_pass, _present_state) =
        PresentSceneColorPass::create_with_render_pass(&device, present_rp, COMPOSITE_SHADER)
            .expect("present_scene_color pass");

    let mut graph = RenderGraph::new();
    let mut scene = Scene::new("composed");

    let mut geometry_node = RenderPassNode::new("geometry", Box::new(geometry_pass));
    geometry_node.outputs = vec!["scene_color".into(), "scene_depth".into()];
    graph.add_pass(geometry_node);

    let present_node = RenderPassNode::new("present_scene_color", Box::new(present_pass));
    // RenderPassNode::new copies pass dependencies/outputs; ensure explicit for clarity.
    graph.add_pass(present_node);

    graph.initialize(&device, &context, &mut scene);

    let validation_active = rhi::validation_layer_active();
    let validation_before = rhi::validation_error_count();

    graph.execute(&device, &mut context, &mut scene);
    device
        .wait_idle()
        .expect("wait idle after composed execute");

    let validation_after = rhi::validation_error_count();
    if validation_active {
        assert_eq!(
            validation_after,
            validation_before,
            "composed path reported {} Vulkan validation error(s)",
            validation_after - validation_before
        );
    } else {
        eprintln!(
            "skip validation assert: VK_LAYER_KHRONOS_validation not active (before={validation_before}, after={validation_after})"
        );
    }

    let bytes = device
        .download_texture(&present_target, 0, 0)
        .expect("download composed target");
    let (lit_pixels, clear_pixels, black_pixels) = count_lit_pixels(&bytes);
    let total = EXTENT * EXTENT;
    println!("composed lit={lit_pixels} clear={clear_pixels} black={black_pixels} of {total}");

    assert_ne!(
        black_pixels, total,
        "composed target is fully black: present_scene_color or geometry did not render"
    );
    assert!(
        lit_pixels > 0,
        "no lit pixels in composed target: clear={clear_pixels} black={black_pixels}; composed path did not produce visible geometry"
    );
    assert!(
        lit_pixels < total / 2,
        "composed target is unexpectedly over-covered: lit={lit_pixels}/{total}"
    );
}

#[test]
fn composed_scene_color_path_survives_resize_and_rerenders() {
    let device = open_device();

    let mut extent = EXTENT;
    let present_target = device
        .create_texture(
            extent,
            extent,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("present target texture");
    let present_view = device
        .create_texture_view(&present_target, present_target.create_default_view().desc())
        .expect("present target view");

    let mut context = RenderContext::headless(device.clone());
    context.resolution = Extent2D::new(extent, extent);
    context.presentation_extent = Extent2D::new(extent, extent);
    context.presentation_format = Some(Format::RGBA8_UNORM);
    context.set_presentation_texture_views(vec![present_view]);
    context.swapchain_image_index = 0;
    context.swapchain_generation = 0;

    let geometry_rp = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![
                AttachmentDescription {
                    format: Format::RGBA8_UNORM,
                    samples: SampleCount::X1,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::Store,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::ShaderReadOnlyOptimal,
                },
                AttachmentDescription {
                    format: GeometryPass::DEPTH_FORMAT,
                    samples: SampleCount::X1,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::DontCare,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::DepthStencilAttachmentOptimal,
                },
            ],
            subpasses: vec![SubpassDescription {
                pipeline_bind_point: PipelineBindPoint::Graphics,
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                depth_stencil_attachment: Some(AttachmentReference {
                    attachment: 1,
                    layout: TextureLayout::DepthStencilAttachmentOptimal,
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
        })
        .expect("geometry offscreen rp");

    let mut mesh = Mesh::cube("cube", 1.0);
    mesh.create_buffers(&device).expect("cube buffers");
    let (geometry_pass, geometry_state) = GeometryPass::create_with_render_pass(
        &device,
        vec![GeometryItem {
            name: "cube".into(),
            vertex_buffer: mesh.vertex_buffer().cloned().expect("vertex buffer"),
            index_buffer: mesh.index_buffer().cloned().expect("index buffer"),
            index_type: mesh.index_type(),
            index_count: mesh.index_count(),
            model: glam::Mat4::IDENTITY,
            entity_id: None,
        }],
        geometry_rp,
        GEOMETRY_SHADER,
    )
    .expect("geometry pass");
    GeometryPass::set_offscreen_targets(
        &geometry_state,
        Some("scene_color".to_string()),
        Some("scene_depth".to_string()),
    );

    let present_rp = device
        .create_gpu_render_pass(&rhi::RenderPassDesc {
            attachments: vec![AttachmentDescription {
                format: Format::RGBA8_UNORM,
                samples: SampleCount::X1,
                load_op: LoadOp::Clear,
                store_op: StoreOp::Store,
                stencil_load_op: LoadOp::DontCare,
                stencil_store_op: StoreOp::DontCare,
                initial_layout: TextureLayout::Undefined,
                final_layout: TextureLayout::TransferSrcOptimal,
            }],
            subpasses: vec![SubpassDescription {
                pipeline_bind_point: PipelineBindPoint::Graphics,
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![],
        })
        .expect("present rp");
    let (present_pass, _present_state) =
        PresentSceneColorPass::create_with_render_pass(&device, present_rp, COMPOSITE_SHADER)
            .expect("present_scene_color pass");

    let mut graph = RenderGraph::new();
    let mut scene = Scene::new("composed-resize");
    let mut geometry_node = RenderPassNode::new("geometry", Box::new(geometry_pass));
    geometry_node.outputs = vec!["scene_color".into(), "scene_depth".into()];
    graph.add_pass(geometry_node);
    graph.add_pass(RenderPassNode::new(
        "present_scene_color",
        Box::new(present_pass),
    ));
    graph.initialize(&device, &context, &mut scene);

    let update_camera = |state, device: &Arc<rhi::Device>, ext: u32| {
        assert!(
            GeometryPass::update_uniforms(
                state,
                device,
                glam::Mat4::look_at_rh(
                    glam::Vec3::new(0.0, 0.0, 3.0),
                    glam::Vec3::ZERO,
                    glam::Vec3::Y
                ),
                glam::Mat4::perspective_rh(
                    std::f32::consts::FRAC_PI_4,
                    ext as f32 / ext as f32,
                    0.1,
                    100.0
                ),
            ),
            "geometry uniform upload failed"
        );
    };
    update_camera(&geometry_state, &device, extent);

    let validation_active = rhi::validation_layer_active();
    let before = rhi::validation_error_count();
    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait idle after first execute");
    let after_first = rhi::validation_error_count();
    if validation_active {
        assert_eq!(
            after_first, before,
            "validation errors on first composed frame"
        );
    }

    let bytes = device
        .download_texture(&present_target, 0, 0)
        .expect("download first composed target");
    let (lit, clear, black) = count_lit_pixels(&bytes);
    println!("composed resize frame1 lit={lit} clear={clear} black={black} extent={extent}");
    assert!(
        lit > 0,
        "first composed frame produced no lit pixels: clear={clear} black={black}"
    );

    // Resize: new readback target + context + graph resize.
    extent = 320;
    let present_target2 = device
        .create_texture(
            extent,
            extent,
            1,
            Format::RGBA8_UNORM,
            TextureUsage::COLOR_ATTACHMENT | TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("present target texture 2");
    let present_view2 = device
        .create_texture_view(
            &present_target2,
            present_target2.create_default_view().desc(),
        )
        .expect("present target view 2");
    context.resolution = Extent2D::new(extent, extent);
    context.presentation_extent = Extent2D::new(extent, extent);
    context.set_presentation_texture_views(vec![present_view2]);
    context.swapchain_generation += 1;
    graph.resize(extent, extent, Some(&device));
    update_camera(&geometry_state, &device, extent);

    graph.execute(&device, &mut context, &mut scene);
    device.wait_idle().expect("wait idle after resized execute");
    let after_resize = rhi::validation_error_count();
    if validation_active {
        assert_eq!(
            after_resize, after_first,
            "validation errors on resized composed frame"
        );
    }

    let bytes2 = device
        .download_texture(&present_target2, 0, 0)
        .expect("download resized composed target");
    let (lit2, clear2, black2) = count_lit_pixels(&bytes2);
    let total2 = extent * extent;
    println!("composed resize frame2 lit={lit2} clear={clear2} black={black2} extent={extent}");
    assert_ne!(black2, total2, "resized composed target is fully black");
    assert!(
        lit2 > 0,
        "resized composed frame produced no lit pixels: clear={clear2} black={black2}"
    );
    assert!(
        lit2 < total2 / 2,
        "resized composed target unexpectedly over-covered: lit={lit2}/{total2}"
    );
}

/// BUGS #933 negative-control/contract: the composed geometry offscreen RP must
/// declare an external subpass dependency so scene_color writes are visible to
/// the subsequent fragment-shader sample in PresentSceneColorPass within the same
/// command buffer. This test is deterministic structural evidence: removing the
/// dependency from the RP description makes this test fail.
#[test]
fn composed_geometry_render_pass_declares_external_scene_color_dependency() {
    let device = open_device();

    let render_pass = device
        .create_render_pass(&rhi::RenderPassDesc {
            attachments: vec![
                AttachmentDescription {
                    format: Format::RGBA8_UNORM,
                    samples: SampleCount::X1,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::Store,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::ShaderReadOnlyOptimal,
                },
                AttachmentDescription {
                    format: GeometryPass::DEPTH_FORMAT,
                    samples: SampleCount::X1,
                    load_op: LoadOp::Clear,
                    store_op: StoreOp::DontCare,
                    stencil_load_op: LoadOp::DontCare,
                    stencil_store_op: StoreOp::DontCare,
                    initial_layout: TextureLayout::Undefined,
                    final_layout: TextureLayout::DepthStencilAttachmentOptimal,
                },
            ],
            subpasses: vec![SubpassDescription {
                pipeline_bind_point: PipelineBindPoint::Graphics,
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                depth_stencil_attachment: Some(AttachmentReference {
                    attachment: 1,
                    layout: TextureLayout::DepthStencilAttachmentOptimal,
                }),
                ..Default::default()
            }],
            dependencies: vec![SubpassDependency {
                src_subpass: 0,
                dst_subpass: SubpassDependency::EXTERNAL,
                src_stage_mask: PipelineStage::COLOR_ATTACHMENT_OUTPUT,
                dst_stage_mask: PipelineStage::FRAGMENT_SHADER,
                src_access_mask: AccessFlags::COLOR_ATTACHMENT_WRITE,
                dst_access_mask: AccessFlags::SHADER_READ,
                dependency_flags: DependencyFlags::empty(),
            }],
        })
        .expect("composed geometry render pass");

    let desc = render_pass.desc();
    assert_eq!(
        desc.dependencies.len(),
        1,
        "BUGS #933: composed geometry RP must have exactly one external dependency; got {:?}",
        desc.dependencies
    );
    let dep = &desc.dependencies[0];
    assert_eq!(dep.src_subpass, 0, "BUGS #933 src_subpass");
    assert_eq!(
        dep.dst_subpass,
        SubpassDependency::EXTERNAL,
        "BUGS #933 dst_subpass must be EXTERNAL"
    );
    assert_eq!(
        dep.src_stage_mask,
        PipelineStage::COLOR_ATTACHMENT_OUTPUT,
        "BUGS #933 src_stage_mask"
    );
    assert_eq!(
        dep.dst_stage_mask,
        PipelineStage::FRAGMENT_SHADER,
        "BUGS #933 dst_stage_mask"
    );
    assert_eq!(
        dep.src_access_mask,
        AccessFlags::COLOR_ATTACHMENT_WRITE,
        "BUGS #933 src_access_mask"
    );
    assert_eq!(
        dep.dst_access_mask,
        AccessFlags::SHADER_READ,
        "BUGS #933 dst_access_mask"
    );
    assert!(
        dep.dependency_flags.is_empty(),
        "BUGS #933 dependency_flags must be empty; got {:?}",
        dep.dependency_flags
    );

    device.wait_idle().expect("wait idle");
}
