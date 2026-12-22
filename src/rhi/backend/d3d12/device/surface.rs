//! Window surfaces, swapchains and presentation passes for the D3D12 device.

use super::*;

impl D3D12Device {
    /// Enter a swapchain back buffer into the handle table as a texture and
    /// a view, returning both ids.
    ///
    /// The buffer is DXGI's, not created here, but every consumer of a
    /// texture resolves it through this table: adopting it means giving it
    /// the same entries a created one has. Its home state is `PRESENT`, which
    /// is where DXGI keeps it between frames and what the recorded-list
    /// translator seeds its tracker from.
    pub(super) fn register_present_image(
        &self,
        resource: &ID3D12Resource,
        desc: TextureDesc,
    ) -> RhiResult<(u64, u64)> {
        let texture_handle = self.next_handle();
        let view_handle = self.next_handle();
        let mut handles = self.handles.lock().unwrap();
        handles.insert(
            texture_handle,
            D3DObject::Texture(TextureEntry {
                resource: DxCom(resource.clone()),
                desc: desc.clone(),
                home_state: D3D12_RESOURCE_STATE_PRESENT,
            }),
        );
        handles.insert(
            view_handle,
            D3DObject::View(ViewEntry {
                resource: DxCom(resource.clone()),
                texture_handle,
                format: desc.format,
                view_type: crate::resource::TextureViewType::D2,
                dimensions: TextureDimensions::D2,
                multisampled: false,
                base_mip: 0,
                mip_levels: desc.mip_levels,
                base_layer: 0,
                layer_count: desc.array_layers,
            }),
        );
        Ok((texture_handle, view_handle))
    }
}

impl D3D12Device {
    /// The window surface is the `HWND` itself: DXGI creates the chain from
    /// it, and D3D12 has no separate instance object to own.
    pub(super) fn create_window_surface(
        &self,
        _hinstance: u64,
        hwnd: u64,
    ) -> RhiResult<crate::present::WindowSurface> {
        Ok(crate::present::WindowSurface::d3d12(
            super::super::present::WindowSurface::new(hwnd as isize),
        ))
    }

    /// Build the DXGI flip-model chain and register its back buffers.
    ///
    /// The back buffers are not created by this device, but they are resources
    /// it draws into and reads from, so each one is entered into the same
    /// handle table a created texture uses: the render layer adopts the images
    /// and builds framebuffers from the views by id, and a swapchain buffer
    /// outside the table would be a view nothing can resolve. Their home state
    /// is `PRESENT`, the state DXGI keeps them in between frames.
    pub(super) fn create_swapchain(
        &self,
        surface: &crate::present::WindowSurface,
        request: crate::present::SwapchainRequest,
        old: Option<&mut crate::present::Swapchain>,
    ) -> RhiResult<crate::present::Swapchain> {
        let Some(surface) = surface.as_d3d12() else {
            return Err(RhiError::NotSupported(
                "the surface was not created by the D3D12 backend".into(),
            ));
        };
        let hwnd = HWND(surface.hwnd() as *mut core::ffi::c_void);
        let width = request.width.max(1);
        let height = request.height.max(1);
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            // Two buffers: one presented while the other is drawn. Three would
            // add a frame of latency the renderer does not need yet.
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };
        // D8: the contract hands the old chain to the backend because DXGI,
        // like Vulkan, refuses a second chain for the same HWND. Release the
        // old back-buffer entries and resize in place rather than creating a
        // second chain beside the live one.
        let mut reused: Option<DxCom<IDXGISwapChain3>> = None;
        if let Some(old) = old {
            if let Some(old_chain) = old.as_d3d12_mut() {
                old_chain.release_present_images();
                self.wait_idle()?;
                unsafe {
                    old_chain.swapchain.0.ResizeBuffers(
                        desc.BufferCount,
                        width,
                        height,
                        desc.Format,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )
                }
                .map_err(|e| RhiError::BackendError(format!("ResizeBuffers: {e}")))?;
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
                        &self.queue.0,
                        hwnd,
                        &desc,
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
        let texture_desc = TextureDesc {
            width,
            height,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format,
            usage: TextureUsage::COLOR_ATTACHMENT,
            sample_count: SampleCount::X1,
            dimensions: TextureDimensions::D2,
            sharing_mode: crate::types::SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        };
        let mut images = Vec::with_capacity(desc.BufferCount as usize);
        let mut views = Vec::with_capacity(desc.BufferCount as usize);
        for index in 0..desc.BufferCount {
            let buffer: ID3D12Resource = unsafe { chain.0.GetBuffer(index) }
                .map_err(|e| RhiError::BackendError(format!("GetBuffer({index}): {e}")))?;
            let (image, view) = self.register_present_image(&buffer, texture_desc.clone())?;
            images.push(image);
            views.push(view);
        }

        Ok(crate::present::Swapchain::d3d12(
            super::super::present::Swapchain {
                swapchain: chain,
                format,
                extent: Extent2D::new(width, height),
                images,
                views,
                present_mode: request.present_mode,
                handles: self.handles.clone(),
                states: self.states.clone(),
            },
        ))
    }

    /// The presentation pass: the back buffer arrives in `PRESENT` and leaves
    /// in it, ready for `Present`.
    pub(super) fn presentation_render_pass_desc(
        &self,
        format: crate::types::Format,
    ) -> RhiResult<crate::command::pass::render::RenderPassDesc> {
        Ok(crate::command::pass::render::RenderPassDesc {
            attachments: vec![crate::command::pass::render::AttachmentDescription {
                format,
                samples: SampleCount::X1,
                load_op: crate::command::pass::render::LoadOp::Clear,
                store_op: crate::command::pass::render::StoreOp::Store,
                stencil_load_op: crate::command::pass::render::LoadOp::DontCare,
                stencil_store_op: crate::command::pass::render::StoreOp::DontCare,
                // The back buffer's real state between frames. Claiming
                // `Undefined` here would make the recorded transition name a
                // `StateBefore` DXGI never put the resource in, which the
                // debug layer reports.
                initial_layout: TextureLayout::PresentSrc,
                final_layout: TextureLayout::PresentSrc,
            }],
            subpasses: vec![crate::command::pass::render::SubpassDescription {
                pipeline_bind_point: crate::command::pass::render::PipelineBindPoint::Graphics,
                color_attachments: vec![crate::command::pass::render::AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![],
        })
    }

    /// The presentation pass with a depth attachment, in the state the
    /// geometry pass leaves its depth target in.
    pub(super) fn presentation_render_pass_desc_with_depth(
        &self,
        format: crate::types::Format,
        depth_format: crate::types::Format,
    ) -> RhiResult<crate::command::pass::render::RenderPassDesc> {
        let mut desc = self.presentation_render_pass_desc(format)?;
        desc.attachments
            .push(crate::command::pass::render::AttachmentDescription {
                format: depth_format,
                samples: SampleCount::X1,
                load_op: crate::command::pass::render::LoadOp::Clear,
                store_op: crate::command::pass::render::StoreOp::Store,
                stencil_load_op: crate::command::pass::render::LoadOp::DontCare,
                stencil_store_op: crate::command::pass::render::StoreOp::DontCare,
                initial_layout: TextureLayout::DepthStencilAttachmentOptimal,
                final_layout: TextureLayout::DepthStencilAttachmentOptimal,
            });
        desc.subpasses[0].depth_stencil_attachment =
            Some(crate::command::pass::render::AttachmentReference {
                attachment: 1,
                layout: TextureLayout::DepthStencilAttachmentOptimal,
            });
        Ok(desc)
    }
}
