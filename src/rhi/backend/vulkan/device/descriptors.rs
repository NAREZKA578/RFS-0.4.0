//! Descriptor set layouts, sets and writes, with their pre-driver validation.

use super::tracking::TrackedKind;
use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::convert;
use crate::backend::vulkan::instance::vk_fail;
use crate::descriptor::{
    DescriptorInfo, DescriptorSet, DescriptorSetLayout, DescriptorSetLayoutDesc, DescriptorWrite,
};
use crate::error::{RhiError, RhiResult};
use crate::resource::GpuResource;
use ash::vk;
use ash::vk::Handle;

impl VulkanLogicalDeviceResource {
    pub(super) fn create_descriptor_set_layout(
        &self,
        desc: &DescriptorSetLayoutDesc,
    ) -> RhiResult<DescriptorSetLayout> {
        let bindings: Vec<vk::DescriptorSetLayoutBinding> = desc
            .bindings
            .iter()
            .map(|b| vk::DescriptorSetLayoutBinding {
                binding: b.binding,
                descriptor_type: convert::descriptor_type(b.ty),
                descriptor_count: b.count,
                stage_flags: convert::shader_stage_flags(b.stages),
                ..Default::default()
            })
            .collect();
        let create_info = vk::DescriptorSetLayoutCreateInfo {
            binding_count: bindings.len() as u32,
            p_bindings: bindings.as_ptr(),
            ..Default::default()
        };
        // SAFETY: device valid; create_info valid (bindings list is live for call, descriptors/types valid).
        let layout = unsafe { self.device.create_descriptor_set_layout(&create_info, None) }
            .map_err(|e| vk_fail(e, "create descriptor set layout"))?;
        let mut out = DescriptorSetLayout::new(desc.clone());
        out.set_backend(GpuResource {
            handle: layout.as_raw(),
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) =
            self.track(TrackedKind::DescriptorSetLayout, layout.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn create_descriptor_set(
        &self,
        layout: &DescriptorSetLayout,
    ) -> RhiResult<DescriptorSet> {
        let Some(layout_backend) = layout.backend() else {
            return Err(RhiError::BackendError(
                "descriptor set layout has no GPU backing".into(),
            ));
        };
        let vk_layout = vk::DescriptorSetLayout::from_raw(layout_backend.handle);
        let mut sizes: Vec<vk::DescriptorPoolSize> = layout
            .bindings()
            .iter()
            .map(|b| vk::DescriptorPoolSize {
                ty: convert::descriptor_type(b.ty),
                descriptor_count: b.count,
            })
            .collect();
        if sizes.is_empty() {
            sizes.push(vk::DescriptorPoolSize {
                ty: vk::DescriptorType::UNIFORM_BUFFER,
                descriptor_count: 1,
            });
        }
        let pool_info = vk::DescriptorPoolCreateInfo {
            max_sets: 1,
            pool_size_count: sizes.len() as u32,
            p_pool_sizes: sizes.as_ptr(),
            ..Default::default()
        };
        // SAFETY: device valid; pool_info valid (sizes list is live for call, counts within limits).
        let pool = unsafe { self.device.create_descriptor_pool(&pool_info, None) }
            .map_err(|e| vk_fail(e, "create descriptor pool"))?;
        let alloc_info = vk::DescriptorSetAllocateInfo {
            descriptor_pool: pool,
            descriptor_set_count: 1,
            p_set_layouts: &vk_layout,
            ..Default::default()
        };
        // SAFETY: device and pool are valid; alloc_info valid (vk_layout is a live layout handle on this device).
        let vk_set = match unsafe { self.device.allocate_descriptor_sets(&alloc_info) } {
            Ok(mut sets) => match sets.pop() {
                Some(set) => set,
                None => {
                    // The pool was created for this one set; nothing owns it
                    // on the failure path, so it must be destroyed here.
                    // SAFETY: pool was created above, holds no sets.
                    unsafe { self.device.destroy_descriptor_pool(pool, None) };
                    return Err(RhiError::BackendError(
                        "allocate_descriptor_sets returned no set".into(),
                    ));
                }
            },
            Err(e) => {
                // Without this the pool leaks on every allocation failure;
                // it was created a few lines up and no set was handed out.
                // SAFETY: pool was created above, holds no sets.
                unsafe { self.device.destroy_descriptor_pool(pool, None) };
                return Err(vk_fail(e, "allocate descriptor set"));
            }
        };

        let mut out = DescriptorSet::new(layout.clone());
        out.set_backend(GpuResource {
            handle: vk_set.as_raw(),
            memory: pool.as_raw(),
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        // The pool owns the set: freeing the pool frees every set allocated from
        // it, so the set itself is tracked as zero-`object` rather than tracked
        // separately. Recording the pool is what actually stops the leak.
        //
        // The pool's generation is stored on the set besides its handle: a
        // release that only knows the handle cannot tell a live pool from a
        // stale one whose handle was reused.
        let (slot, generation) = self.track(TrackedKind::DescriptorPool, pool.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn write_descriptors(
        &self,
        set: &DescriptorSet,
        writes: &[DescriptorWrite],
    ) -> RhiResult<()> {
        let Some(set_backend) = set.backend() else {
            return Err(RhiError::BackendError(
                "descriptor set has no GPU backing".into(),
            ));
        };
        let dst_set = vk::DescriptorSet::from_raw(set_backend.handle);
        let mut buffer_infos: Vec<vk::DescriptorBufferInfo> = Vec::new();
        let mut image_infos: Vec<vk::DescriptorImageInfo> = Vec::new();
        let mut planned: Vec<(u32, u32, vk::DescriptorType, usize, usize)> = Vec::new();

        for write in writes {
            // The native target comes from `set`, but each write names its own
            // set. Ignoring that field applied writes to a set they were not
            // built for.
            if !write.dst_set.same_identity(set) {
                return Err(RhiError::ValidationError(format!(
                    "descriptor write for binding {} targets a different set",
                    write.dst_binding
                )));
            }
            let binding = set.layout().binding(write.dst_binding).ok_or_else(|| {
                RhiError::BackendError(format!(
                    "descriptor binding {} not declared in layout",
                    write.dst_binding
                ))
            })?;
            let ty = convert::descriptor_type(binding.ty);
            // The write has to stay inside the array the layout declares:
            // Vulkan validates dst_array_element + descriptor_count against
            // the binding's descriptorCount, but a failing update here is a
            // late, unclear VUID rather than a named error.
            if !array_write_fits(
                binding.count,
                write.dst_array_element,
                write.descriptors.len(),
            ) {
                return Err(RhiError::ValidationError(format!(
                    "descriptor write for binding {} covers array elements {}..{} but the \
                     binding declares {} descriptor(s)",
                    write.dst_binding,
                    write.dst_array_element,
                    write.dst_array_element as u64 + write.descriptors.len() as u64,
                    binding.count
                )));
            }
            for (i, info) in write.descriptors.iter().enumerate() {
                let array_element = write.dst_array_element + i as u32;
                // A write whose info does not match the binding's type is
                // refused by the driver with a VUID about the union member;
                // naming it here says which binding and which kind.
                if !info_is_compatible(info, ty) {
                    return Err(RhiError::ValidationError(format!(
                        "descriptor info {info:?} does not fit binding {} of type {ty:?}",
                        write.dst_binding
                    )));
                }
                match info {
                    DescriptorInfo::Buffer(buffer, offset, size) => {
                        let Some(b) = buffer.backend() else {
                            return Err(RhiError::BackendError(
                                "descriptor buffer has no GPU backing".into(),
                            ));
                        };
                        buffer_infos.push(vk::DescriptorBufferInfo {
                            buffer: vk::Buffer::from_raw(b.handle),
                            offset: *offset,
                            range: *size,
                        });
                        planned.push((
                            write.dst_binding,
                            array_element,
                            ty,
                            buffer_infos.len() - 1,
                            usize::MAX,
                        ));
                    }
                    DescriptorInfo::Sampler(sampler) => {
                        let sampler_handle = sampler
                            .backend()
                            .ok_or_else(|| {
                                RhiError::BackendError(
                                    "descriptor sampler has no GPU backing".into(),
                                )
                            })?
                            .handle;
                        image_infos.push(vk::DescriptorImageInfo {
                            sampler: vk::Sampler::from_raw(sampler_handle),
                            image_view: vk::ImageView::null(),
                            image_layout: vk::ImageLayout::UNDEFINED,
                        });
                        planned.push((
                            write.dst_binding,
                            array_element,
                            ty,
                            usize::MAX,
                            image_infos.len() - 1,
                        ));
                    }
                    DescriptorInfo::Texture(view, sampler) => {
                        let Some(v) = view.backend() else {
                            return Err(RhiError::BackendError(
                                "descriptor texture view has no GPU backing".into(),
                            ));
                        };
                        // A depth or stencil view is not an ordinary texture, and
                        // treating it as one is what the RHI could not do before.
                        //
                        // Two Vulkan rules meet here. The first is about the
                        // layout: an image with a depth format that is read by a
                        // shader lives in `DEPTH_STENCIL_READ_ONLY_OPTIMAL`,
                        // not in the layout every other sampled image uses. The
                        // second is about the sampler: a depth image may only be
                        // filtered by a comparison sampler, and a plain
                        // filtering sampler over it is
                        // `VUID-vkCmdDraw-None-08611`.
                        //
                        // The shadow map is exactly such an image - it is
                        // written as a depth attachment and read by the
                        // lighting shader - so without this the RHI had no
                        // way to express the one thing a shadow map is for.
                        let format = view.format();
                        let is_depth = format.is_depth() || format.is_stencil();
                        let image_layout = if ty == vk::DescriptorType::STORAGE_IMAGE {
                            // A storage image is read/written as storage, not
                            // sampled: Vulkan requires GENERAL here, and the
                            // sampled layouts are invalid for it.
                            vk::ImageLayout::GENERAL
                        } else if is_depth {
                            vk::ImageLayout::DEPTH_STENCIL_READ_ONLY_OPTIMAL
                        } else {
                            vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                        };
                        if let Some(s) = sampler {
                            if filters_a_depth_image(
                                is_depth,
                                s.is_comparison(),
                                s.desc().min_filter,
                                s.desc().mag_filter,
                            ) {
                                return Err(RhiError::BackendError(
                                    "a depth texture may only be sampled with a comparison sampler \
                                     or without filtering (VUID-vkCmdDraw-None-08611)"
                                        .into(),
                                ));
                            }
                        }
                        let sampler_handle = if let Some(s) = sampler {
                            s.backend()
                                .ok_or_else(|| {
                                    RhiError::BackendError(
                                        "descriptor sampler has no GPU backing".into(),
                                    )
                                })?
                                .handle
                        } else {
                            0
                        };
                        image_infos.push(vk::DescriptorImageInfo {
                            sampler: vk::Sampler::from_raw(sampler_handle),
                            image_view: vk::ImageView::from_raw(v.handle),
                            image_layout,
                        });
                        planned.push((
                            write.dst_binding,
                            array_element,
                            ty,
                            usize::MAX,
                            image_infos.len() - 1,
                        ));
                    }
                    DescriptorInfo::AccelerationStructure(_) => {
                        return Err(RhiError::NotSupported(
                            "acceleration structure descriptors are not supported yet".into(),
                        ));
                    }
                    DescriptorInfo::InlineUniformBlock(_) => {
                        return Err(RhiError::NotSupported(
                            "inline uniform block descriptors are not supported".into(),
                        ));
                    }
                }
            }
        }

        let vk_writes: Vec<vk::WriteDescriptorSet> = planned
            .iter()
            .map(|&(binding, array, ty, buf_idx, img_idx)| {
                let mut write = vk::WriteDescriptorSet {
                    dst_set,
                    dst_binding: binding,
                    dst_array_element: array,
                    descriptor_count: 1,
                    descriptor_type: ty,
                    ..Default::default()
                };
                if buf_idx != usize::MAX {
                    write.p_buffer_info = &buffer_infos[buf_idx] as *const _;
                } else if img_idx != usize::MAX {
                    write.p_image_info = &image_infos[img_idx] as *const _;
                }
                write
            })
            .collect();

        // SAFETY: device and dst_set are valid; vk_writes entries point into buffer_infos/image_infos
        // vecs that live for the duration of the call; buffer/image handles in infos are live resources.
        unsafe { self.device.update_descriptor_sets(&vk_writes, &[]) };
        Ok(())
    }
}

/// Whether a descriptor write stays inside the array the binding declares.
///
/// `dst_array_element + descriptors.len()` is checked with `checked_add` so a
/// huge array element cannot wrap into "fits".
pub(super) fn array_write_fits(binding_count: u32, dst_array_element: u32, count: usize) -> bool {
    (dst_array_element as usize)
        .checked_add(count)
        .is_some_and(|end| end <= binding_count as usize)
}

/// Whether a descriptor info union member fits the binding's Vulkan type.
///
/// Handing `pBufferInfo` to an image binding (or the reverse) is a driver-side
/// VUID about the wrong union member; refusing it here names the binding.
pub(super) fn info_is_compatible(info: &DescriptorInfo, ty: vk::DescriptorType) -> bool {
    use vk::DescriptorType as Vk;
    match info {
        // A texel buffer is addressed through a `VkBufferView`, not a
        // `VkBuffer`: `p_buffer_info` is the wrong union member for
        // UNIFORM/STORAGE_TEXEL_BUFFER. `DescriptorInfo` has no buffer-view
        // variant, so those types are refused rather than written wrongly.
        DescriptorInfo::Buffer(..) => matches!(
            ty,
            Vk::UNIFORM_BUFFER
                | Vk::STORAGE_BUFFER
                | Vk::UNIFORM_BUFFER_DYNAMIC
                | Vk::STORAGE_BUFFER_DYNAMIC
        ),
        DescriptorInfo::Sampler(_) => ty == Vk::SAMPLER,
        DescriptorInfo::Texture(..) => matches!(
            ty,
            Vk::SAMPLED_IMAGE
                | Vk::STORAGE_IMAGE
                | Vk::COMBINED_IMAGE_SAMPLER
                | Vk::INPUT_ATTACHMENT
        ),
        DescriptorInfo::AccelerationStructure(_) => ty == Vk::ACCELERATION_STRUCTURE_KHR,
        DescriptorInfo::InlineUniformBlock(_) => ty == Vk::INLINE_UNIFORM_BLOCK_EXT,
    }
}

/// Whether a sampler filters a depth/stencil image, which Vulkan forbids
/// unless it is a comparison sampler (`VUID-vkCmdDraw-None-08611`).
///
/// Both filters count: checking only `mag_filter` let `min_filter = Linear`
/// through.
pub(super) fn filters_a_depth_image(
    is_depth: bool,
    is_comparison: bool,
    min_filter: crate::FilterMode,
    mag_filter: crate::FilterMode,
) -> bool {
    is_depth
        && !is_comparison
        && (min_filter == crate::FilterMode::Linear || mag_filter == crate::FilterMode::Linear)
}

#[cfg(test)]
mod compatibility {
    use super::*;
    use crate::resource::{Buffer, BufferDesc};

    fn buffer_info() -> DescriptorInfo {
        DescriptorInfo::Buffer(Buffer::from_desc(BufferDesc::default()), 0, 8)
    }

    /// A `VkBuffer` cannot fill a texel-buffer binding: that one needs a
    /// `VkBufferView`, and writing `p_buffer_info` there is a driver VUID.
    #[test]
    fn a_buffer_does_not_fit_a_texel_buffer() {
        let info = buffer_info();
        assert!(!info_is_compatible(
            &info,
            vk::DescriptorType::UNIFORM_TEXEL_BUFFER
        ));
        assert!(!info_is_compatible(
            &info,
            vk::DescriptorType::STORAGE_TEXEL_BUFFER
        ));
        // Ordinary buffer bindings are still accepted.
        assert!(info_is_compatible(
            &info,
            vk::DescriptorType::UNIFORM_BUFFER
        ));
        assert!(info_is_compatible(
            &info,
            vk::DescriptorType::STORAGE_BUFFER
        ));
    }
}
