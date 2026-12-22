//! Buffer and texture memory operations for the Direct3D 12 device.

use super::*;

impl D3D12Device {
    pub(super) fn create_buffer(&self, desc: &BufferDesc) -> RhiResult<Buffer> {
        desc.validate().map_err(|e| {
            RhiError::BufferCreationError(format!("invalid buffer description: {e}"))
        })?;
        if desc.size > u32::MAX as u64 {
            return Err(RhiError::BufferCreationError(format!(
                "D3D12 buffer size {} exceeds u32::MAX; view descriptors use 32-bit sizes",
                desc.size
            )));
        }
        let host_visible = desc.is_host_mappable();
        let (heap, initial_state) = if host_visible {
            // UPLOAD heap: CPU writes, GPU reads; the initial state is
            // GENERIC_READ as the documentation requires for uploads.
            (D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)
        } else {
            (D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_STATE_COMMON)
        };
        // Bug #978: D3D12 constant-buffer views require SizeInBytes to be a
        // multiple of D3D12_CONSTANT_BUFFER_DATA_PLACEMENT_ALIGNMENT (256).
        // Small UNIFORM buffers (e.g. 16-byte uniform blocks) must therefore
        // allocate aligned storage; shader reads still see the logical bytes
        // first, trailing bytes are uninitialized padding never read by valid
        // shaders. The RHI Buffer keeps its logical size; BufferEntry.size
        // tracks actual allocation for backend range checks.
        let allocation_size = if desc.usage.contains(crate::types::BufferUsage::UNIFORM) {
            u64::from(Self::cbv_view_size(desc.size.max(1)))
        } else {
            desc.size
        };
        let props = Self::heap_properties(heap);
        // A storage buffer is read/written through UAV views, and D3D12
        // refuses a UAV view (removing the device) unless the resource was
        // created with ALLOW_UNORDERED_ACCESS (BUGS №1052).
        let buffer_flags = if desc.usage.contains(crate::types::BufferUsage::STORAGE) {
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS
        } else {
            D3D12_RESOURCE_FLAG_NONE
        };
        let d3d_desc = Self::buffer_desc(allocation_size, buffer_flags);
        let mut buffer: Option<ID3D12Resource> = None;
        unsafe {
            self.device.0.CreateCommittedResource(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &d3d_desc,
                initial_state,
                None,
                &mut buffer,
            )
        }
        .map_err(|e| {
            RhiError::BufferCreationError(format!(
                "CreateCommittedResource of a {}-byte buffer: {e}",
                desc.size
            ))
        })?;
        let buffer = buffer.ok_or_else(|| {
            RhiError::BufferCreationError("CreateCommittedResource returned no resource".into())
        })?;
        let mut mapped = std::ptr::null_mut();
        if host_visible {
            // D3D12 upload-heap buffers stay mapped for their whole life
            // (the API allows it and the pointer stays valid), so host
            // writes go straight in.
            unsafe { buffer.Map(0, None, Some(&mut mapped)) }
                .map_err(|e| RhiError::BufferCreationError(format!("upload buffer Map: {e}")))?;
        }
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::Buffer(BufferEntry {
                resource: DxCom(buffer),
                size: allocation_size,
                upload_heap: host_visible,
                mapped,
                home_state: initial_state,
            }),
        );
        let mut out = Buffer::from_desc(desc.clone());
        out.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: allocation_size,
            memory_type_index: 0,
            mapped: mapped as usize,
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
        if data.is_empty() {
            return Ok(());
        }
        let entry = self.buffer_entry(gpu.handle)?;
        if entry.upload_heap {
            // Persistently mapped from creation: the pointer stored in the
            // handle table is valid for the buffer's lifetime.
            if entry.mapped.is_null() {
                return Err(RhiError::InternalError(
                    "the upload-heap buffer lost its persistent mapping".into(),
                ));
            }
            unsafe {
                std::ptr::copy_nonoverlapping(data.as_ptr(), entry.mapped as *mut u8, data.len());
            }
            return Ok(());
        }
        // Device-only buffers copy through the UPLOAD heap.
        let staging = self.staging_buffer(data.len() as u64, true)?;
        unsafe {
            let mut ptr = std::ptr::null_mut();
            staging
                .Map(0, None, Some(&mut ptr))
                .map_err(|e| RhiError::BackendError(format!("staging buffer Map: {e}")))?;
            std::ptr::copy_nonoverlapping(data.as_ptr(), ptr as *mut u8, data.len());
            staging.Unmap(0, None);
        }
        let dst = entry.resource.clone();
        let handle = gpu.handle;
        let home = entry.home_state();
        // BUGS №1068: the copy transitions go through the persistent tracker
        // like the texture paths do. A hardcoded COMMON pair lies about
        // StateBefore whenever an earlier recorded list left the buffer in
        // another state, and leaves the tracker believing the old state.
        self.submit_tracked(|list, tracker| {
            let restore = self.tracked_transition(
                tracker,
                list,
                &dst.0,
                handle,
                home,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            unsafe {
                // `CopyBufferRegion` is note-exceptional among the D3D12 copy
                // calls: the DESTINATION comes first (dst, dstoffset, src,
                // srcoffset, bytes), for both the SDK and the windows 0.61
                // bindings. Reading it as src-first copies backwards: the
                // upload zeroes the staging instead of filling the buffer
                // (BUGS №729).
                list.CopyBufferRegion(&dst.0, 0, &staging, 0, data.len() as u64)
            };
            self.tracked_transition(tracker, list, &dst.0, handle, home, restore);
            Ok(())
        })?;
        // The staging resource releases itself on drop.
        Ok(())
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
        let entry = self.buffer_entry(gpu.handle)?;
        if entry.upload_heap {
            // Bug #977: UPLOAD heap buffers stay in GENERIC_READ; transition to
            // COPY_SOURCE/COMMON is invalid. Read directly from persistent map.
            if entry.mapped.is_null() {
                return Err(RhiError::InternalError(
                    "the upload-heap buffer lost its persistent mapping".into(),
                ));
            }
            let mut out = vec![0u8; size as usize];
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (entry.mapped as *const u8).add(offset as usize),
                    out.as_mut_ptr(),
                    size as usize,
                );
            }
            return Ok(out);
        }
        let staging = self.staging_buffer(size, false)?;
        let src = entry.resource.clone();
        let handle = gpu.handle;
        let home = entry.home_state();
        // BUGS №1068: tracked transitions, not a hardcoded COMMON pair.
        self.submit_tracked(|list, tracker| {
            let restore = self.tracked_transition(
                tracker,
                list,
                &src.0,
                handle,
                home,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            unsafe {
                // Destination-first order, see the upload comment above
                // (BUGS №729): the READBACK staging is written from the
                // device-local buffer.
                list.CopyBufferRegion(&staging, 0, &src.0, offset, size)
            };
            self.tracked_transition(tracker, list, &src.0, handle, home, restore);
            Ok(())
        })?;
        let mut out = vec![0u8; size as usize];
        unsafe {
            let mut ptr = std::ptr::null_mut();
            staging
                .Map(0, None, Some(&mut ptr))
                .map_err(|e| RhiError::BackendError(format!("download staging Map: {e}")))?;
            std::ptr::copy_nonoverlapping(ptr as *const u8, out.as_mut_ptr(), size as usize);
            staging.Unmap(0, None);
        }
        Ok(out)
    }

    pub(super) fn create_texture(&self, desc: &TextureDesc) -> RhiResult<Texture> {
        desc.validate()?;
        if desc.depth > 1 && desc.array_layers > 1 {
            return Err(RhiError::TextureCreationError(
                "D3D12 supports 3D textures or texture arrays, not both at once".into(),
            ));
        }
        let d3d_desc = Self::texture_desc(desc)?;
        let props = Self::heap_properties(D3D12_HEAP_TYPE_DEFAULT);
        let mut texture: Option<ID3D12Resource> = None;
        unsafe {
            self.device.0.CreateCommittedResource(
                &props,
                D3D12_HEAP_FLAG_NONE,
                &d3d_desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut texture,
            )
        }
        .map_err(|e| {
            RhiError::TextureCreationError(format!("CreateCommittedResource texture: {e}"))
        })?;
        let texture = texture.ok_or_else(|| {
            RhiError::TextureCreationError("CreateCommittedResource returned no texture".into())
        })?;
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::Texture(TextureEntry {
                resource: DxCom(texture),
                desc: desc.clone(),
                home_state: D3D12_RESOURCE_STATE_COMMON,
            }),
        );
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
        let entry = self.texture_entry(gpu.handle)?;
        let desc = entry.desc.clone();
        desc.validate()?;
        if !matches!(
            desc.dimensions,
            TextureDimensions::D1 | TextureDimensions::D2
        ) {
            return Err(RhiError::NotSupported(
                "D3D12 texture uploads cover 1D and 2D textures; 3D and cube roofs need a \
                 different layout and are honest rejections here"
                    .into(),
            ));
        }
        if texture.is_multisampled() {
            return Err(RhiError::NotSupported(
                "multisampled textures have no direct upload path in D3D12; \
                 uploads go through a resolve"
                    .into(),
            ));
        }
        // The upload contract is the one the Vulkan backend carries today:
        // the mip chain of layer 0 fills from one tightly packed buffer, and
        // anything wider is refused rather than half-written. The first
        // version of this path wrote subresource 0 with a hand-rolled mip-0
        // layout and left the rest of the chain as uninitialized committed
        // memory (bug №737).
        if desc.array_layers > 1 {
            return Err(RhiError::NotSupported(
                "multi-layer texture upload is not supported yet".into(),
            ));
        }
        // The staging geometry is the driver's word, not a re-derivation: one
        // `GetCopyableFootprints` call covers the layer-0 mip chain —
        // subresource indexing puts the mip above the layer, so the first
        // `mip_levels` entries are exactly layer 0 — and returns every
        // subresource's 256-byte-aligned staging offset, row count, and
        // tight row size. The desc must be the one the resource was created
        // from (`texture_desc` may hand back a typeless base for depth
        // formats; rows and pitches are computed the same either way).
        let resource_desc = Self::texture_desc(&desc)?;
        let count = desc.mip_levels.max(1);
        let mut layouts = vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); count as usize];
        let mut num_rows = vec![0u32; count as usize];
        let mut row_size = vec![0u64; count as usize];
        let mut total = 0u64;
        // SAFETY: the three output slices match `count` exactly and the
        // resource desc is a plain value passed by reference.
        unsafe {
            self.device.0.GetCopyableFootprints(
                &resource_desc,
                0,
                count,
                0,
                Some(layouts.as_mut_ptr()),
                Some(num_rows.as_mut_ptr()),
                Some(row_size.as_mut_ptr()),
                Some(&mut total),
            );
        }
        // The input rows sit at the tight row size the driver reports — for
        // every format of the current table this equals the 4-aligned row
        // stride the contract shares with Vulkan — and every staging row
        // sits at the 256-byte `RowPitch`.
        let needed = num_rows
            .iter()
            .zip(row_size.iter())
            .map(|(rows, size)| *rows as u64 * *size)
            .sum::<u64>();
        if (data.len() as u64) != needed {
            // D9: D3D12 (like Vulkan) copies exactly the mip chain; extra
            // trailing bytes hide a caller's layout mistake (wrong mip
            // count/pitch) and were silently ignored before.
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
        let staging = self.staging_buffer(total, true)?;
        // SAFETY: `total` bytes come from the freshly created staging buffer;
        // every slice below stays inside it by construction.
        unsafe {
            let mut ptr = std::ptr::null_mut();
            staging
                .Map(0, None, Some(&mut ptr))
                .map_err(|e| RhiError::BackendError(format!("upload staging Map: {e}")))?;
            let base = ptr as *mut u8;
            let mut cursor = 0usize;
            for mip in 0..count as usize {
                let rows = num_rows[mip] as usize;
                let tight = row_size[mip] as usize;
                let pitch = layouts[mip].Footprint.RowPitch as usize;
                let dst = base.add(layouts[mip].Offset as usize);
                let src = data.as_ptr().add(cursor);
                for row in 0..rows {
                    std::ptr::copy_nonoverlapping(
                        src.add(row * tight),
                        dst.add(row * pitch),
                        tight,
                    );
                }
                cursor += rows * tight;
            }
            staging.Unmap(0, None);
        }
        // One transition pair spans the whole chain: the resource goes to
        // COPY_DEST once, the copies land mip by mip — dst-first per the
        // `CopyTextureRegion` argument order (bug №729's lesson) — and the
        // resource returns to the state it had (D2: tracked, not a hardcoded
        // COMMON; the tracker spans submits).
        let tex = entry.resource.clone();
        let handle = gpu.handle;
        let home = entry.home_state();
        // D2: transitions are recorded into the tracker the submit owns and
        // published only after the list executed; a failed Close leaves the
        // tracker as it was. BUGS №1067: the snapshot/commit pair lives under
        // the submit lock inside `submit_tracked`.
        self.submit_tracked(|list, tracker| {
            let restore = self.tracked_transition(
                tracker,
                list,
                &tex.0,
                handle,
                home,
                D3D12_RESOURCE_STATE_COPY_DEST,
            );
            for mip in 0..count as usize {
                let src_view = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: layouts[mip],
                    },
                };
                let dst_view = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::ManuallyDrop::new(Some(tex.0.clone())),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        SubresourceIndex: Self::subresource_index(&desc, mip as u32, 0),
                    },
                };
                unsafe { list.CopyTextureRegion(&dst_view, 0, 0, 0, &src_view, None) };
                // CopyTextureRegion keeps nothing. The cloned COM references
                // inside the two locations are ours; unwrapping and dropping
                // them is what releases them (ManuallyDrop never does).
                for mut view in [src_view, dst_view] {
                    // SAFETY: the view is not used again after the copy.
                    drop(unsafe { std::mem::ManuallyDrop::take(&mut view.pResource) });
                }
            }
            self.tracked_transition(tracker, list, &tex.0, handle, home, restore);
            Ok(())
        })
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
        let entry = self.texture_entry(gpu.handle)?;
        let desc = entry.desc.clone();
        if mip_level >= desc.mip_levels {
            return Err(RhiError::BackendError(format!(
                "mip level {} is outside a {}-level texture",
                mip_level, desc.mip_levels
            )));
        }
        if array_layer >= desc.array_layers {
            return Err(RhiError::BackendError(format!(
                "array layer {} is outside a {}-layer texture",
                array_layer, desc.array_layers
            )));
        }
        if !matches!(
            desc.dimensions,
            TextureDimensions::D1 | TextureDimensions::D2
        ) {
            return Err(RhiError::NotSupported(
                "D3D12 texture downloads cover 1D and 2D textures; 3D and cube roofs need a \
                 different layout and are honest rejections here"
                    .into(),
            ));
        }
        if texture.is_multisampled() {
            return Err(RhiError::NotSupported(
                "multisampled textures have no direct download path in D3D12; \
                 downloads go through a resolve"
                    .into(),
            ));
        }
        // D6: the driver's own copyable footprint is the only authority on
        // the readback geometry. For a block-compressed format a "row" is
        // one BLOCK tall: the old code counted texel rows, sized the
        // readback four times too large, and a hand-built footprint was
        // refused at command-list close. `GetCopyableFootprints` returns
        // the exact RowPitch, block-row count and staging size for this
        // subresource - the same call the upload path already trusts.
        let resource_desc = Self::texture_desc(&desc)?;
        let subresource = Self::subresource_index(&desc, mip_level, array_layer);
        let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut rows = 0u32;
        let mut tight_row = 0u64;
        let mut staging_bytes = 0u64;
        // SAFETY: the output pointers each name the one subresource the
        // `count` asks for; the resource desc is a plain value.
        unsafe {
            self.device.0.GetCopyableFootprints(
                &resource_desc,
                subresource,
                1,
                0,
                Some(&mut layout),
                Some(&mut rows),
                Some(&mut tight_row),
                Some(&mut staging_bytes),
            );
        }
        let staging = self.staging_buffer(staging_bytes, false)?;
        let tex = entry.resource.clone();
        let handle = gpu.handle;
        let home = entry.home_state();
        let mut dst_view = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(staging.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                PlacedFootprint: layout,
            },
        };
        let mut src_view = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::ManuallyDrop::new(Some(tex.0.clone())),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                SubresourceIndex: subresource,
            },
        };
        // D2: as in the upload path, the tracker is owned by the submit and
        // published only after the list executed (BUGS №1067: under the
        // submit lock).
        let outcome = self.submit_tracked(|list, tracker| {
            let restore = self.tracked_transition(
                tracker,
                list,
                &tex.0,
                handle,
                home,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            );
            unsafe { list.CopyTextureRegion(&dst_view, 0, 0, 0, &src_view, None) };
            self.tracked_transition(tracker, list, &tex.0, handle, home, restore);
            Ok(())
        });
        // `CopyTextureRegion` keeps nothing: the cloned COM references inside
        // the two locations are ours, and `ManuallyDrop` never releases them.
        // Released on the error path too, because the clones were made before
        // the submit could fail.
        release_copy_location(&mut dst_view.pResource);
        release_copy_location(&mut src_view.pResource);
        outcome?;
        let tight_row = tight_row as usize;
        let row_pitch = layout.Footprint.RowPitch as usize;
        let rows = rows as usize;
        let mut out = vec![0u8; rows * tight_row];
        unsafe {
            let mut ptr = std::ptr::null_mut();
            staging
                .Map(0, None, Some(&mut ptr))
                .map_err(|e| RhiError::BackendError(format!("readback staging Map: {e}")))?;
            let base = ptr as *const u8;
            for row in 0..rows {
                std::ptr::copy_nonoverlapping(
                    base.add(row * row_pitch),
                    out.as_mut_ptr().add(row * tight_row),
                    tight_row,
                );
            }
            staging.Unmap(0, None);
        }
        Ok(out)
    }
}
