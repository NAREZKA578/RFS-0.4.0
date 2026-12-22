//! The DXGI chain on a hidden window: D3D12's real presentation path.
//!
//! A swapchain is the one part of a backend that cannot be exercised
//! headless — there is nothing to present to — so this creates its own
//! hidden Win32 window. It skips on a machine with no D3D12 adapter, the
//! same contract the GPU tests keep on the Vulkan side.

use crate::backend::create_backend;
use std::sync::Arc;
use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassW, CW_USEDEFAULT, WNDCLASSW,
    WS_OVERLAPPEDWINDOW,
};

/// The plain default procedure, in the ABI the class expects.
unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

struct HiddenWindow(HWND);

impl Drop for HiddenWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn hidden_window() -> Option<HiddenWindow> {
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        let class = w!("rfs-rhi-d3d12-presentation");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module.into(),
            lpszClassName: class,
            ..Default::default()
        };
        // A second registration in the same process fails harmlessly; the
        // class from the first one is what the window uses.
        let _ = RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            windows::Win32::UI::WindowsAndMessaging::WINDOW_EX_STYLE(0),
            class,
            w!("rfs hidden"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            64,
            64,
            None,
            None,
            Some(windows::Win32::Foundation::HINSTANCE(module.0)),
            None,
        )
        .ok()?;
        Some(HiddenWindow(hwnd))
    }
}

#[test]
fn a_d3d12_swapchain_acquires_and_presents() {
    let backend = create_backend(&crate::RhiConfig {
        api: crate::types::GraphicsApi::Direct3D12,
        validation: false,
        ..Default::default()
    })
    .expect("the D3D12 backend");
    let adapters = backend.enumerate_physical_devices().expect("adapters");
    if adapters.is_empty() {
        eprintln!("skipped: no D3D12 adapter on this machine");
        return;
    }
    let device = Arc::new(
        backend
            .create_device(&adapters[0], &crate::core::DeviceDesc::default())
            .expect("a D3D12 device"),
    );
    let Some(window) = hidden_window() else {
        eprintln!("skipped: the hidden test window could not be created");
        return;
    };
    let surface = device
        .create_window_surface(0, window.0 .0 as u64)
        .expect("the window surface");
    let mut chain = device
        .create_swapchain(
            &surface,
            crate::present::SwapchainRequest {
                width: 64,
                height: 64,
                ..Default::default()
            },
            None,
        )
        .expect("the DXGI swapchain");
    assert_eq!(chain.image_count(), 2, "a double-buffered flip chain");
    assert!(chain.rhi_format().is_some(), "the chain names its format");
    assert_eq!(chain.extent(), crate::Extent2D::new(64, 64));

    // Two full frames: acquire hands out the current buffer, present hands
    // it back and rotates. This is the whole of DXGI's frame handshake.
    let mut seen = Vec::new();
    for _ in 0..2 {
        let acquired = chain
            .acquire(u64::MAX, crate::ash::vk::Semaphore::null())
            .expect("acquire");
        seen.push(acquired.image_index);
        chain
            .present(acquired.image_index, crate::ash::vk::Semaphore::null())
            .expect("present");
    }
    assert_eq!(seen, vec![0, 1], "present rotates the back buffers");

    // D1/D8: a rebuilt chain must not accumulate handle-table entries.
    // The first chain registered two back buffers and two views.
    let tracked = || {
        device
            .backend_resource()
            .expect("the D3D12 device")
            .tracked_object_count()
    };
    assert_eq!(tracked(), 4, "two back buffers, two views");
    let chain2 = device
        .create_swapchain(
            &surface,
            crate::present::SwapchainRequest {
                width: 32,
                height: 32,
                ..Default::default()
            },
            Some(&mut chain),
        )
        .expect("the replacement DXGI swapchain");
    assert_eq!(
        tracked(),
        4,
        "D1/D8: rebuilding releases the old entries instead of leaking them"
    );
    assert_eq!(chain2.extent(), crate::Extent2D::new(32, 32));
    drop(chain);
    drop(chain2);
    assert_eq!(tracked(), 0, "D1: dropping a chain releases its entries");
    device.wait_idle().expect("idle");
}
