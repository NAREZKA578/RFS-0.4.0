//! Device construction, descriptor heaps, D3D12 resource descriptions, and raw accessors.

use super::*;

impl D3D12Device {
    /// Build the device resource around objects the instance created, and
    /// create the copy infrastructure: a direct command allocator and a
    /// graphics command list. The list comes out in the recording state
    /// (as documented for `CreateCommandList`), so it is closed here to
    /// make the first `Reset` legal.
    pub(crate) fn new(
        device: DxCom<ID3D12Device>,
        queue: DxCom<ID3D12CommandQueue>,
        fence: DxCom<ID3D12Fence>,
        physical: &crate::core::PhysicalDevice,
    ) -> RhiResult<Self> {
        unsafe {
            let allocator: ID3D12CommandAllocator = device
                .0
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                .map_err(|e| {
                    RhiError::DeviceCreationError(format!("CreateCommandAllocator: {e}"))
                })?;
            let command_list: ID3D12GraphicsCommandList = device
                .0
                .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)
                .map_err(|e| RhiError::DeviceCreationError(format!("CreateCommandList: {e}")))?;
            command_list.Close().map_err(|e| {
                RhiError::DeviceCreationError(format!("initial command list Close: {e}"))
            })?; // so the first Reset is legal
            let heaps = super::super::descriptor::DescriptorHeaps::new(&device.0)?;
            Ok(Self {
                device,
                queue,
                fence,
                allocator: DxCom(allocator),
                command_list: DxCom(command_list),
                heaps,
                physical_name: physical.name.clone(),
                handles: Arc::new(Mutex::new(HashMap::new())),
                next_id: AtomicU64::new(1),
                states: Arc::new(Mutex::new(StateTracker::default())),
                submit: Mutex::new(()),
            })
        }
    }

    /// The descriptor heaps shared by every view, set, and pipeline creator
    /// (M3, Баг№707).
    pub(crate) fn heaps(&self) -> &super::super::descriptor::DescriptorHeaps {
        &self.heaps
    }

    /// A handle that never hands out zero, the invalid sentinel.
    pub(crate) fn next_handle(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Standard heap properties for one of the three heap types.
    pub(super) fn heap_properties(heap: D3D12_HEAP_TYPE) -> D3D12_HEAP_PROPERTIES {
        D3D12_HEAP_PROPERTIES {
            Type: heap,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_UNKNOWN,
            MemoryPoolPreference: D3D12_MEMORY_POOL_UNKNOWN,
            CreationNodeMask: 0,
            VisibleNodeMask: 0,
        }
    }

    /// The resource description D3D12 wants for a byte buffer: the layout is
    /// ROW MAJOR by definition (the documentation calls UNKNOWN invalid for
    /// `D3D12_RESOURCE_DIMENSION_BUFFER`). `flags` carries the self-sufficiency
    /// bits the buffer's usage needs (`ALLOW_UNORDERED_ACCESS` for UAV views).
    pub(super) fn buffer_desc(
        bytes: u64,
        flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
        }
    }

    /// The resource description for a texture of the RHI description.
    ///
    /// D1 keeps `Height` and `depth`-like fields at their degenerate values;
    /// Cube is a 2D texture with six array layers; D3 packs its depth into
    /// `DepthOrArraySize`. Usage bits drive the self-sufficiency flags D3D12
    /// requires for render targets, depth-stencil views and unordered access.
    ///
    /// Depth formats are created per the `convert.rs` contract (bug №737):
    /// the resource itself takes the *typeless base*, and the DSV/SRV views
    /// carry the typed format — a typed depth resource would refuse the
    /// reinterpreted views the format pairing was built for. Every non-depth
    /// format keeps its typed format, since only the depth family has a
    /// typeless base.
    pub(super) fn texture_desc(desc: &TextureDesc) -> RhiResult<D3D12_RESOURCE_DESC> {
        let format = match convert::typeless_base(desc.format) {
            Some(typeless) => typeless,
            None => convert::dxgi_format(desc.format).ok_or_else(|| {
                RhiError::TextureCreationError(format!("no D3D12 format for {:?}", desc.format))
            })?,
        };
        let dimension = match desc.dimensions {
            TextureDimensions::D1 => D3D12_RESOURCE_DIMENSION_TEXTURE1D,
            TextureDimensions::D2 | TextureDimensions::Cube => D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            TextureDimensions::D3 => D3D12_RESOURCE_DIMENSION_TEXTURE3D,
        };
        let height = match desc.dimensions {
            TextureDimensions::D1 => 1,
            _ => desc.height,
        };
        let depth_or_array = match desc.dimensions {
            TextureDimensions::D1 | TextureDimensions::D2 | TextureDimensions::Cube => {
                desc.array_layers as u16
            }
            TextureDimensions::D3 => desc.depth as u16,
        };
        let mut flags = D3D12_RESOURCE_FLAG_NONE;
        if desc.usage.contains(TextureUsage::COLOR_ATTACHMENT) {
            flags |= D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
        }
        if desc.usage.contains(TextureUsage::DEPTH_STENCIL_ATTACHMENT) {
            flags |= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        }
        if desc.usage.contains(TextureUsage::STORAGE) {
            flags |= D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        }
        Ok(D3D12_RESOURCE_DESC {
            Dimension: dimension,
            Alignment: 0,
            Width: desc.width as u64,
            Height: height,
            DepthOrArraySize: depth_or_array,
            MipLevels: desc.mip_levels as u16,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: desc.sample_count.as_count(),
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        })
    }

    /// A short-lived staging buffer in the UPLOAD (to copy from the CPU) or
    /// READBACK (to read back to the CPU) heap. Not tracked in the handle
    /// table: the object lives only inside one transfer.
    pub(super) fn staging_buffer(&self, bytes: u64, for_upload: bool) -> RhiResult<ID3D12Resource> {
        let (heap, state) = if for_upload {
            (D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)
        } else {
            (D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST)
        };
        let props = Self::heap_properties(heap);
        let mut out: Option<ID3D12Resource> = None;
        let desc = Self::buffer_desc(bytes, D3D12_RESOURCE_FLAG_NONE);
        unsafe {
            self.device.0.CreateCommittedResource(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                state,
                None,
                &mut out,
            )
        }
        .map_err(|e| {
            RhiError::BackendError(format!(
                "D3D12 staging ({}) buffer of {} bytes: {e}",
                if for_upload { "upload" } else { "readback" },
                bytes
            ))
        })?;
        out.ok_or_else(|| RhiError::BackendError("the D3D12 staging buffer was not created".into()))
    }

    /// The raw device, for the recorder's temporary-view creations: a
    /// standalone clear binds its view through a CPU pool slot the recorder
    /// owns, and the descriptor creator it needs is the device's.
    pub(crate) fn raw_device(&self) -> &ID3D12Device {
        &self.device.0
    }
}
