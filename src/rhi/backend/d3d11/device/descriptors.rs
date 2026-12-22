//! Descriptor layouts, sets, their recorded writes, and the D3D11 bind slots.

use crate::descriptor::layout::{DescriptorSetLayout, DescriptorSetLayoutDesc, DescriptorType};
use crate::descriptor::{DescriptorInfo, DescriptorSet, DescriptorWrite};
use crate::error::{RhiError, RhiResult};
use crate::resource::GpuResource;
use crate::types::{BufferUsage, ShaderStage};

use windows::Win32::Graphics::Direct3D11::ID3D11DeviceContext;

use super::{D3D11Device, D3DObject, SetWrite, WriteKind};

/// Which register a buffer write occupies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BufferBind {
    /// A constant buffer (b#).
    Constant,
    /// A storage buffer (u# in compute, t# for graphics reads).
    Storage,
}

/// Whether a texture binding is a shader write: a storage texture must be
/// bound as its UAV, never as the SRV (which made the write a read-only
/// no-op the runtime silently ignored).
pub(crate) fn texture_binds_as_uav(ty: DescriptorType) -> bool {
    ty == DescriptorType::StorageTexture
}

/// Decide a buffer write's register from the *layout binding*, not from the
/// buffer's usage bits.
///
/// A buffer may be created with `UNIFORM | STORAGE`; the old check
/// `usage.contains(UNIFORM)` then bound it as a constant buffer even though
/// the shader read it as a UAV. The declared binding is the contract.
pub(crate) fn buffer_bind(ty: DescriptorType, usage: BufferUsage) -> RhiResult<BufferBind> {
    match ty {
        DescriptorType::UniformBuffer | DescriptorType::DynamicUniformBuffer => {
            if !usage.contains(BufferUsage::UNIFORM) {
                return Err(RhiError::BackendError(format!(
                    "{ty:?} binding needs a UNIFORM buffer, got {usage:?}"
                )));
            }
            Ok(BufferBind::Constant)
        }
        DescriptorType::StorageBuffer
        | DescriptorType::DynamicStorageBuffer
        | DescriptorType::StorageTexelBuffer => {
            if !usage.contains(BufferUsage::STORAGE) {
                return Err(RhiError::BackendError(format!(
                    "{ty:?} binding needs a STORAGE buffer, got {usage:?}"
                )));
            }
            Ok(BufferBind::Storage)
        }
        _ => Err(RhiError::BackendError(format!(
            "{ty:?} is not a buffer binding"
        ))),
    }
}

impl D3D11Device {
    pub(super) fn create_descriptor_set_layout(
        &self,
        _desc: &DescriptorSetLayoutDesc,
    ) -> RhiResult<DescriptorSetLayout> {
        // D3D11 has no layout object; the backend validates bindings when a
        // pipeline is created. Keep the layout at its description so writes can
        // still be checked there.
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .map
            .insert(handle, D3DObject::Layout);
        let mut out = DescriptorSetLayout::new(_desc.clone());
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
        layout: &DescriptorSetLayout,
    ) -> RhiResult<DescriptorSet> {
        if !layout.has_gpu_backing() {
            return Err(RhiError::BackendError(
                "the descriptor set layout has no GPU backing".into(),
            ));
        }
        let handle = self.next_handle();
        let mut set = DescriptorSet::new(layout.clone());
        set.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(set)
    }

    pub(super) fn write_descriptors(
        &self,
        set: &DescriptorSet,
        writes: &[DescriptorWrite],
    ) -> RhiResult<()> {
        let gpu = set.backend().ok_or_else(|| {
            RhiError::BackendError("the descriptor set has no GPU backing".into())
        })?;
        let mut sets = self.sets.lock().unwrap();
        let entries = sets.entry(gpu.handle).or_default();
        for write in writes {
            let binding = write.dst_binding;
            let layout_binding = set.layout().binding(binding).ok_or_else(|| {
                RhiError::BackendError(format!(
                    "binding {} is not in the set layout, so D3D11 cannot know \
                         the slot the write belongs to",
                    binding
                ))
            })?;
            // Bug №814: validate the destination range against the declared array size.
            let write_end = (write.dst_array_element as u64)
                .checked_add(write.descriptors.len() as u64)
                .ok_or_else(|| {
                    RhiError::BackendError(
                        "descriptor write range overflows in D3D11 backend".into(),
                    )
                })?;
            if write_end > layout_binding.count as u64 {
                return Err(RhiError::BackendError(format!(
                    "descriptor write to binding {} exceeds array count ({} + {} > {})",
                    binding,
                    write.dst_array_element,
                    write.descriptors.len(),
                    layout_binding.count
                )));
            }
            for (element, info) in write.descriptors.iter().enumerate() {
                // A combined binding whose sampler is immutable in the layout
                // is written as the texture alone; the sampler comes from the
                // layout. Rejecting that write made a valid Vulkan-style write
                // impossible to express here.
                let resolved;
                let info = match (layout_binding.ty, info) {
                    (
                        DescriptorType::CombinedTextureSampler,
                        DescriptorInfo::Texture(view, None),
                    ) => {
                        let sampler = layout_binding
                            .immutable_samplers
                            .as_ref()
                            .and_then(|samplers| {
                                samplers
                                    .get(write.dst_array_element as usize + element)
                                    .or_else(|| samplers.first())
                            })
                            .ok_or_else(|| {
                                RhiError::BackendError(format!(
                                    "binding {binding} is a combined texture sampler written \
                                     without a sampler, and the layout declares no immutable one"
                                ))
                            })?;
                        resolved = DescriptorInfo::Texture(view.clone(), Some(sampler.clone()));
                        &resolved
                    }
                    _ => info,
                };
                // Bug #1007: reject descriptor writes whose payload kind does
                // not match the layout binding type, instead of silently
                // recording an incompatible write.
                match (&layout_binding.ty, info) {
                    (DescriptorType::Sampler, DescriptorInfo::Sampler(_)) => {}
                    (
                        DescriptorType::UniformBuffer | DescriptorType::DynamicUniformBuffer,
                        DescriptorInfo::Buffer(buf, _, _),
                    ) if buf.desc().usage.contains(BufferUsage::UNIFORM) => {}
                    (
                        DescriptorType::StorageBuffer | DescriptorType::DynamicStorageBuffer,
                        DescriptorInfo::Buffer(buf, _, _),
                    ) if buf.desc().usage.contains(BufferUsage::STORAGE) => {}
                    (
                        DescriptorType::SampledTexture | DescriptorType::InputAttachment,
                        DescriptorInfo::Texture(_, None),
                    ) => {}
                    (
                        DescriptorType::CombinedTextureSampler,
                        DescriptorInfo::Texture(_, Some(_)),
                    ) => {}
                    (DescriptorType::StorageTexture, DescriptorInfo::Texture(_, _)) => {}
                    _ => {
                        return Err(RhiError::BackendError(format!(
                            "descriptor write type mismatch at binding {}: layout {:?}, write {:?}",
                            binding,
                            layout_binding.ty,
                            std::mem::discriminant(info)
                        )));
                    }
                }
                entries.push(SetWrite {
                    binding,
                    base_element: write.dst_array_element + element as u32,
                    ty: layout_binding.ty,
                    stages: layout_binding.stages,
                    kind: self.build_write(info, layout_binding.ty)?,
                });
            }
        }
        Ok(())
    }
}

// Descriptor binding state and pipelines.
impl D3D11Device {
    pub(crate) fn build_write(
        &self,
        info: &DescriptorInfo,
        ty: DescriptorType,
    ) -> RhiResult<WriteKind> {
        let slot_err = |what: &'static str| {
            RhiError::BackendError(format!(
                "the resource behind a {} write has no GPU backing",
                what
            ))
        };
        match info {
            DescriptorInfo::Sampler(sampler) => {
                let gpu = sampler.backend().ok_or_else(|| slot_err("sampler"))?;
                let sampler = self.with_object(gpu.handle, "sampler", |object| {
                    let D3DObject::Sampler(s) = object else {
                        return Err(RhiError::InternalError(
                            "a sampler handle lost its kind".into(),
                        ));
                    };
                    Ok(s.clone())
                })?;
                Ok(WriteKind::Sampler { sampler })
            }
            DescriptorInfo::Texture(view, combined) => {
                let gpu = view.backend().ok_or_else(|| slot_err("texture view"))?;
                let roles =
                    self.with_object(gpu.handle, "texture view", |object| match object {
                        D3DObject::Texture(entry) => Ok(entry.roles.clone()),
                        D3DObject::View(entry) => Ok(entry.clone()),
                        _ => Err(RhiError::InternalError(
                            "a texture view handle lost its kind".into(),
                        )),
                    })?;
                // A storage-texture binding is a UAV. Binding its SRV instead
                // made every shader write a read-only view the runtime
                // silently ignored.
                if texture_binds_as_uav(ty) {
                    let uav = roles.uav.ok_or_else(|| {
                        RhiError::BackendError(
                            "the texture has no UAV for a storage write; was it created \
                             with STORAGE usage?"
                                .into(),
                        )
                    })?;
                    return Ok(WriteKind::StorageTexture { uav });
                }
                let srv = roles.srv.ok_or_else(|| {
                    RhiError::BackendError(
                        "the texture has no SRV for a shader read; was it created \
                         with SAMPLED or STORAGE usage?"
                            .into(),
                    )
                })?;
                if let Some(sampler) = combined {
                    let gpu = sampler.backend().ok_or_else(|| slot_err("sampler"))?;
                    let sampler = self.with_object(gpu.handle, "sampler", |object| {
                        let D3DObject::Sampler(s) = object else {
                            return Err(RhiError::InternalError(
                                "a combined sampler handle lost its kind".into(),
                            ));
                        };
                        Ok(s.clone())
                    })?;
                    return Ok(WriteKind::CombinedTextureSampler { srv, sampler });
                }
                Ok(WriteKind::Texture { srv })
            }
            DescriptorInfo::Buffer(buffer, offset, _) => {
                let binding = buffer
                    .desc()
                    .usage
                    .intersects(BufferUsage::UNIFORM | BufferUsage::STORAGE);
                if !binding {
                    return Err(RhiError::BackendError(
                        "the buffer write is not a uniform or storage buffer".into(),
                    ));
                }
                let gpu = buffer.backend().ok_or_else(|| slot_err("buffer"))?;
                self.with_object(gpu.handle, "buffer", |object| {
                    let D3DObject::Buffer(entry) = object else {
                        return Err(RhiError::InternalError(
                            "a buffer handle lost its kind".into(),
                        ));
                    };
                    if *offset != 0 {
                        return Err(RhiError::NotSupported(
                            "D3D11 binds constant buffers whole, and this backend \
                             binds storage buffers whole too, so a write carrying a \
                             non-zero offset cannot be honoured"
                                .into(),
                        ));
                    }
                    // The layout binding decides the register kind, not the
                    // buffer's usage bits: a buffer created with both
                    // UNIFORM and STORAGE written into a storage binding was
                    // bound as a constant buffer, which the shader's UAV read
                    // never saw.
                    match buffer_bind(ty, entry.usage)? {
                        BufferBind::Constant => Ok(WriteKind::Constant {
                            buffer: entry.buffer.clone(),
                        }),
                        BufferBind::Storage => Ok(WriteKind::Storage {
                            uav: entry.uav.clone(),
                            srv: entry.srv.clone(),
                        }),
                    }
                })
            }
            other => Err(RhiError::NotSupported(format!(
                "this D3D11 descriptor write kind ({other:?}) has no mapping",
            ))),
        }
    }

    pub(crate) fn bind_compute_slot(
        &self,
        ctx: &ID3D11DeviceContext,
        write: &SetWrite,
    ) -> RhiResult<()> {
        // The register is the binding number plus the array element: every
        // element of a descriptor array used to land on the same register,
        // so only the last write survived.
        let slot = write.slot();
        match &write.kind {
            WriteKind::Constant { buffer } => {
                unsafe { ctx.CSSetConstantBuffers(slot, Some(&[Some(buffer.0.clone())][..])) };
            }
            WriteKind::Storage { uav, srv } => {
                if let Some(uav) = uav {
                    unsafe {
                        ctx.CSSetUnorderedAccessViews(
                            slot,
                            1,
                            Some([Some(uav.0.clone())].as_ptr()),
                            None,
                        )
                    };
                } else if let Some(srv) = srv {
                    unsafe { ctx.CSSetShaderResources(slot, Some(&[Some(srv.0.clone())][..])) };
                } else {
                    return Err(RhiError::BackendError(
                        "a storage write has neither a UAV nor an SRV".into(),
                    ));
                }
            }
            WriteKind::StorageTexture { uav } => {
                unsafe {
                    ctx.CSSetUnorderedAccessViews(
                        slot,
                        1,
                        Some([Some(uav.0.clone())].as_ptr()),
                        None,
                    )
                };
            }
            WriteKind::Texture { srv } => {
                unsafe { ctx.CSSetShaderResources(slot, Some(&[Some(srv.0.clone())][..])) };
            }
            WriteKind::Sampler { sampler } => {
                unsafe { ctx.CSSetSamplers(slot, Some(&[Some(sampler.0.clone())][..])) };
            }
            WriteKind::CombinedTextureSampler { srv, sampler } => unsafe {
                ctx.CSSetShaderResources(slot, Some(&[Some(srv.0.clone())][..]));
                ctx.CSSetSamplers(slot, Some(&[Some(sampler.0.clone())][..]));
            },
        }
        Ok(())
    }

    pub(crate) fn set_writes(&self, handle: u64) -> Vec<SetWrite> {
        self.sets
            .lock()
            .unwrap()
            .get(&handle)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn bind_graphics_slot(
        &self,
        ctx: &ID3D11DeviceContext,
        stages: ShaderStage,
        write: &SetWrite,
    ) -> RhiResult<()> {
        if stages.contains(ShaderStage::COMPUTE) {
            return self.bind_compute_slot(ctx, write);
        }
        // A layout may name several stages for one binding (the same uniform
        // read by VS and PS). Matching the whole mask against a single stage
        // sent that to the error arm and killed the draw: bind each stage on
        // its own path instead.
        let mut bound = false;
        for stage in [ShaderStage::VERTEX, ShaderStage::FRAGMENT] {
            if stages.contains(stage) {
                self.bind_graphics_stage(ctx, write, stage)?;
                bound = true;
            }
        }
        if !bound {
            return Err(RhiError::NotSupported(format!(
                "no D3D11 binding path for stage {stages:?}"
            )));
        }
        Ok(())
    }

    fn bind_graphics_stage(
        &self,
        ctx: &ID3D11DeviceContext,
        write: &SetWrite,
        stage: ShaderStage,
    ) -> RhiResult<()> {
        let slot = write.slot();
        match (stage, &write.kind) {
            (ShaderStage::VERTEX, WriteKind::Constant { buffer }) => {
                let buffers = [Some(buffer.0.clone())];
                unsafe { ctx.VSSetConstantBuffers(slot, Some(&buffers[..])) };
            }
            (ShaderStage::VERTEX, WriteKind::Texture { srv }) => {
                let views = [Some(srv.0.clone())];
                unsafe { ctx.VSSetShaderResources(slot, Some(&views[..])) };
            }
            (ShaderStage::VERTEX, WriteKind::CombinedTextureSampler { srv, sampler }) => {
                let views = [Some(srv.0.clone())];
                unsafe { ctx.VSSetShaderResources(slot, Some(&views[..])) };
                let samplers = [Some(sampler.0.clone())];
                unsafe { ctx.VSSetSamplers(slot, Some(&samplers[..])) };
            }
            (ShaderStage::VERTEX, WriteKind::Sampler { sampler }) => {
                let samplers = [Some(sampler.0.clone())];
                unsafe { ctx.VSSetSamplers(slot, Some(&samplers[..])) };
            }
            (ShaderStage::VERTEX, WriteKind::Storage { srv, .. }) => {
                let Some(srv) = srv else {
                    return Err(RhiError::BackendError(
                        "a graphics storage read has no SRV; D3D11 graphics stages \
                         read storage buffers through them"
                            .into(),
                    ));
                };
                let views = [Some(srv.0.clone())];
                unsafe { ctx.VSSetShaderResources(slot, Some(&views[..])) };
            }
            (ShaderStage::FRAGMENT, WriteKind::Constant { buffer }) => {
                let buffers = [Some(buffer.0.clone())];
                unsafe { ctx.PSSetConstantBuffers(slot, Some(&buffers[..])) };
            }
            (ShaderStage::FRAGMENT, WriteKind::Texture { srv }) => {
                let views = [Some(srv.0.clone())];
                unsafe { ctx.PSSetShaderResources(slot, Some(&views[..])) };
            }
            (ShaderStage::FRAGMENT, WriteKind::CombinedTextureSampler { srv, sampler }) => {
                let views = [Some(srv.0.clone())];
                unsafe { ctx.PSSetShaderResources(slot, Some(&views[..])) };
                let samplers = [Some(sampler.0.clone())];
                unsafe { ctx.PSSetSamplers(slot, Some(&samplers[..])) };
            }
            (ShaderStage::FRAGMENT, WriteKind::Sampler { sampler }) => {
                let samplers = [Some(sampler.0.clone())];
                unsafe { ctx.PSSetSamplers(slot, Some(&samplers[..])) };
            }
            (ShaderStage::FRAGMENT, WriteKind::Storage { srv, .. }) => {
                let Some(srv) = srv else {
                    return Err(RhiError::BackendError(
                        "a graphics storage read has no SRV; D3D11 graphics stages \
                         read storage buffers through them"
                            .into(),
                    ));
                };
                let views = [Some(srv.0.clone())];
                unsafe { ctx.PSSetShaderResources(slot, Some(&views[..])) };
            }
            (_, WriteKind::StorageTexture { .. }) => {
                return Err(RhiError::NotSupported(
                    "a storage texture is a UAV, and the D3D11 graphics path binds \
                     UAVs through the output-merger stage, which this recorder does \
                     not model; bind it in a compute dispatch"
                        .into(),
                ));
            }
            (stage, _) => {
                return Err(RhiError::NotSupported(format!(
                    "no D3D11 binding path for stage {:?}",
                    stage
                )));
            }
        }
        Ok(())
    }
}
