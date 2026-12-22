//! DXGI presentation objects for the D3D12 backend.
//!
//! The neutral presentation types in [`crate::present`] carry these inside
//! their D3D12 variants. Unlike Vulkan there is nothing to acquire: a DXGI
//! flip-model chain hands out `GetCurrentBackBufferIndex`, and `Present` is
//! the whole of the release. The Vulkan-shaped synchronisation parameters
//! on the neutral API are therefore ignored here, which is why this type
//! implements only the parts DXGI has.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::backend::d3d12::device::{D3DObject, DxCom};
use crate::error::{RhiError, RhiResult};
use crate::present::PresentMode;
use crate::types::Extent2D;
use windows::Win32::Graphics::Dxgi::{IDXGISwapChain3, DXGI_PRESENT};

use super::record::StateTracker;

/// The window a D3D12 chain presents to.
///
/// The `HWND` travels as an `isize`: it is an opaque OS handle that is only
/// ever handed back to DXGI on the thread that creates the chain, and the raw
/// pointer type would make the neutral surface neither `Send` nor `Sync` for
/// no gain.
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

/// A live flip-model swapchain and what the handle table holds for it.
///
/// `images` and `views` are handle-table ids, not raw COM pointers: the
/// render layer adopts the images as RHI textures and builds framebuffers
/// from the views, and both paths resolve ids through the D3D12 device. The
/// chain owns the underlying `ID3D12Resource`s; the table holds references
/// to them.
pub struct Swapchain {
    pub(crate) swapchain: DxCom<IDXGISwapChain3>,
    pub(crate) format: crate::types::Format,
    pub(crate) extent: Extent2D,
    /// One texture id per back buffer, in buffer order.
    pub(crate) images: Vec<u64>,
    /// One view id per back buffer, parallel to `images`.
    pub(crate) views: Vec<u64>,
    pub(crate) present_mode: PresentMode,
    /// The device's handle table (shared, not owned): the back buffers were
    /// entered into it at creation, so the chain is what has to take them out
    /// again. D1/E1: without this the table kept two textures and two views
    /// (plus their COM references) alive per resize, forever.
    pub(crate) handles: Arc<Mutex<HashMap<u64, D3DObject>>>,
    /// The device's barrier tracker, shared for the same reason: a back buffer
    /// that leaves the table must not leave a state belief behind (and a
    /// rebuilt chain's ids are new, so the stale entry would only leak).
    pub(crate) states: Arc<Mutex<StateTracker>>,
}

impl Swapchain {
    /// Remove this chain's back buffers and views from the device's handle
    /// table and barrier tracker.
    ///
    /// D1/E1: called by `Drop`, and explicitly by `create_swapchain` before
    /// `ResizeBuffers` (D8) — DXGI refuses to resize while any reference to
    /// the old back buffers is alive. Idempotent: a handle already removed is
    /// simply not found.
    pub(crate) fn release_present_images(&mut self) {
        if let Ok(mut handles) = self.handles.lock() {
            for id in self.images.iter().chain(self.views.iter()) {
                handles.remove(id);
            }
        }
        if let Ok(mut states) = self.states.lock() {
            for id in self.images.iter().chain(self.views.iter()) {
                states.forget(*id);
            }
        }
        self.images.clear();
        self.views.clear();
    }

    /// The back buffer the next frame draws into. DXGI owns the rotation;
    /// there is no acquire step and therefore no timeout to honour.
    pub fn acquire(&mut self, _timeout: u64) -> RhiResult<u32> {
        Ok(unsafe { self.swapchain.0.GetCurrentBackBufferIndex() })
    }

    /// The image view id for one back buffer.
    pub fn image_view(&self, image_index: u32) -> Option<u64> {
        self.views.get(image_index as usize).copied()
    }

    /// Hand the finished frame to the display.
    pub fn present(&self, _image_index: u32) -> RhiResult<()> {
        // The sync interval is the present mode DXGI has: a flip-model chain
        // waits for vblank at 1, tears at 0. Mailbox has no DXGI spelling and
        // degrades to the vsynced present.
        let sync = match self.present_mode {
            PresentMode::Immediate => 0,
            PresentMode::Fifo | PresentMode::FifoRelaxed | PresentMode::Mailbox => 1,
        };
        let result = unsafe { self.swapchain.0.Present(sync, DXGI_PRESENT(0)) };
        if result.is_ok() {
            // Includes DXGI_STATUS_OCCLUDED: the window is minimised, and the
            // caller has nothing different to do about it than about success.
            return Ok(());
        }
        let code = result.0 as u32;
        // DXGI_ERROR_DEVICE_REMOVED / RESET are terminal; anything else means
        // the chain needs a rebuild, the same answer the Vulkan path gives for
        // VK_ERROR_OUT_OF_DATE_KHR.
        if code == 0x887A_0005 || code == 0x887A_0007 {
            Err(RhiError::DeviceLost)
        } else {
            Err(RhiError::SwapchainOutOfDate)
        }
    }
}

impl Drop for Swapchain {
    fn drop(&mut self) {
        // D1/E1: the chain owns the handle-table entries it registered for its
        // back buffers. Dropping the DXGI chain without removing them leaked
        // two textures, two views and their COM references on every rebuild.
        self.release_present_images();
    }
}
