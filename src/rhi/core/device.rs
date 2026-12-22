//! Device and PhysicalDevice
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::backend::common::{BackendResource, ReleaseKind};
use crate::command::pass::render::{
    Framebuffer, FramebufferAttachment, FramebufferDesc, RenderPass, RenderPassDesc,
};
use crate::error::RhiResult;
use crate::pipeline::graphics::{GraphicsPipeline, GraphicsPipelineDesc};
use crate::present::{Swapchain, SwapchainRequest, WindowSurface};
use crate::resource::{
    AddressMode, Buffer, BufferDesc, FilterMode, Sampler, SamplerDesc, Texture, TextureDesc,
    TextureView, TextureViewDesc,
};
use crate::types::*;
use serde::{Deserialize, Serialize};

/// Physical device type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PhysicalDeviceType {
    Discrete,
    Integrated,
    Virtual,
    Cpu,
}

/// Memory properties
#[derive(Debug, Clone, Default)]
pub struct MemoryProperties {
    pub memory_types: Vec<MemoryType>,
    pub memory_heaps: Vec<MemoryHeap>,
}

/// Memory type
#[derive(Debug, Clone)]
pub struct MemoryType {
    pub flags: MemoryPropertyFlags,
    pub heap_index: u32,
}

/// Canonical physical-device memory heap metadata.
///
/// Bug №124: `rhi::memory::heap::MemoryHeap` is unified as a type alias to this
/// canonical shape (the former `index` field had no in-workspace users). The
/// `to_indexed`/`memory::heap::from_core` compatibility helpers remain for
/// source compatibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryHeap {
    pub size: u64,
    pub flags: MemoryHeapFlags,
}

impl MemoryHeap {
    /// Converts this canonical heap into the indexed allocator-oriented heap type.
    ///
    /// Bug №124: `memory::heap::MemoryHeap` is unified with this type; `index` is
    /// accepted for source compatibility and ignored.
    pub fn to_indexed(self, _index: u32) -> crate::memory::heap::MemoryHeap {
        self
    }
}

/// Queue family
#[derive(Debug, Clone)]
pub struct QueueFamily {
    pub index: u32,
    pub flags: QueueFlags,
    pub queue_count: u32,
    pub timestamp_valid_bits: u32,
    pub min_image_transfer_granularity: Extent3D,
}

/// Physical GPU device
#[derive(Debug, Clone)]
pub struct PhysicalDevice {
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub device_type: PhysicalDeviceType,
    pub features: Features,
    pub limits: Limits,
    pub memory_properties: MemoryProperties,
    pub queue_families: Vec<QueueFamily>,
}

impl PhysicalDevice {
    pub fn get_queue_family(&self, flags: QueueFlags) -> Option<&QueueFamily> {
        self.queue_families.iter().find(|q| q.flags.contains(flags))
    }
}

/// Queue
#[derive(Debug, Clone)]
pub struct Queue {
    pub family_index: u32,
    pub index: u32,
    pub flags: QueueFlags,
}

impl Queue {
    pub fn supports_graphics(&self) -> bool {
        self.flags.contains(QueueFlags::GRAPHICS)
    }
    pub fn supports_compute(&self) -> bool {
        self.flags.contains(QueueFlags::COMPUTE)
    }
    pub fn supports_transfer(&self) -> bool {
        self.flags.contains(QueueFlags::TRANSFER)
    }
}

/// Device creation description
#[derive(Debug, Clone, Default)]
pub struct DeviceDesc {
    pub features: Features,
    pub queue_family_indices: Vec<u32>,
    pub validation: bool,
}

/// A backend object that can be destroyed ahead of teardown. Bug №294.
///
/// A thin enum so one batch can mix kinds without exposing raw handles to the
/// render layer. See [`Device::release_many`].
pub enum Releasable<'a> {
    Texture(&'a Texture),
    TextureView(&'a TextureView),
    Framebuffer(&'a Framebuffer),
    Buffer(&'a crate::resource::Buffer),
    Sampler(&'a crate::resource::Sampler),
    ShaderModule(&'a crate::shader::module::ShaderModule),
    DescriptorSetLayout(&'a crate::descriptor::layout::DescriptorSetLayout),
    DescriptorSet(&'a crate::descriptor::set::DescriptorSet),

    RenderPass(&'a crate::command::pass::render::RenderPass),
    GraphicsPipeline(&'a crate::pipeline::GraphicsPipeline),
    ComputePipeline(&'a crate::pipeline::compute::ComputePipeline),
}

/// Logical device
pub struct Device {
    physical_device: PhysicalDevice,
    queues: Vec<Queue>,
    backend_resource: Option<Box<dyn BackendResource>>,
}

impl Device {
    pub fn from_parts(
        physical_device: PhysicalDevice,
        queues: Vec<Queue>,
        backend_resource: Box<dyn BackendResource>,
    ) -> Self {
        Self {
            physical_device,
            queues,
            backend_resource: Some(backend_resource),
        }
    }

    pub fn physical_device(&self) -> &PhysicalDevice {
        &self.physical_device
    }
    pub fn queues(&self) -> &[Queue] {
        &self.queues
    }
    pub fn graphics_queue(&self) -> Option<&Queue> {
        self.queues.iter().find(|q| q.supports_graphics())
    }
    pub fn backend_resource(&self) -> Option<&dyn BackendResource> {
        self.backend_resource.as_deref()
    }
    pub fn wait_idle(&self) -> RhiResult<()> {
        if let Some(backend_resource) = &self.backend_resource {
            backend_resource.wait_idle()
        } else {
            Ok(())
        }
    }

    /// Create a graphics pipeline from a description.
    ///
    /// Takes the render pass and the descriptor set layouts because the backend
    /// genuinely cannot build a pipeline without them: the subpass index and the
    /// attachment compatibility come from the pass, and the layout from the
    /// layouts. Bug №314 — this method used to accept only `desc` and return
    /// `Ok(GraphicsPipeline::new(desc.clone()))` unconditionally, never calling
    /// the backend. The pipeline it produced had `backend: None`, could not be
    /// drawn with, and reported success, which is the most convincing kind of
    /// broken: a caller would bind it and draw nothing.
    ///
    /// There is no fallback here on purpose. A descriptor-only pipeline is
    /// exactly the defect, so returning one again would reintroduce it with the
    /// signature change as cover.
    pub fn create_graphics_pipeline(
        &self,
        desc: &GraphicsPipelineDesc,
        render_pass: &RenderPass,
        set_layouts: &[&crate::descriptor::DescriptorSetLayout],
    ) -> RhiResult<GraphicsPipeline> {
        if let Some(backend) = &self.backend_resource {
            return backend.create_graphics_pipeline(desc, render_pass, set_layouts);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot create graphics pipelines".into(),
        ))
    }

    /// Create a render pass from a description.
    ///
    /// Bug №314, the same defect as `create_graphics_pipeline`: this returned
    /// `RenderPass::new(desc)` without ever calling the backend, so the pass had
    /// no native handle. It was worse there, because it did not even return a
    /// `Result` — there was nowhere for a failure to be reported and nothing to
    /// distinguish a real pass from a descriptor.
    ///
    /// Found while fixing №314 in the pipeline path: fixing pipelines alone
    /// would have left every pipeline unable to reach a usable pass.
    pub fn create_render_pass(&self, desc: &RenderPassDesc) -> crate::error::RhiResult<RenderPass> {
        // Bug №125: attachment references, subpass indices and stage/access
        // pairs are checked once here, for every backend.
        desc.validate()?;
        if let Some(backend) = &self.backend_resource {
            return backend.create_render_pass(desc);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot create render passes".into(),
        ))
    }

    /// Create a framebuffer from the given render pass and texture views.
    ///
    /// Bug #646: this used to build a `Framebuffer` object and never call the
    /// backend. The result had no native handle, and the two passes that used
    /// it — `transparent` and `water` — bound it and then recorded a
    /// `BeginRenderPass` against it, which the translator refuses:
    /// "framebuffer has no GPU backing". So those two passes could not record
    /// a frame at all, and the error pointed at the pass rather than at the
    /// method that produced an object with nothing in it.
    ///
    /// The name did the damage: it reads as "create a framebuffer", next to
    /// `create_gpu_framebuffer`, which is the one that reaches the backend. The
    /// two differ only by a prefix, and the shorter one was the one that looked
    /// like the ordinary way to do it.
    ///
    /// The error is now the error, rather than a framebuffer that cannot be
    /// bound to anything.
    pub fn create_framebuffer(
        &self,
        render_pass: &RenderPass,
        attachments: Vec<TextureView>,
        width: u32,
        height: u32,
    ) -> RhiResult<Framebuffer> {
        let attachments = attachments
            .into_iter()
            .map(|texture_view| FramebufferAttachment {
                texture_view,
                layer: 0,
                mip_level: 0,
            })
            .collect();
        self.create_gpu_framebuffer(&FramebufferDesc {
            render_pass: render_pass.clone(),
            attachments,
            width,
            height,
            layers: 1,
        })
    }

    /// Create a sampler with uniform wrap/filter modes.
    ///
    /// Bug #642: this used to hide a refusal by the backend behind a
    /// handle-less CPU stand-in reported as a success — a sampler that cannot
    /// be bound to anything, surfacing later as a texture that samples black.
    /// The stand-in is gone: the signature is fallible now and the backend's
    /// answer is the caller's answer. There is no fallback here on purpose,
    /// the same reason [`Self::create_texture_from_desc`] has none.
    pub fn create_sampler(
        &self,
        wrap_mode: AddressMode,
        filter_mode: FilterMode,
        anisotropy: f32,
    ) -> crate::error::RhiResult<Sampler> {
        let desc = SamplerDesc {
            mag_filter: filter_mode,
            min_filter: filter_mode,
            mipmap_mode: filter_mode,
            address_mode_u: wrap_mode,
            address_mode_v: wrap_mode,
            address_mode_w: wrap_mode,
            max_anisotropy: anisotropy,
            ..Default::default()
        };
        desc.validate()?;
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create samplers".into(),
            ));
        };
        backend.create_sampler(&desc)
    }

    /// Create a sampler from a full description.
    ///
    /// The convenience [`Self::create_sampler`] takes the wrap and filter
    /// modes and nothing else, and that is not enough for a comparison
    /// sampler: `compare_enable` and `compare_op` live in the description, and
    /// a comparison sampler is the only sampler that may filter a depth
    /// image. So a shadow map had no sampler it could legally use.
    ///
    /// The fallible shape on purpose, like [`Self::create_texture_from_desc`]:
    /// a sampler without a native handle cannot be bound to anything, and a
    /// caller that believes it has one draws with a broken descriptor.
    pub fn create_sampler_from_desc(&self, desc: &SamplerDesc) -> crate::error::RhiResult<Sampler> {
        desc.validate()?;
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create samplers".into(),
            ));
        };
        backend.create_sampler(desc)
    }

    /// Create a 2D/3D texture (convenience used by the legacy client render code).
    ///
    /// Bug #642: same shape as [`Self::create_sampler`] — a refused texture
    /// came back as a handle-less stand-in reported as a success, and a
    /// framebuffer built on it drew nothing. The stand-in is gone; the refusal
    /// travels to the caller, and there is no fallback here on purpose.
    pub fn create_texture(
        &self,
        width: u32,
        height: u32,
        depth: u32,
        format: Format,
        usage: TextureUsage,
        mip_levels: u32,
    ) -> crate::error::RhiResult<Texture> {
        let desc = TextureDesc {
            width,
            height,
            depth,
            mip_levels,
            array_layers: 1,
            format,
            usage,
            sample_count: SampleCount::X1,
            // The signature promises 2D/3D: a depth greater than one is a
            // volume, and describing it as D2 made `validate` reject it (or,
            // worse, a backend create the wrong image type).
            dimensions: if depth > 1 {
                TextureDimensions::D3
            } else {
                TextureDimensions::D2
            },
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        };
        desc.validate()?;
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create textures".into(),
            ));
        };
        backend.create_texture(&desc)
    }

    /// Create a texture from a full description.
    ///
    /// Bug #642: this returned `Ok(Texture::from_desc(desc.clone()))` when the
    /// backend refused — a texture with no native handle, reported as a success.
    /// The caller would go on to bind it and draw nothing, with no error
    /// anywhere. There is no fallback here on purpose, the same reason
    /// [`Self::create_graphics_pipeline`] has none: a descriptor-only texture
    /// is exactly the defect, so returning one again would reintroduce it with
    /// the signature as cover.
    pub fn create_texture_from_desc(&self, desc: &TextureDesc) -> RhiResult<Texture> {
        desc.validate()?;
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create textures".into(),
            ));
        };
        backend.create_texture(desc)
    }

    /// Create a texture view on the active backend.
    ///
    /// Bug #642: same shape as [`Self::create_texture_from_desc`] — a refused
    /// view used to come back as a handle-less stand-in reported as a success.
    /// A view without a native handle cannot be bound to anything, so the
    /// caller only found out when the draw produced nothing.
    pub fn create_texture_view(
        &self,
        texture: &Texture,
        desc: &TextureViewDesc,
    ) -> RhiResult<TextureView> {
        desc.validate(texture)?;
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create texture views".into(),
            ));
        };
        backend.create_texture_view(texture, desc)
    }

    /// Create a buffer (convenience used by the legacy client render code).
    ///
    /// Bug #642: same shape as [`Self::create_sampler`]. A refused buffer came
    /// back as a handle-less stand-in, and an upload into it wrote nowhere.
    /// The refusal travels to the caller now, and there is no fallback here.
    pub fn create_buffer(
        &self,
        size: u64,
        usage: BufferUsage,
        cpu_visible: bool,
    ) -> crate::error::RhiResult<Buffer> {
        let memory_flags = if cpu_visible {
            MemoryPropertyFlags::HOST_VISIBLE | MemoryPropertyFlags::HOST_COHERENT
        } else {
            MemoryPropertyFlags::DEVICE_LOCAL
        };
        let desc = BufferDesc {
            size,
            usage,
            memory_flags,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        };
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create buffers".into(),
            ));
        };
        backend.create_buffer(&desc)
    }

    /// Create a buffer from a full description.
    ///
    /// Bug #642: same shape as [`Self::create_texture_from_desc`] — a refused
    /// buffer used to come back as a handle-less stand-in reported as a
    /// success, and an upload into it then wrote nowhere.
    pub fn create_buffer_from_desc(&self, desc: &BufferDesc) -> RhiResult<Buffer> {
        if !desc.is_valid() {
            return Err(crate::error::RhiError::BackendError(
                "invalid buffer description".into(),
            ));
        }
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create buffers".into(),
            ));
        };
        backend.create_buffer(desc)
    }

    /// Upload data to a buffer. Delegates to the active backend when the
    /// buffer has GPU backing, otherwise acts as a CPU-side no-op.
    ///
    /// Returns the backend's result. It used to be discarded here, which made a
    /// failed upload indistinguishable from a successful one: the caller went on
    /// to bind a buffer that held nothing, and the draw produced nothing with
    /// no error anywhere.
    pub fn upload_buffer<T>(&self, buffer: &Buffer, data: &[T]) -> RhiResult<()> {
        let Some(backend) = &self.backend_resource else {
            // There is no device to upload to, so nothing was written. That is
            // not the same statement as "the upload happened", and reporting
            // success would let the caller go on to bind a buffer that holds
            // nothing.
            return Err(crate::error::RhiError::BackendError(
                "no active backend to upload to".into(),
            ));
        };
        let bytes = unsafe {
            std::slice::from_raw_parts(
                data.as_ptr() as *const u8,
                data.len().saturating_mul(std::mem::size_of::<T>()),
            )
        };
        backend.upload_buffer(buffer, bytes)
    }

    /// Returns a view into the host-mapped memory of a host-visible buffer,
    /// if the buffer has GPU backing and its memory is mapped.
    ///
    /// The backend is asked to make pending device writes visible first: for
    /// non-coherent host memory the slice would otherwise show the previous
    /// contents of the range.
    ///
    /// A failed invalidate means the range cannot be trusted — the device may
    /// have written to it since the last invalidate, and those writes are not
    /// visible. The answer is then `None` rather than the stale bytes: "I
    /// cannot give you a current view" and "here is what was there before" are
    /// different statements, and only one of them is true. The error used to be
    /// discarded, so a stale read looked exactly like a current one.
    ///
    /// Returns an owned copy (`Vec<u8>`) rather than a borrowed slice tied to
    /// `&self`. The previous `&[u8]` form bound the slice lifetime to the device,
    /// not to the buffer mapping, which allowed a caller to keep bytes alive past
    /// buffer release/remap (UAF footgun, bug #718). Copying is cheap for readback
    /// paths and makes the API safe by construction.
    pub fn buffer_data(&self, buffer: &Buffer) -> Option<Vec<u8>> {
        let gpu = buffer.backend()?;
        if gpu.mapped == 0 {
            return None;
        }
        if let Some(backend) = &self.backend_resource {
            if backend.invalidate_mapped_buffer(buffer).is_err() {
                return None;
            }
        }
        let len = buffer.size() as usize;
        let mut out = vec![0u8; len];
        unsafe {
            std::ptr::copy_nonoverlapping(gpu.mapped as *const u8, out.as_mut_ptr(), len);
        }
        Some(out)
    }

    /// Upload data to a texture (delegated to the backend when available).
    ///
    /// Returns the backend's result rather than discarding it, for the same
    /// reason as [`Self::upload_buffer`].
    pub fn upload_texture(&self, texture: &Texture, data: &[u8]) -> RhiResult<()> {
        texture.desc().validate()?;
        let Some(backend) = &self.backend_resource else {
            // Nothing was written; see `upload_buffer` for why this is an error
            // rather than a success.
            return Err(crate::error::RhiError::BackendError(
                "no active backend to upload to".into(),
            ));
        };
        backend.upload_texture(texture, data)
    }

    /// Compile a shader module on the active backend.
    ///
    /// Bug #642: this used to hide a refusal behind a descriptor-only module —
    /// exactly the defect of [`Self::create_graphics_pipeline`], one level
    /// down. The backend's answer travels to the caller now.
    pub fn create_shader_module(
        &self,
        desc: &crate::shader::module::ShaderModuleDesc,
    ) -> crate::error::RhiResult<crate::shader::module::ShaderModule> {
        // Bug №959: the format/entry-point contract is checked once here,
        // before the backend, so every backend answers the same way instead of
        // each rejecting the source formats on its own.
        desc.validate()?;
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create shader modules".into(),
            ));
        };
        backend.create_shader_module(desc)
    }

    /// Create a descriptor set layout on the active backend.
    ///
    /// Bug #642: same shape as [`Self::create_sampler`]. A refused layout came
    /// back as a stand-in, and a descriptor set allocated from it holds
    /// nothing — so the draw that used it produced nothing, with no error.
    /// The refusal travels to the caller now, and there is no fallback here.
    pub fn create_descriptor_set_layout(
        &self,
        desc: &crate::descriptor::DescriptorSetLayoutDesc,
    ) -> crate::error::RhiResult<crate::descriptor::DescriptorSetLayout> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot create descriptor set layouts".into(),
            ));
        };
        backend.create_descriptor_set_layout(desc)
    }

    /// Allocate a descriptor set on the active backend.
    pub fn create_descriptor_set(
        &self,
        layout: &crate::descriptor::DescriptorSetLayout,
    ) -> RhiResult<crate::descriptor::DescriptorSet> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "active backend cannot allocate descriptor sets".into(),
            ));
        };
        // The backend's refusal is the caller's answer: the generic message
        // used to hide whether the pool was exhausted, the layout was
        // unsupported or the heap was poisoned.
        backend.create_descriptor_set(layout)
    }

    /// Write descriptors into a set on the active backend.
    pub fn write_descriptors(
        &self,
        set: &crate::descriptor::DescriptorSet,
        writes: &[crate::descriptor::DescriptorWrite],
    ) -> RhiResult<()> {
        // The layout check is the RHI's, not a backend's: one error for every
        // API, before any native descriptor is touched.
        for write in writes {
            set.validate_write(write)?;
        }
        let Some(backend) = &self.backend_resource else {
            // Nothing was written; see `upload_buffer` for why this is an error
            // rather than a success. A descriptor set that was never written
            // reads as uninitialised memory in the shader.
            return Err(crate::error::RhiError::BackendError(
                "no active backend to write descriptors on".into(),
            ));
        };
        backend.write_descriptors(set, writes)
    }

    /// Create a compute pipeline on the active backend.
    pub fn create_compute_pipeline(
        &self,
        desc: &crate::pipeline::compute::ComputePipelineDesc,
        layout: &crate::descriptor::DescriptorSetLayout,
    ) -> RhiResult<crate::pipeline::compute::ComputePipeline> {
        if let Some(backend) = &self.backend_resource {
            return backend.create_compute_pipeline(desc, layout);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot create compute pipelines".into(),
        ))
    }

    /// Dispatch a compute pipeline on the active backend.
    ///
    /// Bug #641: this used to return `()` and throw the backend's result away
    /// with `let _ = backend.dispatch_compute(...)`. It was the only method on
    /// `Device` with no error channel at all, and the only one where a failed
    /// dispatch — a pipeline layout the backend rejects, a descriptor set that
    /// was never written — was invisible to the caller. A dispatch that did not
    /// happen looked exactly like a dispatch that did.
    ///
    /// The no-backend arm is an error rather than a silent success, for the
    /// same reason: "there was no device to dispatch on" is not the same
    /// statement as "the dispatch happened".
    pub fn dispatch_compute(
        &self,
        pipeline: &crate::pipeline::compute::ComputePipeline,
        sets: &[&crate::descriptor::DescriptorSet],
        group_count_x: u32,
        group_count_y: u32,
        group_count_z: u32,
    ) -> RhiResult<()> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "no active backend to dispatch a compute pipeline on".into(),
            ));
        };
        backend.dispatch_compute(pipeline, sets, group_count_x, group_count_y, group_count_z)
    }

    /// Read a range of a buffer back to the host on the active backend.
    pub fn download_buffer(&self, buffer: &Buffer, offset: u64, size: u64) -> RhiResult<Vec<u8>> {
        if let Some(backend) = &self.backend_resource {
            return backend.download_buffer(buffer, offset, size);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot download buffers".into(),
        ))
    }

    /// Create a render pass on the active backend.
    pub fn create_gpu_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
        desc.validate()?;
        if let Some(backend) = &self.backend_resource {
            return backend.create_render_pass(desc);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot create render passes".into(),
        ))
    }

    /// Create a framebuffer on the active backend.
    pub fn create_gpu_framebuffer(&self, desc: &FramebufferDesc) -> RhiResult<Framebuffer> {
        if let Some(backend) = &self.backend_resource {
            return backend.create_framebuffer(desc);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot create framebuffers".into(),
        ))
    }

    /// Create a graphics pipeline on the active backend.
    pub fn create_gpu_graphics_pipeline(
        &self,
        desc: &GraphicsPipelineDesc,
        render_pass: &RenderPass,
        set_layouts: &[&crate::descriptor::DescriptorSetLayout],
    ) -> RhiResult<GraphicsPipeline> {
        if let Some(backend) = &self.backend_resource {
            return backend.create_graphics_pipeline(desc, render_pass, set_layouts);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot create graphics pipelines".into(),
        ))
    }

    /// Replay a recorded command list on the GPU.
    ///
    /// The consumer side of the RHI command path: `CommandEncoder` records
    /// `Command`s, `finish()` moves them into the buffer, and this hands them
    /// to the backend to translate. An empty list is refused rather than
    /// submitted, because "the recording produced nothing" is a real and common
    /// state that should be visible.
    pub fn submit_recorded(&self, commands: &[crate::command::commands::Command]) -> RhiResult<()> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "no active backend to submit commands to".into(),
            ));
        };
        backend.submit_commands(commands)
    }

    /// Give back a presentation frame whose submit will not happen. Bug №282.
    ///
    /// See `BackendResource::cancel_presentation_frame` on the active backend resource.
    pub fn cancel_presentation_frame(&self) {
        if let Some(backend) = &self.backend_resource {
            backend.cancel_presentation_frame();
        }
    }

    /// Destroy a texture now instead of at device teardown.
    ///
    /// Bug №289: objects go into a teardown list that is only walked at
    /// `vkDestroyDevice`. A texture replaced on every resize therefore stayed
    /// resident in VRAM for the whole session — one leak per resize step, which is
    /// not visible in any test and very visible in a long play session.
    ///
    /// Waits for the device to be idle first, because Vulkan forbids destroying an
    /// object the GPU may still be reading. That is affordable here: callers release
    /// on resize, not per frame.
    pub fn release_texture(&self, texture: &crate::resource::Texture) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_texture(texture);
    }

    /// Destroy a framebuffer now instead of at device teardown.
    ///
    /// Same reasoning as [`release_texture`](Self::release_texture); see bug №289.
    pub fn release_framebuffer(&self, framebuffer: &crate::command::pass::render::Framebuffer) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_framebuffer(framebuffer);
    }

    /// Destroy a texture view now instead of at device teardown.
    ///
    /// Bug №289. Must be called before the texture the view was created from, or
    /// the view is left referencing freed memory — which the driver does not report
    /// at the mistake but later, at whatever command used it.
    pub fn release_texture_view(&self, view: &crate::resource::TextureView) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_texture_view(view);
    }

    /// Destroy a buffer now instead of at device teardown.
    ///
    /// Same resize/rebuild leak class as textures/framebuffers: pass-internal and
    /// screen-sized buffers replaced on resize must be released explicitly or they
    /// remain in the backend teardown list for the whole session.
    pub fn release_buffer(&self, buffer: &crate::resource::Buffer) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_buffer(buffer);
    }

    /// Destroy a sampler now instead of at device teardown.
    pub fn release_sampler(&self, sampler: &crate::resource::Sampler) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_sampler(sampler);
    }

    /// Destroy a shader module now instead of at device teardown.
    pub fn release_shader_module(&self, module: &crate::shader::module::ShaderModule) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_shader_module(module);
    }

    /// Destroy a descriptor set layout now instead of at device teardown.
    pub fn release_descriptor_set_layout(
        &self,
        layout: &crate::descriptor::layout::DescriptorSetLayout,
    ) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_descriptor_set_layout(layout);
    }

    /// Destroy a descriptor set's backing pool now instead of at device teardown.
    ///
    /// Descriptor sets are pool-allocated; Vulkan frees sets when the pool is destroyed.
    /// This releases the pool tracked for the set. Safe to call on sets without backing.
    pub fn release_descriptor_set(&self, set: &crate::descriptor::set::DescriptorSet) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_descriptor_set(set);
    }

    /// Destroy a render pass now instead of at device teardown.
    pub fn release_render_pass(&self, pass: &crate::command::pass::render::RenderPass) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_render_pass(pass);
    }

    /// Destroy a graphics pipeline now instead of at device teardown.
    pub fn release_graphics_pipeline(&self, pipeline: &crate::pipeline::GraphicsPipeline) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_graphics_pipeline(pipeline);
    }

    /// Destroy a compute pipeline now instead of at device teardown.
    ///
    /// Compute pipelines own a pipeline layout in Vulkan backends; implementations
    /// must release both to avoid tracked-object growth.
    pub fn release_compute_pipeline(&self, pipeline: &crate::pipeline::compute::ComputePipeline) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        backend.release_compute_pipeline(pipeline);
    }

    /// How many backend objects are still alive and waiting for teardown.
    ///
    /// Bug №289. Zero means nothing is tracked, which is the honest answer for a
    /// backend that keeps no list.
    pub fn tracked_object_count(&self) -> usize {
        match &self.backend_resource {
            Some(backend) => backend.tracked_object_count(),
            None => 0,
        }
    }

    /// Wrap an image this device did not create, without taking ownership.
    ///
    /// Bug №298. For swapchain images and nothing else: they are owned by
    /// `Swapchain`, which destroys them, and this handle is deliberately *not*
    /// tracked, so nothing here will destroy it a second time. Adopting a handle that
    /// this crate already tracks would produce exactly that.
    ///
    /// The reason it exists is asymmetry: `create_texture` returns a typed `Texture`
    /// that any pass can build a framebuffer from, but swapchain images were
    /// reachable only as raw `u64` handles, so a pass could target the window and
    /// could not target an offscreen texture — which made the window path impossible
    /// to verify by reading pixels back.
    pub fn adopt_texture(
        &self,
        desc: crate::resource::TextureDesc,
        image_handle: u64,
    ) -> RhiResult<Texture> {
        crate::resource::Texture::adopt(desc, image_handle)
    }

    /// Which backend objects are still alive, broken down by kind. Bug №289.
    pub fn tracked_object_summary(&self) -> String {
        match &self.backend_resource {
            Some(backend) => backend.tracked_object_summary(),
            None => String::new(),
        }
    }

    /// Backend-neutral staging pool diagnostics (#834/#805).
    ///
    /// Returns an empty string for backends without staging pool telemetry.
    pub fn staging_pool_summary(&self) -> String {
        match &self.backend_resource {
            Some(backend) => backend.staging_pool_summary(),
            None => String::new(),
        }
    }

    /// Destroy several tracked objects with a single device wait. Bug №294.
    ///
    /// Takes resource references rather than raw handles on purpose: `backend()` is
    /// private to this crate, which is exactly why the single-object helpers exist
    /// at all. Exposing handles would undo that, and the caller has no way to be
    /// right about them.
    ///
    /// Order is the caller's responsibility and is not checked: the backend destroys
    /// in the order given, and Vulkan requires dependents before dependencies. A
    /// wrong order is a use-after-free, so it is left visible rather than silently
    /// sorted.
    pub fn release_many(&self, objects: &[Releasable<'_>]) {
        let Some(backend) = &self.backend_resource else {
            return;
        };
        // Generation-aware on purpose: a bare handle cannot distinguish the
        // live object from a stale one whose handle the driver reused, so the
        // generation stored with every `GpuResource` travels with it.
        let mut raw: Vec<(ReleaseKind, u64, u32)> = Vec::with_capacity(objects.len());
        for item in objects {
            match item {
                Releasable::Texture(texture) => {
                    if let Some(gpu) = texture.backend() {
                        raw.push((ReleaseKind::Image, gpu.handle, gpu.generation));
                    }
                }
                Releasable::TextureView(view) => {
                    if let Some(gpu) = view.backend() {
                        raw.push((ReleaseKind::ImageView, gpu.handle, gpu.generation));
                    }
                }
                Releasable::Framebuffer(framebuffer) => {
                    if let Some(gpu) = framebuffer.backend() {
                        raw.push((ReleaseKind::Framebuffer, gpu.handle, gpu.generation));
                    }
                }
                Releasable::Buffer(buffer) => {
                    if let Some(gpu) = buffer.backend() {
                        raw.push((ReleaseKind::Buffer, gpu.handle, gpu.generation));
                    }
                }
                Releasable::Sampler(sampler) => {
                    if let Some(gpu) = sampler.backend() {
                        raw.push((ReleaseKind::Sampler, gpu.handle, gpu.generation));
                    }
                }
                Releasable::ShaderModule(module) => {
                    if let Some(gpu) = module.backend() {
                        raw.push((ReleaseKind::ShaderModule, gpu.handle, gpu.generation));
                    }
                }
                Releasable::DescriptorSetLayout(layout) => {
                    if let Some(gpu) = layout.backend() {
                        raw.push((ReleaseKind::DescriptorSetLayout, gpu.handle, gpu.generation));
                    }
                }
                Releasable::DescriptorSet(set) => {
                    if let Some(gpu) = set.backend() {
                        raw.push((ReleaseKind::DescriptorSet, gpu.handle, 0));
                        if gpu.memory != 0 {
                            // The pool owns the set; its generation is stored
                            // on the set's GpuResource by the Vulkan backend.
                            raw.push((ReleaseKind::DescriptorPool, gpu.memory, gpu.generation));
                        }
                    }
                }
                Releasable::RenderPass(pass) => {
                    if let Some(gpu) = pass.backend() {
                        raw.push((ReleaseKind::RenderPass, gpu.handle, gpu.generation));
                    }
                }
                Releasable::GraphicsPipeline(pipeline) => {
                    if let Some(gpu) = pipeline.backend() {
                        raw.push((ReleaseKind::GraphicsPipeline, gpu.handle, gpu.generation));
                        // Vulkan stores pipeline layout handle in GpuResource.memory
                        // and tracks it separately; releasing both avoids layout leaks.
                        // Its generation rides in `memory_type_index` (unused for
                        // pipelines) so the layout is validated independently too.
                        if gpu.memory != 0 {
                            raw.push((
                                ReleaseKind::PipelineLayout,
                                gpu.memory,
                                gpu.memory_type_index,
                            ));
                        }
                    }
                }
                Releasable::ComputePipeline(pipeline) => {
                    if let Some(gpu) = pipeline.backend() {
                        raw.push((ReleaseKind::ComputePipeline, gpu.handle, gpu.generation));
                        // Same pipeline-layout pairing as the graphics pipeline.
                        if gpu.memory != 0 {
                            raw.push((
                                ReleaseKind::PipelineLayout,
                                gpu.memory,
                                gpu.memory_type_index,
                            ));
                        }
                    }
                }
            }
        }
        backend.release_many_checked(&raw);
    }

    /// Bug №282: `vkQueuePresentKHR` has to wait on a semaphore that the frame's
    /// submit signals, and the submit happens deep inside the render graph, which
    /// has no idea whether its output reaches a swapchain. The renderer arms this
    /// before running the graph and reads the semaphore back afterwards.
    ///
    /// A flag rather than a parameter, because threading a "is this presented"
    /// argument through `RenderGraph::execute` would put a presentation concern
    /// into the graph for the sake of one caller.
    pub fn arm_presentation_signal(&self) {
        if let Some(backend) = &self.backend_resource {
            backend.arm_presentation_signal();
        }
    }

    /// The semaphore [`present`](Self::arm_presentation_signal) waits on.
    ///
    /// Null when the active backend is not Vulkan, which is exactly what `present`
    /// needs to skip the wait rather than wait on nothing.
    pub fn render_finished_semaphore(&self) -> crate::ash::vk::Semaphore {
        self.backend_resource
            .as_ref()
            .map(|b| b.render_finished_semaphore())
            .unwrap_or_else(crate::ash::vk::Semaphore::null)
    }

    /// Create a window surface from raw Win32 handles (`HINSTANCE`, `HWND`),
    /// as obtained from `raw-window-handle`.
    ///
    /// Step 2 of the render plan. Until this existed there was no way to reach
    /// a screen: `Renderer::new` took a window pointer and ignored it, and the
    /// `SwapChain` type was a CPU-only stub.
    pub fn create_window_surface(&self, hinstance: u64, hwnd: u64) -> RhiResult<WindowSurface> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "no active backend for window presentation".into(),
            ));
        };
        backend.create_window_surface(hinstance, hwnd)
    }

    /// Create a swapchain for an existing surface.
    ///
    /// Pass `old` when replacing a chain. It has to reach Vulkan as
    /// `oldSwapchain` — creating a second chain for the same window and dropping
    /// the first afterwards fails with `ERROR_NATIVE_WINDOW_IN_USE_KHR`.
    pub fn create_swapchain(
        &self,
        surface: &WindowSurface,
        request: SwapchainRequest,
        old: Option<&mut Swapchain>,
    ) -> RhiResult<Swapchain> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "no active backend for swapchain creation".into(),
            ));
        };
        let swapchain = backend.create_swapchain(surface, request, old)?;
        // The present waits on one semaphore per swapchain *image*, and the
        // number of images is known only now. A backend that keeps a semaphore
        // per image is told how many it needs; a chain that is rebuilt with a
        // different count only ever grows the pool.
        backend.ensure_presentation_images(swapchain.image_count());
        Ok(swapchain)
    }

    /// The swapchain image the frame being recorded will be presented into.
    ///
    /// The present waits on the semaphore of that image, so the submit has to
    /// know which one it is rendering into. Only the renderer knows: the
    /// acquire is what assigns the image.
    pub fn set_present_image(&self, image_index: u32) {
        if let Some(backend) = &self.backend_resource {
            backend.set_present_image(image_index);
        }
    }

    /// A render pass matching a presentation surface's negotiated format.
    ///
    /// The swapchain picks the format, not the caller, so a pass has to be built
    /// for whatever it reports — hardcoding `B8G8R8A8_SRGB` produces a pass that
    /// is incompatible with the surface on any driver that chose differently.
    pub fn presentation_render_pass(&self, format: Format) -> RhiResult<RenderPass> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "no active backend for a presentation render pass".into(),
            ));
        };
        let desc = backend.presentation_render_pass_desc(format)?;
        self.create_gpu_render_pass(&desc)
    }

    /// A presentation render pass that also has a depth attachment.
    ///
    /// Without a depth attachment and a depth test, a closed solid renders as
    /// an open shell: the far walls pass the depth-less rasteriser and are drawn
    /// over the near ones, so any volumetric object looks inside out. The
    /// caller must then supply a depth image of the same size and format.
    pub fn presentation_render_pass_with_depth(
        &self,
        format: crate::types::Format,
        depth_format: crate::types::Format,
    ) -> RhiResult<RenderPass> {
        let Some(backend) = &self.backend_resource else {
            return Err(crate::error::RhiError::BackendError(
                "no active backend for a presentation render pass".into(),
            ));
        };
        let desc = backend.presentation_render_pass_desc_with_depth(format, depth_format)?;
        self.create_gpu_render_pass(&desc)
    }

    /// A framebuffer rendering into one image of a swapchain, plus a depth image.
    ///
    /// The attachment order has to match the render pass: the colour view is
    /// attachment 0 and the depth view is attachment 1, which is what
    /// `presentation_render_pass_with_depth` sets up.
    #[allow(clippy::too_many_arguments)] // the attachment set is the API
    pub fn swapchain_image_framebuffer_with_depth(
        &self,
        render_pass: &RenderPass,
        image: u64,
        image_view: u64,
        depth_view: crate::resource::TextureView,
        format: crate::types::Format,
        width: u32,
        height: u32,
    ) -> RhiResult<Framebuffer> {
        let (_texture, view) = Texture::adopt_backend_image(
            width,
            height,
            format,
            crate::types::TextureDimensions::D2,
            image,
            image_view,
        );
        self.create_gpu_framebuffer(&FramebufferDesc {
            render_pass: render_pass.clone(),
            attachments: vec![
                FramebufferAttachment {
                    texture_view: view,
                    layer: 0,
                    mip_level: 0,
                },
                FramebufferAttachment {
                    texture_view: depth_view,
                    layer: 0,
                    mip_level: 0,
                },
            ],
            width,
            height,
            layers: 1,
        })
    }
    ///
    /// The image belongs to the swapchain, so the framebuffer is only valid for
    /// as long as that chain does. Rebuilt per frame is correct but wasteful;
    /// once several frames are in flight it should be cached per image index.
    pub fn swapchain_image_framebuffer(
        &self,
        render_pass: &RenderPass,
        image: u64,
        image_view: u64,
        format: Format,
        width: u32,
        height: u32,
    ) -> RhiResult<Framebuffer> {
        let (_texture, view) = Texture::adopt_backend_image(
            width,
            height,
            format,
            crate::types::TextureDimensions::D2,
            image,
            image_view,
        );
        self.create_gpu_framebuffer(&FramebufferDesc {
            render_pass: render_pass.clone(),
            attachments: vec![FramebufferAttachment {
                texture_view: view,
                layer: 0,
                mip_level: 0,
            }],
            width,
            height,
            layers: 1,
        })
    }

    /// Draw into a framebuffer with a single pipeline and submit the commands.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_framebuffer(
        &self,
        framebuffer: &Framebuffer,
        pipeline: &GraphicsPipeline,
        sets: &[&crate::descriptor::DescriptorSet],
        vertex_buffer: Option<(&Buffer, u32)>,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
        clear_values: &[ClearValue],
    ) -> RhiResult<()> {
        if let Some(backend) = &self.backend_resource {
            return backend.draw_framebuffer(
                framebuffer,
                pipeline,
                sets,
                vertex_buffer,
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
                clear_values,
            );
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot draw into framebuffers".into(),
        ))
    }

    /// Draw into a framebuffer with a single pipeline and an optional index
    /// buffer and submit the commands.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_framebuffer_indexed(
        &self,
        framebuffer: &Framebuffer,
        pipeline: &GraphicsPipeline,
        sets: &[&crate::descriptor::DescriptorSet],
        vertex_buffer: Option<(&Buffer, u32)>,
        index_buffer: Option<(&Buffer, u32)>,
        index_type: IndexType,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
        index_count: u32,
        first_index: u32,
        vertex_offset: i32,
        clear_values: &[ClearValue],
    ) -> RhiResult<()> {
        if let Some(backend) = &self.backend_resource {
            return backend.draw_framebuffer_indexed(
                framebuffer,
                pipeline,
                sets,
                vertex_buffer,
                index_buffer,
                index_type,
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
                index_count,
                first_index,
                vertex_offset,
                clear_values,
            );
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot draw into framebuffers".into(),
        ))
    }

    /// Read a texture mip/array slice back to the host on the active backend.
    pub fn download_texture(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
    ) -> RhiResult<Vec<u8>> {
        if let Some(backend) = &self.backend_resource {
            return backend.download_texture(texture, mip_level, array_layer);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot download textures".into(),
        ))
    }

    /// Read a texture mip/array slice back when the caller knows the current layout.
    ///
    /// Intended for externally-owned/untracked images such as swapchain images.
    pub fn download_texture_with_layout(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
        layout: crate::resource::TextureLayout,
    ) -> RhiResult<Vec<u8>> {
        if let Some(backend) = &self.backend_resource {
            return backend.download_texture_with_layout(texture, mip_level, array_layer, layout);
        }
        Err(crate::error::RhiError::BackendError(
            "active backend cannot download textures".into(),
        ))
    }

    /// The layout the backend believes the image behind `texture` is in. Bug #644.
    ///
    /// `None` means the backend does not track that image — a swapchain image,
    /// whose layout belongs to whoever owns it. That is different from
    /// `Some(Undefined)`, which means the backend tracks it and believes its
    /// contents are gone.
    ///
    /// This exists because a stale layout is invisible by construction. The one
    /// thing that reads it is the readback, and a readback that names the
    /// wrong old layout produces bytes that look right on a driver that kept
    /// them — so nothing fails and nothing is wrong, until a driver that
    /// honours the contract zeroes the contents.
    pub fn texture_layout(&self, texture: &Texture) -> Option<crate::resource::TextureLayout> {
        let gpu = texture.backend()?;
        let backend = self.backend_resource.as_ref()?;
        backend.image_layout(gpu.handle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::GpuResource;
    use crate::types::GraphicsApi;
    use std::sync::{Arc, Mutex};

    /// Everything the mock backend was asked to do, kept outside the device
    /// because the device owns (and drops) the backend itself.
    #[derive(Default)]
    struct Capture {
        released: Mutex<Vec<(ReleaseKind, u64, u32)>>,
        textures: Mutex<Vec<TextureDesc>>,
    }

    struct CapturingBackend(Arc<Capture>);

    impl BackendResource for CapturingBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }

        fn create_texture(&self, desc: &TextureDesc) -> RhiResult<Texture> {
            self.0.textures.lock().unwrap().push(desc.clone());
            Ok(Texture::new(desc.clone()))
        }

        fn release_many_checked(&self, objects: &[(ReleaseKind, u64, u32)]) {
            self.0.released.lock().unwrap().extend_from_slice(objects);
        }
    }

    fn device(capture: &Arc<Capture>) -> Device {
        Device::from_parts(
            PhysicalDevice {
                name: "test".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: PhysicalDeviceType::Discrete,
                features: Features::default(),
                limits: Limits::default(),
                memory_properties: MemoryProperties::default(),
                queue_families: Vec::new(),
            },
            Vec::new(),
            Box::new(CapturingBackend(Arc::clone(capture))),
        )
    }

    /// The convenience signature is documented as 2D/3D; it used to always
    /// build D2, which `validate` then rejected for a volume.
    #[test]
    fn create_texture_picks_d3_for_a_volume() {
        let capture = Arc::new(Capture::default());
        let dev = device(&capture);
        dev.create_texture(4, 4, 4, Format::RGBA8_UNORM, TextureUsage::SAMPLED, 1)
            .expect("a 4x4x4 volume is valid");
        dev.create_texture(4, 4, 1, Format::RGBA8_UNORM, TextureUsage::SAMPLED, 1)
            .expect("a 4x4 image is valid");

        let seen = capture.textures.lock().unwrap();
        assert_eq!(seen[0].dimensions, TextureDimensions::D3);
        assert_eq!(seen[1].dimensions, TextureDimensions::D2);
    }

    /// A raw handle alone cannot tell a live object from a stale one; the
    /// generation stored in the resource has to reach the backend.
    #[test]
    fn release_many_forwards_generations() {
        let capture = Arc::new(Capture::default());
        let dev = device(&capture);
        let mut texture = Texture::new(TextureDesc::default());
        texture.set_backend(GpuResource {
            handle: 42,
            generation: 7,
            ..Default::default()
        });

        dev.release_many(&[Releasable::Texture(&texture)]);

        assert_eq!(
            *capture.released.lock().unwrap(),
            vec![(ReleaseKind::Image, 42, 7)]
        );
    }
}
