//! D3D12 texture views, render passes and framebuffers.

use super::*;

impl D3D12Device {
    pub(super) fn create_texture_view(
        &self,
        texture: &Texture,
        desc: &crate::resource::TextureViewDesc,
    ) -> RhiResult<TextureView> {
        let gpu = texture.backend().ok_or_else(|| {
            RhiError::BackendError("the texture being viewed has no GPU backing".into())
        })?;
        let tex = self.texture_entry(gpu.handle)?;
        desc.validate(texture)?;
        let resource_format = tex.desc().format;
        // The format policy follows the D3D11 backend's honesty with one
        // D3D12 extension: a view keeps the resource's format, and only a
        // depth resource (created typeless) recasts to the typed depth-side
        // format the conversion layer pairs with it.
        let format = desc.format.unwrap_or(resource_format);
        if desc.format.is_some() && desc.format != Some(resource_format) {
            let paired = convert::typeless_base(resource_format).is_some()
                && convert::depth_srv_format(resource_format) == convert::dxgi_format(format);
            if !paired {
                return Err(RhiError::NotSupported(format!(
                    "a D3D12 view cannot recast {:?} into {:?}; views keep the \
                     resource's format, and only the depth family couples with \
                     its typeless SRV partner",
                    resource_format, format
                )));
            }
        }
        // The subresource windows: a zero count is "the rest", the remainder
        // convention the RHI view descriptions name. Every window must land
        // inside the resource — an out-of-window view would read subresources
        // the resource never made.
        let base_mip = desc.base_mip_level;
        let mip_levels = if desc.mip_level_count == 0 {
            tex.desc().mip_levels - base_mip
        } else {
            desc.mip_level_count
        };
        if base_mip >= tex.desc().mip_levels
            || mip_levels == 0
            || base_mip + mip_levels > tex.desc().mip_levels
        {
            return Err(RhiError::BackendError(format!(
                "the view mip window {}..{} does not fit the resource's {} \
                 mip levels",
                base_mip,
                base_mip + mip_levels,
                tex.desc().mip_levels
            )));
        }
        let base_layer = desc.base_array_layer;
        let layer_count = if desc.array_layer_count == 0 {
            tex.desc().array_layers - base_layer
        } else {
            desc.array_layer_count
        };
        if base_layer >= tex.desc().array_layers
            || layer_count == 0
            || base_layer + layer_count > tex.desc().array_layers
        {
            return Err(RhiError::BackendError(format!(
                "the view layer window {}..{} does not fit the resource's {} \
                 array layers",
                base_layer,
                base_layer + layer_count,
                tex.desc().array_layers
            )));
        }
        // The view shape announces what the shaders read through: every
        // shape only reads out of the resource tree it cuts into.
        let wants_d1 = matches!(
            desc.view_type,
            crate::resource::TextureViewType::D1 | crate::resource::TextureViewType::D1Array
        );
        let has_d1 = matches!(tex.desc().dimensions, TextureDimensions::D1);
        if wants_d1 != has_d1 {
            return Err(RhiError::BackendError(format!(
                "a {:?} view reads a D1 tree; the resource is {:?}",
                desc.view_type,
                tex.desc().dimensions
            )));
        }
        let wants_d2 = matches!(
            desc.view_type,
            crate::resource::TextureViewType::D2
                | crate::resource::TextureViewType::D2Array
                | crate::resource::TextureViewType::Cube
                | crate::resource::TextureViewType::CubeArray
        );
        let has_d2 = matches!(
            tex.desc().dimensions,
            TextureDimensions::D2 | TextureDimensions::Cube
        );
        if wants_d2 != has_d2 {
            return Err(RhiError::BackendError(format!(
                "a {:?} view reads a D2 tree; the resource is {:?}",
                desc.view_type,
                tex.desc().dimensions
            )));
        }
        let wants_d3 = matches!(desc.view_type, crate::resource::TextureViewType::D3);
        let has_d3 = matches!(tex.desc().dimensions, TextureDimensions::D3);
        if wants_d3 != has_d3 {
            return Err(RhiError::BackendError(format!(
                "a {:?} view reads a D3 tree; the resource is {:?}",
                desc.view_type,
                tex.desc().dimensions
            )));
        }
        if (desc.view_type == crate::resource::TextureViewType::Cube && layer_count != 6)
            || (desc.view_type == crate::resource::TextureViewType::CubeArray
                && layer_count % 6 != 0)
        {
            return Err(RhiError::BackendError(format!(
                "a cube view reads cube faces in whole six-face groups; the \
                 asked window of {} layers is not one",
                layer_count
            )));
        }
        let multisampled = tex.desc().sample_count.as_count() > 1;
        if multisampled && (base_mip != 0 || mip_levels != 1) {
            return Err(RhiError::BackendError(
                "a multisampled resource carries one mip level; its views \
                 read that one level"
                    .into(),
            ));
        }
        let entry = ViewEntry {
            resource: tex.resource.clone(),
            texture_handle: gpu.handle,
            format,
            view_type: desc.view_type,
            dimensions: tex.desc().dimensions,
            multisampled,
            base_mip,
            mip_levels,
            base_layer,
            layer_count,
        };
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .insert(handle, D3DObject::View(entry));
        let mut out = TextureView::from_parts(texture.clone(), desc.clone());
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

    pub(super) fn create_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
        if desc.subpasses.len() > 1 {
            return Err(RhiError::NotSupported(format!(
                "a D3D12 render pass is one subpass today; the description \
                 names {} subpasses, and a recorded NextSubpass has no \
                 translation",
                desc.subpasses.len()
            )));
        }
        for (index, attachment) in desc.attachments.iter().enumerate() {
            if convert::dxgi_format(attachment.format).is_none() {
                return Err(RhiError::BackendError(format!(
                    "render pass attachment {} has no D3D12 form for {:?}",
                    index, attachment.format
                )));
            }
        }
        for subpass in &desc.subpasses {
            for reference in subpass
                .color_attachments
                .iter()
                .chain(subpass.input_attachments.iter())
                .chain(subpass.resolve_attachments.iter())
            {
                if reference.attachment as usize >= desc.attachments.len() {
                    return Err(RhiError::BackendError(format!(
                        "a subpass references attachment {}, which the pass \
                         does not declare",
                        reference.attachment
                    )));
                }
            }
            if let Some(depth) = &subpass.depth_stencil_attachment {
                if depth.attachment as usize >= desc.attachments.len() {
                    return Err(RhiError::BackendError(format!(
                        "a subpass references its depth attachment {}, which \
                         the pass does not declare",
                        depth.attachment
                    )));
                }
            }
        }
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .insert(handle, D3DObject::Pass(desc.clone()));
        let mut out = RenderPass::new(desc.clone());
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

    pub(super) fn create_framebuffer(&self, desc: &FramebufferDesc) -> RhiResult<Framebuffer> {
        let Some(pass_gpu) = desc.render_pass.backend() else {
            return Err(RhiError::BackendError(
                "the framebuffer's render pass has no GPU backing".into(),
            ));
        };
        let pass = match self.lookup(pass_gpu.handle, "render pass")? {
            D3DObject::Pass(entry) => entry,
            _ => Err(RhiError::InternalError(
                "a render pass handle lost its kind".into(),
            ))?,
        };
        if desc.attachments.len() != pass.attachments.len() {
            return Err(RhiError::BackendError(format!(
                "the framebuffer declares {} attachments and its render pass \
                 described {}",
                desc.attachments.len(),
                pass.attachments.len()
            )));
        }
        if desc.layers != 1 {
            return Err(RhiError::NotSupported(format!(
                "a D3D12 framebuffer renders one array layer today; the \
                 description names {}",
                desc.layers
            )));
        }
        if desc.width == 0 || desc.height == 0 {
            return Err(RhiError::BackendError(
                "a framebuffer of zero extent describes nothing to render \
                 into"
                    .into(),
            ));
        }
        // Slots claimed per attachment, rewound when any attachment fails —
        // a half-made framebuffer leaves the pool exactly as it found it.
        type Claimed = Vec<(super::super::descriptor::DescriptorKind, usize, usize)>;
        let mut claimed: Claimed = Vec::new();
        let build = |claimed: &mut Claimed| {
            let mut rtv_slots: Vec<usize> = Vec::new();
            let mut rtv_handles: Vec<u64> = Vec::new();
            let mut dsv_slot = None;
            let mut dsv_handle = None;
            for (index, attachment) in desc.attachments.iter().enumerate() {
                let Some(view_gpu) = attachment.texture_view.backend() else {
                    return Err(RhiError::BackendError(format!(
                        "framebuffer attachment {} has no GPU backing",
                        index
                    )));
                };
                let view = self.view_entry(view_gpu.handle)?;
                if pass.attachments[index].format != view.rhi_format() {
                    return Err(RhiError::BackendError(format!(
                        "framebuffer attachment {} reads {:?} while the render \
                         pass declared {:?}; the pass and its framebuffers \
                         agree on formats",
                        index,
                        view.rhi_format(),
                        pass.attachments[index].format
                    )));
                }
                let depth = convert::typeless_base(view.rhi_format()).is_some();
                if depth {
                    if dsv_slot.is_some() {
                        return Err(RhiError::BackendError(
                            "the framebuffer declares more than one depth \
                             attachment"
                                .into(),
                        ));
                    }
                    let slot = self
                        .heaps
                        .alloc(super::super::descriptor::DescriptorKind::Dsv, 1)?;
                    claimed.push((super::super::descriptor::DescriptorKind::Dsv, slot, 1));
                    let dsv_desc =
                        Self::framebuffer_dsv_desc(&view, attachment.mip_level, attachment.layer)?;
                    unsafe {
                        self.device.0.CreateDepthStencilView(
                            view.resource(),
                            Some(&dsv_desc),
                            self.heaps
                                .cpu(super::super::descriptor::DescriptorKind::Dsv, slot),
                        );
                    }
                    dsv_slot = Some(slot);
                    dsv_handle = Some(view.texture_handle());
                } else {
                    let slot = self
                        .heaps
                        .alloc(super::super::descriptor::DescriptorKind::Rtv, 1)?;
                    claimed.push((super::super::descriptor::DescriptorKind::Rtv, slot, 1));
                    let rtv_desc =
                        Self::framebuffer_rtv_desc(&view, attachment.mip_level, attachment.layer)?;
                    unsafe {
                        self.device.0.CreateRenderTargetView(
                            view.resource(),
                            Some(&rtv_desc),
                            self.heaps
                                .cpu(super::super::descriptor::DescriptorKind::Rtv, slot),
                        );
                    }
                    rtv_slots.push(slot);
                    rtv_handles.push(view.texture_handle());
                }
            }
            Ok(FramebufferEntry {
                rtv_slots,
                rtv_handles,
                dsv_slot,
                dsv_handle,
                width: desc.width,
                height: desc.height,
            })
        };
        let built = build(&mut claimed);
        let entry = match built {
            Ok(entry) => entry,
            Err(e) => {
                for (kind, base, count) in claimed {
                    self.heaps.rewind(kind, base, count);
                }
                return Err(e);
            }
        };
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .insert(handle, D3DObject::Framebuffer(entry));
        let mut out = Framebuffer::new(desc.clone());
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
}
