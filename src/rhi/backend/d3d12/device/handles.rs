//! Handle-table lookups and typed entry accessors for tracked D3D12 objects.

use super::*;

impl D3D12Device {
    pub(super) fn lookup(&self, handle: u64, what: &str) -> RhiResult<D3DObject> {
        self.handles
            .lock()
            .unwrap()
            .get(&handle)
            .map(|object| match object {
                D3DObject::Buffer(entry) => D3DObject::Buffer(BufferEntry {
                    resource: entry.resource.clone(),
                    size: entry.size,
                    upload_heap: entry.upload_heap,
                    mapped: entry.mapped,
                    home_state: entry.home_state,
                }),
                D3DObject::Texture(entry) => D3DObject::Texture(TextureEntry {
                    resource: entry.resource.clone(),
                    desc: entry.desc.clone(),
                    home_state: entry.home_state,
                }),
                D3DObject::View(entry) => D3DObject::View(entry.clone()),
                D3DObject::Sampler(entry) => D3DObject::Sampler(entry.clone()),
                D3DObject::Shader(entry) => D3DObject::Shader(entry.clone()),
                D3DObject::GraphicsPipeline(entry) => D3DObject::GraphicsPipeline(entry.clone()),
                D3DObject::ComputePipeline(entry) => D3DObject::ComputePipeline(entry.clone()),
                D3DObject::Pass(desc) => D3DObject::Pass(desc.clone()),
                D3DObject::Framebuffer(entry) => D3DObject::Framebuffer(entry.clone()),
                D3DObject::Layout(entry) => D3DObject::Layout(entry.clone()),
                D3DObject::Set(entry) => D3DObject::Set(entry.clone()),
            })
            .ok_or_else(|| {
                RhiError::InternalError(format!("the {} handle {} is not tracked", what, handle))
            })
    }

    pub(crate) fn buffer_entry(&self, handle: u64) -> RhiResult<BufferEntry> {
        match self.lookup(handle, "buffer")? {
            D3DObject::Buffer(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a buffer handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn texture_entry(&self, handle: u64) -> RhiResult<TextureEntry> {
        match self.lookup(handle, "texture")? {
            D3DObject::Texture(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a texture handle lost its kind".into(),
            )),
        }
    }

    /// Subresource index for a mip level and array layer. D3D12 lays
    /// subresources out mip-major: index = mip + layer * mip_levels, the
    /// same order the D3D11 backend uses.
    pub(crate) fn subresource_index(desc: &TextureDesc, mip_level: u32, array_layer: u32) -> u32 {
        mip_level + array_layer * desc.mip_levels
    }

    /// Subresource index including plane slice (depth=0, stencil=1 for D3D12).
    /// For color/single-plane formats, `plane` is 0.
    pub(crate) fn subresource_index_with_plane(
        desc: &TextureDesc,
        mip_level: u32,
        array_layer: u32,
        plane: u32,
    ) -> u32 {
        mip_level
            + array_layer * desc.mip_levels
            + plane * desc.mip_levels * desc.array_layers.max(1)
    }

    pub(crate) fn view_entry(&self, handle: u64) -> RhiResult<ViewEntry> {
        match self.lookup(handle, "texture view")? {
            D3DObject::View(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a texture view handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn sampler_entry(&self, handle: u64) -> RhiResult<SamplerEntry> {
        match self.lookup(handle, "sampler")? {
            D3DObject::Sampler(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a sampler handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn shader_entry(&self, handle: u64) -> RhiResult<ShaderEntry> {
        match self.lookup(handle, "shader module")? {
            D3DObject::Shader(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a shader module handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn layout_entry(&self, handle: u64) -> RhiResult<LayoutEntry> {
        match self.lookup(handle, "descriptor set layout")? {
            D3DObject::Layout(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a descriptor set layout handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn set_entry(&self, handle: u64) -> RhiResult<SetEntry> {
        match self.lookup(handle, "descriptor set")? {
            D3DObject::Set(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a descriptor set handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn framebuffer_entry(&self, handle: u64) -> RhiResult<FramebufferEntry> {
        match self.lookup(handle, "framebuffer")? {
            D3DObject::Framebuffer(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a framebuffer handle lost its kind".into(),
            )),
        }
    }

    /// The render pass description its tracked handle carries: a D3D12
    /// render pass is only its description, and the recorded
    /// `BeginRenderPass` reads it back.
    pub(crate) fn pass_description(&self, handle: u64) -> RhiResult<RenderPassDesc> {
        match self.lookup(handle, "render pass")? {
            D3DObject::Pass(desc) => Ok(desc),
            _ => Err(RhiError::InternalError(
                "a render pass handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn pipeline_entry(&self, handle: u64) -> RhiResult<GraphicsPipelineEntry> {
        match self.lookup(handle, "graphics pipeline")? {
            D3DObject::GraphicsPipeline(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a graphics pipeline handle lost its kind".into(),
            )),
        }
    }

    pub(crate) fn compute_pipeline_entry(&self, handle: u64) -> RhiResult<ComputePipelineEntry> {
        match self.lookup(handle, "compute pipeline")? {
            D3DObject::ComputePipeline(entry) => Ok(entry),
            _ => Err(RhiError::InternalError(
                "a compute pipeline handle lost its kind".into(),
            )),
        }
    }
}
