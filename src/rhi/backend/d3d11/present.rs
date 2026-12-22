//! DXGI presentation objects for the D3D11 backend.
//!
//! The same shape as the D3D12 module: the neutral presentation types in
//! [`crate::present`] carry these inside their D3D11 variants, and the
//! Vulkan-shaped synchronisation parameters are ignored because DXGI's
//! handshake is `GetCurrentBackBufferIndex` plus `Present`.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::sync::{Arc, Mutex};

use crate::backend::d3d11::device::{DxCom, HandleTable};
use crate::error::{RhiError, RhiResult};
use crate::present::PresentMode;
use crate::types::Extent2D;
use windows::Win32::Graphics::Dxgi::{IDXGISwapChain3, DXGI_PRESENT};

/// The window a D3D11 chain presents to.
///
/// The `HWND` travels as an `isize`, the same opaque-handle convention the
/// D3D12 surface uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSurface {
    pub(crate) hwnd: isize,
}

impl WindowSurface {
    pub(crate) fn new(hwnd: isize) -> Self {
        Self { hwnd }
    }

    pub fn hwnd(&self) -> isize {
        self.hwnd
    }
}

/// A live flip-model swapchain and the handle-table ids of its back buffers.
pub struct Swapchain {
    pub(crate) swapchain: DxCom<IDXGISwapChain3>,
    pub(crate) format: crate::types::Format,
    pub(crate) extent: Extent2D,
    /// One texture id per back buffer. D3D11 reuses the texture's own handle
    /// for its views, so the view id of a buffer is the same number.
    pub(crate) images: Vec<u64>,
    pub(crate) present_mode: PresentMode,
    /// The device's handle table (shared, not owned). The back buffer entered
    /// it at creation, so the chain takes it out again on rebuild/drop.
    /// D1/E1: the table used to keep the buffer and its COM reference alive
    /// for the life of the device, one per resize.
    pub(crate) handles: Arc<Mutex<HandleTable>>,
}

impl Swapchain {
    /// Remove this chain's back buffers from the device's handle table.
    ///
    /// D1/E1: called by `Drop`, and explicitly by `create_swapchain` before
    /// `ResizeBuffers` (D8), which DXGI refuses while the old back buffer is
    /// still referenced. Idempotent: removing an absent handle is a no-op.
    pub(crate) fn release_present_images(&mut self) {
        if let Ok(mut table) = self.handles.lock() {
            for id in &self.images {
                table.map.remove(id);
            }
        }
        self.images.clear();
    }

    /// The back buffer the next frame draws into: the only one, index 0.
    ///
    /// The chain is single-buffered on purpose (see `create_swapchain`): the
    /// flip model refuses `GetBuffer` for any buffer but 0, so there is no
    /// per-image set to rotate and the index is a constant.
    pub fn acquire(&mut self, _timeout: u64) -> RhiResult<u32> {
        Ok(0)
    }

    /// The image view id for one back buffer: the buffer's own tracked id.
    pub fn image_view(&self, image_index: u32) -> Option<u64> {
        self.images.get(image_index as usize).copied()
    }

    /// Hand the finished frame to the display.
    pub fn present(&self, _image_index: u32) -> RhiResult<()> {
        let sync = match self.present_mode {
            PresentMode::Immediate => 0,
            PresentMode::Fifo | PresentMode::FifoRelaxed | PresentMode::Mailbox => 1,
        };
        let result = unsafe { self.swapchain.0.Present(sync, DXGI_PRESENT(0)) };
        if result.is_ok() {
            return Ok(());
        }
        let code = result.0 as u32;
        if code == 0x887A_0005 || code == 0x887A_0007 {
            Err(RhiError::DeviceLost)
        } else {
            Err(RhiError::SwapchainOutOfDate)
        }
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // D1/E1: the back buffer's handle-table entry (and its COM reference)
        // belongs to the chain; without this removal every rebuilt chain left
        // one texture behind in the table until the device died.
        self.release_present_images();
    }
}
