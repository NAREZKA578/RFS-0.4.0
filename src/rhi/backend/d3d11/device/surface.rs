//! The window surface, the DXGI swapchain, and the presentation render-pass
//! descriptions.

use crate::command::pass::render::{
    AttachmentDescription, AttachmentReference, LoadOp, PipelineBindPoint, RenderPassDesc, StoreOp,
    SubpassDescription,
};
use crate::error::{RhiError, RhiResult};
use crate::resource::TextureDesc;
use crate::types::{Extent2D, Format, SampleCount, SharingMode, TextureDimensions, TextureUsage};
use crate::TextureLayout;

use windows::core::Interface;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_SCALING_UNSPECIFIED,
    DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED, DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIFactory2, IDXGISwapChain3, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_CHAIN_FULLSCREEN_DESC, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

use super::{D3D11Device, DxCom};

impl D3D11Device {
    /// The window surface is the `HWND`: DXGI creates the chain from it.
    pub(super) fn create_window_surface(
        &self,
        _hinstance: u64,
        hwnd: u64,
    ) -> RhiResult<crate::present::WindowSurface> {
        Ok(crate::present::WindowSurface::d3d11(
            crate::backend::d3d11::present::WindowSurface::new(hwnd as isize),
        ))
    }

    /// Build the DXGI flip-model chain and register its back buffers.
    ///
    /// Each back buffer is entered into the handle table as a texture whose
    /// view roles carry the render-target view, because that is how
    /// `create_framebuffer` finds an attachment's RTV: a buffer outside the
    /// table would be a presentation image no pass could bind.
    pub(super) fn create_swapchain(
        &self,
        surface: &crate::present::WindowSurface,
        request: crate::present::SwapchainRequest,
        old: Option<&mut crate::present::Swapchain>,
    ) -> RhiResult<crate::present::Swapchain> {
        let Some(surface) = surface.as_d3d11() else {
            return Err(RhiError::NotSupported(
                "the surface was not created by the D3D11 backend".into(),
            ));
        };
        let hwnd = HWND(surface.hwnd() as *mut core::ffi::c_void);
        let width = request.width.max(1);
        let height = request.height.max(1);
        let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            // One buffer, the classic blt model. The flip model refuses
            // `GetBuffer` for anything but buffer 0 (DXGI_ERROR_INVALID_CALL
            // on buffer 1), which makes a per-image RTV set impossible to own
            // stably; a single-buffer chain has one stable image and one RTV,
            // and this backend is not the presentation-rate path anyway.
            BufferCount: 1,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: windows::Win32::Graphics::Dxgi::DXGI_SWAP_EFFECT_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        // D8: a second DXGI chain for the same HWND cannot coexist with the
        // first. When the caller hands the old chain over, release its back
        // buffer entries and resize that chain instead of creating another.
        let mut reused: Option<DxCom<IDXGISwapChain3>> = None;
        if let Some(old) = old {
            if let Some(old_chain) = old.as_d3d11_mut() {
                old_chain.release_present_images();
                self.wait_idle()?;
                let resized = unsafe {
                    old_chain.swapchain.0.ResizeBuffers(
                        swap_desc.BufferCount,
                        width,
                        height,
                        swap_desc.Format,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                };
                if let Err(e) = resized {
                    // ResizeBuffers failed: the old chain still owns its
                    // old-size buffers. Put them back into the handle table
                    // (and the chain's image list) so the caller can keep
                    // presenting instead of being left with a chain that has
                    // no images at all.
                    let restore = (|| -> RhiResult<()> {
                        let texture_desc = present_texture_desc(
                            old_chain.extent.width,
                            old_chain.extent.height,
                            old_chain.format,
                        );
                        for index in 0..swap_desc.BufferCount {
                            let buffer: ID3D11Texture2D =
                                unsafe { old_chain.swapchain.0.GetBuffer(index) }.map_err(|e| {
                                    RhiError::BackendError(format!(
                                        "GetBuffer({index}) after a failed resize: {e}"
                                    ))
                                })?;
                            let id = self.register_present_buffer(&buffer, texture_desc.clone())?;
                            old_chain.images.push(id);
                        }
                        Ok(())
                    })();
                    return Err(match restore {
                        Ok(()) => RhiError::BackendError(format!("ResizeBuffers: {e}")),
                        Err(restore) => RhiError::BackendError(format!(
                            "ResizeBuffers: {e}; restoring the old chain's images also \
                             failed: {restore}"
                        )),
                    });
                }
                reused = Some(old_chain.swapchain.clone());
            }
        }
        let chain = match reused {
            Some(chain) => chain,
            None => {
                let factory: IDXGIFactory2 =
                    unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
                        .map_err(|e| RhiError::BackendError(format!("CreateDXGIFactory2: {e}")))?;
                let fullscreen = DXGI_SWAP_CHAIN_FULLSCREEN_DESC {
                    RefreshRate: DXGI_RATIONAL {
                        Numerator: 0,
                        Denominator: 0,
                    },
                    ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                    Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
                    Windowed: true.into(),
                };
                let chain1 = unsafe {
                    factory.CreateSwapChainForHwnd(
                        &self.device.0,
                        hwnd,
                        &swap_desc,
                        Some(&fullscreen),
                        None,
                    )
                }
                .map_err(|e| RhiError::BackendError(format!("CreateSwapChainForHwnd: {e}")))?;
                let chain: IDXGISwapChain3 = chain1
                    .cast()
                    .map_err(|e| RhiError::BackendError(format!("IDXGISwapChain3 cast: {e}")))?;
                DxCom(chain)
            }
        };

        let format = Format::B8G8R8A8_UNORM;
        let texture_desc = present_texture_desc(width, height, format);
        let mut images = Vec::with_capacity(swap_desc.BufferCount as usize);
        for index in 0..swap_desc.BufferCount {
            let buffer: ID3D11Texture2D = unsafe { chain.0.GetBuffer(index) }
                .map_err(|e| RhiError::BackendError(format!("GetBuffer({index}): {e}")))?;
            images.push(self.register_present_buffer(&buffer, texture_desc.clone())?);
        }

        Ok(crate::present::Swapchain::d3d11(
            crate::backend::d3d11::present::Swapchain {
                swapchain: chain,
                format,
                extent: Extent2D::new(width, height),
                images,
                present_mode: request.present_mode,
                handles: self.handles.clone(),
            },
        ))
    }

    /// The presentation pass: the back buffer arrives in `PRESENT` and leaves
    /// in it, ready for `Present`.
    pub(super) fn presentation_render_pass_desc(
        &self,
        format: crate::types::Format,
    ) -> RhiResult<RenderPassDesc> {
        Ok(RenderPassDesc {
            attachments: vec![AttachmentDescription {
                format,
                samples: SampleCount::X1,
                load_op: LoadOp::Clear,
                store_op: StoreOp::Store,
                stencil_load_op: LoadOp::DontCare,
                stencil_store_op: StoreOp::DontCare,
                initial_layout: TextureLayout::PresentSrc,
                final_layout: TextureLayout::PresentSrc,
            }],
            subpasses: vec![SubpassDescription {
                pipeline_bind_point: PipelineBindPoint::Graphics,
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![],
        })
    }

    /// The presentation pass with a depth attachment.
    pub(super) fn presentation_render_pass_desc_with_depth(
        &self,
        format: crate::types::Format,
        depth_format: crate::types::Format,
    ) -> RhiResult<RenderPassDesc> {
        let mut desc = self.presentation_render_pass_desc(format)?;
        desc.attachments.push(AttachmentDescription {
            format: depth_format,
            samples: SampleCount::X1,
            load_op: LoadOp::Clear,
            store_op: StoreOp::Store,
            stencil_load_op: LoadOp::DontCare,
            stencil_store_op: StoreOp::DontCare,
            initial_layout: TextureLayout::DepthStencilAttachmentOptimal,
            final_layout: TextureLayout::DepthStencilAttachmentOptimal,
        });
        desc.subpasses[0].depth_stencil_attachment = Some(AttachmentReference {
            attachment: 1,
            layout: TextureLayout::DepthStencilAttachmentOptimal,
        });
        Ok(desc)
    }
}

/// The texture description a swapchain back buffer is entered under.
fn present_texture_desc(width: u32, height: u32, format: Format) -> TextureDesc {
    TextureDesc {
        width,
        height,
        depth: 1,
        mip_levels: 1,
        array_layers: 1,
        format,
        usage: TextureUsage::COLOR_ATTACHMENT,
        sample_count: SampleCount::X1,
        dimensions: TextureDimensions::D2,
        sharing_mode: SharingMode::Exclusive,
        queue_family_indices: Vec::new(),
    }
}
