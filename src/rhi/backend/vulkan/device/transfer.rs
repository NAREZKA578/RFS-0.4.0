//! Uploads, readbacks and the host/transfer barriers around staging copies.

use super::staging::StagingBufferGuard;
use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::convert;
use crate::backend::vulkan::memory::VulkanAllocation;
use crate::error::{RhiError, RhiResult};
use crate::resource::{Buffer, Texture};
use ash::vk;
use ash::vk::Handle;

/// The dependency that makes host writes to a staging buffer visible to the
/// transfer that reads them.
///
/// Bug №375: `upload_buffer` recorded it, `upload_texture` did not. Without it
/// the copy may read the staging buffer before the flushed host writes are
/// visible to the transfer stage, which is a data race the driver is free to
/// lose. Returned with its stage masks so the pair cannot be split at a call
/// site.
pub(super) fn staging_upload_barrier(
    buffer: vk::Buffer,
    size: u64,
) -> (
    vk::PipelineStageFlags,
    vk::PipelineStageFlags,
    vk::BufferMemoryBarrier<'static>,
) {
    (
        vk::PipelineStageFlags::HOST,
        vk::PipelineStageFlags::TRANSFER,
        vk::BufferMemoryBarrier {
            src_access_mask: vk::AccessFlags::HOST_WRITE,
            dst_access_mask: vk::AccessFlags::TRANSFER_READ,
            src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            buffer,
            offset: 0,
            size,
            ..Default::default()
        },
    )
}

/// The dependency that makes a transfer's write to a staging buffer visible
/// to the host read that follows the fence.
///
/// Bug №375: the download barrier named the device-side source but never the
/// host stage the readback happens in. A fence wait does make device writes
/// available to the host by itself, but the dependency is what says so in the
/// command stream, and the readback must not rely on the fence alone.
pub(super) fn staging_download_barrier(
    buffer: vk::Buffer,
    size: u64,
) -> (
    vk::PipelineStageFlags,
    vk::PipelineStageFlags,
    vk::BufferMemoryBarrier<'static>,
) {
    (
        vk::PipelineStageFlags::TRANSFER,
        vk::PipelineStageFlags::HOST,
        vk::BufferMemoryBarrier {
            src_access_mask: vk::AccessFlags::TRANSFER_WRITE,
            dst_access_mask: vk::AccessFlags::HOST_READ,
            src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
            buffer,
            offset: 0,
            size,
            ..Default::default()
        },
    )
}

fn align_up(value: u64, align: u64) -> u64 {
    debug_assert!(align.is_power_of_two());
    (value + (align - 1)) & !(align - 1)
}

impl VulkanLogicalDeviceResource {
    /// Bytes per texel for a format, used to build staging layouts.
    /// Bug №182: this used to carry its own hand-maintained table, and it had
    /// drifted: D16_UNORM was 4 (should be 2), RGBA16_* were 4 (should be 8),
    /// D32_SFLOAT_S8_UINT was 4 (should be 8) and S8_UINT was 4 (should be 1).
    /// Since this function sizes staging copies, each of those mistakes either
    /// under- or over-allocated a staging buffer and corrupted the upload.
    ///
    /// There is now a single source of truth — `pipeline::format_size`, fixed in
    /// №221 — so the two tables cannot disagree again.
    ///
    /// Returns `None` for block-compressed formats: their size depends on the
    /// mip extents, so a per-texel figure is meaningless and a staging layout
    /// built from one would be wrong. `mip_level_size` handles those.
    fn bytes_per_texel(format: crate::types::Format) -> Option<u32> {
        use crate::pipeline::{format_size, is_compressed_format};
        if is_compressed_format(format) {
            return None;
        }
        let bpp = format_size(format);
        if bpp == 0 {
            None
        } else {
            Some(bpp)
        }
    }

    /// Bytes one texel of the DEPTH aspect occupies in transfer data.
    ///
    /// Per the Vulkan copy rules the DEPTH plane of a depth/stencil image is
    /// sized by its depth texel alone — `D16_UNORM` takes 2, every other depth
    /// format takes 4 — and the STENCIL plane takes 1. `format_size` cannot
    /// stand in for this: it reports a whole-format number (8 for
    /// `D32_SFLOAT_S8_UINT`), which is neither plane's transfer size, so
    /// dual-aspect copies cannot reuse it.
    fn depth_plane_bytes_per_texel(format: crate::types::Format) -> u32 {
        if format == crate::types::Format::D16_UNORM {
            2
        } else {
            4
        }
    }

    /// The buffer planes a copy of this format moves, in order.
    ///
    /// The upload data contract follows this list plane by plane: every mip of
    /// the first plane, then every mip of the second. Depth and stencil always
    /// travel as separate regions — one `BufferImageCopy` naming both aspects
    /// is not what the copy rules define, and a single stride cannot describe
    /// two aspects of different texel sizes anyway (Bug №177: the upload used
    /// to name `DEPTH | STENCIL` in one region and size the data with
    /// `format_size`, which for `D32_SFLOAT_S8_UINT` is 8 bytes per texel —
    /// double the depth plane, no stencil plane, an invalid layout).
    ///
    /// `None` for the compressed formats: a texel size cannot describe a
    /// block, and this backend refuses those uploads outright.
    pub(super) fn copy_planes_for(
        format: crate::types::Format,
    ) -> Option<Vec<(vk::ImageAspectFlags, u32)>> {
        if format.is_depth() && format.is_stencil() {
            return Some(vec![
                (
                    vk::ImageAspectFlags::DEPTH,
                    Self::depth_plane_bytes_per_texel(format),
                ),
                (vk::ImageAspectFlags::STENCIL, 1),
            ]);
        }
        if format.is_depth() {
            return Some(vec![(
                vk::ImageAspectFlags::DEPTH,
                Self::depth_plane_bytes_per_texel(format),
            )]);
        }
        if format.is_stencil() {
            return Some(vec![(vk::ImageAspectFlags::STENCIL, 1)]);
        }
        let bpp = Self::bytes_per_texel(format)?;
        Some(vec![(vk::ImageAspectFlags::COLOR, bpp)])
    }

    /// The copy regions and the total staged size for an upload of this shape.
    ///
    /// `mip_dims` carries the mip extents in order (the caller takes them from
    /// the texture). Each region names exactly one aspect; per plane the rows
    /// are 4-byte aligned, the same stride the code has always staged. The
    /// planes are laid out back to back: the DEPTH plane's mips first, then
    /// the STENCIL plane's.
    ///
    /// Pure on purpose, so the offsets are unit-testable without a device.
    pub(super) fn texture_upload_regions(
        format: crate::types::Format,
        mip_dims: &[(u32, u32, u32)],
        array_layers: u32,
    ) -> RhiResult<(Vec<vk::BufferImageCopy>, u64)> {
        let planes = Self::copy_planes_for(format).ok_or_else(|| {
            RhiError::NotSupported(format!("unsupported upload format {format:?}"))
        })?;
        let layers = array_layers.max(1);
        let mut regions: Vec<vk::BufferImageCopy> = Vec::new();
        let mut total: u64 = 0;
        // The data contract, in this order: plane, mip, layer. One copy
        // region per (plane, mip, layer) because each region names one array
        // layer; a single-layer texture produces exactly the regions it did
        // before the layer loop existed.
        for &(aspect, bpp) in &planes {
            let mut plane_offset = total;
            for (mip, &(w, h, d)) in mip_dims.iter().enumerate() {
                let row_pitch = align_up(w as u64 * bpp as u64, 4);
                let layer_size = row_pitch * h as u64 * d as u64;
                for layer in 0..layers {
                    regions.push(vk::BufferImageCopy {
                        buffer_offset: plane_offset,
                        buffer_row_length: (row_pitch / bpp as u64) as u32,
                        buffer_image_height: 0,
                        image_subresource: vk::ImageSubresourceLayers {
                            aspect_mask: aspect,
                            mip_level: mip as u32,
                            base_array_layer: layer,
                            layer_count: 1,
                        },
                        image_offset: vk::Offset3D::default(),
                        image_extent: vk::Extent3D {
                            width: w,
                            height: h,
                            depth: d,
                        },
                    });
                    plane_offset += layer_size;
                }
            }
            total = plane_offset;
        }
        Ok((regions, total))
    }

    fn download_texture_with_vk_layout(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
        old_layout: vk::ImageLayout,
        update_tracker: bool,
    ) -> RhiResult<Vec<u8>> {
        let Some(backend) = texture.backend() else {
            return Err(RhiError::BackendError("texture has no GPU backing".into()));
        };
        let planes = Self::copy_planes_for(texture.format()).ok_or_else(|| {
            RhiError::NotSupported(format!(
                "downloads for texture format {:?} are not supported",
                texture.format()
            ))
        })?;
        // Bug #177: the readback plane follows the FORMAT, not the usage
        // flags. `is_depth_stencil()` is a usage predicate, so a depth format
        // without the attachment usage took the COLOR branch (an invalid
        // aspect for a depth image) and `S8_UINT` took DEPTH. The first plane
        // of the copy planes is the one the readback returns: DEPTH for a
        // depth format, STENCIL for a stencil-only one, COLOR otherwise. Its
        // size is the plane's transfer size - 4 bytes per texel for D32S8's
        // depth plane, not format_size's whole-format 8 - so the readback
        // returns that plane and nothing else.
        let (aspect, plane_bpp) = planes[0];
        // Barriers describe the whole image subresource, not one copy plane.
        // For D32S8 without separateDepthStencilLayouts the range must name
        // both aspects even though the copy below returns only the depth plane.
        let barrier_aspects = planes
            .iter()
            .fold(vk::ImageAspectFlags::empty(), |mask, &(a, _)| mask | a);
        let bpp = plane_bpp as u64;
        let (width, height, depth) = texture.mip_size(mip_level);
        let row_pitch = align_up(width as u64 * bpp, 4);
        let total = row_pitch
            .checked_mul(height as u64)
            .and_then(|v| v.checked_mul(depth as u64))
            .ok_or_else(|| RhiError::BackendError("texture download size overflow".into()))?;
        if total == 0 {
            return Ok(Vec::new());
        }

        let image = vk::Image::from_raw(backend.handle);
        let (staging, staging_alloc, ptr, staging_size, staging_usage) =
            self.create_staging_buffer(total, vk::BufferUsageFlags::TRANSFER_DST)?;
        let _staging_guard = StagingBufferGuard {
            device: self,
            buffer: staging,
            alloc: staging_alloc,
            size: staging_size,
            usage: staging_usage,
            armed: true,
        };

        let (src_access, src_stage) = match old_layout {
            l if l == vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
                vk::AccessFlags::COLOR_ATTACHMENT_WRITE,
                vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
            ),
            l if l == vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => (
                vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
            ),
            l if l == vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL => (
                vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE | vk::AccessFlags::SHADER_READ,
                vk::PipelineStageFlags::LATE_FRAGMENT_TESTS
                    | vk::PipelineStageFlags::FRAGMENT_SHADER,
            ),
            l if l == vk::ImageLayout::TRANSFER_DST_OPTIMAL => (
                vk::AccessFlags::TRANSFER_WRITE,
                vk::PipelineStageFlags::TRANSFER,
            ),
            l if l == vk::ImageLayout::TRANSFER_SRC_OPTIMAL => (
                vk::AccessFlags::TRANSFER_READ,
                vk::PipelineStageFlags::TRANSFER,
            ),
            l if l == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
                vk::AccessFlags::SHADER_READ,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            ),
            l if l == vk::ImageLayout::PRESENT_SRC_KHR => (
                vk::AccessFlags::empty(),
                vk::PipelineStageFlags::BOTTOM_OF_PIPE,
            ),
            _ => (
                vk::AccessFlags::SHADER_WRITE,
                vk::PipelineStageFlags::FRAGMENT_SHADER,
            ),
        };

        let result = self.submit_one_shot(|cb| {
            unsafe {
                let barrier = vk::ImageMemoryBarrier {
                    src_access_mask: src_access,
                    dst_access_mask: vk::AccessFlags::TRANSFER_READ,
                    old_layout,
                    new_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    image,
                    subresource_range: vk::ImageSubresourceRange {
                        aspect_mask: barrier_aspects,
                        base_mip_level: mip_level,
                        level_count: 1,
                        base_array_layer: array_layer,
                        layer_count: 1,
                    },
                    ..Default::default()
                };
                self.device.cmd_pipeline_barrier(
                    cb,
                    src_stage,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    std::slice::from_ref(&barrier),
                );
                let region = vk::BufferImageCopy {
                    buffer_offset: 0,
                    buffer_row_length: (row_pitch / bpp) as u32,
                    buffer_image_height: 0,
                    image_subresource: vk::ImageSubresourceLayers {
                        aspect_mask: aspect,
                        mip_level,
                        base_array_layer: array_layer,
                        layer_count: 1,
                    },
                    image_offset: vk::Offset3D::default(),
                    image_extent: vk::Extent3D {
                        width,
                        height,
                        depth,
                    },
                };
                self.device.cmd_copy_image_to_buffer(
                    cb,
                    image,
                    vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                    staging,
                    &[region],
                );
                // Bug №375: the readback reads staging from the host; the
                // dependency has to name the host stage.
                let (transfer_stage, host_stage, to_host) =
                    staging_download_barrier(staging, total);
                self.device.cmd_pipeline_barrier(
                    cb,
                    transfer_stage,
                    host_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[to_host],
                    &[],
                );
                if old_layout != vk::ImageLayout::TRANSFER_SRC_OPTIMAL {
                    let (dst_access, dst_stage) = match old_layout {
                        l if l == vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL => (
                            vk::AccessFlags::COLOR_ATTACHMENT_WRITE
                                | vk::AccessFlags::COLOR_ATTACHMENT_READ,
                            vk::PipelineStageFlags::COLOR_ATTACHMENT_OUTPUT,
                        ),
                        l if l == vk::ImageLayout::DEPTH_STENCIL_ATTACHMENT_OPTIMAL => (
                            vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ
                                | vk::AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
                            vk::PipelineStageFlags::EARLY_FRAGMENT_TESTS
                                | vk::PipelineStageFlags::LATE_FRAGMENT_TESTS,
                        ),
                        l if l == vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL => (
                            vk::AccessFlags::SHADER_READ,
                            vk::PipelineStageFlags::FRAGMENT_SHADER,
                        ),
                        l if l == vk::ImageLayout::PRESENT_SRC_KHR => (
                            vk::AccessFlags::empty(),
                            vk::PipelineStageFlags::BOTTOM_OF_PIPE,
                        ),
                        _ => (
                            vk::AccessFlags::MEMORY_READ | vk::AccessFlags::MEMORY_WRITE,
                            vk::PipelineStageFlags::ALL_COMMANDS,
                        ),
                    };
                    let restore = vk::ImageMemoryBarrier {
                        src_access_mask: vk::AccessFlags::TRANSFER_READ,
                        dst_access_mask: dst_access,
                        old_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                        new_layout: old_layout,
                        src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                        dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                        image,
                        subresource_range: vk::ImageSubresourceRange {
                            aspect_mask: barrier_aspects,
                            base_mip_level: mip_level,
                            level_count: 1,
                            base_array_layer: array_layer,
                            layer_count: 1,
                        },
                        ..Default::default()
                    };
                    self.device.cmd_pipeline_barrier(
                        cb,
                        vk::PipelineStageFlags::TRANSFER,
                        dst_stage,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        std::slice::from_ref(&restore),
                    );
                }
            }
            Ok(())
        });
        result?;

        // Bug #644: the tracker must name the layout the image is really in.
        // A readback is a transient transfer: the copy needs
        // `TRANSFER_SRC_OPTIMAL`, then the same command buffer restores the
        // image to the layout it found. Leaving it in `TRANSFER_SRC_OPTIMAL`
        // made the next render pass submit against a layout the validator
        // still considered a transfer source (VUID-vkCmdDraw-None-09600),
        // because the render pass declares its own initial layout and does
        // not consult this tracker.
        //
        // The restore covers one subresource window, so the statement is about
        // that window. A whole-image note here used to erase the per-mip /
        // per-layer facts of every other subresource: after reading mip 0 the
        // tracker claimed the whole image was in mip 0's layout, and the next
        // barrier for mip 1 named a layout it never left.
        if update_tracker {
            let desc = texture.desc();
            self.note_image_window(
                backend.handle,
                old_layout,
                super::aspect_key_from_vk(barrier_aspects),
                Self::aspect_key_bits(crate::types::TextureAspectFlags::empty(), desc.format),
                mip_level,
                1,
                array_layer,
                1,
                desc.mip_levels,
                desc.array_layers,
            );
        }

        self.allocator.invalidate(&staging_alloc, total)?;
        let raw = unsafe { std::slice::from_raw_parts(ptr, total as usize) };
        let tight_row = width as usize * bpp as usize;
        let mut out = Vec::with_capacity(tight_row * height as usize * depth as usize);
        for z in 0..depth as usize {
            for y in 0..height as usize {
                let start = (z * height as usize + y) * row_pitch as usize;
                out.extend_from_slice(&raw[start..start + tight_row]);
            }
        }
        Ok(out)
    }

    pub(super) fn upload_buffer(&self, buffer: &Buffer, data: &[u8]) -> RhiResult<()> {
        let Some(gpu) = buffer.backend() else {
            return Err(RhiError::BackendError("buffer has no GPU backing".into()));
        };
        if data.len() as u64 > buffer.size() {
            return Err(RhiError::BackendError(format!(
                "upload size {} exceeds buffer size {}",
                data.len(),
                buffer.size()
            )));
        }
        // V11: nothing to upload. A zero-length flush is
        // VUID-VkMappedMemoryRange-size-00685 ("size must be greater than 0"),
        // and the device-local path would ask for a zero-sized staging buffer,
        // which `create_staging_buffer` refuses anyway. Returning here is the
        // only outcome that is both valid and a no-op.
        if data.is_empty() {
            return Ok(());
        }
        if gpu.mapped != 0 {
            // SAFETY: gpu.mapped points into a live device memory mapping created by this allocator
            // (not freed elsewhere); data.len() was checked <= buffer.size() above (mapped region covers buffer).
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), gpu.mapped as *mut u8, data.len());
            }
            // Without this the device may read the previous contents of the
            // range: fine on a coherent integrated heap, stale on a discrete
            // card, where host writes only reach the GPU after a flush.
            let alloc = VulkanAllocation {
                memory: vk::DeviceMemory::from_raw(gpu.memory),
                offset: gpu.memory_offset,
                size: gpu.alloc_size,
                memory_type_index: gpu.memory_type_index,
                mapped_ptr: gpu.mapped,
            };
            self.allocator.flush(&alloc, data.len() as u64)?;
            return Ok(());
        }

        // Device-local buffer: upload through a host-visible staging buffer.
        if !buffer.supports_transfer() {
            return Err(RhiError::BackendError(
                "buffer memory is not host mapped and the buffer lacks transfer usage".into(),
            ));
        }
        let (staging, staging_alloc, ptr, staging_size, staging_usage) =
            self.create_staging_buffer(data.len() as u64, vk::BufferUsageFlags::TRANSFER_SRC)?;
        let _staging_guard = StagingBufferGuard {
            device: self,
            buffer: staging,
            alloc: staging_alloc,
            size: staging_size,
            usage: staging_usage,
            armed: true,
        };
        // SAFETY: ptr points into live device memory mapping (from create_staging_buffer), large enough for data.len().
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        }
        self.allocator.flush(&staging_alloc, data.len() as u64)?;
        let dst = vk::Buffer::from_raw(gpu.handle);
        // V5: the copy is bracketed by the two dependencies it needs, and the
        // upload used to record it with neither.
        //
        // Before the copy, the staging contents are *host* writes: without a
        // HOST_WRITE -> TRANSFER_READ dependency the transfer may read the
        // buffer before the writes are visible, even though they were flushed.
        //
        // After the copy, the destination holds TRANSFER_WRITE data that the
        // next user reads according to the buffer's usage (vertex fetch,
        // index fetch, uniform/storage reads, indirect fetch, another copy).
        // `buffer_use` derives that scope from the usage flags, so the write
        // is visible to every purpose the buffer was created for.
        let (dst_stage, dst_access) = convert::buffer_use(buffer.desc().usage);
        self.submit_one_shot(|cb| {
            // SAFETY: cb is a valid command buffer in recording state (owned by this device); staging
            // and dst are valid buffers on this device; region covers full valid range of both buffers.
            unsafe {
                let (host_stage, transfer_stage, to_transfer) =
                    staging_upload_barrier(staging, data.len() as u64);
                self.device.cmd_pipeline_barrier(
                    cb,
                    host_stage,
                    transfer_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[to_transfer],
                    &[],
                );
                let region = vk::BufferCopy {
                    src_offset: 0,
                    dst_offset: 0,
                    size: data.len() as u64,
                };
                self.device.cmd_copy_buffer(cb, staging, dst, &[region]);
                let to_use = vk::BufferMemoryBarrier {
                    src_access_mask: vk::AccessFlags::TRANSFER_WRITE,
                    dst_access_mask: dst_access,
                    src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    buffer: dst,
                    offset: 0,
                    size: data.len() as u64,
                    ..Default::default()
                };
                self.device.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::TRANSFER,
                    dst_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[to_use],
                    &[],
                );
            }
            Ok(())
        })
    }

    pub(super) fn upload_texture(&self, texture: &Texture, data: &[u8]) -> RhiResult<()> {
        texture.desc().validate()?;
        let Some(gpu) = texture.backend() else {
            return Err(RhiError::BackendError(
                "texture has no GPU image backing".into(),
            ));
        };
        if !texture
            .desc()
            .usage
            .contains(crate::types::TextureUsage::TRANSFER_DST)
        {
            return Err(RhiError::ValidationError(format!(
                "texture upload requires TRANSFER_DST usage; {:?} was created without it",
                texture.format()
            )));
        }
        let mip_dims: Vec<(u32, u32, u32)> = (0..texture.mip_levels())
            .map(|m| texture.mip_size(m))
            .collect();
        let (regions, total) =
            Self::texture_upload_regions(texture.format(), &mip_dims, texture.array_layers())?;

        // Bug №177: the size is the plane contract, exactly — data larger than
        // the planes is refused with the same message, because a bigger buffer
        // means the caller believes a different layout than the one this
        // backend copies planes for, and copy-completing half of it silently
        // is how misaligned data gets into a depth image.
        if data.len() as u64 != total {
            return Err(RhiError::BackendError(format!(
                "texture upload data size mismatch: {} bytes, {total} needed for \
                 {:?} ({} mips, {} layer(s)); the contract is plane-ordered — \
                 DEPTH plane first, then STENCIL plane, and within a plane mip \
                 levels, each layer of a mip one after another",
                data.len(),
                texture.format(),
                texture.mip_levels(),
                texture.array_layers()
            )));
        }
        let range_aspect_mask = Self::copy_planes_for(texture.format())
            .map(|planes| {
                planes
                    .iter()
                    .fold(vk::ImageAspectFlags::empty(), |m, &(a, _)| m | a)
            })
            .unwrap_or_else(vk::ImageAspectFlags::empty);

        let image = vk::Image::from_raw(gpu.handle);
        let range = vk::ImageSubresourceRange {
            aspect_mask: range_aspect_mask,
            base_mip_level: 0,
            level_count: texture.mip_levels(),
            base_array_layer: 0,
            layer_count: texture.array_layers(),
        };
        let (staging, staging_alloc, ptr, staging_size, staging_usage) =
            self.create_staging_buffer(total, vk::BufferUsageFlags::TRANSFER_SRC)?;
        let _staging_guard = StagingBufferGuard {
            device: self,
            buffer: staging,
            alloc: staging_alloc,
            size: staging_size,
            usage: staging_usage,
            armed: true,
        };
        // SAFETY: ptr points into live staging buffer mapping, large enough for `total` bytes (checked above).
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, total as usize);
        }
        self.allocator.flush(&staging_alloc, total)?;
        let sampled = texture.is_sampled();
        let result = self.submit_one_shot(|cb| {
            // SAFETY: cb valid, in recording state; image valid and owned by this device; layout
            // transitions match the copy (UNDEFINED->TRANSFER_DST before copy, ->SHADER_READ after if sampled).
            unsafe {
                // Bug №375: the texture upload reads host-written staging data,
                // and unlike `upload_buffer` it had no HOST -> TRANSFER
                // dependency before the copy.
                let (host_stage, transfer_stage, staging_barrier) =
                    staging_upload_barrier(staging, total);
                self.device.cmd_pipeline_barrier(
                    cb,
                    host_stage,
                    transfer_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[staging_barrier],
                    &[],
                );
                let to_transfer = vk::ImageMemoryBarrier {
                    src_access_mask: vk::AccessFlags::empty(),
                    dst_access_mask: vk::AccessFlags::TRANSFER_WRITE,
                    old_layout: vk::ImageLayout::UNDEFINED,
                    new_layout: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    image,
                    subresource_range: range,
                    ..Default::default()
                };
                self.device.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::TOP_OF_PIPE,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[],
                    &[to_transfer],
                );
                self.device.cmd_copy_buffer_to_image(
                    cb,
                    staging,
                    image,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    &regions,
                );
                if sampled {
                    let to_sampled = vk::ImageMemoryBarrier {
                        src_access_mask: vk::AccessFlags::TRANSFER_WRITE,
                        dst_access_mask: vk::AccessFlags::SHADER_READ,
                        old_layout: vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                        new_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                        src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                        dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                        image,
                        subresource_range: range,
                        ..Default::default()
                    };
                    self.device.cmd_pipeline_barrier(
                        cb,
                        vk::PipelineStageFlags::TRANSFER,
                        vk::PipelineStageFlags::FRAGMENT_SHADER,
                        vk::DependencyFlags::empty(),
                        &[],
                        &[],
                        &[to_sampled],
                    );
                }
            }
            Ok(())
        });
        // Bug #644: the tracker has to know where the image ended up.
        //
        // The two barriers above are written straight into the command buffer,
        // so they never pass through `note_layout_transitions` — the tracker
        // still said `UNDEFINED` for a texture that had just been uploaded.
        // `download_texture` reads the tracked layout, so a readback right
        // after an upload built a barrier with `oldLayout = UNDEFINED`, which
        // discards the contents: the readback returned nothing at all.
        //
        // The layout recorded is the one the upload ended in: a sampled image
        // is left in `SHADER_READ_ONLY_OPTIMAL` for the sampler to read, and
        // anything else stays in `TRANSFER_DST_OPTIMAL`.
        if result.is_ok() {
            self.note_image_layout(
                gpu.handle,
                if sampled {
                    vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                } else {
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL
                },
            );
        }
        result
    }

    pub(super) fn invalidate_mapped_buffer(&self, buffer: &Buffer) -> RhiResult<()> {
        let Some(backend) = buffer.backend() else {
            return Ok(());
        };
        if backend.mapped == 0 {
            return Ok(());
        }
        let alloc = VulkanAllocation {
            memory: vk::DeviceMemory::from_raw(backend.memory),
            offset: backend.memory_offset,
            size: backend.alloc_size,
            memory_type_index: backend.memory_type_index,
            mapped_ptr: backend.mapped,
        };
        self.allocator.invalidate(&alloc, buffer.size())
    }

    pub(super) fn download_buffer(
        &self,
        buffer: &Buffer,
        offset: u64,
        size: u64,
    ) -> RhiResult<Vec<u8>> {
        let Some(backend) = buffer.backend() else {
            return Err(RhiError::BackendError("buffer has no GPU backing".into()));
        };
        if size == 0 {
            return Ok(Vec::new());
        }
        if offset
            .checked_add(size)
            .is_none_or(|end| end > buffer.size())
        {
            return Err(RhiError::BackendError(format!(
                "download range {}..{} exceeds buffer size {}",
                offset,
                offset + size,
                buffer.size()
            )));
        }
        let src = vk::Buffer::from_raw(backend.handle);
        let (staging, staging_alloc, ptr, staging_size, staging_usage) =
            self.create_staging_buffer(size, vk::BufferUsageFlags::TRANSFER_DST)?;
        let _staging_guard = StagingBufferGuard {
            device: self,
            buffer: staging,
            alloc: staging_alloc,
            size: staging_size,
            usage: staging_usage,
            armed: true,
        };
        let result = self.submit_one_shot(|cb| {
            // SAFETY: cb valid, in recording state; src and staging are valid buffers on this device;
            // barrier covers the exact [offset, offset+size) range being copied, which was bounds-checked above.
            unsafe {
                // V6: `TOP_OF_PIPE` with an empty source access mask is not a
                // dependency on anything: it orders the copy against nothing,
                // so it can read the buffer while an earlier write is still
                // in flight. The writer is not known here (a previous frame,
                // a compute dispatch, an upload), hence `ALL_COMMANDS` with
                // `MEMORY_WRITE`, which covers every write stage there is.
                let barrier = vk::BufferMemoryBarrier {
                    src_access_mask: vk::AccessFlags::MEMORY_WRITE,
                    dst_access_mask: vk::AccessFlags::TRANSFER_READ,
                    src_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    dst_queue_family_index: vk::QUEUE_FAMILY_IGNORED,
                    buffer: src,
                    offset,
                    size,
                    ..Default::default()
                };
                self.device.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::ALL_COMMANDS,
                    vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[barrier],
                    &[],
                );
                let region = vk::BufferCopy {
                    src_offset: offset,
                    dst_offset: 0,
                    size,
                };
                self.device.cmd_copy_buffer(cb, src, staging, &[region]);
                // Bug №375: the host reads the staging buffer right after the
                // fence; name that dependency instead of relying on the fence's
                // implicit availability.
                let (transfer_stage, host_stage, to_host) = staging_download_barrier(staging, size);
                self.device.cmd_pipeline_barrier(
                    cb,
                    transfer_stage,
                    host_stage,
                    vk::DependencyFlags::empty(),
                    &[],
                    &[to_host],
                    &[],
                );
            }
            Ok(())
        });
        result?;
        // The device wrote this range; without an invalidate the host may read the
        // contents the range held before the copy.
        self.allocator.invalidate(&staging_alloc, size)?;
        // SAFETY: ptr is the live mapped pointer from create_staging_buffer, covering `size` bytes;
        // to_vec() copies out before staging buffer is destroyed by the guard.
        let data = unsafe { std::slice::from_raw_parts(ptr, size as usize) }.to_vec();
        Ok(data)
    }

    pub(super) fn download_texture(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
    ) -> RhiResult<Vec<u8>> {
        let Some(backend) = texture.backend() else {
            return Err(RhiError::BackendError("texture has no GPU backing".into()));
        };
        // The window's layout, not the whole image's: a mixed image can still
        // have a uniform subresource, and that is the one being read.
        let aspect_key = Self::copy_planes_for(texture.format())
            .and_then(|planes| planes.first().copied())
            .map(|(aspects, _)| super::aspect_key_from_vk(aspects))
            .unwrap_or_default();
        let old_layout = self
            .image_window_layout(backend.handle, aspect_key, mip_level, array_layer)
            .ok_or_else(|| {
                RhiError::BackendError(
                    "cannot download a texture whose layout is not tracked: the backend \
                     does not know what layout this image is in, and guessing from its \
                     usage flags produces an invalid barrier. Images created through this \
                     device are tracked; images adopted from elsewhere (swapchain) are \
                     not, and must be transitioned by the caller first. Use \
                     download_texture_with_layout for externally-owned images when the \
                     caller knows the current layout."
                        .into(),
                )
            })?;
        self.download_texture_with_vk_layout(texture, mip_level, array_layer, old_layout, true)
    }

    pub(super) fn download_texture_with_layout(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
        layout: crate::resource::TextureLayout,
    ) -> RhiResult<Vec<u8>> {
        let vk_layout = convert::texture_layout(layout);
        // If the backend tracks this image, keep tracker consistent. For
        // externally-owned/untracked images (swapchain), caller owns layout.
        // The check is "is this image tracked at all", not "does it have one
        // whole-image layout": a mixed image still has a known window, and the
        // readback now updates exactly that window.
        let tracked = texture
            .backend()
            .is_some_and(|b| self.layout_state(b.handle).is_some());
        self.download_texture_with_vk_layout(texture, mip_level, array_layer, vk_layout, tracked)
    }
}
