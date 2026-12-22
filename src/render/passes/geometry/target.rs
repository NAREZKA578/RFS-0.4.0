//! Resolving the framebuffer the pass draws into for the current frame.

use std::collections::HashMap;

use crate::render::core::RenderContext;
use crate::render::graph::resource::GraphResource;
use crate::rhi::{Extent2D, Framebuffer, FramebufferAttachment, FramebufferDesc};

use super::state::GeometryPassState;
use super::GeometryPass;

impl GeometryPass {
    /// The framebuffer this pass should draw into this frame.
    ///
    /// A caller-pinned framebuffer wins: the caller said exactly where to draw,
    /// so there is nothing to resolve. Otherwise the pass draws into the image
    /// the renderer acquired, building a framebuffer for it on first use and
    /// again whenever the acquired index changes.
    ///
    /// The framebuffer is cached per image and reused while the acquired index
    /// does not change. A swapchain alternates between a small fixed set of
    /// images, so building one per frame would be pure cost; a resize is picked
    /// up because the extent it is built from is the presentation extent.
    ///
    /// `None` when there is no surface, or the recorded index is not a live
    /// image — the case where drawing is skipped rather than guessed at.
    pub(super) fn resolve_target(
        state: &mut GeometryPassState,
        context: &RenderContext,
        resources: &HashMap<String, GraphResource>,
    ) -> Option<Framebuffer> {
        if state.framebuffer_pinned {
            return state.framebuffer.clone();
        }

        // Offscreen graph-resource target path (env-gated composed path).
        if let Some(color_name) = state.offscreen_color_target.clone() {
            let Some(color_res) = resources.get(&color_name) else {
                eprintln!("[geometry] offscreen: resource {color_name:?} not found in graph map");
                return None;
            };
            let Some(color_view) = color_res.view.clone() else {
                eprintln!(
                    "[geometry] offscreen: resource {color_name:?} has no view (texture={}, w={}, h={}, usage={:?})",
                    color_res.texture.is_some(),
                    color_res.width,
                    color_res.height,
                    color_res.usage
                );
                return None;
            };
            let width = color_res.width;
            let height = color_res.height;
            if width == 0 || height == 0 {
                eprintln!(
                    "[geometry] offscreen: resource {color_name:?} has zero size {width}x{height}"
                );
                return None;
            }
            let depth_view = if let Some(depth_name) = state.offscreen_depth_target.as_ref() {
                let depth_res = resources.get(depth_name)?;
                if depth_res.width != width || depth_res.height != height {
                    return None;
                }
                depth_res.view.clone()?
            } else {
                // Fallback to pass-owned depth texture.
                let stale = state
                    .depth_texture
                    .as_ref()
                    .is_none_or(|t| t.width() != width || t.height() != height);
                if stale {
                    let mut batch: Vec<crate::rhi::core::device::Releasable<'_>> = Vec::new();
                    if let Some(old) = state.framebuffer.as_ref() {
                        batch.push(crate::rhi::core::device::Releasable::Framebuffer(old));
                    }
                    if let Some(old) = state.depth_view.as_ref() {
                        batch.push(crate::rhi::core::device::Releasable::TextureView(old));
                    }
                    if let Some(old) = state.depth_texture.as_ref() {
                        batch.push(crate::rhi::core::device::Releasable::Texture(old));
                    }
                    context.device().release_many(&batch);
                    state.framebuffer = None;
                    state.depth_view = None;
                    state.depth_texture = None;
                    state.offscreen_color_view = None;
                    state.offscreen_depth_view = None;
                    let depth = context
                        .device()
                        .create_texture(
                            width,
                            height,
                            1,
                            state.depth_format,
                            crate::rhi::TextureUsage::DEPTH_STENCIL_ATTACHMENT
                                | crate::rhi::TextureUsage::TRANSFER_SRC,
                            1,
                        )
                        .ok()?;
                    let depth_view = match context.device().create_texture_view(
                        &depth,
                        &crate::rhi::TextureViewDesc {
                            texture: depth.clone(),
                            format: None,
                            view_type: crate::rhi::TextureViewType::D2,
                            aspects: crate::rhi::TextureAspectFlags::DEPTH,
                            base_mip_level: 0,
                            mip_level_count: 1,
                            base_array_layer: 0,
                            array_layer_count: 1,
                        },
                    ) {
                        Ok(view) => view,
                        Err(e) => {
                            crate::error!("geometry", "offscreen depth view failed: {e}");
                            // The image was created for this view and has no
                            // user now: release it through the device instead
                            // of dropping it into the teardown list (class
                            // №289).
                            context.device().release_texture(&depth);
                            return None;
                        }
                    };
                    state.depth_texture = Some(depth);
                    state.depth_view = Some(depth_view);
                }
                state.depth_view.clone()?
            };

            let same = state.framebuffer_extent == Some(Extent2D { width, height })
                && state.offscreen_color_view.as_ref() == Some(&color_view)
                && state.offscreen_depth_view.as_ref() == Some(&depth_view);
            if same {
                if let Some(fb) = state.framebuffer.clone() {
                    return Some(fb);
                }
            }

            let _format = color_res.format;
            let rp = state.render_pass.clone();
            let mut attachments = vec![FramebufferAttachment {
                texture_view: color_view.clone(),
                layer: 0,
                mip_level: 0,
            }];
            if Self::render_pass_has_depth(&rp) {
                attachments.push(FramebufferAttachment {
                    texture_view: depth_view.clone(),
                    layer: 0,
                    mip_level: 0,
                });
            }
            let fb = match context.device().create_gpu_framebuffer(&FramebufferDesc {
                render_pass: rp,
                attachments,
                width,
                height,
                layers: 1,
            }) {
                Ok(fb) => fb,
                Err(e) => {
                    crate::error!("geometry", "offscreen framebuffer failed: {e}");
                    return None;
                }
            };
            // Release the old framebuffer if replacing (avoid leak on resize).
            // Unconditionally: the framebuffer is this pass's own object, and
            // the condition used to inspect the *cached* offscreen views
            // before they were updated, so a framebuffer built on the
            // swapchain path and then replaced by an offscreen one was
            // dropped into the backend's teardown list for the session.
            if let Some(old) = state.framebuffer.take() {
                context.device().release_framebuffer(&old);
            }
            state.framebuffer = Some(fb.clone());
            state.framebuffer_image = None;
            state.framebuffer_extent = Some(Extent2D { width, height });
            state.framebuffer_generation = None;
            state.offscreen_color_view = Some(color_view);
            state.offscreen_depth_view = Some(depth_view);
            return Some(fb);
        }

        // The extent is part of the cache key, not just the image index: see
        // `framebuffer_extent`. Without it, a resize that happens to reacquire
        // the same image number returns a framebuffer whose attachments are still
        // sized for the previous window.
        //
        // The generation is the other half, and unlike the extent it guards against
        // memory that no longer exists: see `framebuffer_generation`. Checked first
        // because it is the only part that can be wrong about *liveness* rather than
        // about sizing.
        let current_extent = context.presentation_extent;
        if state.framebuffer_generation == Some(context.swapchain_generation)
            && state.framebuffer_image == Some(context.swapchain_image_index)
            && state.framebuffer_extent == Some(current_extent)
        {
            return state.framebuffer.clone();
        }
        // Out of range until the renderer publishes presentation state, and
        // after a resize that rebuilt the chain mid-frame.
        let (image, view) = context.acquired_image()?;
        let format = context.presentation_format?;
        let width = context.presentation_extent.width;
        let height = context.presentation_extent.height;

        // The depth image is created on demand and rebuilt when the target size
        // changes, because a framebuffer's attachments must all be the same size
        // as the render area.
        if Self::render_pass_has_depth(&state.render_pass) {
            let stale = state
                .depth_texture
                .as_ref()
                .is_none_or(|t| t.width() != width || t.height() != height);
            if stale {
                // Bug №289: the old depth image is released *before* the new one
                // is created. Dropping the Rust `Texture` used to be enough
                // because the backend tracked nothing — but now every object goes
                // into a teardown list that is only walked at `vkDestroyDevice`,
                // so a depth image replaced on every resize would stay resident
                // in VRAM for the life of the process. A window dragged around for
                // an hour leaks one depth texture per resize step.
                //
                // Order matters more than it looks, and the first attempt at this
                // was wrong. The framebuffer currently cached references *both* the
                // old depth view and the old swapchain image view, so destroying
                // the depth first leaves that framebuffer holding a dead attachment.
                // Vulkan reports it at the next `vkCmdBeginRenderPass` as
                // `VUID-VkRenderPassBeginInfo-framebuffer-parameter` — an
                // invalid `VkImageView`, far from the call that caused it.
                //
                // So: framebuffer first (it references the views), then the depth
                // view (referenced by the framebuffer), then the depth image
                // (referenced by the view). That is the same dependency order the
                // device uses at teardown, applied early.
                // Bug №294: one device wait for the whole batch, not one per object.
                // Three objects are replaced at once, and three waits stall the GPU
                // three times for work that only needed finishing once — visible as
                // stutter on every resize step.
                //
                // Order is dependencies first, and it is not checked for us:
                // framebuffer references both views, the depth view references the
                // depth image. Backwards, the framebuffer is left holding a destroyed
                // attachment and the driver reports
                // `VUID-VkRenderPassBeginInfo-framebuffer-parameter` at the next
                // `beginRenderPass`, with nothing pointing back here.
                let mut batch: Vec<crate::rhi::core::device::Releasable<'_>> = Vec::new();
                if let Some(old) = state.framebuffer.as_ref() {
                    batch.push(crate::rhi::core::device::Releasable::Framebuffer(old));
                }
                if let Some(old) = state.depth_view.as_ref() {
                    batch.push(crate::rhi::core::device::Releasable::TextureView(old));
                }
                if let Some(old) = state.depth_texture.as_ref() {
                    batch.push(crate::rhi::core::device::Releasable::Texture(old));
                }
                context.device().release_many(&batch);

                state.framebuffer = None;
                state.depth_view = None;
                state.depth_texture = None;
                // The cached framebuffer is gone now, so it must not be reused even
                // though its recorded image and extent still match.
                state.framebuffer_image = None;
                state.framebuffer_extent = None;
                state.framebuffer_generation = None;
                let depth = match context.device().create_texture(
                    width,
                    height,
                    1,
                    state.depth_format,
                    // `TRANSFER_SRC` as well: the depth buffer is the one thing
                    // that says where the geometry actually is, and reading it
                    // back is the only way to check that — a depth test that
                    // never fires and a depth test that always fires produce
                    // the same picture. The shadow map's test needs it too.
                    crate::rhi::TextureUsage::DEPTH_STENCIL_ATTACHMENT
                        | crate::rhi::TextureUsage::TRANSFER_SRC,
                    1,
                ) {
                    Ok(texture) => texture,
                    Err(e) => {
                        crate::error!("geometry", "depth texture failed: {e}");
                        return None;
                    }
                };
                // Through the device, not `Texture::create_view`: the latter
                // builds a CPU-side handle with no GPU backing, and a framebuffer
                // attachment without backing is rejected — reported as
                // "framebuffer attachment has no GPU backing" from the frame
                // that tried to use it, with nothing at the point of the mistake.
                let depth_view = match context.device().create_texture_view(
                    &depth,
                    &crate::rhi::TextureViewDesc {
                        texture: depth.clone(),
                        format: None,
                        view_type: crate::rhi::TextureViewType::D2,
                        aspects: crate::rhi::TextureAspectFlags::DEPTH,
                        base_mip_level: 0,
                        mip_level_count: 1,
                        base_array_layer: 0,
                        array_layer_count: 1,
                    },
                ) {
                    Ok(view) => view,
                    Err(e) => {
                        crate::error!("geometry", "depth view failed: {e}");
                        return None;
                    }
                };
                state.depth_texture = Some(depth);
                state.depth_view = Some(depth_view);
            }
        }

        let framebuffer = if Self::render_pass_has_depth(&state.render_pass) {
            let depth_view = state.depth_view.clone()?;
            context.device().swapchain_image_framebuffer_with_depth(
                &state.render_pass,
                image,
                view,
                depth_view,
                format,
                width,
                height,
            )
        } else {
            context.device().swapchain_image_framebuffer(
                &state.render_pass,
                image,
                view,
                format,
                width,
                height,
            )
        };

        match framebuffer {
            Ok(framebuffer) => {
                // Same reason as the depth image above: a framebuffer replaced
                // because the acquired image or the extent changed used to stay in
                // the teardown list forever. Vulkan forbids destroying a framebuffer
                // whose attachments are still in flight, so this waits for the device
                // to go idle first — correct here precisely because the replacement
                // happens a handful of times per second at most, not per frame.
                //
                // Usually `None` already: the depth branch above takes it when the
                // size changed. This covers the case where the depth did not change
                // but the swapchain was rebuilt at the same extent.
                if let Some(old) = state.framebuffer.take() {
                    context.device().release_framebuffer(&old);
                }
                state.framebuffer = Some(framebuffer.clone());
                state.framebuffer_image = Some(context.swapchain_image_index);
                state.framebuffer_extent = Some(current_extent);
                state.framebuffer_generation = Some(context.swapchain_generation);
                Some(framebuffer)
            }
            Err(e) => {
                crate::error!(
                    "geometry",
                    "framebuffer for image {} failed: {e}",
                    context.swapchain_image_index
                );
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    use super::*;
    use crate::rhi::backend::common::BackendResource;
    use crate::rhi::{
        Format, GraphicsApi, PhysicalDevice, PhysicalDeviceType, Queue, QueueFlags, Texture,
        TextureDesc, TextureUsage,
    };

    #[derive(Default)]
    struct Releases {
        framebuffers: AtomicUsize,
    }

    /// A device with no GPU that hands out CPU-side objects and records
    /// framebuffer releases, so a dropped handle shows up as a missing count.
    struct CountingBackend {
        releases: Arc<Releases>,
    }

    impl BackendResource for CountingBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }

        fn create_framebuffer(
            &self,
            desc: &crate::rhi::FramebufferDesc,
        ) -> crate::rhi::RhiResult<crate::rhi::Framebuffer> {
            Ok(crate::rhi::Framebuffer::new(desc.clone()))
        }

        fn release_framebuffer(&self, _framebuffer: &crate::rhi::Framebuffer) {
            self.releases.framebuffers.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn counting_device() -> (Arc<crate::rhi::Device>, Arc<Releases>) {
        let releases = Arc::new(Releases::default());
        let device = Arc::new(crate::rhi::Device::from_parts(
            PhysicalDevice {
                name: "geometry target test".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: PhysicalDeviceType::Cpu,
                features: Default::default(),
                limits: Default::default(),
                memory_properties: Default::default(),
                queue_families: Vec::new(),
            },
            vec![Queue {
                family_index: 0,
                index: 0,
                flags: QueueFlags::GRAPHICS,
            }],
            Box::new(CountingBackend {
                releases: releases.clone(),
            }),
        ));
        (device, releases)
    }

    fn colour_resource(name: &str) -> GraphResource {
        let texture = Texture::new(TextureDesc {
            width: 64,
            height: 64,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED,
            ..Default::default()
        });
        let view = texture.create_default_view();
        let mut resource = GraphResource::new_texture(
            name.to_string(),
            64,
            64,
            Format::RGBA8_UNORM,
            crate::render::graph::types::ResourceUsage::ColorAttachment,
        );
        resource.texture = Some(texture);
        resource.view = Some(view);
        resource
    }

    fn depth_resource(name: &str) -> GraphResource {
        let texture = Texture::new(TextureDesc {
            width: 64,
            height: 64,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::D32_SFLOAT,
            usage: TextureUsage::DEPTH_STENCIL_ATTACHMENT,
            ..Default::default()
        });
        let view = texture.create_default_view();
        let mut resource = GraphResource::new_texture(
            name.to_string(),
            64,
            64,
            Format::D32_SFLOAT,
            crate::render::graph::types::ResourceUsage::DEPTH_STENCIL,
        );
        resource.texture = Some(texture);
        resource.view = Some(view);
        resource
    }

    fn empty_state() -> GeometryPassState {
        GeometryPassState::with_resources(
            crate::rhi::GraphicsPipeline::new(Default::default()),
            crate::rhi::DescriptorSetLayout::new(Default::default()),
            Vec::new(),
            Vec::new(),
            crate::rhi::RenderPass::new(Default::default()),
            Vec::new(),
        )
    }

    /// A framebuffer cached by an earlier target path must be released when
    /// the offscreen target replaces it. The old condition inspected the
    /// *cached* offscreen views before they were updated, so a framebuffer
    /// from the swapchain path (both `None`) was merely dropped and stayed in
    /// the backend's teardown list for the session.
    #[test]
    fn an_offscreen_target_releases_a_framebuffer_from_another_path() {
        let (device, releases) = counting_device();
        let context = RenderContext::headless(device.clone());
        let mut state = empty_state();
        state.offscreen_color_target = Some("color".to_string());
        state.offscreen_depth_target = Some("depth".to_string());
        // What an earlier swapchain frame left behind.
        state.framebuffer = Some(crate::rhi::Framebuffer::new(Default::default()));

        let mut resources = HashMap::new();
        resources.insert("color".to_string(), colour_resource("color"));
        resources.insert("depth".to_string(), depth_resource("depth"));

        let framebuffer = GeometryPass::resolve_target(&mut state, &context, &resources)
            .expect("the offscreen target must resolve");
        assert_eq!(framebuffer.desc().width, 64);
        assert_eq!(
            releases.framebuffers.load(Ordering::SeqCst),
            1,
            "the replaced framebuffer was dropped instead of released"
        );
    }
}
