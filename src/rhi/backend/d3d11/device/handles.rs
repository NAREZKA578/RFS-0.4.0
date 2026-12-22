//! The device object's accessors and its handle table: allocating ids,
//! entering present buffers, and looking objects up under the table lock.

use std::sync::atomic::Ordering;

use crate::error::{RhiError, RhiResult};
use crate::resource::TextureDesc;
use crate::types::GraphicsApi;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Resource, ID3D11Texture2D,
};

use super::{
    D3D11Device, D3DObject, DxCom, StageCaps, TextureEntry, ViewEntry, ViewShape, ViewWindow,
};

impl D3D11Device {
    pub(super) fn as_raw(&self) -> *const () {
        (self.device.0.as_raw()) as *const ()
    }

    pub(super) fn backend_type(&self) -> GraphicsApi {
        GraphicsApi::Direct3D11
    }
}

impl D3D11Device {
    pub(crate) fn next_handle(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Enter a swapchain back buffer into the handle table as a texture whose
    /// view roles carry its render-target view, returning the id.
    ///
    /// D3D11 reuses the texture's handle for every view of it, so this one id
    /// is both the image and the view the render layer publishes.
    pub(super) fn register_present_buffer(
        &self,
        texture: &ID3D11Texture2D,
        desc: TextureDesc,
    ) -> RhiResult<u64> {
        let resource: ID3D11Resource = texture.cast().map_err(|e| {
            RhiError::BackendError(format!("the back buffer as an ID3D11Resource: {e}"))
        })?;
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe {
            self.device
                .0
                .CreateRenderTargetView(&resource, None, Some(&mut rtv))
        }
        .map_err(|e| RhiError::TextureCreationError(format!("the back buffer's RTV: {e}")))?;
        let rtv = rtv.ok_or_else(|| {
            RhiError::TextureCreationError("CreateRenderTargetView returned no view".into())
        })?;
        let shape = ViewShape::whole(&desc);
        let window = ViewWindow {
            resource: DxCom(resource.clone()),
            texture: desc.clone(),
            shape,
        };
        let handle = self.next_handle();
        self.handles.lock().unwrap().map.insert(
            handle,
            D3DObject::Texture(TextureEntry {
                resource: DxCom(resource),
                desc,
                roles: ViewEntry {
                    srv: None,
                    rtv: Some(DxCom(rtv)),
                    uav: None,
                    dsv: None,
                    window,
                },
            }),
        );
        Ok(handle)
    }

    pub(crate) fn context(&self) -> &ID3D11DeviceContext {
        &self.context.0
    }

    // Bug №788: accessors for the D3D11 record path, which the render layer
    // has not started calling. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) fn device(&self) -> &ID3D11Device {
        &self.device.0
    }

    #[allow(dead_code)]
    pub(crate) fn caps(&self) -> StageCaps {
        self.caps
    }

    /// Take an object by handle out of tracking.
    // Bug №788: the D3D11 record path that would consume it is not wired.
    // Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) fn take_object(&self, handle: u64, what: &str) -> RhiResult<D3DObject> {
        self.handles
            .lock()
            .unwrap()
            .map
            .remove(&handle)
            .ok_or_else(|| {
                RhiError::InternalError(format!(
                    "{what} handle {handle} is not tracked by the D3D11 backend"
                ))
            })
    }

    /// Hold the handle-table lock across a closure over one object.
    ///
    /// No command path inside the closure re-enters the table, so no practical
    /// deadlock arises; this keeps the object alive through the whole call
    /// without cloning COM references.
    pub(crate) fn with_object<R>(
        &self,
        handle: u64,
        what: &str,
        f: impl FnOnce(&D3DObject) -> RhiResult<R>,
    ) -> RhiResult<R> {
        let table = self.handles.lock().unwrap();
        let object = table.map.get(&handle).ok_or_else(|| {
            RhiError::InternalError(format!(
                "{what} handle {handle} is not tracked by the D3D11 backend"
            ))
        })?;
        f(object)
    }
}
