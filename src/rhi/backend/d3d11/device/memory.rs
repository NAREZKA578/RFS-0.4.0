//! Memory-facing work: native buffer/texture objects, their raw views, and
//! the upload/download copy paths.

use crate::backend::d3d11::convert::{self, dxgi_format};
use crate::error::{RhiError, RhiResult};
use crate::resource::{Buffer, BufferDesc, GpuResource, Texture, TextureDesc};
use crate::types::{BufferUsage, TextureDimensions, TextureUsage};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Buffer, ID3D11Resource, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11Texture3D,
    ID3D11UnorderedAccessView, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_UNORDERED_ACCESS, D3D11_BIND_VERTEX_BUFFER, D3D11_BOX, D3D11_BUFFEREX_SRV,
    D3D11_BUFFEREX_SRV_FLAG_RAW, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_BUFFER_UAV_FLAG_RAW,
    D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_MAP_WRITE, D3D11_MAP_WRITE_DISCARD, D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS,
    D3D11_RESOURCE_MISC_TEXTURECUBE, D3D11_SHADER_RESOURCE_VIEW_DESC, D3D11_TEXTURE2D_DESC,
    D3D11_TEXTURE3D_DESC, D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC,
    D3D11_USAGE, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R32_TYPELESS, DXGI_SAMPLE_DESC,
};

use super::{BufferEntry, D3D11Device, D3DObject, DxCom, TextureEntry};

// ===========================================================================
// Resource creation
// ===========================================================================

impl D3D11Device {
    fn buffer_flags(desc: &BufferDesc) -> RhiResult<(D3D11_USAGE, u32, u32, u32)> {
        // Storage must be a default-usage buffer anyway (UAV forbids DYNAMIC),
        // and a host-visible storage buffer would silently lose CPU access.
        if desc.usage.contains(BufferUsage::STORAGE) && desc.is_host_mappable() {
            return Err(RhiError::BufferCreationError(
                "D3D11 storage buffers must be device-local: a UAV forbids the \
                 DYNAMIC usage a host-visible buffer needs"
                    .into(),
            ));
        }
        if desc.usage.contains(BufferUsage::UNIFORM) && desc.size > 65536 {
            return Err(RhiError::BufferCreationError(format!(
                "D3D11 constant buffers cannot exceed 65536 bytes (asked for {})",
                desc.size
            )));
        }
        let mut bind = 0u32;
        if desc.usage.contains(BufferUsage::VERTEX) {
            bind |= D3D11_BIND_VERTEX_BUFFER.0 as u32;
        }
        if desc.usage.contains(BufferUsage::INDEX) {
            bind |= D3D11_BIND_INDEX_BUFFER.0 as u32;
        }
        if desc.usage.contains(BufferUsage::UNIFORM) {
            bind |= D3D11_BIND_CONSTANT_BUFFER.0 as u32;
        }
        if desc.usage.contains(BufferUsage::STORAGE) {
            bind |= D3D11_BIND_SHADER_RESOURCE.0 as u32;
            bind |= D3D11_BIND_UNORDERED_ACCESS.0 as u32;
        }
        let misc = if desc.usage.contains(BufferUsage::STORAGE) {
            D3D11_RESOURCE_MISC_BUFFER_ALLOW_RAW_VIEWS.0 as u32
        } else {
            0
        };
        if desc.is_host_mappable() {
            if bind & (D3D11_BIND_UNORDERED_ACCESS.0 as u32) != 0 {
                return Err(RhiError::BufferCreationError(
                    "a GPU-writable storage buffer cannot also be host-visible on D3D11".into(),
                ));
            }
            // Uploads map with WRITE_DISCARD per call; D3D11 never hands out a
            // stable mapping to the caller.
            Ok((
                D3D11_USAGE_DYNAMIC,
                bind,
                D3D11_CPU_ACCESS_WRITE.0 as u32,
                misc,
            ))
        } else {
            Ok((D3D11_USAGE_DEFAULT, bind, 0, misc))
        }
    }

    // Bug №788: raw-buffer view element count — the UAV call site computes
    // counts inline today. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    fn element_count(size: u64) -> u32 {
        // Raw buffer views count DWORDs: an empty buffer is never legal anyway
        // because `BufferDesc::is_valid` rejects zero size.
        (size / 4) as u32
    }

    #[allow(clippy::type_complexity)] // the pair is the RHI's storage-view result
    pub(crate) fn create_storage_views(
        &self,
        buffer: &ID3D11Buffer,
        desc: &D3D11_BUFFER_DESC,
    ) -> RhiResult<(
        Option<DxCom<ID3D11ShaderResourceView>>,
        Option<DxCom<ID3D11UnorderedAccessView>>,
    )> {
        if self.uav_support {
            let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: windows::Win32::Graphics::Direct3D::D3D_SRV_DIMENSION_BUFFEREX,
                Anonymous:
                    windows::Win32::Graphics::Direct3D11::D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                        BufferEx: D3D11_BUFFEREX_SRV {
                            FirstElement: 0,
                            NumElements: desc.ByteWidth / 4,
                            Flags: D3D11_BUFFEREX_SRV_FLAG_RAW.0 as u32,
                        },
                    },
            };
            let mut srv: Option<ID3D11ShaderResourceView> = None;
            unsafe {
                self.device
                    .0
                    .CreateShaderResourceView(buffer, Some(&srv_desc), Some(&mut srv))
            }
            .map_err(|e| RhiError::BufferCreationError(format!("raw storage-buffer SRV: {e}")))?;
            let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                Anonymous:
                    windows::Win32::Graphics::Direct3D11::D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D11_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: desc.ByteWidth / 4,
                            Flags: D3D11_BUFFER_UAV_FLAG_RAW.0 as u32,
                        },
                    },
            };
            let mut uav: Option<ID3D11UnorderedAccessView> = None;
            unsafe {
                self.device
                    .0
                    .CreateUnorderedAccessView(buffer, Some(&uav_desc), Some(&mut uav))
            }
            .map_err(|e| RhiError::BufferCreationError(format!("raw storage-buffer UAV: {e}")))?;
            let srv = srv.ok_or_else(|| {
                RhiError::BufferCreationError("raw storage-buffer SRV: no object returned".into())
            })?;
            let uav = uav.ok_or_else(|| {
                RhiError::BufferCreationError("raw storage-buffer UAV: no object returned".into())
            })?;
            Ok((Some(DxCom(srv)), Some(DxCom(uav))))
        } else {
            Err(RhiError::NotSupported(
                "this D3D11 adapter has no raw/structured-buffer-UAV support \
                 (D3D10.x hardware option absent), so storage buffers are unusable"
                    .into(),
            ))
        }
    }
}

// Texture objects and their views.
impl D3D11Device {
    /// Bind flags for a texture description.
    fn texture_flags(&self, desc: &TextureDesc) -> RhiResult<u32> {
        if desc.usage.contains(TextureUsage::STORAGE) && !self.uav_support {
            return Err(RhiError::NotSupported(
                "this D3D11 adapter cannot create storage textures: no raw \
                 UAV support"
                    .into(),
            ));
        }
        let mut bind = 0u32;
        if desc.usage.contains(TextureUsage::SAMPLED) || desc.usage.contains(TextureUsage::STORAGE)
        {
            bind |= D3D11_BIND_SHADER_RESOURCE.0 as u32;
        }
        if desc.usage.contains(TextureUsage::STORAGE) {
            bind |= D3D11_BIND_UNORDERED_ACCESS.0 as u32;
        }
        if desc.usage.contains(TextureUsage::COLOR_ATTACHMENT) {
            bind |= D3D11_BIND_RENDER_TARGET.0 as u32;
        }
        if desc.usage.contains(TextureUsage::DEPTH_STENCIL_ATTACHMENT) {
            bind |= D3D11_BIND_DEPTH_STENCIL.0 as u32;
        }
        if bind == 0 {
            return Err(RhiError::TextureCreationError(
                "the texture usage produces no D3D11 bind flag; a transfer-only \
                 texture is not expressible in D3D11"
                    .into(),
            ));
        }
        Ok(bind)
    }

    /// Create the native texture object for a description.
    ///
    /// Depth/stencil textures are created with a typeless format, which is the
    /// only shape where a DSV and shader read views can coexist on D3D11.
    fn create_texture_object(
        &self,
        desc: &TextureDesc,
    ) -> RhiResult<(DxCom<ID3D11Resource>, DXGI_FORMAT, DXGI_FORMAT)> {
        let dxgi = dxgi_format(desc.format).ok_or_else(|| {
            RhiError::TextureCreationError(format!(
                "D3D11 has no mapping for format {:?}",
                desc.format
            ))
        })?;
        // The format the RESOURCE is created with: typeless for depth, so a
        // DSV and a shader read view can coexist.
        let typeless = convert::resource_format(desc.format).ok_or_else(|| {
            RhiError::TextureCreationError(format!(
                "D3D11 has no creatable format for {:?}",
                desc.format
            ))
        })?;
        let bind = self.texture_flags(desc)?;
        let handle: DxCom<ID3D11Resource> = match desc.dimensions {
            TextureDimensions::D1 => {
                if desc.height != 1 || desc.depth != 1 {
                    return Err(RhiError::TextureCreationError(
                        "a 1D texture has height and depth 1".into(),
                    ));
                }
                if desc.sample_count.as_count() > 1 {
                    return Err(RhiError::NotSupported(
                        "multisampled textures are not supported by the D3D11 backend yet".into(),
                    ));
                }
                let d = D3D11_TEXTURE2D_DESC {
                    Width: desc.width,
                    Height: desc.height,
                    MipLevels: desc.mip_levels,
                    ArraySize: desc.array_layers,
                    Format: typeless,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut out: Option<ID3D11Texture2D> = None;
                unsafe { self.device.0.CreateTexture2D(&d, None, Some(&mut out)) }.map_err(
                    |e| {
                        RhiError::TextureCreationError(format!(
                            "CreateTexture2D 1D {}x{}: {e}",
                            desc.width, desc.height
                        ))
                    },
                )?;
                let resource = out
                    .ok_or_else(|| RhiError::TextureCreationError("no texture object".into()))?
                    .cast::<ID3D11Resource>()
                    .map_err(|e| {
                        RhiError::TextureCreationError(format!("texture resource cast: {e}"))
                    })?;
                DxCom(resource)
            }
            TextureDimensions::D2 | TextureDimensions::Cube => {
                if desc.dimensions == TextureDimensions::Cube
                    && (desc.width != desc.height || !desc.array_layers.is_multiple_of(6))
                {
                    return Err(RhiError::TextureCreationError(
                        "a cube texture is square and its layer count a multiple of 6".into(),
                    ));
                }
                if desc.sample_count.as_count() > 1 {
                    return Err(RhiError::NotSupported(
                        "multisampled textures are not supported by the D3D11 backend yet".into(),
                    ));
                }
                // For a cube the RHI's `array_layers` already counts faces
                // (a validation-enforced multiple of six), which is exactly
                // D3D11's `ArraySize` for a cube resource: multiplying by six
                // again created six faces per requested face.
                let d = D3D11_TEXTURE2D_DESC {
                    Width: desc.width,
                    Height: desc.height,
                    MipLevels: desc.mip_levels,
                    ArraySize: desc.array_layers,
                    Format: typeless,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    // A cube SRV/TEXTURECUBE form is only legal on a resource
                    // created with this flag; without it every cube view was a
                    // 2D view of six unrelated layers.
                    MiscFlags: if desc.dimensions == TextureDimensions::Cube {
                        D3D11_RESOURCE_MISC_TEXTURECUBE.0 as u32
                    } else {
                        0
                    },
                };
                let mut out: Option<ID3D11Texture2D> = None;
                unsafe { self.device.0.CreateTexture2D(&d, None, Some(&mut out)) }.map_err(
                    |e| {
                        RhiError::TextureCreationError(format!(
                            "CreateTexture2D {}x{}: {e}",
                            desc.width, desc.height
                        ))
                    },
                )?;
                let resource = out
                    .ok_or_else(|| RhiError::TextureCreationError("no texture object".into()))?
                    .cast::<ID3D11Resource>()
                    .map_err(|e| {
                        RhiError::TextureCreationError(format!("texture resource cast: {e}"))
                    })?;
                DxCom(resource)
            }
            TextureDimensions::D3 => {
                if desc.sample_count.as_count() > 1 {
                    return Err(RhiError::NotSupported(
                        "multisampled textures are not supported by the D3D11 backend yet".into(),
                    ));
                }
                let d = D3D11_TEXTURE3D_DESC {
                    Width: desc.width,
                    Height: desc.height,
                    Depth: desc.depth,
                    MipLevels: desc.mip_levels,
                    Format: typeless,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: bind,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let mut out: Option<ID3D11Texture3D> = None;
                unsafe { self.device.0.CreateTexture3D(&d, None, Some(&mut out)) }.map_err(
                    |e| {
                        RhiError::TextureCreationError(format!(
                            "CreateTexture3D {}x{}x{}: {e}",
                            desc.width, desc.height, desc.depth
                        ))
                    },
                )?;
                let resource = out
                    .ok_or_else(|| RhiError::TextureCreationError("no texture object".into()))?
                    .cast::<ID3D11Resource>()
                    .map_err(|e| {
                        RhiError::TextureCreationError(format!("texture resource cast: {e}"))
                    })?;
                DxCom(resource)
            }
        };
        Ok((handle, dxgi, typeless))
    }

    /// The D3D subresource index of one RHI mip/array pair.
    ///
    /// D3D11 orders subresources mip-major: `mip + array_layer * mip_levels`.
    fn subresource_index(texture: &TextureDesc, mip_level: u32, array_layer: u32) -> u32 {
        mip_level + array_layer * texture.mip_levels
    }

    pub(crate) fn create_texture_inner(&self, desc: &TextureDesc) -> RhiResult<u64> {
        desc.validate()?;
        let (resource, typed, base) = self.create_texture_object(desc)?;
        let roles = self.create_view_roles(&resource.0, desc, typed, base)?;
        let handle = self.next_handle();
        self.handles.lock().unwrap().map.insert(
            handle,
            D3DObject::Texture(TextureEntry {
                resource,
                desc: desc.clone(),
                roles,
            }),
        );
        Ok(handle)
    }
}

impl D3D11Device {
    pub(super) fn create_buffer(&self, desc: &BufferDesc) -> RhiResult<Buffer> {
        desc.validate().map_err(|e| {
            RhiError::BufferCreationError(format!("invalid buffer description: {e}"))
        })?;
        // Bug №816: D3D11 buffer sizes are expressed as u32 ByteWidth.
        if desc.size > u32::MAX as u64 {
            return Err(RhiError::BufferCreationError(format!(
                "buffer size {} exceeds D3D11 ByteWidth (u32::MAX)",
                desc.size
            )));
        }
        let (usage, bind, cpu_access, misc) = Self::buffer_flags(desc)?;
        let d3d_desc = D3D11_BUFFER_DESC {
            ByteWidth: desc.size as u32,
            Usage: usage,
            BindFlags: bind,
            CPUAccessFlags: cpu_access,
            MiscFlags: misc,
            StructureByteStride: 0,
        };
        let mut buffer: Option<ID3D11Buffer> = None;
        unsafe {
            self.device
                .0
                .CreateBuffer(&d3d_desc, None, Some(&mut buffer))
        }
        .map_err(|e| {
            RhiError::BufferCreationError(format!("CreateBuffer of {} bytes: {e}", desc.size))
        })?;
        let buffer = buffer.ok_or_else(|| {
            RhiError::BufferCreationError("CreateBuffer returned no object".into())
        })?;
        let (srv, uav) = if desc.usage.contains(BufferUsage::STORAGE) {
            self.create_storage_views(&buffer, &d3d_desc)?
        } else {
            (None, None)
        };
        let handle = self.next_handle();
        self.handles.lock().unwrap().map.insert(
            handle,
            D3DObject::Buffer(BufferEntry {
                buffer: DxCom(buffer),
                size: desc.size,
                usage: desc.usage,
                host_visible: desc.is_host_mappable(),
                srv,
                uav,
            }),
        );
        let mut out = Buffer::from_desc(desc.clone());
        out.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(out)
    }

    pub(super) fn upload_buffer(&self, buffer: &Buffer, data: &[u8]) -> RhiResult<()> {
        let gpu = buffer
            .backend()
            .ok_or_else(|| RhiError::BackendError("the buffer has no GPU backing".into()))?;
        if data.len() as u64 > buffer.size() {
            return Err(RhiError::BackendError(format!(
                "upload of {} bytes overflows a {}-byte buffer",
                data.len(),
                buffer.size()
            )));
        }
        self.with_object(gpu.handle, "buffer", |object| {
            let D3DObject::Buffer(entry) = object else {
                return Err(RhiError::BackendError("buffer handle lost its kind".into()));
            };
            let resource: ID3D11Resource = entry
                .buffer
                .0
                .cast::<ID3D11Resource>()
                .map_err(|e| RhiError::InternalError(format!("buffer resource cast: {e}")))?;
            if !entry.host_visible {
                // A device-only (DEFAULT) buffer cannot be mapped. Fill a
                // staging buffer on the CPU and let the runtime copy it over:
                // the same size, so CopyResource covers the whole buffer and
                // the untouched tail stays zero-initialised.
                let staging_desc = D3D11_BUFFER_DESC {
                    ByteWidth: entry.size as u32,
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    MiscFlags: 0,
                    StructureByteStride: 0,
                };
                let mut staging: Option<ID3D11Buffer> = None;
                unsafe {
                    self.device
                        .0
                        .CreateBuffer(&staging_desc, None, Some(&mut staging))
                }
                .map_err(|e| RhiError::BackendError(format!("upload staging buffer: {e}")))?;
                let staging = staging.ok_or_else(|| {
                    RhiError::BackendError("the upload staging buffer was not created".into())
                })?;
                let staging: ID3D11Resource = staging
                    .cast()
                    .map_err(|e| RhiError::InternalError(format!("staging resource cast: {e}")))?;
                let mut mapped: D3D11_MAPPED_SUBRESOURCE = unsafe { std::mem::zeroed() };
                unsafe {
                    self.context
                        .0
                        .Map(&staging, 0, D3D11_MAP_WRITE, 0, Some(&mut mapped))
                        .map_err(|e| RhiError::BackendError(format!("staging Map: {e}")))?;
                    // Same contract as the host-visible path's WRITE_DISCARD:
                    // the upload replaces the buffer's contents, so the tail
                    // beyond `data` is zero, not uninitialised staging bytes.
                    std::ptr::write_bytes(mapped.pData as *mut u8, 0, entry.size as usize);
                    std::ptr::copy_nonoverlapping(
                        data.as_ptr(),
                        mapped.pData as *mut u8,
                        data.len(),
                    );
                    self.context.0.Unmap(&staging, 0);
                    // CopyResource is a void call: its failures are debug-layer
                    // messages only. Both resources are full-size DEFAULT/
                    // STAGING twins, which is the shape it accepts.
                    self.context.0.CopyResource(&resource, &staging);
                }
                return Ok(());
            }
            let mut mapped: D3D11_MAPPED_SUBRESOURCE = unsafe { std::mem::zeroed() };
            unsafe {
                self.context
                    .0
                    .Map(&resource, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))
                    .map_err(|e| RhiError::BackendError(format!("buffer Map: {e}")))?;
            }
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), mapped.pData as *mut u8, data.len());
                self.context.0.Unmap(&resource, 0);
            }
            Ok(())
        })?;
        Ok(())
    }

    pub(super) fn create_texture(&self, desc: &TextureDesc) -> RhiResult<Texture> {
        let handle = self.create_texture_inner(desc)?;
        let mut out = Texture::from_desc(desc.clone());
        out.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(out)
    }

    pub(super) fn upload_texture(&self, texture: &Texture, data: &[u8]) -> RhiResult<()> {
        let gpu = texture
            .backend()
            .ok_or_else(|| RhiError::BackendError("the texture has no GPU backing".into()))?;
        self.with_object(gpu.handle, "texture", |object| {
            let D3DObject::Texture(entry) = object else {
                return Err(RhiError::InternalError(
                    "a texture handle lost its kind".into(),
                ));
            };
            let desc = entry.desc.clone();
            desc.validate()?;
            // The upload contract is the one the Vulkan and D3D12 backends
            // carry today (bug №738): the mip chain of layer 0 fills from one
            // tightly packed buffer, and anything wider is refused rather
            // than half-written. D3's volume layout and cube faces need a
            // different copy path; multisampled textures never reach here at
            // all because the D3D11 creator refuses them first.
            if !matches!(
                desc.dimensions,
                TextureDimensions::D1 | TextureDimensions::D2
            ) {
                return Err(RhiError::NotSupported(
                    "D3D11 texture uploads cover 1D and 2D textures; 3D volumes \
                     and cube faces need a different copy path and are honest \
                     rejections here"
                        .into(),
                ));
            }
            if desc.array_layers > 1 {
                return Err(RhiError::NotSupported(
                    "multi-layer texture upload is not supported yet".into(),
                ));
            }
            // The input rows sit at the tight row size of each mip; every
            // staging row walks the `RowPitch` the driver reports for that
            // subresource. The buffer the caller hands in must cover the
            // whole chain — earlier versions checked only mip 0.
            let count = desc.mip_levels.max(1);
            let mut mip_rows = Vec::with_capacity(count as usize);
            let mut needed = 0usize;
            for mip in 0..count {
                let mip_w = (desc.width >> mip.min(31)).max(1);
                let mip_h = (desc.height >> mip.min(31)).max(1);
                let row_bytes = convert::row_pitch(desc.format, mip_w) as usize;
                // A compressed row is one BLOCK tall, not one texel: counting
                // texel rows asked for four times the data a caller can
                // supply and then walked past the staging region the driver
                // sized for the real block rows.
                let rows = match crate::pipeline::format_block(desc.format) {
                    Some(block) => mip_h.div_ceil(block.height) as usize,
                    None => mip_h as usize,
                };
                needed += rows * row_bytes;
                mip_rows.push((rows, row_bytes));
            }
            if data.len() != needed {
                // D9: exactly the mip chain, as Vulkan demands. A longer
                // buffer used to pass and hide a caller's wrong layout.
                return Err(RhiError::BackendError(format!(
                    "the {}-byte upload does not match the mip chain: it needs exactly {} bytes \
                     (format {:?}, {}x{}, {} mips)",
                    data.len(),
                    needed,
                    desc.format,
                    desc.width,
                    desc.height,
                    desc.mip_levels
                )));
            }
            // The staging mirrors the target's full mip chain — a one-mip
            // staging used to make `CopyResource` fail with mismatched
            // subresource counts while the ignored result hid the refusal.
            // Layer count stays 1: wider arrays were refused above, so this
            // staging covers exactly what is about to be copied.
            let staging = D3D11_TEXTURE2D_DESC {
                Width: desc.width,
                Height: desc.height,
                MipLevels: desc.mip_levels,
                ArraySize: 1,
                // The format the target was CREATED with, not its typed face:
                // a depth texture is typeless, and a typed staging makes the
                // void CopyResource below silently copy nothing.
                Format: convert::resource_format(entry.desc.format).ok_or_else(|| {
                    RhiError::BackendError(format!(
                        "no D3D11 staging format for {:?}",
                        entry.desc.format
                    ))
                })?,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                MiscFlags: 0,
            };
            let mut st: Option<ID3D11Texture2D> = None;
            unsafe { self.device.0.CreateTexture2D(&staging, None, Some(&mut st)) }
                .map_err(|e| RhiError::BackendError(format!("staging texture: {e}")))?;
            let st_res = st.ok_or_else(|| {
                RhiError::BackendError("the staging texture object was not created".into())
            })?;
            let st_res: ID3D11Resource = st_res
                .cast()
                .map_err(|e| RhiError::BackendError(format!("staging resource cast: {e}")))?;
            let mut cursor = 0usize;
            for (mip, (rows, row_bytes)) in mip_rows.iter().enumerate() {
                let mut mapped: D3D11_MAPPED_SUBRESOURCE = unsafe { std::mem::zeroed() };
                unsafe {
                    self.context
                        .0
                        .Map(&st_res, mip as u32, D3D11_MAP_WRITE, 0, Some(&mut mapped))
                }
                .map_err(|e| RhiError::BackendError(format!("staging Map for mip {mip}: {e}")))?;
                // SAFETY: the mapped region is at least `rows * RowPitch`
                // bytes tall with `RowPitch >= row_bytes`, and the source
                // cursor stays inside `data` by the `needed` check above.
                unsafe {
                    let dst = mapped.pData as *mut u8;
                    for row in 0..*rows {
                        std::ptr::copy_nonoverlapping(
                            data.as_ptr().add(cursor + row * row_bytes),
                            dst.add(row * mapped.RowPitch as usize),
                            *row_bytes,
                        );
                    }
                    self.context.0.Unmap(&st_res, mip as u32);
                }
                cursor += rows * row_bytes;
            }
            // CopyResource is a void call whose failures surface only as
            // debug-layer messages, so the honest guards are upstream: the
            // staging mirrors the target's full mip chain (a one-mip staging
            // used to make the copy silently copy nothing — bug №738) and
            // every Map/creation error travels to the caller.
            unsafe { self.context.0.CopyResource(&entry.resource.0, &st_res) };
            Ok(())
        })
    }

    pub(super) fn download_buffer(
        &self,
        buffer: &Buffer,
        offset: u64,
        size: u64,
    ) -> RhiResult<Vec<u8>> {
        if size == 0 {
            return Ok(Vec::new());
        }
        let gpu = buffer
            .backend()
            .ok_or_else(|| RhiError::BackendError("the buffer has no GPU backing".into()))?;
        let end = offset.saturating_add(size);
        if end > buffer.size() {
            return Err(RhiError::BackendError(format!(
                "the download of {}..{} overflows a {}-byte buffer",
                offset,
                end,
                buffer.size()
            )));
        }
        let staging = D3D11_BUFFER_DESC {
            ByteWidth: size as u32,
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut st: Option<ID3D11Buffer> = None;
        unsafe { self.device.0.CreateBuffer(&staging, None, Some(&mut st)) }
            .map_err(|e| RhiError::BackendError(format!("download staging: {e}")))?;
        let st = st.ok_or_else(|| {
            RhiError::BackendError("the download staging buffer was not created".into())
        })?;
        let st_res: ID3D11Resource = st
            .cast()
            .map_err(|e| RhiError::BackendError(format!("staging resource cast: {e}")))?;
        self.with_object(gpu.handle, "buffer", |object| {
            let D3DObject::Buffer(entry) = object else {
                return Err(RhiError::InternalError(
                    "a buffer handle lost its kind".into(),
                ));
            };
            let src: ID3D11Resource = entry
                .buffer
                .0
                .cast()
                .map_err(|e| RhiError::InternalError(format!("buffer resource cast: {e}")))?;
            let region = D3D11_BOX {
                left: offset as u32,
                right: end as u32,
                top: 0,
                bottom: 1,
                front: 0,
                back: 1,
            };
            unsafe {
                self.context.0.CopySubresourceRegion(
                    &st_res,
                    0,
                    0,
                    0,
                    0,
                    &src,
                    0,
                    Some(&region as *const D3D11_BOX),
                )
            };
            Ok(())
        })?;
        let mut mapped: D3D11_MAPPED_SUBRESOURCE = unsafe { std::mem::zeroed() };
        let mut out = vec![0u8; size as usize];
        unsafe {
            self.context
                .0
                .Map(&st_res, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| RhiError::BackendError(format!("download Map: {e}")))?;
            std::ptr::copy_nonoverlapping(
                mapped.pData as *const u8,
                out.as_mut_ptr(),
                size as usize,
            );
            self.context.0.Unmap(&st_res, 0);
        }
        Ok(out)
    }

    pub(super) fn download_texture(
        &self,
        texture: &Texture,
        mip_level: u32,
        array_layer: u32,
    ) -> RhiResult<Vec<u8>> {
        let gpu = texture
            .backend()
            .ok_or_else(|| RhiError::BackendError("the texture has no GPU backing".into()))?;
        self.with_object(gpu.handle, "texture", |object| {
            let D3DObject::Texture(entry) = object else {
                return Err(RhiError::InternalError(
                    "a texture handle lost its kind".into(),
                ));
            };
            let desc = &entry.desc;
            // For a cube `array_layers` is already the face count (the same
            // number D3D11's texture was created with), not a cube count.
            let effective_array_layers = desc.array_layers;
            if mip_level >= desc.mip_levels {
                return Err(RhiError::BackendError(format!(
                    "mip level {} is outside a {}-level texture",
                    mip_level, desc.mip_levels
                )));
            }
            if array_layer >= effective_array_layers {
                return Err(RhiError::BackendError(format!(
                    "array layer {} is outside a {}-layer texture",
                    array_layer, effective_array_layers
                )));
            }
            if desc.depth > 1 {
                return Err(RhiError::NotSupported(
                    "D3D11 texture downloads are implemented for 1D/2D textures \
                     only, not 3D volumes"
                        .into(),
                ));
            }
            // The format the texture was created with (typeless for depth), or
            // CopyResource copies nothing.
            let format = convert::resource_format(desc.format).ok_or_else(|| {
                RhiError::BackendError(format!("no D3D11 staging format for {:?}", desc.format))
            })?;
            let staging = D3D11_TEXTURE2D_DESC {
                Width: desc.width,
                Height: desc.height,
                MipLevels: desc.mip_levels,
                ArraySize: effective_array_layers,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut st: Option<ID3D11Texture2D> = None;
            unsafe { self.device.0.CreateTexture2D(&staging, None, Some(&mut st)) }
                .map_err(|e| RhiError::BackendError(format!("download staging: {e}")))?;
            let st = st.ok_or_else(|| {
                RhiError::BackendError("the download staging texture was not created".into())
            })?;
            let st_res: ID3D11Resource = st
                .cast()
                .map_err(|e| RhiError::BackendError(format!("staging resource cast: {e}")))?;
            unsafe { self.context.0.CopyResource(&st_res, &entry.resource.0) };
            let subresource = Self::subresource_index(desc, mip_level, array_layer);
            let mip_w = (desc.width >> mip_level).max(1);
            let mip_h = (desc.height >> mip_level).max(1);
            let row_bytes = convert::row_pitch(desc.format, mip_w) as usize;
            // One row of a compressed image is one BLOCK tall: walking texel
            // rows would read past the staging texture's real block rows.
            let rows = match crate::pipeline::format_block(desc.format) {
                Some(block) => mip_h.div_ceil(block.height) as usize,
                None => mip_h as usize,
            };
            let mut mapped: D3D11_MAPPED_SUBRESOURCE = unsafe { std::mem::zeroed() };
            let mut out = vec![0u8; rows * row_bytes];
            unsafe {
                self.context
                    .0
                    .Map(&st_res, subresource, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| RhiError::BackendError(format!("download Map: {e}")))?;
                let base = mapped.pData as *const u8;
                let src_pitch = mapped.RowPitch as usize;
                for row in 0..rows {
                    let src = base.add(row * src_pitch);
                    let dst = out.as_mut_ptr().add(row * row_bytes);
                    std::ptr::copy_nonoverlapping(src, dst, row_bytes);
                }
                self.context.0.Unmap(&st_res, subresource);
            }
            Ok(out)
        })
    }
}
