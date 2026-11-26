// Integration tests for the rhi::sync module.
//
// Covers: Fence, Semaphore, TimelineSemaphore, barriers and copy regions.

use rhi::resource::buffer::{Buffer, BufferDesc};
use rhi::resource::texture::{Texture, TextureDesc};
use rhi::sync::barrier::{
    BufferBarrier, BufferCopy, BufferTextureCopy, MemoryBarrier, PipelineBarrier, TextureBarrier,
    TextureSubresourceRange, SUBRESOURCE_REMAINING,
};
use rhi::sync::fence::{Fence, FenceDesc};
use rhi::sync::semaphore::{Semaphore, SemaphoreDesc, SemaphoreFlags, TimelineSemaphore};
use rhi::{
    AccessFlags, BufferUsage, Format, MemoryPropertyFlags, PipelineStage, TextureAspectFlags,
    TextureDimensions, TextureLayout, TextureUsage,
};

#[test]
fn fence_new_and_desc() {
    let fence = Fence::new(FenceDesc { signaled: true });
    assert!(fence.desc().signaled);
    let fence = Fence::new(FenceDesc { signaled: false });
    assert!(!fence.desc().signaled);
}

#[test]
fn fence_desc_default() {
    let d = FenceDesc::default();
    assert!(!d.signaled);
}

#[test]
fn semaphore_new_and_desc() {
    let sem = Semaphore::new(SemaphoreDesc {
        flags: SemaphoreFlags::NONE,
    });
    assert_eq!(sem.desc().flags, SemaphoreFlags::NONE);
}

#[test]
fn semaphore_desc_default() {
    let d = SemaphoreDesc::default();
    assert!(d.flags.is_empty());
}

#[test]
fn timeline_semaphore_new() {
    let ts = TimelineSemaphore::new(42);
    let _ = ts;
}

#[test]
fn memory_barrier_creation() {
    let barrier = MemoryBarrier {
        src_access: AccessFlags::HOST_WRITE,
        dst_access: AccessFlags::SHADER_READ,
    };
    assert!(!barrier.src_access.is_empty());
    assert!(!barrier.dst_access.is_empty());
}

#[test]
fn buffer_barrier_creation() {
    let buffer = Buffer::new(BufferDesc {
        size: 1024,
        usage: BufferUsage::UNIFORM,
        ..Default::default()
    });
    let barrier = BufferBarrier {
        buffer,
        src_access: AccessFlags::HOST_WRITE,
        dst_access: AccessFlags::UNIFORM_READ,
        offset: 0,
        size: 1024,
        ..Default::default()
    };
    assert_eq!(barrier.size, 1024);
}

#[test]
fn texture_barrier_creation() {
    let texture = Texture::new(TextureDesc {
        width: 256,
        height: 256,
        usage: TextureUsage::SAMPLED,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::COLOR_ATTACHMENT_WRITE,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::ColorAttachmentOptimal,
        new_layout: TextureLayout::ShaderReadOnlyOptimal,
        ..Default::default()
    };
    assert_eq!(barrier.old_layout, TextureLayout::ColorAttachmentOptimal);
}

#[test]
fn pipeline_barrier_creation() {
    let pbar = PipelineBarrier {
        src_stage: PipelineStage::COLOR_ATTACHMENT_OUTPUT,
        dst_stage: PipelineStage::FRAGMENT_SHADER,
        memory_barriers: vec![MemoryBarrier::default()],
        buffer_barriers: vec![],
        texture_barriers: vec![],
    };
    assert_eq!(pbar.memory_barriers.len(), 1);
}

#[test]
fn buffer_copy_regions() {
    let copy = BufferCopy {
        src_offset: 0,
        dst_offset: 16,
        size: 256,
    };
    assert_eq!(copy.dst_offset, 16);

    let tex_copy = BufferTextureCopy {
        buffer_offset: 0,
        size: 4096,
        ..Default::default()
    };
    assert_eq!(tex_copy.size, 4096);
    assert_eq!(tex_copy.buffer_row_length, 0);
    assert_eq!(tex_copy.buffer_image_height, 0);
    assert_eq!(tex_copy.image_offset.x, 0);
    assert_eq!(tex_copy.image_extent.width, 0);
    assert_eq!(tex_copy.image_subresource.mip_level, 0);
    assert_eq!(tex_copy.image_subresource.layer_count, 1);
}

#[test]
fn fence_state_machine() {
    let fence = Fence::new(FenceDesc { signaled: false });
    assert!(!fence.get_status().unwrap());
    // Bug №181: `wait` used to ignore its timeout and answer instantly, so
    // these polls now pass an explicit `Some(0)` to say "check now" — a
    // `None` would mean the one-second default budget.
    assert!(!fence.wait(Some(0)).unwrap());

    fence.signal().unwrap();
    assert!(fence.get_status().unwrap());
    assert!(fence.wait(None).unwrap());

    fence.reset().unwrap();
    assert!(!fence.get_status().unwrap());
    assert!(!fence.wait(Some(0)).unwrap());
}

#[test]
fn fence_signal_constructor() {
    let signaled = Fence::from_desc(FenceDesc { signaled: true });
    assert!(signaled.wait(None).unwrap());
}

#[test]
fn semaphore_signaling() {
    let sem = Semaphore::new(SemaphoreDesc::default());
    assert!(!sem.signaled());
    sem.signal();
    assert!(sem.signaled());
    sem.reset();
    assert!(!sem.signaled());
}

#[test]
fn timeline_semaphore_value_progression() {
    let ts = TimelineSemaphore::new(5);
    assert_eq!(ts.initial_value(), 5);
    assert_eq!(ts.get_value().unwrap(), 5);

    // Bug №182: `wait` used to ignore its timeout and answer instantly. An
    // explicit `Some(0)` is a non-blocking poll; `None` is a one-second budget.
    assert!(!ts.wait(10, Some(0)).unwrap());

    ts.signal(10).unwrap();
    assert!(ts.wait(10, None).unwrap());
    assert!(ts.wait(8, None).unwrap());
    assert!(!ts.wait(11, Some(0)).unwrap());

    // Bug №182: a timeline semaphore may not go backwards.
    assert!(ts.signal(9).is_err());
    assert_eq!(ts.get_value().unwrap(), 10, "the value must not move back");
}

#[test]
fn timeline_semaphore_actually_blocks_until_signalled() {
    use std::sync::Arc;
    let ts = Arc::new(TimelineSemaphore::new(0));
    let writer = ts.clone();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        writer.signal(1).unwrap();
    });

    let start = std::time::Instant::now();
    assert!(ts.wait(1, Some(5_000)).unwrap());
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(10),
        "wait returned before the signal arrived"
    );
    handle.join().unwrap();
}

#[test]
fn buffer_barrier_ownership_transfer_defaults_ignored() {
    let buffer = Buffer::new(BufferDesc {
        size: 256,
        usage: BufferUsage::UNIFORM,
        memory_flags: MemoryPropertyFlags::HOST_VISIBLE,
        ..Default::default()
    });
    let barrier = BufferBarrier {
        buffer,
        src_access: AccessFlags::HOST_WRITE,
        dst_access: AccessFlags::UNIFORM_READ,
        offset: 0,
        size: 256,
        ..Default::default()
    };
    assert_eq!(
        barrier.src_queue_family_index,
        rhi::sync::QUEUE_FAMILY_IGNORED
    );
    assert_eq!(
        barrier.dst_queue_family_index,
        rhi::sync::QUEUE_FAMILY_IGNORED
    );
    assert!(!barrier.is_ownership_transfer());
    barrier.validate().unwrap();
}

#[test]
fn texture_barrier_ownership_transfer_defaults_ignored() {
    let texture = Texture::new(TextureDesc {
        width: 64,
        height: 64,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::SAMPLED,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::SHADER_READ,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::ShaderReadOnlyOptimal,
        new_layout: TextureLayout::ShaderReadOnlyOptimal,
        ..Default::default()
    };
    assert!(!barrier.is_ownership_transfer());
    barrier.validate().unwrap();
}

#[test]
fn buffer_barrier_ownership_transfer_explicit_pair() {
    let buffer = Buffer::new(BufferDesc {
        size: 128,
        usage: BufferUsage::STORAGE,
        memory_flags: MemoryPropertyFlags::DEVICE_LOCAL,
        ..Default::default()
    });
    let barrier = BufferBarrier {
        buffer,
        src_access: AccessFlags::SHADER_WRITE,
        dst_access: AccessFlags::SHADER_READ,
        offset: 0,
        size: 128,
        ..Default::default()
    }
    .with_queue_families(0, 1);
    assert!(barrier.is_ownership_transfer());
    assert_eq!(barrier.src_queue_family_index, 0);
    assert_eq!(barrier.dst_queue_family_index, 1);
    barrier.validate().unwrap();
}

#[test]
fn texture_barrier_ownership_transfer_explicit_pair() {
    let texture = Texture::new(TextureDesc {
        width: 32,
        height: 32,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::SAMPLED,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::SHADER_WRITE,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::General,
        new_layout: TextureLayout::ShaderReadOnlyOptimal,
        ..Default::default()
    }
    .with_queue_families(2, 3);
    assert!(barrier.is_ownership_transfer());
    barrier.validate().unwrap();
}

#[test]
fn buffer_barrier_ownership_transfer_mismatched_pair_rejected() {
    let buffer = Buffer::new(BufferDesc {
        size: 64,
        usage: BufferUsage::UNIFORM,
        memory_flags: MemoryPropertyFlags::HOST_VISIBLE,
        ..Default::default()
    });
    let barrier = BufferBarrier {
        buffer,
        src_access: AccessFlags::HOST_WRITE,
        dst_access: AccessFlags::UNIFORM_READ,
        offset: 0,
        size: 64,
        src_queue_family_index: 0,
        dst_queue_family_index: rhi::sync::QUEUE_FAMILY_IGNORED,
    };
    assert!(barrier.validate().is_err());
}

#[test]
fn texture_barrier_ownership_transfer_mismatched_pair_rejected() {
    let texture = Texture::new(TextureDesc {
        width: 16,
        height: 16,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::SAMPLED,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::SHADER_READ,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::ShaderReadOnlyOptimal,
        new_layout: TextureLayout::ShaderReadOnlyOptimal,
        src_queue_family_index: rhi::sync::QUEUE_FAMILY_IGNORED,
        dst_queue_family_index: 1,
        ..Default::default()
    };
    assert!(barrier.validate().is_err());
}

#[test]
fn texture_subresource_range_default_is_whole_color() {
    let range = TextureSubresourceRange::default();
    assert_eq!(range.aspects, TextureAspectFlags::COLOR);
    assert_eq!(range.base_mip_level, 0);
    assert_eq!(range.mip_level_count, SUBRESOURCE_REMAINING);
    assert_eq!(range.base_array_layer, 0);
    assert_eq!(range.layer_count, SUBRESOURCE_REMAINING);
    assert!(range.has_remaining_sentinels());
}

#[test]
fn texture_subresource_range_resolves_sentinels() {
    let range = TextureSubresourceRange::default();
    let resolved = range.resolved(4, 6);
    assert_eq!(resolved.mip_level_count, 4);
    assert_eq!(resolved.layer_count, 6);
    assert!(!resolved.has_remaining_sentinels());

    let partial = TextureSubresourceRange::new(TextureAspectFlags::COLOR, 1, 2, 3, 1);
    assert_eq!(partial.resolved(8, 8), partial);
}

#[test]
fn texture_subresource_range_single_mip_layer() {
    let range = TextureSubresourceRange::single_mip_layer(TextureAspectFlags::COLOR, 2, 5);
    assert_eq!(range.base_mip_level, 2);
    assert_eq!(range.mip_level_count, 1);
    assert_eq!(range.base_array_layer, 5);
    assert_eq!(range.layer_count, 1);
}

#[test]
fn texture_barrier_default_color_aspect_on_depth_format_is_permissive() {
    // Bug #125: default COLOR aspect is allowed on depth/stencil formats for
    // ergonomic call sites; backends resolve the actual aspect from format.
    let texture = Texture::new(TextureDesc {
        width: 64,
        height: 64,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format: Format::D32_SFLOAT,
        usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::DepthStencilAttachmentOptimal,
        new_layout: TextureLayout::DepthStencilReadOnlyOptimal,
        subresource_range: TextureSubresourceRange::all(TextureAspectFlags::COLOR),
        ..Default::default()
    };
    barrier
        .validate()
        .expect("default COLOR aspect on depth format should be permissive");
}

#[test]
fn texture_barrier_rejects_explicit_color_aspect_on_depth_format() {
    // Explicitly mixed COLOR|DEPTH on a depth-only format is invalid - COLOR
    // is not a real aspect of D32_SFLOAT.
    let texture = Texture::new(TextureDesc {
        width: 64,
        height: 64,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format: Format::D32_SFLOAT,
        usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::DepthStencilAttachmentOptimal,
        new_layout: TextureLayout::DepthStencilReadOnlyOptimal,
        subresource_range: TextureSubresourceRange::all(
            TextureAspectFlags::COLOR | TextureAspectFlags::DEPTH,
        ),
        ..Default::default()
    };
    let err = barrier
        .validate()
        .expect_err("explicit COLOR|DEPTH on depth-only format must be rejected");
    let msg = format!("{err}");
    assert!(msg.contains("COLOR"), "unexpected error: {msg}");
}

#[test]
fn texture_barrier_accepts_depth_stencil_aspects_for_depth_stencil_format() {
    let texture = Texture::new(TextureDesc {
        width: 64,
        height: 64,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format: Format::D24_UNORM_S8_UINT,
        usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        dst_access: AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
        old_layout: TextureLayout::DepthStencilAttachmentOptimal,
        new_layout: TextureLayout::DepthStencilReadOnlyOptimal,
        subresource_range: TextureSubresourceRange::depth_stencil(),
        ..Default::default()
    };
    barrier
        .validate()
        .expect("depth+stencil aspects should be valid for D24S8");
}

#[test]
fn texture_barrier_rejects_subresource_range_out_of_bounds() {
    let texture = Texture::new(TextureDesc {
        width: 64,
        height: 64,
        depth: 1,
        mip_levels: 2,
        array_layers: 1,
        format: Format::RGBA8_UNORM,
        usage: TextureUsage::SAMPLED,
        dimensions: TextureDimensions::D2,
        ..Default::default()
    });
    let barrier = TextureBarrier {
        texture,
        src_access: AccessFlags::SHADER_READ,
        dst_access: AccessFlags::SHADER_READ,
        old_layout: TextureLayout::ShaderReadOnlyOptimal,
        new_layout: TextureLayout::ShaderReadOnlyOptimal,
        subresource_range: TextureSubresourceRange::new(TextureAspectFlags::COLOR, 1, 2, 0, 1),
        ..Default::default()
    };
    assert!(
        barrier.validate().is_err(),
        "mip range exceeding texture must be rejected"
    );
}
