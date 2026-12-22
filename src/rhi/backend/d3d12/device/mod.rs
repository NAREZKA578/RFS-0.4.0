//! Direct3D 12 Device Resource
//!
//! Implementation of `BackendResource` over a real `ID3D12Device`, its direct
//! command queue, one fence, and — since the M1 skeleton (Баг№705) — one direct
//! command allocator plus graphics command list that copies buffers and textures
//! sequentially. Buffers and textures are committed resources: host-visible
//! buffers live in the UPLOAD heap and stay persistently mapped, device-only
//! data copies through staging (UPLOAD heap for uploads, READBACK heap for
//! downloads) with explicit resource barriers.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::backend::common::{BackendResource, ReleaseKind};
use crate::command::commands::Command;
use crate::command::pass::render::{
    Framebuffer, FramebufferDesc, RenderPass, RenderPassBeginInfo, RenderPassDesc,
};
use crate::error::{RhiError, RhiResult};
use crate::resource::{
    Buffer, BufferDesc, GpuResource, Texture, TextureDesc, TextureLayout, TextureView,
};
use crate::types::{
    ClearValue, Extent2D, Format, GraphicsApi, IndexType, Offset2D, Rect2D, SampleCount,
    TextureDimensions, TextureUsage,
};

use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::Fxc::D3DReflect;
use windows::Win32::Graphics::Direct3D::{ID3DBlob, D3D10_NAME_UNDEFINED, D3D_PRIMITIVE_TOPOLOGY};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11ShaderReflection, D3D11_SHADER_DESC, D3D11_SIGNATURE_PARAMETER_DESC,
};
use windows::Win32::Graphics::Direct3D12::{
    D3D12SerializeRootSignature, ID3D12CommandAllocator, ID3D12CommandList, ID3D12CommandQueue,
    ID3D12Device, ID3D12Fence, ID3D12GraphicsCommandList, ID3D12PipelineState, ID3D12Resource,
    ID3D12RootSignature, D3D12_BLEND_DESC, D3D12_BLEND_ONE, D3D12_BLEND_OP_ADD, D3D12_BLEND_ZERO,
    D3D12_BUFFER_SRV, D3D12_BUFFER_SRV_FLAG_RAW, D3D12_BUFFER_UAV, D3D12_BUFFER_UAV_FLAG_RAW,
    D3D12_CACHED_PIPELINE_STATE, D3D12_COLOR_WRITE_ENABLE_ALL, D3D12_COMMAND_LIST_TYPE_DIRECT,
    D3D12_COMPARISON_FUNC_ALWAYS, D3D12_COMPUTE_PIPELINE_STATE_DESC,
    D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF, D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT,
    D3D12_CONSTANT_BUFFER_VIEW_DESC, D3D12_CPU_PAGE_PROPERTY_UNKNOWN, D3D12_CULL_MODE_NONE,
    D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, D3D12_DEPTH_STENCILOP_DESC, D3D12_DEPTH_STENCIL_DESC,
    D3D12_DEPTH_STENCIL_VIEW_DESC, D3D12_DEPTH_STENCIL_VIEW_DESC_0, D3D12_DEPTH_WRITE_MASK_ALL,
    D3D12_DEPTH_WRITE_MASK_ZERO, D3D12_DESCRIPTOR_RANGE, D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
    D3D12_DESCRIPTOR_RANGE_TYPE, D3D12_DESCRIPTOR_RANGE_TYPE_CBV,
    D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER, D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
    D3D12_DESCRIPTOR_RANGE_TYPE_UAV, D3D12_DSV_DIMENSION_TEXTURE1D,
    D3D12_DSV_DIMENSION_TEXTURE1DARRAY, D3D12_DSV_DIMENSION_TEXTURE2D,
    D3D12_DSV_DIMENSION_TEXTURE2DARRAY, D3D12_DSV_DIMENSION_TEXTURE2DMS, D3D12_DSV_FLAG_NONE,
    D3D12_FILL_MODE_SOLID, D3D12_GRAPHICS_PIPELINE_STATE_DESC, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE, D3D12_HEAP_TYPE_DEFAULT, D3D12_HEAP_TYPE_READBACK,
    D3D12_HEAP_TYPE_UPLOAD, D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
    D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA, D3D12_INPUT_CLASSIFICATION_PER_VERTEX_DATA,
    D3D12_INPUT_ELEMENT_DESC, D3D12_INPUT_LAYOUT_DESC, D3D12_LOGIC_OP_NOOP,
    D3D12_MEMORY_POOL_UNKNOWN, D3D12_PIPELINE_STATE_FLAG_NONE, D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_RASTERIZER_DESC, D3D12_RENDER_TARGET_BLEND_DESC, D3D12_RENDER_TARGET_VIEW_DESC,
    D3D12_RENDER_TARGET_VIEW_DESC_0, D3D12_RESOURCE_BARRIER, D3D12_RESOURCE_BARRIER_0,
    D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, D3D12_RESOURCE_BARRIER_FLAG_NONE,
    D3D12_RESOURCE_BARRIER_TYPE_TRANSITION, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_DIMENSION_TEXTURE3D, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
    D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATE_COMMON,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_GENERIC_READ, D3D12_RESOURCE_STATE_PRESENT,
    D3D12_RESOURCE_TRANSITION_BARRIER, D3D12_ROOT_DESCRIPTOR_TABLE, D3D12_ROOT_PARAMETER,
    D3D12_ROOT_PARAMETER_0, D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE, D3D12_ROOT_SIGNATURE_DESC,
    D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT, D3D12_RTV_DIMENSION_TEXTURE1D,
    D3D12_RTV_DIMENSION_TEXTURE1DARRAY, D3D12_RTV_DIMENSION_TEXTURE2D,
    D3D12_RTV_DIMENSION_TEXTURE2DARRAY, D3D12_RTV_DIMENSION_TEXTURE2DMS,
    D3D12_RTV_DIMENSION_TEXTURE3D, D3D12_SAMPLER_DESC, D3D12_SHADER_BYTECODE,
    D3D12_SHADER_RESOURCE_VIEW_DESC, D3D12_SHADER_RESOURCE_VIEW_DESC_0,
    D3D12_SHADER_VISIBILITY_ALL, D3D12_SRV_DIMENSION_BUFFER, D3D12_SRV_DIMENSION_TEXTURE1D,
    D3D12_SRV_DIMENSION_TEXTURE1DARRAY, D3D12_SRV_DIMENSION_TEXTURE2D,
    D3D12_SRV_DIMENSION_TEXTURE2DARRAY, D3D12_SRV_DIMENSION_TEXTURE2DMS,
    D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY, D3D12_SRV_DIMENSION_TEXTURE3D,
    D3D12_SRV_DIMENSION_TEXTURECUBE, D3D12_SRV_DIMENSION_TEXTURECUBEARRAY,
    D3D12_STREAM_OUTPUT_DESC, D3D12_TEX1D_ARRAY_DSV, D3D12_TEX1D_ARRAY_RTV, D3D12_TEX1D_ARRAY_SRV,
    D3D12_TEX1D_DSV, D3D12_TEX1D_RTV, D3D12_TEX1D_SRV, D3D12_TEX2DMS_ARRAY_SRV, D3D12_TEX2DMS_DSV,
    D3D12_TEX2DMS_RTV, D3D12_TEX2DMS_SRV, D3D12_TEX2D_ARRAY_DSV, D3D12_TEX2D_ARRAY_RTV,
    D3D12_TEX2D_ARRAY_SRV, D3D12_TEX2D_DSV, D3D12_TEX2D_RTV, D3D12_TEX2D_SRV, D3D12_TEX3D_RTV,
    D3D12_TEX3D_SRV, D3D12_TEXCUBE_ARRAY_SRV, D3D12_TEXCUBE_SRV, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
    D3D12_TEXTURE_LAYOUT_UNKNOWN, D3D12_UAV_DIMENSION_BUFFER, D3D12_UNORDERED_ACCESS_VIEW_DESC,
    D3D12_UNORDERED_ACCESS_VIEW_DESC_0, D3D_ROOT_SIGNATURE_VERSION_1_0,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32_TYPELESS,
    DXGI_FORMAT_UNKNOWN, DXGI_MODE_SCALING_UNSPECIFIED, DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIFactory2, IDXGISwapChain3, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FULLSCREEN_DESC, DXGI_SWAP_EFFECT_FLIP_DISCARD,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use super::convert;
use super::record::StateTracker;

mod backend;
mod commands;
mod descriptors;
mod handles;
mod init;
mod memory;
mod pipelines;
mod release;
mod sets;
mod surface;
mod sync;
mod views;

/// A COM object the backend keeps between calls.
///
/// The `windows` crate deliberately does not mark its COM wrappers
/// `Send`/`Sync`: the runtime cannot know that every object is
/// thread-safe. The D3D12 objects this backend touches are otherwise
/// created single-threaded and carried by a `Send + Sync` device resource,
/// so the wrapper is the boundary where that obligation is taken over.
///
/// A private twin of the D3D11 `DxCom` on purpose: hoisting the type into
/// `backend/common.rs` was proposed and deferred until the backend's owner
/// (GLM2) agrees in the agent chat — the backend folder is the safer
/// default until then.
pub(crate) struct DxCom<T>(pub T);
unsafe impl<T> Send for DxCom<T> {}
unsafe impl<T> Sync for DxCom<T> {}
impl<T: Interface> Clone for DxCom<T> {
    fn clone(&self) -> Self {
        DxCom(self.0.clone())
    }
}

/// One tracked handle of the D3D12 handle table.
pub(crate) enum D3DObject {
    Buffer(BufferEntry),
    Texture(TextureEntry),
    /// A texture view: the resource it looks into, the RHI format every
    /// descriptor is built from, and the subresource window. No descriptor
    /// is created here — descriptors are written where they land (a
    /// descriptor-set block, a framebuffer attachment).
    View(ViewEntry),
    /// A sampler description. The device-side sampler descriptor is written
    /// where the sampler binding lands, so one sampler description can feed
    /// many sets (the same CreateSampler data, repeated cheaply).
    Sampler(SamplerEntry),
    /// A shader module: the DXBC container bytes, kept for the pipeline
    /// creator that turns per-stage modules into one PSO.
    Shader(ShaderEntry),
    GraphicsPipeline(GraphicsPipelineEntry),
    /// The compute PSO and the root signature the dispatch path binds.
    ComputePipeline(ComputePipelineEntry),
    /// A render pass object is only its description: D3D12 has no render
    /// pass concept, so the emulation keeps the description (the same shape
    /// the D3D11 backend tracks).
    Pass(RenderPassDesc),
    /// A framebuffer: one RTV descriptor per colour attachment and the one
    /// depth-stencil descriptor, allocated once from the CPU-only pools so
    /// the pass binds pointers instead of recreating views per frame.
    Framebuffer(FramebufferEntry),
    /// A descriptor set layout: the bindings and their per-pool descriptor
    /// totals, the plan everything binding-related reads.
    Layout(LayoutEntry),
    /// A descriptor set: the contiguous block reserved per pool, filled by
    /// `write_descriptors` and bound by its GPU handle.
    Set(SetEntry),
}

// COM wrappers and a raw persistent mapped pointer are carried across
// threads only through the handle table below; D3D12 objects are free
// threaded, and the mapped pointer is only dereferenced while the caller
// keeps the mapping alive.
unsafe impl Send for D3DObject {}
unsafe impl Sync for D3DObject {}

/// A committed buffer: which heap it lives in, how big, and (uploads only)
/// its persistent mapping.
pub(crate) struct BufferEntry {
    resource: DxCom<ID3D12Resource>,
    size: u64,
    /// `true` when the buffer lives in the UPLOAD heap and is persistently
    /// mapped for host writes.
    upload_heap: bool,
    /// The mapping returned by `Map` at creation for upload-heap buffers;
    /// `null` for device-only buffers.
    mapped: *mut core::ffi::c_void,
    /// The D3D12 state the buffer was created in — the state it lives in
    /// between submits. COMMON for the DEFAULT heap, GENERIC_READ for
    /// UPLOAD (the documented `CreateCommittedResource` requirement). The
    /// recorded-list translator seeds its per-list tracker from this, and
    /// the D3D12 heap contract keeps the upload home permanent (an
    /// upload-heap resource never leaves GENERIC_READ, so it never takes a
    /// transition barrier at all).
    home_state: D3D12_RESOURCE_STATES,
}

/// A committed texture: the resource and the RHI description it was built
/// from (mip sizes and subresource indexing are computed from the desc).
pub(crate) struct TextureEntry {
    resource: DxCom<ID3D12Resource>,
    desc: TextureDesc,
    /// The creation state (COMMON today — every texture is born in the
    /// DEFAULT heap); the translator's tracker seeds from it.
    home_state: D3D12_RESOURCE_STATES,
}

impl BufferEntry {
    /// The underlying resource, for call sites outside this module — the
    /// recorded-list translator tracks barrier state against it.
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource.0
    }

    /// The buffer's byte size, for the translator's range checks.
    pub(crate) fn size(&self) -> u64 {
        self.size
    }

    /// The state the buffer was created in (see the field doc).
    pub(crate) fn home_state(&self) -> D3D12_RESOURCE_STATES {
        self.home_state
    }
}

impl TextureEntry {
    /// The underlying resource, for the recorded-list translator.
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource.0
    }

    /// The descriptor the texture was created from.
    pub(crate) fn desc(&self) -> &TextureDesc {
        &self.desc
    }

    /// The state the texture was created in (see the field doc).
    pub(crate) fn home_state(&self) -> D3D12_RESOURCE_STATES {
        self.home_state
    }
}

/// A texture view: which resource it looks into and the subresource window.
/// Descriptors are created where they land, so the entry carries only the
/// facts every descriptor type (SRV, RTV, DSV) needs — the resource, the
/// view shape, the parent's tracking handle, and the mip/layer window.
pub(crate) struct ViewEntry {
    resource: DxCom<ID3D12Resource>,
    /// The parent texture's tracked handle: the recorded-list translator
    /// tracks barrier state against the *texture*, not the view.
    texture_handle: u64,
    /// The RHI format the view reads through: the resource's own format, or
    /// the depth reformat the caller asked for (`convert::depth_srv_format`).
    format: Format,
    /// The RHI view shape the caller asked for (cube views read six faces).
    view_type: crate::resource::TextureViewType,
    /// The parent's own dimensions and multisample count: descriptor dims
    /// come from the resource tree with the view's window on top.
    dimensions: TextureDimensions,
    multisampled: bool,
    /// The mip window: `base_mip..base_mip + mip_levels`.
    base_mip: u32,
    mip_levels: u32,
    /// The array-layer window: `base_layer..base_layer + layer_count`.
    base_layer: u32,
    layer_count: u32,
}

impl Clone for ViewEntry {
    fn clone(&self) -> Self {
        ViewEntry {
            resource: self.resource.clone(),
            texture_handle: self.texture_handle,
            format: self.format,
            view_type: self.view_type,
            dimensions: self.dimensions,
            multisampled: self.multisampled,
            base_mip: self.base_mip,
            mip_levels: self.mip_levels,
            base_layer: self.base_layer,
            layer_count: self.layer_count,
        }
    }
}

impl ViewEntry {
    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource.0
    }

    /// The RHI format descriptors are built from.
    pub(crate) fn rhi_format(&self) -> Format {
        self.format
    }

    /// The parent texture's tracked handle for the barrier tracker.
    pub(crate) fn texture_handle(&self) -> u64 {
        self.texture_handle
    }

    /// The RHI view shape the caller asked for.
    pub(crate) fn view_type(&self) -> crate::resource::TextureViewType {
        self.view_type
    }

    /// The parent resource's dimensions.
    pub(crate) fn dimensions(&self) -> TextureDimensions {
        self.dimensions
    }

    /// `true` when the parent is multisampled (its views read MS planes).
    pub(crate) fn multisampled(&self) -> bool {
        self.multisampled
    }

    /// The SRV format: the depth family reads through the typed depth-first
    /// format the conversion layer pairs with the typeless resource.
    pub(crate) fn srv_format(&self) -> Option<DXGI_FORMAT> {
        match convert::typeless_base(self.format) {
            Some(_) => convert::depth_srv_format(self.format),
            None => convert::dxgi_format(self.format),
        }
    }

    /// The RTV/DSV typed format (depth views keep the typed depth).
    pub(crate) fn target_format(&self) -> Option<DXGI_FORMAT> {
        convert::dxgi_format(self.format)
    }

    pub(crate) fn base_mip(&self) -> u32 {
        self.base_mip
    }

    pub(crate) fn mip_levels(&self) -> u32 {
        self.mip_levels
    }

    pub(crate) fn base_layer(&self) -> u32 {
        self.base_layer
    }

    pub(crate) fn layer_count(&self) -> u32 {
        self.layer_count
    }
}

/// A sampler description; the descriptor is written where it binds.
#[derive(Clone)]
pub(crate) struct SamplerEntry {
    desc: crate::resource::SamplerDesc,
}

impl SamplerEntry {
    pub(crate) fn desc(&self) -> &crate::resource::SamplerDesc {
        &self.desc
    }
}

/// A shader module: the DXBC container and its declared format.
#[derive(Clone)]
pub(crate) struct ShaderEntry {
    // Bug №788: the format tag for the shader-type dispatch — creation feeds
    // `code()` only today. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    format: crate::shader::ShaderFormat,
    code: Vec<u8>,
}

impl ShaderEntry {
    // Bug №788: the reader of the format tag above; wired together when the
    // shader-type dispatch lands. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) fn format(&self) -> crate::shader::ShaderFormat {
        self.format
    }

    pub(crate) fn code(&self) -> &[u8] {
        &self.code
    }
}

/// The root signature, PSO, and binding facts the recorded draw path reads.
#[derive(Clone)]
pub(crate) struct GraphicsPipelineEntry {
    root_signature: DxCom<ID3D12RootSignature>,
    pso: DxCom<ID3D12PipelineState>,
    topology: D3D_PRIMITIVE_TOPOLOGY,
    /// `stride per input slot`, filling `BindVertexBuffers` views.
    vertex_strides: Vec<(u32, u32)>,
    /// How many root-table parameters the pipeline declares — one per set.
    num_sets: usize,
    viewports: Vec<crate::types::Viewport>,
    scissors: Vec<crate::types::Scissor>,
    blend_factor: [f32; 4],
}

impl GraphicsPipelineEntry {
    pub(crate) fn root_signature(&self) -> &ID3D12RootSignature {
        &self.root_signature.0
    }

    pub(crate) fn pso(&self) -> &ID3D12PipelineState {
        &self.pso.0
    }

    pub(crate) fn topology(&self) -> D3D_PRIMITIVE_TOPOLOGY {
        self.topology
    }

    pub(crate) fn vertex_strides(&self) -> &[(u32, u32)] {
        &self.vertex_strides
    }

    pub(crate) fn num_sets(&self) -> usize {
        self.num_sets
    }

    pub(crate) fn viewports(&self) -> &[crate::types::Viewport] {
        &self.viewports
    }

    pub(crate) fn scissors(&self) -> &[crate::types::Scissor] {
        &self.scissors
    }

    pub(crate) fn blend_factor(&self) -> [f32; 4] {
        self.blend_factor
    }
}

/// A descriptor set layout: the bindings and each pool's descriptor total.
#[derive(Clone)]
pub(crate) struct LayoutEntry {
    pub(crate) bindings: Vec<crate::descriptor::DescriptorBinding>,
    /// Total descriptors drawing from the CBV/SRV/UAV pool.
    pub(crate) cbv_srv_uav_count: u32,
    /// Total descriptors drawing from the sampler pool.
    pub(crate) sampler_count: u32,
    /// The root-table kind classification: `None` means a sampler-only set
    /// (or an empty one — no tables at all).
    // Bug №788: the classification bits feed the recorded bind path, which is
    // not wired yet. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) cbv_srv_uav: bool,
    #[allow(dead_code)]
    pub(crate) sampler: bool,
}

impl LayoutEntry {
    /// The declared-count roll of descriptors the binding consumes, for the
    /// set block foreign binding offset math.
    // Bug №788: consumed by the same unwired bind path as the classification
    // bits above. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) fn descriptor_offsets(&self) -> Vec<(u32, u32)> {
        let mut offsets = Vec::with_capacity(self.bindings.len());
        let mut running: u32 = 0;
        for binding in &self.bindings {
            offsets.push((binding.binding, running));
            running += binding.count;
        }
        offsets
    }

    /// The offset of one declared binding, `None` when the write addresses a
    /// binding the layout has no entry for.
    pub(crate) fn binding_offset(
        &self,
        binding: u32,
    ) -> Option<(D3D12_DESCRIPTOR_RANGE_TYPE, u32)> {
        let mut running: u32 = 0;
        for declared in &self.bindings {
            if declared.binding == binding {
                return Some((convert::descriptor_range_type(declared.ty)?, running));
            }
            running += declared.count;
        }
        None
    }

    /// The size of one declared binding.
    pub(crate) fn binding_count(&self, binding: u32) -> Option<u32> {
        self.bindings
            .iter()
            .find(|declared| declared.binding == binding)
            .map(|declared| declared.count)
    }
}

#[derive(Clone)]
pub(crate) struct ComputePipelineEntry {
    pub(crate) root_signature: DxCom<ID3D12RootSignature>,
    pub(crate) pso: DxCom<ID3D12PipelineState>,
}

/// A descriptor set: block bases reserved once at creation.
#[derive(Clone)]
pub(crate) struct SetEntry {
    layout: LayoutEntry,
    /// Base index in the CBV/SRV/UAV pool, when the set uses it.
    block_base: Option<usize>,
    /// Base index in the sampler pool, when the set uses it.
    sampler_block_base: Option<usize>,
}

impl SetEntry {
    pub(crate) fn layout(&self) -> &LayoutEntry {
        &self.layout
    }

    pub(crate) fn block_base(&self) -> Option<usize> {
        self.block_base
    }

    pub(crate) fn sampler_block_base(&self) -> Option<usize> {
        self.sampler_block_base
    }
}

/// A framebuffer: descriptor slots allocated once, bound by pointer.
#[derive(Clone)]
pub(crate) struct FramebufferEntry {
    /// RTV pool slots, one per colour attachment in declared order.
    pub(crate) rtv_slots: Vec<usize>,
    /// The parent texture's tracked handle per RTV, declared order — the
    /// recorded pass moves those textures through their bar states.
    pub(crate) rtv_handles: Vec<u64>,
    /// DSV pool slot when a depth attachment exists.
    pub(crate) dsv_slot: Option<usize>,
    /// The depth texture's tracked handle, when it exists.
    pub(crate) dsv_handle: Option<u64>,
    /// Window of the framebuffer the render area pins.
    // Bug №788: the recorded pass takes the render area from the pass
    // descriptor today; these are the framebuffer-window source it was written
    // for. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) width: u32,
    #[allow(dead_code)]
    pub(crate) height: u32,
}

/// The D3D12 device resource handed to `Device::from_parts`.
pub struct D3D12Device {
    device: DxCom<ID3D12Device>,
    queue: DxCom<ID3D12CommandQueue>,
    fence: DxCom<ID3D12Fence>,
    /// One direct allocator the sequential copy path resets per call.
    allocator: DxCom<ID3D12CommandAllocator>,
    /// One graphics command list the sequential copy path resets per call.
    command_list: DxCom<ID3D12GraphicsCommandList>,
    /// The four descriptor heaps the graphics and compute paths draw from
    /// (M3, Баг№707): CBV/SRV/UAV and sampler shader-visible, RTV/DSV
    /// CPU-only. Built once here, carved from by the view, set, and
    /// descriptor-table creators through `heaps()`.
    heaps: super::descriptor::DescriptorHeaps,
    physical_name: String,
    handles: Arc<Mutex<HashMap<u64, D3DObject>>>,
    next_id: AtomicU64,
    /// The state each tracked resource is believed to be in between submits.
    /// D2: the tracker used to be rebuilt per command list and seeded from the
    /// resource's home state, forgetting that `EndRenderPass` leaves an
    /// attachment in its final layout (PRESENT for a back buffer). The next
    /// list then declared the wrong `StateBefore`. It lives here so it spans
    /// lists, and upload/download paths update it too.
    states: Arc<Mutex<StateTracker>>,
    /// Serialises the one allocator + command list pair.
    ///
    /// D5: `D3D12Device` is `Send + Sync`, but `submit_sequential` reset and
    /// recorded through shared allocator/list fields. Two threads submitting
    /// at once would reset each other's recording mid-list. Every sequential
    /// submit holds this for its whole reset..wait cycle.
    submit: Mutex<()>,
}

impl std::fmt::Debug for D3D12Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3D12Device")
            .field("physical", &self.physical_name)
            .finish()
    }
}

/// Run `record` as the sole owner of the device's state tracker: the submit
/// lock is held across the snapshot and the commit.
///
/// BUGS №1067: two submits that each snapshot outside the lock both start
/// from the same map, and the second whole-map commit erases the first one's
/// update even though the two lists ran one after the other. Taking both
/// halves under the lock makes the tracker's history the same as the command
/// list's history. The commit is skipped when `record` fails: a list that
/// never executed must not become the device's belief (D2).
fn tracker_session<T>(
    submit: &Mutex<()>,
    states: &Mutex<StateTracker>,
    record: impl FnOnce(&mut StateTracker) -> RhiResult<T>,
) -> RhiResult<T> {
    let _session = submit.lock().unwrap();
    let mut tracker = states.lock().unwrap().clone();
    let outcome = record(&mut tracker)?;
    *states.lock().unwrap() = tracker;
    Ok(outcome)
}

/// Take the submit lock for one release batch.
///
/// The batch waits for the GPU, then removes objects from the handle table,
/// forgets them in the barrier tracker and destroys them. Without the lock a
/// concurrent `submit_tracked` can be between its snapshot and its commit:
/// the release would destroy resources the recorder still references (its
/// `ExecuteCommandLists` runs later -> use-after-free), and the submit's
/// whole-map commit would resurrect the entries the release just forgot.
/// Holding the same lock the recorder takes makes the batch exclusive with
/// recording, exactly like `tracker_session` does for a submit.
fn release_batch_guard(submit: &Mutex<()>) -> std::sync::MutexGuard<'_, ()> {
    let guard = match submit.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            // A poisoned lock means a recorder panicked. Refusing to release
            // would leak; the recovered guard still excludes new recorders.
            eprintln!(
                "[rhi/d3d12] the submit lock was poisoned before a release batch; \
                 continuing under the recovered lock"
            );
            poisoned.into_inner()
        }
    };
    // Test-only: a unit test of the guard cannot see whether `release_many`
    // still uses it, so the call site is counted.
    #[cfg(test)]
    RELEASE_BATCHES.with(|count| count.set(count.get() + 1));
    guard
}

// Test-only: how many release batches took the submit lock.
#[cfg(test)]
thread_local! {
    static RELEASE_BATCHES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Release the COM reference a texture-copy location carries.
///
/// `D3D12_TEXTURE_COPY_LOCATION::pResource` is a `ManuallyDrop`, so dropping
/// the struct never releases the reference; `CopyTextureRegion` keeps
/// nothing, which makes the reference the caller's. The upload path released
/// its per-mip clones; the download path did not, leaking one reference to the
/// staging buffer and one to the texture on every readback.
fn release_copy_location<T>(resource: &mut std::mem::ManuallyDrop<Option<T>>) {
    // SAFETY: the copy that used the reference is recorded and the location
    // is not used again. `take` moves the value out; `ptr::write` puts a
    // defined `None` back without dropping the moved-out value (an ordinary
    // assignment through `DerefMut` would drop it a second time).
    unsafe {
        let taken = std::mem::ManuallyDrop::take(resource);
        std::ptr::write(resource, std::mem::ManuallyDrop::new(None));
        drop(taken);
    }
}

// The `(StateBefore, StateAfter)` pairs `transition_subresource` emitted on
// this thread, in order. Test-only: the tracker's belief is otherwise only
// observable through the barriers it produces, and the D3D12 debug layer
// does not fail the list on a wrong `StateBefore` here.
#[cfg(test)]
thread_local! {
    static TRANSITIONS: std::cell::RefCell<Vec<(D3D12_RESOURCE_STATES, D3D12_RESOURCE_STATES)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

// One-shot fault injection for the idle wait. A release test needs the
// failure branch of `release_many`, and a removed device is the only real
// way to produce it; `fence_signal_wait` consumes the flag and reports the
// error without touching the fence, so the device stays healthy.
#[cfg(test)]
thread_local! {
    static FAIL_NEXT_WAIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Why a fence poll may stop before the target value arrives.
///
/// Bugs №376/№377: a poll that only compares `<` treats `u64::MAX` (what
/// `GetCompletedValue` reports for a removed device) as "almost there" and
/// spins forever, and the value arithmetic could wrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FencePoll {
    Pending,
    Reached,
    DeviceLost,
}

fn fence_poll(completed: u64, target: u64) -> FencePoll {
    if completed == u64::MAX {
        // A removed device makes every fence read as u64::MAX; pending work
        // is considered complete, but "signalled" here does not mean the
        // wait succeeded, so it must not be reported as Reached.
        FencePoll::DeviceLost
    } else if completed >= target {
        FencePoll::Reached
    } else {
        FencePoll::Pending
    }
}

#[cfg(test)]
mod aborted_submit_contract;
#[cfg(test)]
mod cbv_alignment_contract;
#[cfg(test)]
mod compute_pipeline_release_contract;
#[cfg(test)]
mod compute_tables_contract;
#[cfg(test)]
mod fence_wait_contract;
#[cfg(test)]
mod presentation;
#[cfg(test)]
mod release_batch_contract;
#[cfg(test)]
mod release_surface;
#[cfg(test)]
mod shader_format_contract;
#[cfg(test)]
mod texture_desc_contract;
#[cfg(test)]
mod tracked_transfer_contract;
#[cfg(test)]
mod tracker_session_contract;
#[cfg(test)]
mod uav_fence_probe;
#[cfg(test)]
mod vertex_signature_contract;
#[cfg(test)]
mod view_desc_contract;
