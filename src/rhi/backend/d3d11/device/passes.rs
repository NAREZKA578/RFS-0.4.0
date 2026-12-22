//! Render passes and framebuffers: the emulated pass description and the
//! attachment views a framebuffer gathers.

use crate::backend::d3d11::convert;
use crate::command::pass::render::{Framebuffer, FramebufferDesc, RenderPass, RenderPassDesc};
use crate::error::{RhiError, RhiResult};
use crate::resource::GpuResource;

use super::{views, D3D11Device, D3DObject, FramebufferEntry};

impl D3D11Device {
    pub(super) fn create_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .map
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
        let mut rtvs = Vec::new();
        let mut dsv = None;
        for attachment in &desc.attachments {
            let view_gpu = attachment.texture_view.backend().ok_or_else(|| {
                RhiError::BackendError("a framebuffer attachment has no GPU backing".into())
            })?;
            // The view's window is the authority for what this attachment may
            // name: attachment mip/layer are relative to it, so a per-face
            // shadow view addresses exactly its face instead of layer zero.
            let window =
                self.with_object(view_gpu.handle, "texture view", |object| match object {
                    D3DObject::Texture(entry) => Ok(entry.roles.window.clone()),
                    D3DObject::View(entry) => Ok(entry.window.clone()),
                    _ => Err(RhiError::InternalError(
                        "a texture view handle lost its kind".into(),
                    )),
                })?;
            let depth = window.texture.format.is_depth() || window.texture.format.is_stencil();
            let format = convert::dxgi_format(window.texture.format).ok_or_else(|| {
                RhiError::BackendError(format!(
                    "D3D11 has no view format for the attachment {:?}",
                    window.texture.format
                ))
            })?;
            if depth {
                if dsv.is_some() {
                    return Err(RhiError::BackendError(
                        "the framebuffer declares more than one depth attachment; \
                         D3D11 has one depth-stencil slot"
                            .into(),
                    ));
                }
                let view_desc = views::dsv_desc(
                    &window.shape,
                    format,
                    attachment.mip_level,
                    attachment.layer,
                )?;
                let mut out = None;
                unsafe {
                    self.device.0.CreateDepthStencilView(
                        &window.resource.0,
                        Some(&view_desc),
                        Some(&mut out),
                    )
                }
                .map_err(|e| RhiError::TextureCreationError(format!("attachment DSV: {e}")))?;
                dsv = Some(super::DxCom(out.ok_or_else(|| {
                    RhiError::TextureCreationError("CreateDepthStencilView returned no view".into())
                })?));
            } else {
                let view_desc = views::rtv_desc(
                    &window.shape,
                    format,
                    attachment.mip_level,
                    attachment.layer,
                )?;
                let mut out = None;
                unsafe {
                    self.device.0.CreateRenderTargetView(
                        &window.resource.0,
                        Some(&view_desc),
                        Some(&mut out),
                    )
                }
                .map_err(|e| RhiError::TextureCreationError(format!("attachment RTV: {e}")))?;
                rtvs.push(super::DxCom(out.ok_or_else(|| {
                    RhiError::TextureCreationError("CreateRenderTargetView returned no view".into())
                })?));
            }
        }
        if rtvs.is_empty() && dsv.is_none() {
            return Err(RhiError::BackendError(
                "a D3D11 framebuffer needs at least one colour or depth attachment".into(),
            ));
        }
        let entry = FramebufferEntry {
            rtvs,
            dsv,
            width: desc.width,
            height: desc.height,
        };
        let handle = self.next_handle();
        self.handles
            .lock()
            .unwrap()
            .map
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
