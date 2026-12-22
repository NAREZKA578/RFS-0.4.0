//! Direct3D 11 Device Resource
//!
//! Implements `BackendResource` over a real `ID3D11Device` plus its immediate
//! context. Resources are tracked in one handle table keyed by `u64`, mirror
//! of the `GpuResource` handles the RHI types carry.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use crate::command::pass::render::RenderPassDesc;
use crate::descriptor::layout::DescriptorType;
use crate::resource::TextureDesc;
use crate::shader::module::ShaderFormat;
use crate::types::{BufferUsage, ShaderStage, TextureDimensions};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11BlendState, ID3D11Buffer, ID3D11ComputeShader, ID3D11DepthStencilState,
    ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout,
    ID3D11PixelShader, ID3D11RasterizerState, ID3D11RenderTargetView, ID3D11Resource,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11UnorderedAccessView, ID3D11VertexShader,
};

mod backend;
mod commands;
mod descriptors;
mod handles;
mod init;
mod memory;
mod passes;
mod pipelines;
mod release;
mod shaders;
mod surface;
mod views;

#[cfg(test)]
mod blend_attachment_contract;
#[cfg(test)]
mod compute_pipeline_release_contract;
#[cfg(test)]
mod cube_and_samples_contract;
#[cfg(test)]
mod descriptor_slot_contract;
#[cfg(test)]
mod layered_view_contract;
#[cfg(test)]
mod presentation;
#[cfg(test)]
mod release_surface;
#[cfg(test)]
mod shader_container_parts;
#[cfg(test)]
mod shader_format_contract;
#[cfg(test)]
mod uav_options_contract;
#[cfg(test)]
mod vertex_signature_contract;
#[cfg(test)]
mod view_forms_contract;
#[cfg(test)]
mod wait_idle_event_contract;

/// A COM object the backend keeps between calls.
///
/// The `windows` crate deliberately does not mark its COM wrappers `Send`/`
/// `Sync`: the runtime cannot know that every object is thread-safe. The
/// device used here is created with `ID3D11Multithread::SetMultithreadProtected`
/// turned on, and every object the backend touches lives under that device or
/// its immediate context, so shared use stays inside the internal-guard model
/// D3D11 defines for device-created objects. The wrapper is the boundary
/// where that obligation is taken over.
pub(crate) struct DxCom<T>(pub T);
unsafe impl<T> Send for DxCom<T> {}
unsafe impl<T> Sync for DxCom<T> {}
impl<T: Interface> Clone for DxCom<T> {
    fn clone(&self) -> Self {
        DxCom(self.0.clone())
    }
}

/// One managed buffer.
#[derive(Clone)]
pub(crate) struct BufferEntry {
    pub buffer: DxCom<ID3D11Buffer>,
    // Bug №788: no reader yet — the D3D11 bind path will need it for size
    // checks. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub size: u64,
    pub usage: BufferUsage,
    pub host_visible: bool,
    /// Raw-buffer views for storage use; created for a storage buffers at
    /// buffer creation time because both views are trivial then.
    pub srv: Option<DxCom<ID3D11ShaderResourceView>>,
    pub uav: Option<DxCom<ID3D11UnorderedAccessView>>,
}

/// One managed image resource plus its RHI description.
pub(crate) struct TextureEntry {
    pub resource: DxCom<ID3D11Resource>,
    pub desc: TextureDesc,
    /// The whole-resource view roles the resource's usage bits allow. An RHI
    /// view with a narrower window gets its own `D3DObject::View`; this entry
    /// stays the full-texture fallback (and what a swapchain buffer carries).
    pub roles: ViewEntry,
}

/// The subresource window a texture view covers.
///
/// Carried next to the view roles so a framebuffer can build the one-mip
/// one-slice descriptor an attachment names, and so a descriptor write can
/// bind exactly the layers and mips the RHI view declared instead of the
/// whole texture.
#[derive(Clone)]
pub(crate) struct ViewWindow {
    pub resource: DxCom<ID3D11Resource>,
    pub texture: TextureDesc,
    pub shape: ViewShape,
}

/// The shape a view reads its window through: the resource tree, the
/// declared view type, and the resolved mip/layer window.
///
/// Pure data on purpose: the descriptor-form decisions in `views.rs` are
/// functions of it and are unit-tested without a device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ViewShape {
    pub dimensions: TextureDimensions,
    pub view_type: crate::resource::TextureViewType,
    pub depth: u32,
    pub multisampled: bool,
    pub base_mip: u32,
    pub mip_levels: u32,
    pub base_layer: u32,
    pub layer_count: u32,
}

/// All view roles one RHI texture view can serve, created from the source
/// texture's usage bits, plus the window they were made for.
#[derive(Clone)]
pub(crate) struct ViewEntry {
    pub srv: Option<DxCom<ID3D11ShaderResourceView>>,
    pub rtv: Option<DxCom<ID3D11RenderTargetView>>,
    pub uav: Option<DxCom<ID3D11UnorderedAccessView>>,
    pub dsv: Option<DxCom<ID3D11DepthStencilView>>,
    pub window: ViewWindow,
}

#[derive(Clone)]
pub(crate) struct GraphicsPipelineEntry {
    pub vs: Option<DxCom<ID3D11VertexShader>>,
    pub ps: Option<DxCom<ID3D11PixelShader>>,
    pub input_layout: Option<DxCom<ID3D11InputLayout>>,
    pub topology: Option<D3D_PRIMITIVE_TOPOLOGY>,
    pub rasterizer: Option<DxCom<ID3D11RasterizerState>>,
    pub blend: Option<DxCom<ID3D11BlendState>>,
    pub blend_constants: [f32; 4],
    pub depth_stencil: Option<DxCom<ID3D11DepthStencilState>>,
    /// Stride per D3D slot, so `BindVertexBuffers` can fill the call.
    pub vertex_strides: HashMap<u32, u32>,
    // Bug №788: layout ids for bind-time set validation — the D3D11 bind path
    // is not wired. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub set_layouts: Vec<u64>,
}

pub(crate) struct ComputePipelineEntry {
    pub cs: DxCom<ID3D11ComputeShader>,
}

pub(crate) struct ShaderEntry {
    pub format: ShaderFormat,
    pub code: Vec<u8>,
}

pub(crate) struct FramebufferEntry {
    pub rtvs: Vec<DxCom<ID3D11RenderTargetView>>,
    pub dsv: Option<DxCom<ID3D11DepthStencilView>>,
    pub width: u32,
    pub height: u32,
}

/// Everything a bound descriptor slot needs at bind time.
#[derive(Clone)]
pub(crate) enum WriteKind {
    /// A constant buffer, bound whole. D3D11 binds constant buffers without
    /// offsets, so a write carrying a non-zero offset is refused.
    Constant {
        buffer: DxCom<ID3D11Buffer>,
    },
    Texture {
        srv: DxCom<ID3D11ShaderResourceView>,
    },
    /// A storage binding. Compute gets the UAV when there is one; graphics
    /// stages read only, so they always get the SRV.
    Storage {
        uav: Option<DxCom<ID3D11UnorderedAccessView>>,
        srv: Option<DxCom<ID3D11ShaderResourceView>>,
    },
    /// A storage-texture binding: always the texture view's UAV.
    StorageTexture {
        uav: DxCom<ID3D11UnorderedAccessView>,
    },
    Sampler {
        sampler: DxCom<ID3D11SamplerState>,
    },
    CombinedTextureSampler {
        srv: DxCom<ID3D11ShaderResourceView>,
        sampler: DxCom<ID3D11SamplerState>,
    },
}

#[derive(Clone)]
pub(crate) struct SetWrite {
    pub binding: u32,
    /// The descriptor-array element this write addresses, as an offset from
    /// `binding`: the D3D register is `binding + base_element`.
    pub base_element: u32,
    /// The declared type, kept for the bind-check path.
    // Bug №788: no reader yet. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub ty: DescriptorType,
    pub stages: ShaderStage,
    pub kind: WriteKind,
}

/// The D3D register (t#, s#, b# or u#) a descriptor-array write lands on.
///
/// Every element of an array used to be written to the binding's own
/// register, so only the last element of each array survived.
pub(crate) fn descriptor_slot(binding: u32, base_element: u32) -> u32 {
    binding.saturating_add(base_element)
}

impl SetWrite {
    /// The D3D register this write lands on.
    pub(crate) fn slot(&self) -> u32 {
        descriptor_slot(self.binding, self.base_element)
    }
}

pub(crate) enum D3DObject {
    Buffer(BufferEntry),
    Texture(TextureEntry),
    /// A texture view with its own descriptor window: per-layer and per-mip
    /// views cannot reuse the texture's whole-resource roles.
    View(ViewEntry),
    Sampler(DxCom<ID3D11SamplerState>),
    Shader(ShaderEntry),
    GraphicsPipeline(GraphicsPipelineEntry),
    ComputePipeline(ComputePipelineEntry),
    /// A render pass object is only its description: D3D11 has no render pass
    /// concept, so the emulation keeps the description.
    // Bug №788: nothing reads the kept description yet — D3D11 pass execution
    // is not wired. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    Pass(RenderPassDesc),
    Framebuffer(FramebufferEntry),
    /// Tracked for `ReleaseKind::DescriptorSetLayout` bookkeeping only.
    Layout,
}

#[derive(Default)]
pub(crate) struct HandleTable {
    pub map: HashMap<u64, D3DObject>,
}

/// Per-stage slot counts, from the feature level and the confirmed D3D10.x
/// hardware option (compute with raw and structured buffers).
// Bug №788: the slot numbers have no reader — they are meant for the bind-time
// enforcement the D3D11 record path has not reached. Kept per the
// dead-is-not-removed policy.
#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) struct StageCaps {
    pub constant_buffers: u32,
    pub samplers: u32,
    pub srvs: u32,
    pub uavs: u32,
}

/// The D3D11 device resource handed to `Device::from_parts`.
pub struct D3D11Device {
    #[allow(dead_code)]
    pub(crate) device: DxCom<ID3D11Device>,
    pub(crate) context: DxCom<ID3D11DeviceContext>,
    physical_name: String,
    feature_level: u32,
    /// Shared with the swapchains this device created (D1/E1): a chain owns
    /// the entries it registered for its back buffers and must remove them on
    /// rebuild/drop, even if the device outlives it.
    handles: Arc<Mutex<HandleTable>>,
    next_id: AtomicU64,
    sets: Mutex<HashMap<u64, Vec<SetWrite>>>,
    // Bug №788: read today only by the also-dead `caps()` accessor below —
    // the enforcement path that would use it is not wired. Kept per the
    // dead-is-not-removed policy.
    #[allow(dead_code)]
    caps: StageCaps,
    /// "Compute Shaders Plus Raw And Structured Buffers Via Shader 4.x": the
    /// gate for storage UAVs at FL 11_0/11_1.
    pub(crate) uav_support: bool,
}

impl std::fmt::Debug for D3D11Device {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("D3D11Device")
            .field("physical", &self.physical_name)
            .field("feature_level", &format_args!("0x{:X}", self.feature_level))
            .finish()
    }
}
