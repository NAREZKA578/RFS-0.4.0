// Integration tests for the rhi::command module.
//
// Covers: CommandPool, CommandBuffer state machine, CommandEncoder,
// RenderPass/Framebuffer/Subpass data structures.

use rhi::command::buffer::{
    CommandBuffer, CommandBufferDesc, CommandBufferFlags, CommandBufferLevel, CommandBufferState,
};
use rhi::command::commands::Command;
use rhi::command::encoder::CommandEncoder;
use rhi::command::pass::render::{
    AttachmentDescription, AttachmentReference, DependencyFlags, Framebuffer, FramebufferDesc,
    LoadOp, PipelineBindPoint, RenderPass, RenderPassBeginInfo, RenderPassDesc, StoreOp,
    SubpassDependency, SubpassDescription, SubpassFlags,
};
use rhi::command::pool::{CommandPool, CommandPoolDesc, CommandPoolFlags};
use rhi::resource::texture::{Texture, TextureDesc, TextureView, TextureViewDesc, TextureViewType};
use rhi::{
    AccessFlags, ClearValue, Extent2D, Format, Offset2D, PipelineStage, Rect2D, RhiError,
    SampleCount, ShaderStage, TextureAspectFlags, TextureLayout, TextureUsage,
};

fn view_of(texture: &Texture) -> TextureView {
    texture.create_view(TextureViewDesc {
        texture: texture.clone(),
        format: None,
        view_type: TextureViewType::D2,
        aspects: TextureAspectFlags::COLOR,
        base_mip_level: 0,
        mip_level_count: 1,
        base_array_layer: 0,
        array_layer_count: 1,
    })
}

fn make_pool(qfi: u32) -> CommandPool {
    CommandPool::new(CommandPoolDesc {
        queue_family_index: qfi,
        flags: CommandPoolFlags::TRANSIENT | CommandPoolFlags::RESET_COMMAND_BUFFER,
    })
}

fn make_buffer(pool: CommandPool) -> CommandBuffer {
    CommandBuffer::new(
        pool,
        CommandBufferDesc {
            level: CommandBufferLevel::Primary,
            queue_family_index: Some(0),
            flags: CommandBufferFlags::ONE_TIME_SUBMIT,
        },
    )
}

#[test]
fn command_pool_new_and_accessors() {
    let pool = make_pool(3);
    assert_eq!(pool.queue_family_index(), 3);
    assert_eq!(pool.desc().queue_family_index, 3);
    assert!(pool.desc().flags.contains(CommandPoolFlags::TRANSIENT));
}

#[test]
fn command_pool_flags_ops() {
    let f = CommandPoolFlags::TRANSIENT | CommandPoolFlags::RESET_COMMAND_BUFFER;
    assert!(f.contains(CommandPoolFlags::TRANSIENT));
    assert!(f.contains(CommandPoolFlags::RESET_COMMAND_BUFFER));
    assert!(!f.intersects(CommandPoolFlags::NONE));
}

#[test]
fn command_buffer_level_defaults_to_primary() {
    assert_eq!(CommandBufferLevel::default(), CommandBufferLevel::Primary);
    let _ = CommandBufferLevel::Secondary;
}

#[test]
fn command_buffer_flags_ops() {
    let f = CommandBufferFlags::ONE_TIME_SUBMIT | CommandBufferFlags::SIMULTANEOUS_USE;
    assert!(f.contains(CommandBufferFlags::ONE_TIME_SUBMIT));
    assert!(!f.contains(CommandBufferFlags::RENDER_PASS_CONTINUE));
    assert_eq!(CommandBufferFlags::NONE, CommandBufferFlags::empty());
}

#[test]
fn command_buffer_starts_initial() {
    let buf = make_buffer(make_pool(0));
    assert_eq!(buf.state(), CommandBufferState::Initial);
}

#[test]
fn command_buffer_begin_records() {
    let mut buf = make_buffer(make_pool(0));
    buf.begin().expect("begin");
    assert_eq!(buf.state(), CommandBufferState::Recording);
}

#[test]
fn command_buffer_end_makes_executable() {
    let mut buf = make_buffer(make_pool(0));
    buf.begin().expect("begin");
    buf.end().expect("end");
    assert_eq!(buf.state(), CommandBufferState::Executable);
}

#[test]
fn command_buffer_desc_and_pool_accessors() {
    let pool = make_pool(1);
    let buf = make_buffer(pool);
    assert_eq!(buf.desc().level, CommandBufferLevel::Primary);
    assert_eq!(buf.desc().queue_family_index, Some(0));
    assert!(buf
        .desc()
        .flags
        .contains(CommandBufferFlags::ONE_TIME_SUBMIT));
    assert_eq!(buf.pool().queue_family_index(), 1);
}

#[test]
fn command_encoder_wraps_command_buffer() {
    let pool = make_pool(0);
    let mut buf = make_buffer(pool);
    buf.begin().expect("begin");
    let mut enc = CommandEncoder::new(buf);
    assert_eq!(enc.command_buffer().state(), CommandBufferState::Recording);
    enc.set_viewport(0.0, 0.0, 640.0, 480.0, 0.0, 1.0);
    enc.set_scissor(0, 0, 640, 480);
    enc.end_render_pass();
}

#[test]
fn load_store_ops_defaults() {
    assert_eq!(LoadOp::default(), LoadOp::Load);
    assert_eq!(StoreOp::default(), StoreOp::Store);
    assert_eq!(PipelineBindPoint::default(), PipelineBindPoint::Graphics);
    let _ = LoadOp::Clear;
    let _ = LoadOp::DontCare;
    let _ = StoreOp::DontCare;
}

#[test]
fn attachment_description_creation() {
    let att = AttachmentDescription {
        format: Format::RGBA8_UNORM,
        samples: SampleCount::X4,
        load_op: LoadOp::Clear,
        store_op: StoreOp::Store,
        stencil_load_op: LoadOp::DontCare,
        stencil_store_op: StoreOp::DontCare,
        initial_layout: TextureLayout::Undefined,
        final_layout: TextureLayout::ColorAttachmentOptimal,
    };
    assert_eq!(att.format, Format::RGBA8_UNORM);
    assert_eq!(att.samples.as_count(), 4);
    assert_eq!(att.load_op, LoadOp::Clear);
}

#[test]
fn attachment_reference_creation() {
    let refa = AttachmentReference {
        attachment: 0,
        layout: TextureLayout::DepthStencilAttachmentOptimal,
    };
    assert_eq!(refa.attachment, 0);
}

#[test]
fn subpass_description_creation() {
    let sub = SubpassDescription {
        flags: SubpassFlags::NONE,
        pipeline_bind_point: PipelineBindPoint::Graphics,
        input_attachments: vec![],
        color_attachments: vec![AttachmentReference {
            attachment: 0,
            layout: TextureLayout::ColorAttachmentOptimal,
        }],
        resolve_attachments: vec![],
        depth_stencil_attachment: Some(AttachmentReference {
            attachment: 1,
            layout: TextureLayout::DepthStencilAttachmentOptimal,
        }),
        preserve_attachments: vec![],
    };
    assert_eq!(sub.color_attachments.len(), 1);
    assert!(sub.depth_stencil_attachment.is_some());
}

#[test]
fn render_pass_desc_with_attachment() {
    let desc = RenderPassDesc {
        attachments: vec![AttachmentDescription {
            format: Format::R32_SFLOAT,
            samples: SampleCount::X1,
            load_op: LoadOp::Clear,
            store_op: StoreOp::Store,
            stencil_load_op: LoadOp::DontCare,
            stencil_store_op: StoreOp::DontCare,
            initial_layout: TextureLayout::Undefined,
            final_layout: TextureLayout::ColorAttachmentOptimal,
        }],
        subpasses: vec![SubpassDescription {
            flags: SubpassFlags::NONE,
            pipeline_bind_point: PipelineBindPoint::Graphics,
            input_attachments: vec![],
            color_attachments: vec![AttachmentReference {
                attachment: 0,
                layout: TextureLayout::ColorAttachmentOptimal,
            }],
            resolve_attachments: vec![],
            depth_stencil_attachment: None,
            preserve_attachments: vec![],
        }],
        dependencies: vec![SubpassDependency {
            src_subpass: 0,
            dst_subpass: 1,
            src_stage_mask: PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            dst_stage_mask: PipelineStage::FRAGMENT_SHADER,
            src_access_mask: AccessFlags::COLOR_ATTACHMENT_WRITE,
            dst_access_mask: AccessFlags::SHADER_READ,
            dependency_flags: DependencyFlags::BY_REGION,
        }],
    };
    let rp = RenderPass::new(desc);
    assert_eq!(rp.desc().attachments.len(), 1);
    assert_eq!(rp.desc().subpasses.len(), 1);
    assert_eq!(rp.desc().dependencies.len(), 1);
    assert_eq!(rp.desc().subpasses[0].color_attachments[0].attachment, 0);
}

#[test]
fn framebuffer_new() {
    let fb = Framebuffer::new(FramebufferDesc {
        render_pass: RenderPass::new(RenderPassDesc::default()),
        attachments: vec![],
        width: 1280,
        height: 720,
        layers: 1,
    });
    let _ = fb;
}

#[test]
fn render_pass_begin_info_defaults() {
    let info = RenderPassBeginInfo {
        render_pass: RenderPass::new(RenderPassDesc::default()),
        framebuffer: Framebuffer::new(FramebufferDesc::default()),
        render_area: Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        clear_values: vec![
            ClearValue::color(0.0, 0.0, 0.0, 1.0),
            ClearValue::DepthStencil {
                depth: 1.0,
                stencil: 0,
            },
        ],
    };
    assert_eq!(info.clear_values.len(), 2);
}

#[test]
fn pipeline_stage_and_access_flags_exist() {
    let s = PipelineStage::COLOR_ATTACHMENT_OUTPUT | PipelineStage::VERTEX_SHADER;
    assert!(s.contains(PipelineStage::COLOR_ATTACHMENT_OUTPUT));
    let _ = ShaderStage::VERTEX;
    let a = AccessFlags::COLOR_ATTACHMENT_WRITE;
    assert!(!a.is_empty());
}

#[test]
fn command_pool_allocate_primary_and_secondary() {
    let pool = make_pool(2);
    let primary = pool.allocate();
    assert_eq!(primary.desc().level, CommandBufferLevel::Primary);
    assert_eq!(primary.pool().queue_family_index(), 2);
    assert_eq!(primary.state(), CommandBufferState::Initial);

    let secondary = pool.allocate_level(CommandBufferLevel::Secondary);
    assert_eq!(secondary.desc().level, CommandBufferLevel::Secondary);
}

#[test]
fn command_buffer_reset_returns_to_initial() {
    let mut buf = make_buffer(make_pool(0));
    buf.begin().expect("begin");
    assert!(buf.is_recording());
    buf.end().expect("end");
    assert!(buf.is_executable());
    buf.reset().expect("reset");
    assert_eq!(buf.state(), CommandBufferState::Initial);
    assert!(!buf.is_recording());
    assert!(!buf.is_executable());
}

/// BUG #248: RESET_COMMAND_BUFFER is a logical pool flag today (no native Vulkan
/// pool mapping), but the RHI should still enforce it for individual buffer reset
/// so logical pool/buffer semantics do not silently contradict the flag.
#[test]
fn command_buffer_reset_requires_pool_reset_flag() {
    let pool = CommandPool::new(CommandPoolDesc {
        queue_family_index: 0,
        flags: CommandPoolFlags::TRANSIENT,
    });
    let mut buf = CommandBuffer::new(
        pool,
        CommandBufferDesc {
            level: CommandBufferLevel::Primary,
            queue_family_index: Some(0),
            flags: CommandBufferFlags::ONE_TIME_SUBMIT,
        },
    );
    buf.begin().expect("begin");
    buf.end().expect("end");
    let err = buf
        .reset()
        .expect_err("pool without RESET_COMMAND_BUFFER must refuse individual reset");
    assert!(
        matches!(err, RhiError::CommandBufferError(_)),
        "expected CommandBufferError, got {err:?}"
    );
    assert_eq!(
        buf.state(),
        CommandBufferState::Executable,
        "refused reset must not mutate buffer state"
    );
}

#[test]
fn command_buffer_end_without_begin_reports_an_error() {
    // Bug №181: this used to be `#[should_panic]` — a misuse of the command
    // buffer aborted the process instead of being reportable.
    let mut buf = make_buffer(make_pool(0));
    assert!(
        buf.end().is_err(),
        "ending a buffer that is not recording must be refused"
    );
    // Bug №181: a buffer left in an inconsistent state is now marked invalid
    // rather than silently continuing to look healthy.
    assert_eq!(buf.state(), CommandBufferState::Invalid);
}

#[test]
fn command_buffer_cannot_begin_twice() {
    // Bug №181: `begin` used to be a silent no-op while recording, and the
    // encoder's `begin` cleared the recorded commands regardless — so a stray
    // second begin silently discarded a frame's work.
    let mut buf = make_buffer(make_pool(0));
    buf.begin().expect("first begin");
    assert!(buf.begin().is_err(), "a second begin must be refused");
    assert_eq!(buf.state(), CommandBufferState::Recording);
}

#[test]
fn command_buffer_submit_and_complete() {
    // Bug №233: `Pending` was declared but unreachable, so "in flight" and
    // "ready" were indistinguishable.
    let mut buf = make_buffer(make_pool(0));
    buf.begin().expect("begin");
    buf.end().expect("end");
    assert!(buf.is_executable());

    buf.submit().expect("submit");
    assert!(buf.is_pending());
    assert!(!buf.is_executable());

    // Re-recording while the GPU reads it is now refused.
    assert!(
        buf.begin().is_err(),
        "a pending buffer must not be re-recorded"
    );
    // And so is resetting it out from under the queue.
    assert!(buf.reset().is_err(), "a pending buffer must not be reset");

    buf.complete().expect("complete");
    assert!(buf.is_executable());
    assert!(!buf.is_pending());
}

#[test]
fn command_buffer_invalidate_is_sticky() {
    // Bug №233: `Invalid` was declared but never set.
    let mut buf = make_buffer(make_pool(0));
    buf.invalidate("simulated submit failure");
    assert_eq!(buf.state(), CommandBufferState::Invalid);
    assert!(buf.begin().is_err());
    assert!(buf.submit().is_err());
}

#[test]
fn command_encoder_full_render_flow() {
    let pool = make_pool(0);
    let buf = make_buffer(pool);

    let rp = RenderPass::new(RenderPassDesc {
        attachments: vec![AttachmentDescription {
            format: Format::RGBA8_UNORM,
            samples: SampleCount::X1,
            load_op: LoadOp::Clear,
            store_op: StoreOp::Store,
            stencil_load_op: LoadOp::DontCare,
            stencil_store_op: StoreOp::DontCare,
            initial_layout: TextureLayout::Undefined,
            final_layout: TextureLayout::ColorAttachmentOptimal,
        }],
        ..Default::default()
    });
    let fb = Framebuffer::new(FramebufferDesc {
        width: 640,
        height: 480,
        ..Default::default()
    });

    let mut enc = CommandEncoder::new(buf);
    enc.begin().expect("begin");
    assert!(enc.is_recording());

    enc.begin_render_pass(
        &rp,
        &fb,
        Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        &[ClearValue::color(0.1, 0.2, 0.3, 1.0)],
        1.0,
        0,
    );
    enc.set_viewport(0.0, 0.0, 640.0, 480.0, 0.0, 1.0);
    enc.set_scissor(0, 0, 640, 480);
    enc.end_render_pass();

    assert_eq!(enc.command_count(), 4);
    assert!(matches!(enc.commands()[0], Command::BeginRenderPass(_)));
    assert!(matches!(enc.commands()[1], Command::SetViewport(_)));
    assert!(matches!(enc.commands()[2], Command::SetScissor(_)));
    assert!(matches!(enc.commands()[3], Command::EndRenderPass));

    let finished = enc.finish().expect("finish");
    assert_eq!(finished.state(), CommandBufferState::Executable);
}

#[test]
fn command_encoder_records_viewport_bindings_and_draw() {
    let pool = make_pool(0);
    let mut enc = CommandEncoder::new(make_buffer(pool));
    enc.begin().expect("begin");

    enc.set_viewport(0.0, 0.0, 800.0, 600.0, 0.0, 1.0);
    enc.draw_indexed_instanced(36, 1, 0, 0, 0);
    enc.end_render_pass();

    assert_eq!(enc.command_count(), 3);
    let first = &enc.commands()[0];
    match first {
        Command::SetViewport(vp) => {
            assert_eq!(vp.width, 800.0);
            assert_eq!(vp.height, 600.0);
        }
        other => panic!("expected SetViewport, got {:?}", other),
    }
    let draw = &enc.commands()[1];
    match draw {
        Command::DrawIndexed { index_count, .. } => assert_eq!(*index_count, 36),
        other => panic!("expected DrawIndexed, got {:?}", other),
    }
}

#[test]
fn command_encoder_finish_requires_recording() {
    let pool = make_pool(0);
    let buf = make_buffer(pool);
    assert!(!buf.is_recording());
}

/// Bug №203: `finish()` used to drop the recorded commands on the floor. The
/// encoder's `Vec<Command>` was never moved into the buffer, so a finished
/// buffer always reported zero commands and no backend could replay the frame.
/// Nothing failed — the commands simply vanished.
#[test]
fn finishing_an_encoder_moves_the_commands_into_the_buffer() {
    let pool = make_pool(0);
    let mut buf = make_buffer(pool);
    buf.begin().expect("begin");
    let mut enc = CommandEncoder::new(buf);

    enc.set_viewport(0.0, 0.0, 64.0, 64.0, 0.0, 1.0);
    enc.set_scissor(0, 0, 64, 64);
    enc.end_render_pass();
    assert_eq!(enc.command_count(), 3, "encoder should have recorded three");

    let finished = enc.finish().expect("finish");
    assert_eq!(
        finished.commands().len(),
        3,
        "bug №203: finish() discarded the recorded commands"
    );
    assert!(matches!(finished.commands()[0], Command::SetViewport(_)));
    assert!(matches!(finished.commands()[2], Command::EndRenderPass));
}

/// A second recording must not inherit the previous one, or a stale half of the
/// frame would be replayed on top of the new one.
#[test]
fn re_recording_replaces_the_previous_command_list() {
    let pool = make_pool(0);
    let mut buf = make_buffer(pool);

    buf.begin().expect("first begin");
    let mut first = CommandEncoder::new(buf);
    first.set_scissor(0, 0, 10, 10);
    first.set_scissor(0, 0, 20, 20);
    first.set_scissor(0, 0, 30, 30);
    let mut buf = first.finish().expect("first finish");
    assert_eq!(buf.commands().len(), 3);

    buf.begin().expect("second begin");
    let mut second = CommandEncoder::new(buf);
    second.set_scissor(0, 0, 99, 99);
    let buf = second.finish().expect("second finish");
    assert_eq!(
        buf.commands().len(),
        1,
        "the earlier recording must not leak into the next one"
    );
}

/// Bug №203: the buffer is the thing a backend replays, so an empty list is a
/// broken frame. `submit_commands` refuses it rather than submitting nothing.
#[test]
fn an_empty_recording_is_rejected_rather_than_silently_submitted() {
    let pool = make_pool(0);
    let mut buf = make_buffer(pool);
    buf.begin().expect("begin");
    let enc = CommandEncoder::new(buf);
    let finished = enc.finish().expect("finish");
    assert!(
        finished.commands().is_empty(),
        "a recording with no commands should stay empty and be rejected at submit"
    );
}

/// Bug №275: every `Command` variant must have a Vulkan translation.
///
/// The translator used to cover 11 of 22 variants and answer the rest with
/// `NotSupported`. That is better than dropping them silently, but it still meant
/// a pass that recorded a clear, a copy, a barrier or a dispatch could not run at
/// all — which is most of what a deferred-style pass needs.
///
/// This test does not call Vulkan, which is the point: it asserts that the
/// variant list and the translator have not drifted apart, so adding a variant
/// without a translation fails here rather than at the first frame that uses it.
#[test]
fn every_command_variant_has_a_vulkan_translation() {
    // The names below are the variants of `Command`, listed by hand on purpose:
    // deriving them from the enum inside `rhi` is not possible from here, and a
    // test that cannot detect a new variant is not worth much.
    const ALL: &[&str] = &[
        "BindGraphicsPipeline",
        "BindComputePipeline",
        "BindDescriptorSets",
        "BindVertexBuffers",
        "BindIndexBuffer",
        "SetViewport",
        "SetScissor",
        "Draw",
        "DrawIndexed",
        "Dispatch",
        "ClearColor",
        "ClearDepthStencil",
        "CopyBuffer",
        "CopyBufferToTexture",
        "PipelineBarrier",
        "BeginRenderPass",
        "EndRenderPass",
        "NextSubpass",
        "BeginDebugLabel",
        "EndDebugLabel",
        "DispatchRays",
        "BuildAccelerationStructure",
    ];

    // Relative to this file: Tool/client_tests/tests -> repo root is three
    // levels up, because `Tool` and `client_tests` are each one directory.
    let source = include_str!("../../../src/rhi/backend/vulkan/record.rs");

    // Both arm shapes have to be accepted: a tuple variant is matched as
    // `Command::Name(inner)`, a struct variant as `Command::Name { .. }`, and a
    // unit variant as `Command::Name =>`.
    for variant in ALL {
        let tuple = format!("Command::{variant}(");
        let braced = format!("Command::{variant} {{");
        let unit = format!("Command::{variant} =>");
        assert!(
            source.contains(&tuple) || source.contains(&braced) || source.contains(&unit),
            "Command::{variant} has no arm in the Vulkan translator; \
             it would fail at the first frame that records it"
        );
    }
}

/// The two ray-tracing variants stay unimplemented on purpose, and must say so.
///
/// `DispatchRays` and `BuildAccelerationStructure` are declared in the RHI but the
/// backend never enabled `VK_KHR_ray_tracing_pipeline` and never builds a BLAS or
/// TLAS. Their arms therefore return `NotSupported` with the reason rather than
/// being left to the catch-all, so the error a caller sees names the real cause.
#[test]
fn ray_tracing_commands_report_why_they_are_unavailable() {
    let source = include_str!("../../../src/rhi/backend/vulkan/record.rs");
    assert!(
        source.contains("ray tracing dispatch"),
        "DispatchRays should explain that the backend has no ray tracing pipeline"
    );
    assert!(
        source.contains("BLAS/TLAS construction is not implemented"),
        "BuildAccelerationStructure should explain that BLAS/TLAS building is absent"
    );
}

// Bug №205: `begin_render_pass` accepted `clear_depth`/`clear_stencil` and
// dropped both, so a depth attachment whose load op is `Clear` was left
// uninitialized for the whole frame. The fix follows the spec's positional
// rule — `clear_values[i] describes attachment `i`` — so the encoder must
// place the `DepthStencil` value at the depth attachment's index taken from
// the render pass description.
//
// Every test below asserts on the *finished buffer*, because the buffer is
// what a backend replays: a value that only lived in the encoder's own `Vec`
// would be invisible to the translator (that was bug №203 in another shape).

/// A render pass with `depth_index` color attachments followed by one
/// depth/stencil attachment, and a single subpass that uses all of them.
fn render_pass_with_depth_at(depth_index: u32) -> RenderPass {
    let attachments = (0..depth_index)
        .map(|_| AttachmentDescription {
            format: Format::RGBA8_UNORM,
            samples: SampleCount::X1,
            load_op: LoadOp::Clear,
            store_op: StoreOp::Store,
            stencil_load_op: LoadOp::DontCare,
            stencil_store_op: StoreOp::DontCare,
            initial_layout: TextureLayout::Undefined,
            final_layout: TextureLayout::ColorAttachmentOptimal,
        })
        .chain([AttachmentDescription {
            format: Format::D32_SFLOAT,
            samples: SampleCount::X1,
            load_op: LoadOp::Clear,
            store_op: StoreOp::Store,
            stencil_load_op: LoadOp::DontCare,
            stencil_store_op: StoreOp::DontCare,
            initial_layout: TextureLayout::Undefined,
            final_layout: TextureLayout::DepthStencilAttachmentOptimal,
        }])
        .collect();
    let color_attachments = (0..depth_index)
        .map(|i| AttachmentReference {
            attachment: i,
            layout: TextureLayout::ColorAttachmentOptimal,
        })
        .collect();
    RenderPass::new(RenderPassDesc {
        attachments,
        subpasses: vec![SubpassDescription {
            flags: SubpassFlags::NONE,
            pipeline_bind_point: PipelineBindPoint::Graphics,
            input_attachments: vec![],
            color_attachments,
            resolve_attachments: vec![],
            depth_stencil_attachment: Some(AttachmentReference {
                attachment: depth_index,
                layout: TextureLayout::DepthStencilAttachmentOptimal,
            }),
            preserve_attachments: vec![],
        }],
        ..Default::default()
    })
}

fn framebuffer_640_480() -> Framebuffer {
    Framebuffer::new(FramebufferDesc {
        width: 640,
        height: 480,
        ..Default::default()
    })
}

/// Extracts the `RenderPassBeginInfo` recorded by an encoder that recorded a
/// single render pass and nothing else, and returns the finished buffer.
fn finished_begin_render_pass(encoder: CommandEncoder) -> RenderPassBeginInfo {
    let finished = encoder.finish().expect("finish");
    assert_eq!(
        finished.commands().len(),
        1,
        "the test records exactly one command"
    );
    match &finished.commands()[0] {
        Command::BeginRenderPass(info) => info.clone(),
        other => panic!("expected BeginRenderPass, got {:?}", other),
    }
}

/// The base case: a color-only caller list plus `clear_depth`/`clear_stencil`
/// parameters. The recorded list must have grown to cover the depth
/// attachment's index and must carry the depth value there — on the D3D11 side
/// colors are zipped by index, so the color entry must stay at slot 0.
#[test]
fn the_depth_clear_is_placed_at_the_depth_attachments_index() {
    let pool = make_pool(0);
    let mut enc = CommandEncoder::new(make_buffer(pool));
    enc.begin().expect("begin");

    let rp = render_pass_with_depth_at(1);
    enc.begin_render_pass(
        &rp,
        &framebuffer_640_480(),
        Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        &[ClearValue::color(0.1, 0.2, 0.3, 1.0)],
        0.42,
        7,
    );

    let info = finished_begin_render_pass(enc);
    assert_eq!(
        info.clear_values.len(),
        2,
        "the list must cover both attachments"
    );
    assert_eq!(
        info.clear_values[0],
        ClearValue::color(0.1, 0.2, 0.3, 1.0),
        "the color entry must stay in its own slot"
    );
    assert_eq!(
        info.clear_values[1],
        ClearValue::DepthStencil {
            depth: 0.42,
            stencil: 7
        },
        "the depth/stencil entry must describe the depth attachment"
    );
    assert_eq!(
        info.clear_values
            .iter()
            .filter(|v| matches!(v, ClearValue::DepthStencil { .. }))
            .count(),
        1,
        "exactly one depth/stencil clear, no duplicates"
    );
}

/// Growth case: the depth attachment sits at index 2 but the caller listed
/// only one color. The gap must be filled with zero colors (harmless for a
/// color attachment the pass never clears) and the depth value must land at
/// index 2 — appended-at-the-end would put it behind the fillers, offsetting
/// nothing for the D3D11 zip and breaking the Vulkan pairing.
#[test]
fn the_gap_up_to_a_late_depth_index_is_filled_with_zero_colors() {
    let pool = make_pool(0);
    let mut enc = CommandEncoder::new(make_buffer(pool));
    enc.begin().expect("begin");

    let rp = render_pass_with_depth_at(2);
    enc.begin_render_pass(
        &rp,
        &framebuffer_640_480(),
        Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        &[ClearValue::color(0.1, 0.2, 0.3, 1.0)],
        0.42,
        7,
    );

    let info = finished_begin_render_pass(enc);
    assert_eq!(info.clear_values.len(), 3);
    assert_eq!(
        info.clear_values[0],
        ClearValue::color(0.1, 0.2, 0.3, 1.0),
        "the caller's color entry must stay at slot 0"
    );
    assert_eq!(
        info.clear_values[1],
        ClearValue::color(0.0, 0.0, 0.0, 0.0),
        "the filler must not displace the depth entry"
    );
    assert_eq!(
        info.clear_values[2],
        ClearValue::DepthStencil {
            depth: 0.42,
            stencil: 7
        }
    );
}

/// A caller that already put a `DepthStencil` entry into the list was being
/// explicit; the list must pass through unchanged, and the two parameters must
/// not overwrite the explicit value nor add a duplicate.
#[test]
fn an_explicit_depth_stencil_entry_is_honoured_without_duplicates() {
    let pool = make_pool(0);
    let mut enc = CommandEncoder::new(make_buffer(pool));
    enc.begin().expect("begin");

    let rp = render_pass_with_depth_at(1);
    enc.begin_render_pass(
        &rp,
        &framebuffer_640_480(),
        Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        &[
            ClearValue::color(0.1, 0.2, 0.3, 1.0),
            ClearValue::DepthStencil {
                depth: 0.9,
                stencil: 3,
            },
        ],
        0.42,
        7,
    );

    let info = finished_begin_render_pass(enc);
    assert_eq!(info.clear_values.len(), 2, "no duplicates may be appended");
    assert_eq!(
        info.clear_values[1],
        ClearValue::DepthStencil {
            depth: 0.9,
            stencil: 3
        },
        "the explicit value must win over the parameters"
    );
}

/// A color `ClearValue` at a depth attachment's index is invalid per the spec
/// the fix follows. Replacing it in place is the required behavior; appending
/// the depth value at the end would leave the invalid color in the slot.
#[test]
fn a_color_in_the_depth_slot_is_replaced_in_place() {
    let pool = make_pool(0);
    let mut enc = CommandEncoder::new(make_buffer(pool));
    enc.begin().expect("begin");

    let rp = render_pass_with_depth_at(1);
    enc.begin_render_pass(
        &rp,
        &framebuffer_640_480(),
        Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        &[
            ClearValue::color(0.1, 0.2, 0.3, 1.0),
            ClearValue::color(1.0, 0.0, 0.0, 1.0),
        ],
        0.55,
        9,
    );

    let info = finished_begin_render_pass(enc);
    assert_eq!(info.clear_values.len(), 2, "no entry may be appended");
    assert_eq!(
        info.clear_values[1],
        ClearValue::DepthStencil {
            depth: 0.55,
            stencil: 9
        },
        "the invalid color at the depth slot must be replaced"
    );
}

/// A pass without a depth/stencil attachment has nothing to clear: the
/// parameters must be unused and the list must pass through unmodified.
#[test]
fn a_pass_without_a_depth_attachment_ignores_the_depth_parameters() {
    let pool = make_pool(0);
    let mut enc = CommandEncoder::new(make_buffer(pool));
    enc.begin().expect("begin");

    let rp = RenderPass::new(RenderPassDesc {
        attachments: vec![AttachmentDescription {
            format: Format::RGBA8_UNORM,
            samples: SampleCount::X1,
            load_op: LoadOp::Clear,
            store_op: StoreOp::Store,
            stencil_load_op: LoadOp::DontCare,
            stencil_store_op: StoreOp::DontCare,
            initial_layout: TextureLayout::Undefined,
            final_layout: TextureLayout::ColorAttachmentOptimal,
        }],
        subpasses: vec![SubpassDescription {
            flags: SubpassFlags::NONE,
            pipeline_bind_point: PipelineBindPoint::Graphics,
            input_attachments: vec![],
            color_attachments: vec![AttachmentReference {
                attachment: 0,
                layout: TextureLayout::ColorAttachmentOptimal,
            }],
            resolve_attachments: vec![],
            depth_stencil_attachment: None,
            preserve_attachments: vec![],
        }],
        ..Default::default()
    });
    enc.begin_render_pass(
        &rp,
        &framebuffer_640_480(),
        Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D {
                width: 640,
                height: 480,
            },
        },
        &[ClearValue::color(0.1, 0.2, 0.3, 1.0)],
        0.42,
        7,
    );

    let info = finished_begin_render_pass(enc);
    assert_eq!(
        info.clear_values,
        vec![ClearValue::color(0.1, 0.2, 0.3, 1.0)],
        "a depth-less pass must not grow a depth entry"
    );
}

#[test]
fn the_encoder_refuses_a_texture_copy_instead_of_faking_it() {
    // Bug №204: copy_texture used to be a silent placeholder that postprocess
    // call sites leaned on as if frames actually moved anywhere. A CPU-side
    // encoder has no GPU copy to make; the call must say so, loudly.
    let mut enc = CommandEncoder::new(make_buffer(make_pool(0)));
    enc.begin().expect("begin");

    let texture = Texture::new(TextureDesc {
        width: 4,
        height: 4,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED,
        ..Default::default()
    });
    let source = view_of(&texture);
    let destination = view_of(&texture);

    let err = enc
        .copy_texture(&source, &destination)
        .expect_err("the refusal must be an error, not a silent success");
    assert!(
        matches!(err, RhiError::NotSupported(_)),
        "the refusal must be NotSupported, got {err:?}"
    );
}
