//! D3D12 shader modules, samplers and descriptor sets.

use super::*;

impl D3D12Device {
    /// `entry_point` is deliberately not consulted here: D3D12 binds
    /// finished DXBC/DXIL containers whose entry point the producer already
    /// baked in (`compile_hlsl(source, entry_point, target)`), so the field
    /// only has meaning on backends that consume multi-entry-point SPIR-V
    /// modules.
    pub(super) fn create_shader_module(
        &self,
        desc: &crate::shader::ShaderModuleDesc,
    ) -> RhiResult<crate::shader::ShaderModule> {
        // The container magic is the truth, the label a hint.
        let format = crate::shader::ShaderFormat::effective(&desc.code, desc.format);
        if !matches!(format, crate::shader::ShaderFormat::Dxil) {
            let entry_note = match desc.entry_point.as_deref() {
                Some(entry) => format!(
                    "; entry_point {entry:?} is not consulted either - D3D12 binds finished \
                     containers, so the entry point must already be baked in by the producer"
                ),
                None => String::new(),
            };
            return Err(RhiError::NotSupported(format!(
                "D3D12 accepts DXBC/DXIL containers only, got format {:?}{entry_note}",
                desc.format
            )));
        }
        if desc.code.is_empty() {
            return Err(RhiError::ShaderCompilationError(
                "the shader module is empty".into(),
            ));
        }
        // Format by itself is only a label; the bytes must carry the
        // container magic both D3D producers (fxc and dxc) emit, or the
        // refusal belongs here — a driver-level rejection much later would
        // point at the draw, not at the bytes that caused it.
        if &desc.code[..4] != b"DXBC" {
            return Err(RhiError::ShaderCompilationError(
                "the shader module bytes are not a D3D12 shader container; \
                 a DXIL or DXBC container starts with the DXBC magic"
                    .into(),
            ));
        }
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::Shader(ShaderEntry {
                format,
                code: desc.code.clone(),
            }),
        );
        let mut out = crate::shader::ShaderModule::new(desc.clone());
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

    pub(super) fn create_sampler(
        &self,
        desc: &crate::resource::SamplerDesc,
    ) -> RhiResult<crate::resource::Sampler> {
        if desc.unnormalized_coordinates {
            return Err(RhiError::NotSupported(
                "D3D12 sampler coordinates are always normalized".into(),
            ));
        }
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::Sampler(SamplerEntry { desc: desc.clone() }),
        );
        let mut out = crate::resource::Sampler::from_desc(desc.clone());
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

    pub(super) fn create_descriptor_set_layout(
        &self,
        desc: &crate::descriptor::DescriptorSetLayoutDesc,
    ) -> RhiResult<crate::descriptor::DescriptorSetLayout> {
        let (cbv_srv_uav_count, sampler_count, cbv_srv_uav, sampler) =
            Self::classify_descriptors(&desc.bindings)?;
        // Duplicate binding numbers are invisible in the desc but would be
        // a silent overwrite in the offset plan the writes navigate.
        for (index, binding) in desc.bindings.iter().enumerate() {
            for earlier in &desc.bindings[..index] {
                if earlier.binding == binding.binding {
                    return Err(RhiError::PipelineCreationError(format!(
                        "descriptor binding {} is declared twice; D3D12 has \
                         one register per binding number",
                        binding.binding
                    )));
                }
            }
        }
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::Layout(LayoutEntry {
                bindings: desc.bindings.clone(),
                cbv_srv_uav_count,
                sampler_count,
                cbv_srv_uav,
                sampler,
            }),
        );
        let mut out = crate::descriptor::DescriptorSetLayout::new(desc.clone());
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

    pub(super) fn create_descriptor_set(
        &self,
        layout: &crate::descriptor::DescriptorSetLayout,
    ) -> RhiResult<crate::descriptor::DescriptorSet> {
        let Some(gpu) = layout.backend() else {
            return Err(RhiError::BackendError(
                "a descriptor set layout has no GPU backing".into(),
            ));
        };
        let entry = self.layout_entry(gpu.handle)?;
        // The set reserves its block(s) now: a set's descriptors are
        // contiguous by design so binding is one GPU pointer per table.
        let block_base = if entry.cbv_srv_uav_count > 0 {
            Some(self.heaps.alloc(
                super::super::descriptor::DescriptorKind::CbvSrvUav,
                entry.cbv_srv_uav_count as usize,
            )?)
        } else {
            None
        };
        let sampler_block_base = if entry.sampler_count > 0 {
            match self.heaps.alloc(
                super::super::descriptor::DescriptorKind::Sampler,
                entry.sampler_count as usize,
            ) {
                Ok(base) => Some(base),
                Err(e) => {
                    // Bug #979: roll back the CBV/SRV/UAV block if sampler
                    // reservation fails; a half-made set must not eat heap.
                    if let Some(base) = block_base {
                        self.heaps.free(
                            super::super::descriptor::DescriptorKind::CbvSrvUav,
                            base,
                            entry.cbv_srv_uav_count as usize,
                        );
                    }
                    return Err(e);
                }
            }
        } else {
            None
        };
        let handle = self.next_handle();
        self.handles.lock().unwrap().insert(
            handle,
            D3DObject::Set(SetEntry {
                layout: entry.clone(),
                block_base,
                sampler_block_base,
            }),
        );
        let mut out = crate::descriptor::DescriptorSet::new(layout.clone());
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

    pub(super) fn write_descriptors(
        &self,
        set: &crate::descriptor::DescriptorSet,
        writes: &[crate::descriptor::DescriptorWrite],
    ) -> RhiResult<()> {
        let Some(gpu) = set.backend() else {
            return Err(RhiError::BackendError(
                "the descriptor set being written has no GPU backing".into(),
            ));
        };
        let entry = self.set_entry(gpu.handle)?;
        let layout = entry.layout().clone();
        let block_base = entry.block_base();
        let sampler_block_base = entry.sampler_block_base();
        for write in writes {
            let Some((range_type, binding_offset)) = layout.binding_offset(write.dst_binding)
            else {
                return Err(RhiError::BackendError(format!(
                    "a descriptor write addresses binding {}, which the set's \
                     layout has no entry for",
                    write.dst_binding
                )));
            };
            let declared_count = layout.binding_count(write.dst_binding).unwrap_or(0);
            if write.dst_array_element >= declared_count {
                return Err(RhiError::BackendError(format!(
                    "a descriptor write's element {} is past the {} declared \
                     for binding {}",
                    write.dst_array_element, declared_count, write.dst_binding
                )));
            }
            for (slot_index, info) in write.descriptors.iter().enumerate() {
                let slot = binding_offset + write.dst_array_element + slot_index as u32;
                if slot_index as u32 >= declared_count - write.dst_array_element {
                    return Err(RhiError::BackendError(format!(
                        "a descriptor write to binding {} supplies {} items \
                         past element {}, which exceeds the binding's declared {}",
                        write.dst_binding,
                        write.descriptors.len(),
                        write.dst_array_element,
                        declared_count
                    )));
                }
                unsafe {
                    match info {
                        crate::descriptor::DescriptorInfo::Sampler(sampler) => {
                            if range_type != D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER {
                                return Err(RhiError::BackendError(format!(
                                    "binding {} declares a non-sampler kind but \
                                     the write supplies a sampler",
                                    write.dst_binding
                                )));
                            }
                            let Some(sampler_base) = sampler_block_base else {
                                return Err(RhiError::InternalError(
                                    "the set reserved no sampler descriptors".into(),
                                ));
                            };
                            let Some(sampler_gpu) = sampler.backend() else {
                                return Err(RhiError::BackendError(
                                    "the written sampler has no GPU backing".into(),
                                ));
                            };
                            let sampler_entry = self.sampler_entry(sampler_gpu.handle)?;
                            let sampler_desc = self.sampler_desc(sampler_entry.desc());
                            self.device.0.CreateSampler(
                                &sampler_desc,
                                self.heaps.cpu(
                                    super::super::descriptor::DescriptorKind::Sampler,
                                    sampler_base + slot as usize,
                                ),
                            );
                        }
                        crate::descriptor::DescriptorInfo::Buffer(buffer, offset, size) => {
                            if range_type == D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER {
                                return Err(RhiError::BackendError(format!(
                                    "binding {} declares a sampler kind but the \
                                     write supplies a buffer",
                                    write.dst_binding
                                )));
                            }
                            if range_type == D3D12_DESCRIPTOR_RANGE_TYPE_SRV
                                || range_type == D3D12_DESCRIPTOR_RANGE_TYPE_UAV
                            {
                                let Some(base) = block_base else {
                                    return Err(RhiError::InternalError(
                                        "the set reserved no CBV/SRV/UAV descriptors".into(),
                                    ));
                                };
                                let Some(buffer_gpu) = buffer.backend() else {
                                    return Err(RhiError::BackendError(
                                        "the written buffer has no GPU backing".into(),
                                    ));
                                };
                                let buffer_entry = self.buffer_entry(buffer_gpu.handle)?;
                                // D7: a raw buffer view counts DWORDs from
                                // `offset`; a range past the buffer makes the
                                // shader read (SRV) or write (UAV) memory the
                                // buffer does not own. `size == 0` means the
                                // rest of the buffer, as in Vulkan.
                                let available =
                                    buffer_entry.size().checked_sub(*offset).ok_or_else(|| {
                                        RhiError::BackendError(format!(
                                            "the buffer view starts at {} in a {}-byte buffer",
                                            offset,
                                            buffer_entry.size()
                                        ))
                                    })?;
                                let range = if *size == 0 { available } else { *size };
                                if range > available {
                                    return Err(RhiError::BackendError(format!(
                                        "the buffer view covers {}..{} of a {}-byte buffer",
                                        offset,
                                        offset.saturating_add(range),
                                        buffer_entry.size()
                                    )));
                                }
                                if range < 4 {
                                    return Err(RhiError::BackendError(format!(
                                        "the buffer view covers {range} bytes; a raw view \
                                         needs at least one 4-byte element"
                                    )));
                                }
                                let elements = (range / 4) as u32;
                                let heap_slot = self.heaps.cpu(
                                    super::super::descriptor::DescriptorKind::CbvSrvUav,
                                    base + slot as usize,
                                );
                                if range_type == D3D12_DESCRIPTOR_RANGE_TYPE_SRV {
                                    // A raw buffer SRV (the RHI range is bytes,
                                    // with no element type) is R32_TYPELESS with
                                    // the RAW flag; UNKNOWN without it is read as
                                    // a zero-stride structured view.
                                    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
                                        Format: DXGI_FORMAT_R32_TYPELESS,
                                        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                                        Shader4ComponentMapping:
                                            D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                                        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                                            Buffer: D3D12_BUFFER_SRV {
                                                FirstElement: *offset / 4,
                                                NumElements: elements,
                                                StructureByteStride: 0,
                                                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                                            },
                                        },
                                    };
                                    self.device.0.CreateShaderResourceView(
                                        Some(buffer_entry.resource()),
                                        Some(&desc),
                                        heap_slot,
                                    );
                                } else {
                                    // Same raw contract for UAVs (BUGS №1052):
                                    // a zero-stride UNKNOWN-format view is the
                                    // invalid "typed" form D3D12 removes the
                                    // device over.
                                    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                                        Format: DXGI_FORMAT_R32_TYPELESS,
                                        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                                        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                                            Buffer: D3D12_BUFFER_UAV {
                                                FirstElement: *offset / 4,
                                                NumElements: elements,
                                                StructureByteStride: 0,
                                                CounterOffsetInBytes: 0,
                                                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                                            },
                                        },
                                    };
                                    self.device.0.CreateUnorderedAccessView(
                                        Some(buffer_entry.resource()),
                                        None,
                                        Some(&desc),
                                        heap_slot,
                                    );
                                }
                                continue;
                            }
                            if range_type != D3D12_DESCRIPTOR_RANGE_TYPE_CBV {
                                return Err(RhiError::NotSupported(format!(
                                    "binding {} declares a {:?} kind whose write \
                                     supplies a buffer; D3D12 makes a buffer \
                                     binding a constant buffer view here, which \
                                     is M4's compute territory",
                                    write.dst_binding, range_type
                                )));
                            }
                            let Some(base) = block_base else {
                                return Err(RhiError::InternalError(
                                    "the set reserved no CBV/SRV/UAV descriptors".into(),
                                ));
                            };
                            let Some(buffer_gpu) = buffer.backend() else {
                                return Err(RhiError::BackendError(
                                    "the written buffer has no GPU backing".into(),
                                ));
                            };
                            let buffer_entry = self.buffer_entry(buffer_gpu.handle)?;
                            // A CBV addresses the whole buffer from a
                            // 256-aligned location; a non-zero offset has no
                            // place in this binding model — the caller
                            // creates the sub-buffer it means instead.
                            if *offset != 0 {
                                return Err(RhiError::NotSupported(format!(
                                    "a D3D12 constant buffer view binds the \
                                     whole resource; the write's offset {} has \
                                     no reflection — bind the sub-buffer itself",
                                    offset
                                )));
                            }
                            if *size == 0 {
                                return Err(RhiError::BackendError(
                                    "a constant buffer view of zero bytes \
                                     writes nothing and describes nothing"
                                        .into(),
                                ));
                            }
                            let range_end = *offset + *size;
                            if range_end > buffer_entry.size() {
                                return Err(RhiError::BackendError(format!(
                                    "the constant buffer view covers {}..{} of a \
                                     {}-byte buffer",
                                    *offset,
                                    range_end,
                                    buffer_entry.size()
                                )));
                            }
                            let view_size = Self::cbv_view_size(range_end);
                            if (view_size as u64) > buffer_entry.size() {
                                return Err(RhiError::BackendError(format!(
                                    "CBV aligned size {} exceeds buffer size {} (Bug #978)",
                                    view_size,
                                    buffer_entry.size()
                                )));
                            }
                            let view_desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                                BufferLocation: buffer_entry.resource().GetGPUVirtualAddress(),
                                // BUGS №761: D3D12 requires the view's size
                                // to be a multiple of 256; the declared
                                // byte range alone faults the device (the
                                // removal surfaces on the next pipeline
                                // creation as 0x887A0005). The view rounds
                                // the range up: the shader reads the same
                                // first bytes, the trailing range is the
                                // alignment padding.
                                SizeInBytes: view_size,
                            };
                            self.device.0.CreateConstantBufferView(
                                Some(&view_desc),
                                self.heaps.cpu(
                                    super::super::descriptor::DescriptorKind::CbvSrvUav,
                                    base + slot as usize,
                                ),
                            );
                        }
                        crate::descriptor::DescriptorInfo::Texture(view, combined) => {
                            if combined.is_some() {
                                return Err(RhiError::NotSupported(
                                    "a combined image-sampler write has no D3D12 \
                                     form here; the sampler goes into its own \
                                     binding"
                                        .into(),
                                ));
                            }
                            if range_type == D3D12_DESCRIPTOR_RANGE_TYPE_SAMPLER {
                                return Err(RhiError::BackendError(format!(
                                    "binding {} declares a sampler kind but the \
                                     write supplies a texture",
                                    write.dst_binding
                                )));
                            }
                            if range_type != D3D12_DESCRIPTOR_RANGE_TYPE_SRV {
                                return Err(RhiError::NotSupported(format!(
                                    "binding {} declares a {:?} kind whose write \
                                     supplies a texture; storage views are M4 \
                                     compute territory",
                                    write.dst_binding, range_type
                                )));
                            }
                            let Some(base) = block_base else {
                                return Err(RhiError::InternalError(
                                    "the set reserved no CBV/SRV/UAV descriptors".into(),
                                ));
                            };
                            let Some(view_gpu) = view.backend() else {
                                return Err(RhiError::BackendError(
                                    "the written texture view has no GPU backing".into(),
                                ));
                            };
                            let view_entry = self.view_entry(view_gpu.handle)?;
                            let srv_desc = self.srv_desc(&view_entry)?;
                            self.device.0.CreateShaderResourceView(
                                view_entry.resource(),
                                Some(&srv_desc),
                                self.heaps.cpu(
                                    super::super::descriptor::DescriptorKind::CbvSrvUav,
                                    base + slot as usize,
                                ),
                            );
                        }
                        crate::descriptor::DescriptorInfo::InlineUniformBlock(_) => {
                            return Err(RhiError::NotSupported(
                                "inline uniform blocks have no D3D12 form in \
                                 this backend's scope"
                                    .into(),
                            ));
                        }
                        crate::descriptor::DescriptorInfo::AccelerationStructure(_) => {
                            return Err(RhiError::NotSupported(
                                "acceleration structures have no D3D12 form in \
                                 this backend's scope"
                                    .into(),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
