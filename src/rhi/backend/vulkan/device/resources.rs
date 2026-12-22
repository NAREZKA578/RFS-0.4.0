//! Buffer, texture, view, sampler and shader-module creation.

use super::tracking::TrackedKind;
use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::convert;
use crate::backend::vulkan::instance::vk_fail;
use crate::backend::vulkan::memory::use_dedicated_allocation;
use crate::error::{RhiError, RhiResult};
use crate::resource::{
    Buffer, BufferDesc, GpuResource, Sampler, SamplerDesc, Texture, TextureDesc, TextureView,
    TextureViewDesc,
};
use crate::shader::module::{ShaderFormat, ShaderModule, ShaderModuleDesc};
use crate::types::{BufferUsage, SharingMode};
use ash::vk;
use ash::vk::Handle;

impl VulkanLogicalDeviceResource {
    /// A buffer's memory requirements and whether they demand dedicated memory
    /// (#720).
    ///
    /// `VkMemoryDedicatedRequirements` only comes back through the `…2`
    /// entry point, which is Vulkan 1.1 core; the instance requests 1.3. The
    /// boolean is the allocator policy's answer (requirement always, mere
    /// preference only for objects too large to amortise).
    fn buffer_memory_requirements(&self, buffer: vk::Buffer) -> (vk::MemoryRequirements, bool) {
        let mut dedicated = vk::MemoryDedicatedRequirements::default();
        let mut out = vk::MemoryRequirements2 {
            p_next: &mut dedicated as *mut _ as *mut std::ffi::c_void,
            ..Default::default()
        };
        let info = vk::BufferMemoryRequirementsInfo2 {
            buffer,
            ..Default::default()
        };
        // SAFETY: buffer is a valid buffer on this device; `out` is a live local
        // with a valid pNext chain the driver may fill.
        unsafe { self.device.get_buffer_memory_requirements2(&info, &mut out) };
        let requirements = out.memory_requirements;
        let dedicated = use_dedicated_allocation(
            dedicated.requires_dedicated_allocation != 0,
            dedicated.prefers_dedicated_allocation != 0,
            requirements.size,
        );
        (requirements, dedicated)
    }

    /// The image counterpart of [`buffer_memory_requirements`] (#720).
    fn image_memory_requirements(&self, image: vk::Image) -> (vk::MemoryRequirements, bool) {
        let mut dedicated = vk::MemoryDedicatedRequirements::default();
        let mut out = vk::MemoryRequirements2 {
            p_next: &mut dedicated as *mut _ as *mut std::ffi::c_void,
            ..Default::default()
        };
        let info = vk::ImageMemoryRequirementsInfo2 {
            image,
            ..Default::default()
        };
        // SAFETY: image is a valid image on this device; `out` is a live local
        // with a valid pNext chain the driver may fill.
        unsafe { self.device.get_image_memory_requirements2(&info, &mut out) };
        let requirements = out.memory_requirements;
        let dedicated = use_dedicated_allocation(
            dedicated.requires_dedicated_allocation != 0,
            dedicated.prefers_dedicated_allocation != 0,
            requirements.size,
        );
        (requirements, dedicated)
    }

    pub(super) fn create_buffer(&self, desc: &BufferDesc) -> RhiResult<Buffer> {
        desc.validate()
            .map_err(|e| RhiError::ValidationError(format!("invalid buffer description: {e}")))?;
        if desc.sharing_mode == SharingMode::Concurrent {
            return Err(RhiError::NotSupported(
                "concurrent buffer sharing is not supported for buffer creation".into(),
            ));
        }
        let create_info = vk::BufferCreateInfo {
            size: desc.size,
            usage: convert::buffer_usage(desc.usage),
            sharing_mode: vk::SharingMode::EXCLUSIVE,
            ..Default::default()
        };
        // SAFETY: device valid; buffer create info valid (size>0, usage flags consistent).
        let buffer = unsafe { self.device.create_buffer(&create_info, None) }
            .map_err(|e| vk_fail(e, "create buffer"))?;
        let (requirements, dedicated) = self.buffer_memory_requirements(buffer);
        let device_address = desc.usage.contains(BufferUsage::SHADER_DEVICE_ADDRESS);
        // #720: a resource whose requirements demand dedicated memory is bound
        // to a page of its own that names it; everything else suballocates.
        let alloc_result = if dedicated {
            self.allocator.allocate_dedicated(
                requirements.size,
                requirements.alignment.max(1),
                requirements.memory_type_bits,
                desc.memory_flags,
                device_address,
                vk::Image::null(),
                buffer,
            )
        } else {
            self.allocator.allocate(
                requirements.size,
                requirements.alignment.max(1),
                requirements.memory_type_bits,
                desc.memory_flags,
                device_address,
            )
        };
        let alloc = match alloc_result {
            Ok(alloc) => alloc,
            Err(e) => {
                unsafe { self.device.destroy_buffer(buffer, None) };
                return Err(RhiError::BufferCreationError(format!("{e}")));
            }
        };
        if let Err(e) = unsafe {
            self.device
                .bind_buffer_memory(buffer, alloc.memory, alloc.offset)
        } {
            unsafe { self.device.destroy_buffer(buffer, None) };
            self.allocator.free(&alloc);
            return Err(RhiError::BufferCreationError(format!("{e:?}")));
        }

        let mapped = if desc.is_host_mappable() {
            alloc.mapped_ptr
        } else {
            0usize
        };

        let mut out = Buffer::from_desc(desc.clone());
        out.set_backend(GpuResource {
            handle: buffer.as_raw(),
            memory: alloc.memory.as_raw(),
            memory_offset: alloc.offset,
            alloc_size: alloc.size,
            memory_type_index: alloc.memory_type_index,
            mapped,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::Buffer, buffer.as_raw(), Some(alloc));
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }

        if desc.usage.contains(BufferUsage::SHADER_DEVICE_ADDRESS) {
            let address_info = vk::BufferDeviceAddressInfo {
                buffer,
                ..Default::default()
            };
            // SAFETY: buffer is a valid buffer created earlier with SHADER_DEVICE_ADDRESS usage; device valid.
            let address = unsafe { self.device.get_buffer_device_address(&address_info) };
            if address != 0 {
                out.set_device_address(address);
            }
        }

        Ok(out)
    }

    pub(super) fn create_texture(&self, desc: &TextureDesc) -> RhiResult<Texture> {
        desc.validate()?;
        let vk_format = convert::format(desc.format).ok_or_else(|| {
            RhiError::NotSupported(format!("unsupported format {:?}", desc.format))
        })?;
        if desc.sharing_mode == SharingMode::Concurrent {
            return Err(RhiError::NotSupported(
                "concurrent texture sharing is not supported for texture creation".into(),
            ));
        }
        let mut image_flags = vk::ImageCreateFlags::empty();
        if desc.dimensions == crate::types::TextureDimensions::Cube {
            // Required for any Cube view of the image; without it the view is
            // rejected by the driver and the Cube dimension is unusable.
            image_flags |= vk::ImageCreateFlags::CUBE_COMPATIBLE;
        }
        let create_info = vk::ImageCreateInfo {
            flags: image_flags,
            image_type: convert::image_type(desc.dimensions),
            format: vk_format,
            extent: vk::Extent3D {
                width: desc.width,
                height: desc.height,
                depth: desc.depth,
            },
            mip_levels: desc.mip_levels,
            array_layers: desc.array_layers,
            samples: convert::sample_count(desc.sample_count),
            tiling: vk::ImageTiling::OPTIMAL,
            usage: convert::texture_usage(desc.usage),
            sharing_mode: vk::SharingMode::EXCLUSIVE,
            initial_layout: vk::ImageLayout::UNDEFINED,
            ..Default::default()
        };
        // SAFETY: device valid; image create info valid (extent>0, usage flags consistent, format supported).
        let image = unsafe { self.device.create_image(&create_info, None) }
            .map_err(|e| RhiError::TextureCreationError(format!("{e:?}")))?;
        let (requirements, dedicated) = self.image_memory_requirements(image);
        let required = crate::types::MemoryPropertyFlags::DEVICE_LOCAL;
        // #720: see create_buffer — a required dedicated allocation names the
        // image it belongs to.
        let alloc_result = if dedicated {
            self.allocator.allocate_dedicated(
                requirements.size,
                requirements.alignment.max(1),
                requirements.memory_type_bits,
                required,
                false,
                image,
                vk::Buffer::null(),
            )
        } else {
            self.allocator.allocate(
                requirements.size,
                requirements.alignment.max(1),
                requirements.memory_type_bits,
                required,
                false,
            )
        };
        let alloc = match alloc_result {
            Ok(alloc) => alloc,
            Err(e) => {
                unsafe { self.device.destroy_image(image, None) };
                return Err(RhiError::TextureCreationError(format!("{e}")));
            }
        };
        if let Err(e) = unsafe {
            self.device
                .bind_image_memory(image, alloc.memory, alloc.offset)
        } {
            unsafe { self.device.destroy_image(image, None) };
            self.allocator.free(&alloc);
            return Err(RhiError::TextureCreationError(format!("{e:?}")));
        }

        let mut out = Texture::from_desc(desc.clone());
        out.set_backend(GpuResource {
            handle: image.as_raw(),
            memory: alloc.memory.as_raw(),
            memory_offset: alloc.offset,
            alloc_size: alloc.size,
            memory_type_index: alloc.memory_type_index,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::Image, image.as_raw(), Some(alloc));
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn create_texture_view(
        &self,
        texture: &Texture,
        desc: &TextureViewDesc,
    ) -> RhiResult<TextureView> {
        desc.validate(texture)?;
        let Some(gpu) = texture.backend() else {
            return Err(RhiError::BackendError(
                "texture has no GPU image backing".into(),
            ));
        };
        // A format the caller named explicitly must never be silently swapped
        // for the texture's own: the view would then disagree with every
        // descriptor written from it. Only an absent request inherits.
        let format = match desc.format {
            Some(requested) => convert::format(requested).ok_or_else(|| {
                RhiError::NotSupported(format!(
                    "view format {requested:?} has no Vulkan equivalent"
                ))
            })?,
            None => convert::format(texture.format()).ok_or_else(|| {
                RhiError::NotSupported(format!(
                    "the texture's format {:?} has no Vulkan equivalent",
                    texture.format()
                ))
            })?,
        };

        // The neutral contract reads 0 as "everything that remains"; Vulkan has
        // no zero there and spells it VK_REMAINING_*. Passing 0 through was a
        // driver error for a view the core said was valid.
        let range = vk::ImageSubresourceRange {
            aspect_mask: convert::image_aspects(desc.aspects),
            base_mip_level: desc.base_mip_level,
            level_count: if desc.mip_level_count == 0 {
                vk::REMAINING_MIP_LEVELS
            } else {
                desc.mip_level_count
            },
            base_array_layer: desc.base_array_layer,
            layer_count: if desc.array_layer_count == 0 {
                vk::REMAINING_ARRAY_LAYERS
            } else {
                desc.array_layer_count
            },
        };
        let create_info = vk::ImageViewCreateInfo {
            image: vk::Image::from_raw(gpu.handle),
            view_type: convert::image_view_type(desc.view_type),
            format,
            components: vk::ComponentMapping::default(),
            subresource_range: range,
            ..Default::default()
        };
        // SAFETY: device valid; image view create info valid (image is a live image on this device,
        // view type/format/range compatible with image properties).
        let view = unsafe { self.device.create_image_view(&create_info, None) }.map_err(|e| {
            RhiError::TextureCreationError(format!("image view creation failed: {e:?}"))
        })?;

        let mut out = TextureView::from_parts(texture.clone(), desc.clone());
        out.set_backend(GpuResource {
            handle: view.as_raw(),
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::ImageView, view.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn create_sampler(&self, desc: &SamplerDesc) -> RhiResult<Sampler> {
        if !desc.is_valid() {
            return Err(RhiError::ValidationError(
                "invalid sampler description".into(),
            ));
        }
        // Anisotropy means *more than one* sample, so the predicate is `> 1.0`.
        //
        // It used to be `> 0.0`, which meant a sampler asked for one sample
        // (`max_anisotropy = 1.0`) still had anisotropy switched on — and
        // `max_anisotropy = 0.0` with anisotropy on is not a legal combination
        // at all.
        //
        // And the feature has to be enabled on the device: `samplerAnisotropy`
        // is off unless the caller asked for it (`Features::default()` has it
        // off), and a sampler with anisotropy on a device without the feature
        // is `VUID-VkSamplerCreateInfo-anisotropyEnable-01070`. So the request
        // is clamped to what the device can actually do, and the sampler stays
        // legal either way. Enabling the feature is the caller's decision;
        // producing an invalid sampler is nobody's.
        let anisotropy_requested = desc.max_anisotropy > 1.0;
        let anisotropy_enable = anisotropy_requested && self.sampler_anisotropy;
        let max_anisotropy = if anisotropy_enable {
            desc.max_anisotropy
        } else {
            1.0
        };
        // The LOD range clamped into the API's own domain, once: maxLod has the
        // VK_LOD_CLAMP_NONE ceiling and minLod must stay below it.
        let max_lod = desc.max_lod.min(vk::LOD_CLAMP_NONE);
        let min_lod = desc.min_lod.min(max_lod);
        let create_info = vk::SamplerCreateInfo {
            mag_filter: convert::filter(desc.mag_filter),
            min_filter: convert::filter(desc.min_filter),
            mipmap_mode: convert::mipmap_mode(desc.mipmap_mode),
            address_mode_u: convert::address_mode(desc.address_mode_u),
            address_mode_v: convert::address_mode(desc.address_mode_v),
            address_mode_w: convert::address_mode(desc.address_mode_w),
            mip_lod_bias: desc.mip_lod_bias,
            anisotropy_enable: anisotropy_enable as vk::Bool32,
            max_anisotropy,
            compare_enable: desc.compare_enable as vk::Bool32,
            compare_op: convert::compare_op(desc.compare_op),
            min_lod,
            // The API's ceiling, not the caller's: `SamplerDesc` defaults to
            // f32::MAX for "no mip limit", and VkSamplerCreateInfo.maxLod must
            // be <= VK_LOD_CLAMP_NONE (1000.0) or the driver is handed an
            // invalid sampler (VUID-VkSamplerCreateInfo-maxLod-01973).
            max_lod,
            border_color: convert::border_color(desc.border_color),
            unnormalized_coordinates: desc.unnormalized_coordinates as vk::Bool32,
            ..Default::default()
        };
        // SAFETY: device valid; sampler create info fields (filters, address modes, LOD range) valid.
        let sampler = unsafe { self.device.create_sampler(&create_info, None) }
            .map_err(|e| vk_fail(e, "create sampler"))?;
        let mut out = Sampler::from_desc(desc.clone());
        out.set_backend(GpuResource {
            handle: sampler.as_raw(),
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::Sampler, sampler.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }

    pub(super) fn create_shader_module(&self, desc: &ShaderModuleDesc) -> RhiResult<ShaderModule> {
        // Bug №960: this is a bytecode container only. The entry point is a
        // *pipeline stage* property in Vulkan (`p_name` at
        // `create_compute_pipeline` / graphics stages), not something the
        // module fixes, so `ShaderModuleDesc::entry_point` is not consumed
        // here. The D3D11 backend rejecting WGSL while this one accepts SPIR-V
        // is a documented contract difference between shader formats, not a
        // defect: changing it is a cross-backend API decision that belongs to
        // the owner.
        //
        // The magic is the truth: DXBC is refused whatever its label says, and
        // text labelled as SPIR-V is not accepted just because it has no
        // recognisable magic.
        if ShaderFormat::effective(&desc.code, desc.format) != ShaderFormat::SpirV {
            return Err(RhiError::NotSupported(format!(
                "unsupported shader format {:?}; only SpirV is accepted by the Vulkan backend",
                desc.format
            )));
        }
        if !desc.code.len().is_multiple_of(4) {
            return Err(RhiError::ShaderCompilationError(format!(
                "SPIR-V bytecode length {} is not a multiple of 4",
                desc.code.len()
            )));
        }
        if desc.code.len() < 4 {
            return Err(RhiError::ShaderCompilationError(format!(
                "SPIR-V bytecode is {} bytes, too short to hold a magic number",
                desc.code.len()
            )));
        }
        // The magic number. A length that happens to be a multiple of four is
        // not evidence that the bytes are SPIR-V: a GLSL source file whose
        // length is a multiple of four would pass the check above and be
        // handed to the driver, which rejects it much later and with a message
        // about the shader rather than about the bytes.
        //
        // Callers can hand in arbitrary bytes (the stub compiler used to pass
        // GLSL text through as "SPIR-V"), so this is not a hypothetical input.
        const SPIRV_MAGIC: u32 = 0x0723_0203;
        let magic = u32::from_le_bytes([desc.code[0], desc.code[1], desc.code[2], desc.code[3]]);
        if magic != SPIRV_MAGIC {
            return Err(RhiError::ShaderCompilationError(format!(
                "the bytes are not SPIR-V: the magic number is {magic:#010x}, expected \
                 {SPIRV_MAGIC:#010x}"
            )));
        }
        let words: Vec<u32> = desc
            .code
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect();
        let create_info = vk::ShaderModuleCreateInfo {
            code_size: words.len() * 4,
            p_code: words.as_ptr(),
            ..Default::default()
        };
        // SAFETY: device valid; SPIR-V bytecode in words is validated above (length multiple of 4);
        // p_code points to valid words vec that lives for duration of the call.
        let shader = unsafe { self.device.create_shader_module(&create_info, None) }
            .map_err(|e| vk_fail(e, "create shader module"))?;
        let mut out = ShaderModule::new(desc.clone());
        out.set_backend(GpuResource {
            handle: shader.as_raw(),
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        let (slot, generation) = self.track(TrackedKind::ShaderModule, shader.as_raw(), None);
        if let Some(b) = out.backend_mut() {
            b.slot = slot;
            b.generation = generation;
        }
        Ok(out)
    }
}
