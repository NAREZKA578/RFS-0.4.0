//! Main Renderer
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::sync::Arc;
use std::time::Instant;

use super::{GraphicsSettings, RenderApi, RenderContext, RendererConfig, RendererSettings};
use crate::render::graph::RenderGraph;
use crate::render::scene::Scene;
use crate::rhi::core::{DeviceDesc, Queue};
use crate::rhi::error::{RhiError, RhiResult};
use crate::rhi::swapchain::{SwapChain, SwapChainDesc};
use crate::rhi::types::{Extent2D, Features, Format};
use crate::rhi::{backend::create_backend, Device, GraphicsApi, RhiConfig};

/// Main renderer that orchestrates all rendering operations
pub struct Renderer {
    /// RHI Device
    device: Arc<Device>,
    /// Graphics queue
    _graphics_queue: Queue,
    /// Present queue
    _present_queue: Queue,
    /// Render graph
    render_graph: RenderGraph,
    /// Render context
    context: RenderContext,
    /// Settings
    settings: RendererSettings,
    /// Configuration
    config: RendererConfig,
    /// Last frame time
    last_frame_time: Instant,
    /// Is running
    running: bool,
    /// A frame whose swapchain image was already acquired by
    /// [`begin_frame`](Self::begin_frame), still to be recorded and presented
    /// by [`render_frame`](Self::render_frame).
    frame_begun: bool,
    /// The swapchain image index acquired for that frame, carried from the
    /// first half to the present in the second.
    frame_image_index: u32,
    /// What the last frame cost and drew.
    ///
    /// Kept on the renderer rather than in the graph because it is a fact about
    /// the frame as a whole, and the graph is rebuilt while the renderer is not.
    stats: super::RenderStats,
    /// The most recent execution summary, counters included.
    ///
    /// Always current, so a caller can ask what the last frame did. It is not
    /// the change-detection key: the counters in it advance every frame even
    /// when nothing about the graph changed.
    last_execution_summary: String,
    /// Which passes exist and which of them are idle or unreached.
    ///
    /// This, not the counter-laden summary, is what "the graph changed" means.
    /// Comparing summaries made every frame count as a change whenever a pass
    /// did nothing, so an idle overlay pass turned into one warning per frame.
    last_execution_health: (Vec<String>, Vec<String>, Vec<(String, String)>),
    /// The real window presentation, when the renderer was given one.
    ///
    /// `None` means the renderer runs headless: the graph still records and
    /// submits (§209), but there is no surface to acquire from or present to,
    /// so `render_frame` reports that instead of pretending. Previously the
    /// renderer always held a CPU-only `SwapChain` stub whose `present` merely
    /// remembered an index, which made a headless run indistinguishable from a
    /// successful present.
    ///
    /// The surface is kept alive here because it owns the loader that destroys
    /// the `VkSurfaceKHR`, and it must outlive the swapchain.
    presentation: Option<Presentation>,

    /// Optional debug dump requests (env-gated from main). Taken as one-shot per frame match.
    dump_scene_color_path: Option<std::path::PathBuf>,
    dump_presented_path: Option<std::path::PathBuf>,
    dump_frame: Option<u32>,
    /// Monotonic frame counter for debug dump matching.
    render_frame_index: u32,
}

/// A surface and the swapchain presenting to it.
///
/// Bug №295: the field order below is load-bearing, and it was previously the other
/// way round. Rust drops struct fields in declaration order, so declaring the
/// surface first destroyed it *before* the swapchain built from it — which is
/// `VUID-vkDestroySurfaceKHR-surface-01266` on every exit. The struct comment used
/// to claim the opposite of what the code did ("ordered so the surface outlives the
/// chain" with the surface declared first), which is how the mistake survived review.
///
/// So: swapchain first, surface second, because the chain must die first. Reordering
/// these two fields reintroduces the bug, and the comment is here so that the next
/// reader takes the order as intentional rather than accidental.
struct Presentation {
    /// Destroyed first, so the surface below is still alive when it happens. That
    /// ordering is required, not stylistic — see the note above.
    swapchain: crate::rhi::present::Swapchain,
    /// Kept, not prefixed with `_`, because `resize` needs the same surface to
    /// rebuild the chain on. A surface is tied to the window handle and outlives
    /// any particular swapchain, so one surface is built once per window and
    /// every rebuild reuses it.
    surface: crate::rhi::present::WindowSurface,
}

/// Pick the adapter the renderer should run on.
///
/// Enumeration order is whatever the driver happens to return, so taking the
/// first device can land the game on the integrated GPU of a hybrid laptop
/// even when a discrete card is present. Rank by device type first (discrete
/// over integrated over virtual over CPU) and use the largest device-local
/// heap as the tie-breaker. `preferred` is a case-insensitive substring of the
/// adapter name, usually from `RFS_GPU`; when it matches, it wins outright so a
/// machine with two discrete cards can choose between them.
fn select_physical_device(
    mut devices: Vec<crate::rhi::core::PhysicalDevice>,
    preferred: Option<&str>,
) -> RhiResult<crate::rhi::core::PhysicalDevice> {
    if devices.is_empty() {
        return Err(RhiError::NoPhysicalDevices);
    }

    for device in &devices {
        println!(
            "[render] GPU candidate: {} ({:?}, vendor {:04x}, device {:04x})",
            device.name, device.device_type, device.vendor_id, device.device_id
        );
    }

    if let Some(needle) = preferred.map(str::trim).filter(|name| !name.is_empty()) {
        let needle = needle.to_lowercase();
        if let Some(index) = devices
            .iter()
            .position(|device| device.name.to_lowercase().contains(&needle))
        {
            let selected = devices.swap_remove(index);
            println!(
                "[render] GPU selected by RFS_GPU preference: {}",
                selected.name
            );
            return Ok(selected);
        }
        println!("[render] preferred GPU '{needle}' not found; falling back to the device ranking");
    }

    let rank = |device_type: crate::rhi::core::PhysicalDeviceType| match device_type {
        crate::rhi::core::PhysicalDeviceType::Discrete => 3,
        crate::rhi::core::PhysicalDeviceType::Integrated => 2,
        crate::rhi::core::PhysicalDeviceType::Virtual => 1,
        crate::rhi::core::PhysicalDeviceType::Cpu => 0,
    };
    let device_local_bytes = |device: &crate::rhi::core::PhysicalDevice| {
        device
            .memory_properties
            .memory_heaps
            .iter()
            .filter(|heap| {
                heap.flags
                    .contains(crate::rhi::types::MemoryHeapFlags::DEVICE_LOCAL)
            })
            .map(|heap| heap.size)
            .max()
            .unwrap_or(0)
    };

    let selected = devices
        .into_iter()
        .max_by_key(|device| (rank(device.device_type), device_local_bytes(device)))
        .ok_or(RhiError::NoPhysicalDevices)?;
    println!("[render] GPU selected: {}", selected.name);
    Ok(selected)
}

impl Renderer {
    /// Create a new renderer
    pub fn new(_window: *mut std::ffi::c_void, config: RhiConfig) -> RhiResult<Self> {
        // Create RHI device
        let backend = create_backend(&config)?;
        let physical_device = select_physical_device(
            backend.enumerate_physical_devices()?,
            config.preferred_gpu.as_deref(),
        )?;
        // The particle pass's shader reads its system's storage buffer in the
        // VERTEX stage (one quad per particle, picked by
        // `@builtin(instance_index)`). Vulkan gates vertex-stage storage reads
        // behind `vertexPipelineStoresAndAtomics`, which the backend maps onto
        // exactly this flag (`features.storage_buffer`). Without the flag the
        // particle draw is undefined behaviour: the driver survives the
        // submissions that happen never to read and loses the device at the
        // first one that does — bisected against an RTX 2070 Super, see the
        // composite pixel test for the matrix. The D3D backends do not read
        // device features at creation time at all, so asking for the feature
        // costs nothing there.
        let device = Arc::new(backend.create_device(
            &physical_device,
            &DeviceDesc {
                features: Features {
                    storage_buffer: true,
                    ..Features::default()
                },
                ..Default::default()
            },
        )?);

        let graphics_queue = device.graphics_queue().cloned().unwrap_or(Queue {
            family_index: 0,
            index: 0,
            flags: crate::rhi::types::QueueFlags::GRAPHICS,
        });
        let present_queue = graphics_queue.clone();

        // Create swapchain
        let swapchain = SwapChain::new(SwapChainDesc::default());

        // Detect hardware capabilities
        let renderer_config = Self::detect_config(&device, config.api);

        // Apply settings based on hardware
        let mut settings = GraphicsSettings::default();
        if !renderer_config.supports_ray_tracing {
            settings.advanced.ray_tracing = false;
        }

        // Create render context
        let context = RenderContext::new(
            device.clone(),
            graphics_queue.clone(),
            present_queue.clone(),
            swapchain,
            renderer_config.clone(),
            settings,
        );

        Ok(Self {
            device,
            _graphics_queue: graphics_queue,
            _present_queue: present_queue,
            render_graph: RenderGraph::new(),
            context,
            settings: RendererSettings::default(),
            config: renderer_config,
            last_frame_time: Instant::now(),
            running: true,
            frame_begun: false,
            frame_image_index: 0,
            stats: super::RenderStats::new(),
            last_execution_summary: String::new(),
            last_execution_health: (Vec::new(), Vec::new(), Vec::new()),
            presentation: None,
            dump_scene_color_path: None,
            dump_presented_path: None,
            dump_frame: None,
            render_frame_index: 0,
        })
    }

    /// Give the renderer a real window to present to.
    ///
    /// Separate from `new` rather than a new argument because `new` is already
    /// used headless — by tests and by anything that renders to an offscreen
    /// target — and a window is not always available. `hinstance` and `hwnd` are
    /// the raw Win32 handles from `raw-window-handle`; there is no point taking
    /// a `*mut c_void` that has already been thrown away.
    ///
    /// Any existing presentation is replaced, which is also how a resize is
    /// handled: the old chain is handed to Vulkan as `oldSwapchain` so the
    /// window is never momentarily without one.
    pub fn attach_presentation(
        &mut self,
        hinstance: u64,
        hwnd: u64,
        width: u32,
        height: u32,
    ) -> RhiResult<()> {
        let surface = self.device.create_window_surface(hinstance, hwnd)?;
        let request = crate::rhi::present::SwapchainRequest {
            width: width.max(1),
            height: height.max(1),
            present_mode: crate::rhi::present::PresentMode::Fifo,
        };
        // Taken by value, not borrowed: the handover needs `&mut` to mark the old
        // chain as handed over, and `self` is borrowed immutably below.
        let mut old = self.presentation.take();
        let had_old = old.is_some();
        // Bug №1066: a re-attach replaces a live chain, and the typed views
        // over its images keep the back buffers referenced (D3D12: one COM
        // reference per view), which DXGI refuses to resize. Retire them
        // before the handover; the refresh below publishes new ones.
        self.release_presentation_views();
        let swapchain = match old.as_mut() {
            Some(existing) => {
                self.device
                    .create_swapchain(&surface, request, Some(&mut existing.swapchain))?
            }
            None => self.device.create_swapchain(&surface, request, None)?,
        };
        self.presentation = Some(Presentation { surface, swapchain });
        // A replaced chain has new images and views: the generation is what
        // every cached framebuffer keys on, so it must move even when the
        // extent is unchanged, and the graph must be told the new extent.
        if had_old {
            self.advance_swapchain_generation();
        }
        self.render_graph
            .resize(width.max(1), height.max(1), Some(&self.device));
        // `old` drops here. Its swapchain handle was consumed by Vulkan during
        // the handover, so `Drop` leaves it alone; its surface goes with it.
        //
        // Bug #645: the presentation state was not published here, and this is
        // the only path that creates the first chain. `refresh_presentation_state`
        // is the sole producer of `context.presentation_texture_views`, and it
        // was called from `resize` and `rebuild_presentation` — so on a fresh
        // window the vector was empty until the user dragged the window, and
        // `UIPass::execute` returned before drawing anything:
        //
        //     let Some(view) = context.presentation_texture_views.get(..) else { return; };
        //
        // The example written to answer "does a UI pixel reach the screen" could
        // not answer it, because the path it checked was cut short before it
        // got there.
        self.refresh_presentation_state();
        Ok(())
    }

    /// Whether this renderer has a real surface to present to.
    pub fn has_presentation(&self) -> bool {
        self.presentation.is_some()
    }

    /// Draw and present one loading frame, before the graph exists.
    ///
    /// The window exists from the start, but nothing reaches it until the
    /// event loop runs; on a multi-second start that is a blank window that
    /// looks exactly like a hang. This clears the acquired image to a colour
    /// that brightens with `progress` and presents it, so startup shows
    /// movement while the real work happens. The caller puts the phase name
    /// in the window title.
    ///
    /// Deliberately minimal: no graph, no UI, no depth. It must work with the
    /// least possible state, because it runs exactly while that state is
    /// being built.
    pub fn present_loading(&mut self, progress: f32) -> RhiResult<()> {
        let Some(presentation) = self.presentation.as_mut() else {
            return Ok(());
        };
        let Some(format) = presentation.swapchain.rhi_format() else {
            return Ok(());
        };
        let extent = presentation.swapchain.extent();
        let (width, height) = (extent.width.max(1), extent.height.max(1));
        // The blocking acquire is the documented offscreen form and is fine
        // here: a splash frame owns the whole thread and presents at once.
        let acquired = presentation
            .swapchain
            .acquire(u64::MAX, crate::rhi::ash::vk::Semaphore::null())?;
        let Some(image) = presentation
            .swapchain
            .images()
            .get(acquired.image_index as usize)
            .copied()
        else {
            return Ok(());
        };
        let render_pass = self.device.presentation_render_pass(format)?;
        let (_texture, view) = crate::rhi::Texture::adopt_backend_image(
            width,
            height,
            format,
            crate::rhi::TextureDimensions::D2,
            image,
            acquired.image_view,
        );
        let framebuffer = self
            .device
            .create_gpu_framebuffer(&crate::rhi::FramebufferDesc {
                render_pass: render_pass.clone(),
                attachments: vec![crate::rhi::FramebufferAttachment {
                    texture_view: view,
                    layer: 0,
                    mip_level: 0,
                }],
                width,
                height,
                layers: 1,
            })?;

        let level = progress.clamp(0.0, 1.0);
        // A dark blue that warms towards the project's accent as the work
        // completes: one clear per frame, readable progress without a UI.
        let clear = crate::rhi::ClearValue::color(
            0.02 + 0.14 * level,
            0.04 + 0.22 * level,
            0.07 + 0.12 * level,
            1.0,
        );
        // The command owns clones; the originals stay here so the native
        // objects can be released once the GPU is done with them.
        let commands = [
            crate::rhi::Command::BeginRenderPass(
                crate::rhi::command::pass::render::RenderPassBeginInfo {
                    render_pass: render_pass.clone(),
                    framebuffer: framebuffer.clone(),
                    render_area: crate::rhi::Rect2D {
                        offset: crate::rhi::Offset2D { x: 0, y: 0 },
                        extent: crate::rhi::Extent2D { width, height },
                    },
                    clear_values: vec![clear],
                },
            ),
            crate::rhi::Command::EndRenderPass,
        ];
        self.device.submit_recorded(&commands)?;
        // The splash has no semaphore choreography; finishing the work before
        // presenting is the whole synchronisation it needs.
        self.device.wait_idle()?;
        // Both objects were created for this one frame and nothing else owns
        // them: the framebuffer and the pass are native handles, and dropping
        // the Rust wrappers does not destroy them. Releasing them after the
        // GPU is idle keeps each splash frame from leaking a pair.
        self.device.release_framebuffer(&framebuffer);
        self.device.release_render_pass(&render_pass);
        presentation
            .swapchain
            .present(acquired.image_index, crate::rhi::ash::vk::Semaphore::null())
    }

    /// The format the presentation surface actually settled on.
    ///
    /// `None` without a surface. A pipeline must be built for this format and
    /// not for whatever the RHI would have preferred, so anything registering
    /// a pass has to read it from here after `attach_presentation`.
    pub fn presentation_format(&self) -> Option<Format> {
        self.presentation
            .as_ref()
            .and_then(|p| p.swapchain.rhi_format())
    }

    /// The size of the presentation images, which follows the window.
    pub fn presentation_extent(&self) -> Extent2D {
        self.presentation
            .as_ref()
            .map(|p| p.swapchain.extent())
            .unwrap_or(self.context.resolution)
    }

    /// The render graph, for registering passes.
    ///
    /// Pass registration is application-owned: `RenderGraph::initialize`
    /// initializes resources and already-added pass nodes, but does not add
    /// passes. The application registers passes via this accessor before
    /// `Renderer::initialize()`/first frame (see `src/main.rs`).
    pub fn render_graph_mut(&mut self) -> &mut RenderGraph {
        &mut self.render_graph
    }

    /// Detect hardware configuration
    fn detect_config(device: &Device, requested_api: GraphicsApi) -> RendererConfig {
        let mut config = RendererConfig::default();
        config.backend = match requested_api {
            GraphicsApi::Vulkan => RenderApi::Vulkan,
            GraphicsApi::Direct3D12 => RenderApi::Direct3D12,
            GraphicsApi::Direct3D11 => RenderApi::Direct3D11,
        };
        let physical_device = device.physical_device();
        config.device_name = physical_device.name.clone();
        config.vendor = format!(
            "{}:{}",
            physical_device.vendor_id, physical_device.device_id
        );
        config.memory = physical_device
            .memory_properties
            .memory_heaps
            .first()
            .map_or(0, |h| h.size);

        // Check feature support
        let features = &physical_device.features;
        config.supports_ray_tracing = features.ray_tracing;
        config.supports_mesh_shading = features.mesh_shader;
        config.supports_bindless = features.descriptor_indexing;

        // Get limits
        let limits = &physical_device.limits;
        config.max_texture_size = limits.max_texture_size;
        config.max_compute_work_group_size = limits.max_compute_work_group_size;

        config
    }

    /// Initialize the renderer with a scene.
    ///
    /// This initializes the render graph's resources and any passes that were
    /// already registered on it. It does **not** register passes: pass
    /// registration is application-owned and must happen before initialization
    /// (for example via [`Self::render_graph_mut`]). Initializing a graph with
    /// no registered passes leaves it valid but empty; see bug #139/#103.
    pub fn initialize(&mut self, scene: &mut Scene) {
        // Initialize graph resources and already-registered passes.
        self.render_graph
            .initialize(&self.device, &self.context, scene);
    }

    /// Begin a frame up to the point where its swapchain image is acquired.
    ///
    /// Split from [`render_frame`](Self::render_frame) because the CPU writes
    /// per-frame data into host-visible buffers (model matrices, uniforms,
    /// particles) before the graph records, and those writes must not land
    /// while an earlier submission is still reading the same memory. `acquire`
    /// is where the RHI waits for the frame slot's fence (Баг №282), so a
    /// caller that uploads calls this first and `render_frame` after.
    ///
    /// Returns false when the frame cannot start (acquire failed, or the chain
    /// was rebuilt); the caller then skips this frame. `render_frame` alone
    /// still works: it begins the frame itself.
    pub fn begin_frame(&mut self, scene: &mut Scene) -> bool {
        if !self.running {
            return false;
        }
        if self.frame_begun {
            return true;
        }
        // Wait for every in-flight submission, not only the slot the acquire
        // will reuse.
        //
        // The uploads that follow this call write host-visible buffers shared
        // by every frame (uniforms, matrices, particles). With
        // FRAMES_IN_FLIGHT = 2 the previous frame sits in the other slot and
        // may still be reading them; the acquire's fence wait only covers this
        // slot. The RHI exposes no per-slot fence wait to the render layer, so
        // `wait_idle` is the only backend-neutral guarantee. It costs the
        // second frame in flight until those buffers become per-frame rings;
        // landing a write in memory a pending submission is reading is the
        // worse trade.
        if let Err(e) = self.device.wait_idle() {
            crate::error!("renderer", "waiting for in-flight frames failed: {e}");
            return false;
        }
        if !self.begin_frame_inner(scene) {
            return false;
        }
        self.frame_begun = true;
        true
    }

    /// Drop a frame started by [`begin_frame`](Self::begin_frame) without
    /// recording it.
    ///
    /// The acquire already signalled the slot's semaphore **and took an
    /// image**. Draining the semaphore alone makes the next acquire legal but
    /// leaks the image: Vulkan returns an acquired image only through
    /// `vkQueuePresentKHR` (or swapchain destruction), so after enough
    /// cancellations `acquire(u64::MAX)` has nothing left to hand out and
    /// hangs. The image is therefore presented back with null semaphores —
    /// nothing rendered, so there is nothing to wait on. The D3D backends
    /// ignore the semaphore and present their backbuffer; their cancel is
    /// otherwise a no-op.
    ///
    /// A cancelled frame is not a rendered one: the stats and context counters
    /// advanced by `begin_frame` are restored.
    pub fn cancel_frame(&mut self) {
        if !self.frame_begun {
            return;
        }
        self.frame_begun = false;
        // Drain the acquire semaphore first: a binary semaphore is consumed
        // by a submission wait, and the image cannot be presented while its
        // acquire signal is still pending.
        self.device.cancel_presentation_frame();
        if let Some(presentation) = self.presentation.as_ref() {
            let null = crate::rhi::ash::vk::Semaphore::null();
            if let Err(e) = presentation.swapchain.present(self.frame_image_index, null) {
                // An out-of-date chain is rebuilt by the next acquire, and
                // the image dies with the old chain. Anything else is real.
                if !matches!(e, RhiError::SwapchainOutOfDate) {
                    crate::error!(
                        "renderer",
                        "returning the cancelled frame's image failed: {e}"
                    );
                }
            }
        }
        self.stats.abort_frame();
        self.context.abort_frame();
    }

    /// The first half of a frame: clock, scene update, acquire, present arm.
    ///
    /// Returns false when the frame cannot start. On success the caller owns
    /// the frame: it must either call [`render_frame`](Self::render_frame) or
    /// [`cancel_frame`](Self::cancel_frame).
    fn begin_frame_inner(&mut self, scene: &mut Scene) -> bool {
        self.render_frame_index = self.render_frame_index.saturating_add(1);
        self.stats.begin_frame();

        // Calculate delta time
        let now = Instant::now();
        let delta_time = now.duration_since(self.last_frame_time);
        self.last_frame_time = now;

        // Begin frame
        self.context.begin_frame(delta_time);
        // Sync camera position from the active scene camera so LOD,
        // transparent sorting and distance culling measure from the camera.
        self.context.set_camera_position(scene.camera_position());

        // Initialize the graph if nobody has.
        //
        // A graph that was never initialized has no resources and no
        // initialized passes, so every pass in it records nothing and the
        // frame is submitted empty. That failure is invisible from outside:
        // the instrument that knows is an info line, and the default threshold
        // prints warnings and not info. So the first frame initializes the
        // graph by itself, and a caller who added passes and rendered gets
        // them on the screen without having to know about a separate step.
        if !self.render_graph.is_initialized() {
            self.render_graph
                .initialize(&self.device, &self.context, scene);
        }

        // Update scene
        scene.update(delta_time, &self.context);

        // Acquire the image to draw into, before anything records.
        //
        // Previously the graph ran first and presentation second, so a pass
        // that targets the swapchain had no acquired image to bind: it would
        // have had to guess image 0, and the guessed image is not the one being
        // presented. Acquire is a prerequisite of recording, not something that
        // happens after it.
        //
        // This is also the only point where the image being presented to
        // becomes known, so it is where the per-image presentation state is
        // published for the passes.
        let acquired_index = match self.presentation.as_mut() {
            Some(presentation) => {
                // Bug №282: the acquire hands the presentation engine's semaphore
                // to the frame's submit instead of blocking this thread on a
                // fence. The CPU now gets ahead of the GPU by up to
                // `FRAMES_IN_FLIGHT` frames, which is the entire point of the ring.
                //
                // This call also waits for the slot's fence before acquiring,
                // which is the ordering guarantee `begin_frame` exists to give
                // the uploads: by the time it returns, the submission that last
                // used this slot has finished.
                let image_acquired = self
                    .device
                    .backend_resource()
                    .map(|backend| backend.image_acquired_semaphore())
                    .unwrap_or_else(crate::rhi::ash::vk::Semaphore::null);
                let acquired = match presentation.swapchain.acquire(u64::MAX, image_acquired) {
                    Ok(acquired) => acquired,
                    // Out of date means the chain no longer matches the surface,
                    // which happens on every resize and on entering fullscreen.
                    // It used to be a silent `return`, so the frame was skipped
                    // before anything was recorded and nothing was logged — the
                    // window silently stopped updating, and repeated resizes
                    // left it that way permanently because nothing rebuilt the
                    // chain.
                    //
                    // Rebuild now and let this frame go; the next one acquires
                    // from the new chain. Logging matters: without it, a failed
                    // rebuild and a stale acquire look identical from outside.
                    Err(RhiError::SwapchainOutOfDate) => {
                        self.rebuild_presentation("acquire_out_of_date");
                        return false;
                    }
                    Err(e) => {
                        crate::error!("renderer", "swapchain acquire failed: {e}");
                        return false;
                    }
                };
                let swapchain = &presentation.swapchain;
                self.context.set_presentation(
                    swapchain.rhi_format(),
                    swapchain.extent(),
                    swapchain.images(),
                    swapchain.image_views(),
                );
                acquired.image_index
            }
            None => {
                // Headless. Say so once per frame rather than silently.
                self.context.set_presentation(
                    None,
                    self.context.resolution,
                    Vec::new(),
                    Vec::new(),
                );
                0
            }
        };

        // Bug №186: record the acquired index so the passes that target the
        // swapchain render into the image about to be presented, instead of
        // always reaching for image 0.
        self.context.swapchain_image_index = acquired_index;
        // Kept for the present half, which may run in a later call.
        self.frame_image_index = acquired_index;
        // The present waits on the semaphore of the *image* being presented, so
        // the submit has to know which image it renders into. The frame slot and
        // the image are unrelated — a slot comes round again after
        // `FRAMES_IN_FLIGHT` frames, and the present of that image may still be
        // pending — and sharing one semaphore between them is
        // VUID-vkQueueSubmit-pSignalSemaphores-00067.
        self.device.set_present_image(acquired_index);

        // Bug №282: armed so the submit inside `execute` signals the semaphore that
        // `present` waits on. The submit has no other way to know that this
        // particular submission is the one being presented.
        // Bug №282: a single present semaphore is NOT sufficient and was measured not to
        // be. The submit waits on a fence, but `queue_present` only *queues* its
        // wait on the semaphore — the semaphore is consumed later, asynchronously.
        // Re-signalling it on the next frame therefore trips
        // VUID-vkQueueSubmit-pSignalSemaphores-00067 ("may still be in use by
        // VkSwapchainKHR") every frame. With the signal disabled the index stayed
        // at 0 instead of cycling, which is the same defect as before, so this is
        // a reverted experiment rather than a partial fix. The real answer is a
        // ring of frames in flight with one semaphore per slot.
        //
        // Bug №282, closing: `arm_presentation_signal` was never called from
        // anywhere in the tree. The flag existed, the submit honoured it, and the
        // renderer passed a null semaphore to `present` while explaining in a
        // comment that nothing was signalled — which is exactly what was
        // happening. The comment described the defect instead of causing its
        // removal.
        //
        // Arming here, not inside `execute`, because only the renderer knows
        // whether this frame is bound for the swapchain. An offscreen frame must
        // not signal a semaphore nothing waits on, or it stays signalled forever
        // and the next present consumes it without waiting.
        //
        // It lives in the first half so `cancel_frame` can drain exactly the
        // acquire it armed.
        if self.presentation.is_some() {
            if let Some(backend) = self.device.backend_resource() {
                backend.arm_presentation_signal();
            }
        }
        true
    }

    /// Render a frame
    pub fn render_frame(&mut self, scene: &mut Scene) {
        if !self.running {
            return;
        }
        // A caller may have begun the frame already (to upload after the
        // acquire); otherwise this call begins it. Either way the frame is
        // recorded and presented exactly once.
        if !self.frame_begun && !self.begin_frame_inner(scene) {
            return;
        }
        self.frame_begun = false;

        // Execute render graph
        //
        // Recorded after acquire, so a pass targeting the swapchain can bind
        // the image that is about to be presented (§209, §186).
        self.render_graph
            .execute(&self.device, &mut self.context, scene);

        // Picked up rather than read: the graph counted these while it recorded,
        // and the number describes the frame that was just submitted.
        let draws = self.render_graph.take_last_frame_draws();
        self.stats
            .add_draws(draws.draws, draws.triangles, draws.vertices);

        // A change in "which passes ran" is worth one line; the same summary every
        // frame is not. A pass that never runs is raised to a warning because the
        // default threshold prints warnings and not info — the finding must be
        // visible without anyone remembering to raise it (§313). The draw counts
        // ride along on purpose: `RenderStats` used to be written and read by
        // nothing, and a counter with no reader is not a diagnostic. One line per
        // change keeps the log quiet.
        //
        // Bug №653: a pass that was *called* and did nothing is the finding
        // this instrument was built for, and it is not the same as a pass that
        // was never reached. Five of the seven passes were in exactly that
        // state: dispatched every frame, contributing nothing, and the old
        // counter called that "running". So the two lists are separated, and
        // the reasons are printed — "no framebuffer" and "no pipeline" are two
        // different bugs, and a list of names cannot tell them apart.
        let summary = self.render_graph.execution_summary();
        let never = self.render_graph.never_executed();
        let idle = self.render_graph.passes_without_work();
        // Bug: the summary embeds per-frame dispatch counts (`uix120`), so it
        // differs every frame even when the graph is unchanged. Comparing it
        // made an idle pass log a warning every frame, which is the opposite of
        // the "one line per change" this instrument promised. The graph's shape
        // and health are the change to report; the counters are only payload.
        let names: Vec<String> = self
            .render_graph
            .pass_execution_counts()
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        let health = (names, never.clone(), idle.clone());
        self.last_execution_summary = summary.clone();
        if health != self.last_execution_health {
            self.last_execution_health = health;
            let line = format!(
                "graph: {summary}; frame: {} draw(s), {} triangle(s), {} vertex/indices",
                draws.draws, draws.triangles, draws.vertices
            );
            if never.is_empty() && idle.is_empty() {
                crate::info!("renderer", "{line}");
            } else {
                crate::warn!("renderer", "{line}");
                for name in &never {
                    crate::warn!("renderer", "the pass {name:?} was never reached");
                }
                for (name, reason) in &idle {
                    crate::warn!("renderer", "the pass {name:?} did no work: {reason}");
                }
            }
        }

        // Debug dumps: do before present. Presented swapchain image must be
        // downloaded before vkQueuePresentKHR; after present it's no longer acquired.
        if self.dump_frame == Some(self.render_frame_index)
            && (self.dump_scene_color_path.is_some() || self.dump_presented_path.is_some())
        {
            if let Err(e) = self.device.wait_idle() {
                crate::error!("renderer", "dump wait_idle failed: {e}");
            }
            if let Some(path) = self.dump_scene_color_path.take() {
                match self.dump_graph_texture_png("scene_color", &path) {
                    Ok(true) => crate::info!(
                        "renderer",
                        "dumped scene_color frame {} -> {}",
                        self.render_frame_index,
                        path.display()
                    ),
                    Ok(false) => {
                        crate::warn!("renderer", "dump scene_color: resource/texture unavailable")
                    }
                    Err(e) => crate::error!("renderer", "dump scene_color failed: {e}"),
                }
            }
            if let Some(path) = self.dump_presented_path.take() {
                match self.dump_presented_png(&path) {
                    Ok(true) => crate::info!(
                        "renderer",
                        "dumped presented frame {} -> {}",
                        self.render_frame_index,
                        path.display()
                    ),
                    Ok(false) => {
                        crate::warn!("renderer", "dump presented: presentation view unavailable")
                    }
                    Err(e) => crate::error!("renderer", "dump presented failed: {e}"),
                }
            }
        }

        if let Some(presentation) = self.presentation.as_mut() {
            // The submit that just ran signalled this slot's semaphore, and
            // consuming it is what releases the image for the next acquire.
            // `render_finished_semaphore` returns the slot the *last* submit
            // used, which is the one being presented here.
            let render_finished = self
                .device
                .backend_resource()
                .map(|backend| backend.render_finished_semaphore())
                .unwrap_or_else(crate::rhi::ash::vk::Semaphore::null);
            if let Err(e) = presentation
                .swapchain
                .present(self.frame_image_index, render_finished)
            {
                // Bug #649: an out-of-date chain has to be rebuilt here too, not
                // only on the acquire path. The present is where a suboptimal
                // chain is first reported (Bug #640), and the acquire only
                // reports it on the *next* frame — so a window that was resized
                // or minimised kept presenting a stale image for one frame, and
                // the error was swallowed here, so nothing rebuilt it.
                //
                // The acquire path rebuilds and returns; the present path cannot
                // return, because the frame has already been recorded and
                // submitted. It rebuilds and lets the frame go.
                if matches!(e, RhiError::SwapchainOutOfDate) {
                    self.rebuild_presentation("present_out_of_date");
                } else {
                    crate::error!("renderer", "present failed: {e}");
                }
            }
        }

        // No frame counter increment here.
        //
        // Bug №286: `context.begin_frame`, called at the top of this function,
        // already increments `context.frame_number`. This used to increment it a
        // second time, so the counter advanced twice per rendered frame and
        // anything deriving a phase or an id from it — TAA jitter, animation
        // timing, a per-frame index — was wrong by a factor of two. It was
        // invisible while the number was only ever printed.
        //
        // `begin_frame` is the single place that advances the frame, because it
        // is also what advances `frame_index`, `delta_time` and `total_time`.
        //
        // `end_frame` is here for the same reason in reverse: it is the only place
        // that measures the frame that just finished, and it must run after the
        // present so the measurement covers the whole frame rather than the part
        // of it before the swapchain was handed the image.
        self.stats.end_frame();
    }

    /// Resize the renderer
    pub fn resize(&mut self, width: u32, height: u32) {
        // A minimised window reports zero. There is nothing to size and
        // Vulkan rejects a zero-extent swapchain, so leave the last valid
        // frame size in place until the window comes back.
        if width == 0 || height == 0 {
            return;
        }
        self.context.resolution = crate::rhi::types::Extent2D::new(width, height);
        if self.presentation.is_none() {
            self.context.presentation_extent = self.context.resolution;
        }

        // There is no context-wide depth texture to clear any more: the live
        // depth is the frame's shared `DepthTarget`, owned by the passes, and
        // they rebuild it from the size they are told below.

        // Passes are told about the new size before the chain is rebuilt. Bug №311:
        // `RenderPassNode::resize` had no call sites, so a pass holding
        // size-dependent resources would have kept the old ones and rendered at
        // stale dimensions. Order does not matter between this and the rebuild
        // below — both happen before the next frame is recorded — but both must
        // happen before it, which is why neither is deferred to `render_frame`.
        self.render_graph.resize(width, height, Some(&self.device));

        // Rebuild the swapchain at the new extent.
        //
        // This line used to be commented out, and the consequence was a dead
        // render loop rather than a visible error: after a resize `acquire` keeps
        // returning `SUBOPTIMAL`/`OUT_OF_DATE`, `render_frame` returns before
        // recording anything, and the window keeps showing the last frame that
        // was drawn. Nothing was logged, so switching to fullscreen looked
        // exactly like a hang.
        //
        // The handover form is required rather than a fresh chain: Vulkan forbids
        // destroying a chain whose images are still in flight, and passing the old
        // one lets the driver retire them in order.
        // A zero extent was already refused at the top of this method.
        // A window can deliver several resize events with the same size (DPI
        // changes, fullscreen hand-off, a parent layout pass). Rebuilding on
        // each one bumps the swapchain generation, throws away every cached
        // framebuffer and prints a warning, while the presentation itself is
        // already correct. Out-of-date chains are still rebuilt from the
        // surface by `rebuild_presentation`, so skipping an equal-extent resize
        // does not leave a stale chain in place.
        if swapchain_extent_matches(
            self.presentation.as_ref().map(|p| p.swapchain.extent()),
            width,
            height,
        ) {
            // Nothing to rebuild. In particular `refresh_presentation_state`
            // must NOT run here: it releases and recreates the typed views
            // over the same swapchain images, so every cached framebuffer and
            // every in-flight command buffer that names the old views is left
            // pointing at destroyed `VkImageView`s while the swapchain
            // generation stays the same. That race surfaced as
            // `VUID-VkRenderPassBeginInfo-framebuffer-parameter ... is invalid`
            // on the first (cold and slow) run after a build.
            return;
        }
        // Bug №1066: the typed views over the old chain's images hold backend
        // references to those images (a D3D12 COM reference each). DXGI refuses
        // `ResizeBuffers` while any reference is alive, so they must be retired
        // BEFORE the old chain is handed to the backend. The refresh after the
        // rebuild publishes views over the new images.
        self.release_presentation_views();
        if let Some(presentation) = self.presentation.as_mut() {
            let request = crate::rhi::present::SwapchainRequest {
                width,
                height,
                present_mode: crate::rhi::present::PresentMode::Fifo,
            };
            let old_generation = self.context.swapchain_generation;
            let old_extent = presentation.swapchain.extent();
            let old_format = presentation.swapchain.rhi_format();
            match self.device.create_swapchain(
                &presentation.surface,
                request,
                Some(&mut presentation.swapchain),
            ) {
                Ok(swapchain) => {
                    presentation.swapchain = swapchain;
                    // Bug №289: assigning above drops the previous `Swapchain`,
                    // and its `Drop` destroys the image views that any framebuffer
                    // cached for those images still references. Bumping the
                    // generation is what tells passes their cache is stale; without
                    // it a resize that leaves the extent unchanged serves a dead
                    // framebuffer and the driver reports an invalid `VkImageView`
                    // at the next `beginRenderPass`.
                    self.advance_swapchain_generation();
                    let new_extent = self
                        .presentation
                        .as_ref()
                        .map(|p| p.swapchain.extent())
                        .unwrap_or(old_extent);
                    let new_format = self
                        .presentation
                        .as_ref()
                        .and_then(|p| p.swapchain.rhi_format());
                    crate::warn!(
                        "renderer",
                        "swapchain rebuilt (resize): {old_extent:?}/{old_format:?}/gen={old_generation} -> {new_extent:?}/{new_format:?}/gen={}",
                        self.context.swapchain_generation
                    );
                }
                Err(e) => {
                    // Reported rather than swallowed: a resize that could not
                    // rebuild the chain leaves presentation permanently broken,
                    // and the next frames will fail to acquire for a reason that
                    // has nothing to do with acquire itself.
                    crate::error!(
                        "renderer",
                        "swapchain rebuild on resize failed: {e} (requested {width}x{height}, old_extent={old_extent:?}, old_format={old_format:?}, gen={old_generation})"
                    );
                    // The refresh below runs on this path too, and it retires
                    // the typed views the cached framebuffers were built from.
                    // Without moving the generation those caches would keep
                    // serving framebuffers over destroyed views while still
                    // looking current, so a failed rebuild invalidates them
                    // exactly like a successful one.
                    self.advance_swapchain_generation();
                }
            }
            // Same reason as in `rebuild_presentation`: the new handles have to
            // reach the context now, or the next frame renders through the
            // retired chain.
            self.refresh_presentation_state();
        }
    }

    /// Rebuild the presentation chain from the surface's current extent.
    ///
    /// Two callers: `resize`, which knows the new size, and `acquire`/present
    /// reporting out of date, which do not — the surface itself is then the
    /// authority. Falling back to `context.resolution` only when the surface
    /// reports nothing keeps a zero extent from producing a 1x1 chain that then
    /// fails again.
    fn rebuild_presentation(&mut self, reason: &str) {
        // Bug №1066: retire the typed views over the old chain first - they
        // hold backend references to its images (a D3D12 COM reference each),
        // and DXGI refuses `ResizeBuffers` while any reference is alive. This
        // is safe even when there is no chain left to rebuild.
        self.release_presentation_views();
        if self.presentation.is_none() {
            crate::warn!(
                "renderer",
                "out-of-date presentation but no surface to rebuild from (reason={reason})"
            );
            return;
        }
        // The surface is the authority here, because the caller that reaches this
        // path (a failed acquire/present) does not know the new size — only the
        // surface does. `context.resolution` is the fallback when the surface
        // reports nothing.
        let extent = self.presentation_extent();
        let (width, height) = if extent.width > 0 && extent.height > 0 {
            (extent.width, extent.height)
        } else {
            (
                self.context.resolution.width.max(1),
                self.context.resolution.height.max(1),
            )
        };
        // A minimised window reports zero on both axes. Vulkan rejects a chain with
        // a zero imageExtent, and there is nothing useful to rebuild yet, so this
        // is not an error — the chain is rebuilt when the window returns, which
        // arrives as a resize.
        if width == 0 || height == 0 {
            crate::warn!(
                "renderer",
                "presentation rebuild skipped (reason={reason}, extent={width}x{height})"
            );
            return;
        }
        let old_generation = self.context.swapchain_generation;
        let (old_extent, old_format) = match self.presentation.as_ref() {
            Some(presentation) => (
                presentation.swapchain.extent(),
                presentation.swapchain.rhi_format(),
            ),
            None => {
                crate::warn!(
                    "renderer",
                    "out-of-date presentation but no surface to rebuild from (reason={reason})"
                );
                return;
            }
        };
        let Some(presentation) = self.presentation.as_mut() else {
            return;
        };
        let request = crate::rhi::present::SwapchainRequest {
            width,
            height,
            present_mode: crate::rhi::present::PresentMode::Fifo,
        };
        match self.device.create_swapchain(
            &presentation.surface,
            request,
            Some(&mut presentation.swapchain),
        ) {
            Ok(swapchain) => {
                presentation.swapchain = swapchain;
                let (new_extent, new_format) = (
                    presentation.swapchain.extent(),
                    presentation.swapchain.rhi_format(),
                );
                // Bug №289/resize parity: out-of-date/suboptimal rebuilds also retire
                // swapchain image views. Bump generation so framebuffer caches keyed by
                // (extent, generation) invalidate even when extent is unchanged.
                self.advance_swapchain_generation();
                crate::warn!(
                    "renderer",
                    "presentation rebuilt (reason={reason}): {old_extent:?}/{old_format:?}/gen={old_generation} -> {new_extent:?}/{new_format:?}/gen={}",
                    self.context.swapchain_generation
                );
                // Republish once: until the context knows the new handles, a pass
                // would build a framebuffer from the retired chain.
                self.refresh_presentation_state();
            }
            Err(e) => {
                crate::error!(
                    "renderer",
                    "presentation rebuild failed (reason={reason}): {e} (requested {width}x{height}, old_extent={old_extent:?}, old_format={old_format:?}, gen={old_generation})"
                );
                // The typed views were retired before the attempt, so the
                // caches built from them are invalid whatever the outcome -
                // the same rule the resize path applies. Republish from the
                // chain that survived; if its images are gone the publish
                // reports it and leaves the views empty (passes fall back).
                self.advance_swapchain_generation();
                self.refresh_presentation_state();
            }
        }
    }

    /// Move the swapchain generation, invalidating every cached framebuffer.
    ///
    /// Cached framebuffers name the presentation views, so anything that
    /// retires those views must move this number: a successful rebuild has new
    /// images, and a failed one still republishes (and therefore recreates)
    /// the typed views over the old chain. One place for both outcomes is what
    /// keeps the failure path from forgetting it.
    fn advance_swapchain_generation(&mut self) {
        self.context.swapchain_generation = self.context.swapchain_generation.wrapping_add(1);
    }

    /// Retire the typed views over the current chain's images.
    ///
    /// They are created here, not by the swapchain, so nothing else frees
    /// them. And they hold backend references to the presented images: on
    /// D3D12 each view keeps a COM reference to its back buffer, and DXGI
    /// refuses `ResizeBuffers` while any reference is alive (BUG #1066). A
    /// chain rebuild must therefore call this BEFORE handing the old chain to
    /// the backend; `refresh_presentation_state` publishes the new views
    /// afterwards.
    fn release_presentation_views(&mut self) {
        let previous = std::mem::take(&mut self.context.presentation_texture_views);
        if previous.is_empty() {
            return;
        }
        let stale: Vec<crate::rhi::core::device::Releasable<'_>> = previous
            .iter()
            .map(crate::rhi::core::device::Releasable::TextureView)
            .collect();
        self.device.release_many(&stale);
    }

    /// Copy the current chain's format, extent and image handles into the context.
    ///
    /// Split out because both the normal acquire path and the rebuild path need
    /// it, and forgetting it in the second place is exactly the bug above.
    fn refresh_presentation_state(&mut self) {
        let Some(presentation) = self.presentation.as_ref() else {
            self.context
                .set_presentation(None, self.context.resolution, Vec::new(), Vec::new());
            return;
        };
        let swapchain = &presentation.swapchain;
        let format = swapchain.rhi_format();
        let extent = swapchain.extent();
        self.context
            .set_presentation(format, extent, swapchain.images(), swapchain.image_views());
        // Keep the CPU-side description in step with the real chain: the
        // accessor used to hand out a default stub forever, whatever the window
        // and surface actually negotiated.
        self.context.swapchain = SwapChain::new(SwapChainDesc {
            width: extent.width,
            height: extent.height,
            format: format.unwrap_or_default(),
            ..Default::default()
        });
        self.publish_typed_presentation_views();
    }

    /// Build typed `TextureView`s over the live swapchain images. Bug №298.
    ///
    /// A pass needs a typed view to build a framebuffer: `Texture` and `TextureView`
    /// expose no `as_raw`, and a `TextureView` cannot be reconstructed from a `u64`
    /// because it needs the `Texture` it was made from. So the raw handles below are
    /// enough to describe the window and not enough to draw into it.
    ///
    /// Views are created, not adopted, because the swapchain's views are 2D and
    /// single-layer while a `TextureView` carries a description — the description has
    /// to exist either way. The underlying *images* are adopted, never destroyed:
    /// `Swapchain` owns those, and tracking them here as well would give two owners
    /// and a double free.
    ///
    /// A failure here must not take the frame down. Without these views a pass can
    /// fall back to the raw handles it had before, which is exactly the state this
    /// fixes but which does not crash.
    fn publish_typed_presentation_views(&mut self) {
        // The views published last time are ours - created here, not by the
        // swapchain's - so nothing else will free them. Release them before
        // every path that stops publishing, including "no presentation" and
        // the error paths below: skipping that leaked three per rebuild, which
        // the resize self-check showed as 23 -> 26 -> 29 tracked objects. They
        // are independent objects even though they look at the same images;
        // the swapchain destroying its own views does not touch ours.
        self.release_presentation_views();
        let Some(presentation) = self.presentation.as_ref() else {
            return;
        };
        let swapchain = &presentation.swapchain;
        let extent = swapchain.extent();
        let width = extent.width.max(1);
        let height = extent.height.max(1);
        let Some(format) = swapchain.rhi_format() else {
            crate::error!(
                "renderer",
                "swapchain reports no format, so no typed presentation views can be \
                 built; passes needing one will fall back to the raw handles"
            );
            return;
        };

        let mut views = Vec::with_capacity(swapchain.image_count());

        for &image in swapchain.images().iter() {
            let texture = match self.device.adopt_texture(
                crate::rhi::TextureDesc {
                    width,
                    height,
                    depth: 1,
                    mip_levels: 1,
                    array_layers: 1,
                    // The swapchain can report no format before presentation is
                    // attached. Falling back to `R8G8B8A8_UNORM` would silently
                    // describe the image wrong, and the view would then disagree with
                    // the render pass — better to publish nothing and let the caller
                    // fall back to the raw handles.
                    format,
                    usage: crate::rhi::TextureUsage::COLOR_ATTACHMENT,
                    sample_count: crate::rhi::SampleCount::X1,
                    dimensions: crate::rhi::TextureDimensions::D2,
                    sharing_mode: crate::rhi::SharingMode::Exclusive,
                    queue_family_indices: Vec::new(),
                },
                image,
            ) {
                Ok(texture) => texture,
                Err(e) => {
                    crate::error!(
                        "renderer",
                        "typed adoption for a swapchain image failed: {e}; passes needing a \
                         typed view will fall back to the raw handles"
                    );
                    // The views built so far are already native objects;
                    // dropping the vec would leak them.
                    let stale: Vec<crate::rhi::core::device::Releasable<'_>> = views
                        .iter()
                        .map(crate::rhi::core::device::Releasable::TextureView)
                        .collect();
                    self.device.release_many(&stale);
                    return;
                }
            };
            match self.device.create_texture_view(
                &texture,
                &crate::rhi::TextureViewDesc {
                    texture: texture.clone(),
                    format: None,
                    view_type: crate::rhi::TextureViewType::D2,
                    aspects: crate::rhi::TextureAspectFlags::COLOR,
                    base_mip_level: 0,
                    mip_level_count: 1,
                    base_array_layer: 0,
                    array_layer_count: 1,
                },
            ) {
                Ok(view) => views.push(view),
                Err(e) => {
                    crate::error!(
                        "renderer",
                        "typed view for a swapchain image failed: {e}; passes needing a \
                         typed view will fall back to the raw handles"
                    );
                    // Same rule: release what was already created.
                    let stale: Vec<crate::rhi::core::device::Releasable<'_>> = views
                        .iter()
                        .map(crate::rhi::core::device::Releasable::TextureView)
                        .collect();
                    self.device.release_many(&stale);
                    return;
                }
            }
        }
        self.context.set_presentation_texture_views(views);
    }

    /// Update settings.
    ///
    /// The two settings this method owns are merged into the live context
    /// settings. A shadow-quality change is reported as taking effect at the
    /// next start: the shadow pass's GPU resources are built for one
    /// configuration, and rebuilding them mid-session is a separate job.
    pub fn update_settings(&mut self, settings: RendererSettings) {
        // Compare BEFORE overwriting (old code compared the copy to itself).
        let shadow_changed = self.settings.shadow_quality != settings.shadow_quality;
        self.settings = settings;
        // Merge, do not replace: rebuilding `GraphicsSettings` from
        // `Default` silently discarded every field the caller had set.
        self.context.settings.advanced.ray_tracing = self.settings.ray_tracing.enabled;
        self.context.settings.shadow_quality = self.settings.shadow_quality;

        if shadow_changed {
            crate::warn!(
                "renderer",
                "the shadow quality changed; the shadow pass is rebuilt at the next start"
            );
        }
    }

    /// Get renderer configuration
    pub fn config(&self) -> &RendererConfig {
        &self.config
    }

    /// What the last frame cost and drew.
    ///
    /// `RenderStats` used to be exported and never called: `begin_frame`,
    /// `end_frame` and `add_draw_call` had no call sites anywhere, so every
    /// field read zero — a statistic that always reports nothing is worse than
    /// no statistic, because it can be printed and believed.
    pub fn stats(&self) -> &super::RenderStats {
        &self.stats
    }

    /// One line describing which passes ran in the last frame and how often.
    ///
    /// Exists so a caller (an overlay, a test, a log on demand) can ask instead
    /// of only seeing the line `render_frame` emits when the summary changes.
    pub fn execution_summary(&self) -> &str {
        &self.last_execution_summary
    }

    /// Get current settings
    pub fn settings(&self) -> &RendererSettings {
        &self.settings
    }

    /// Get render context
    pub fn context(&self) -> &RenderContext {
        &self.context
    }

    /// Get mutable render context
    pub fn context_mut(&mut self) -> &mut RenderContext {
        &mut self.context
    }

    /// Get device
    pub fn device(&self) -> &Arc<Device> {
        &self.device
    }

    /// Dump a named graph texture to PNG for diagnostics/evidence.
    ///
    /// Returns `Ok(true)` if dumped, `Ok(false)` if resource/texture unavailable.
    pub fn dump_graph_texture_png(
        &self,
        name: &str,
        path: impl AsRef<std::path::Path>,
    ) -> Result<bool, String> {
        let Some(resource) = self.render_graph.get_resource(name) else {
            return Ok(false);
        };
        let Some(texture) = resource.texture().cloned() else {
            return Ok(false);
        };
        self.dump_texture_png(&texture, name, path, None)
    }

    /// Configure one-shot debug dumps for a specific frame index.
    pub fn set_debug_dumps(
        &mut self,
        scene_color_path: Option<std::path::PathBuf>,
        presented_path: Option<std::path::PathBuf>,
        frame: Option<u32>,
    ) {
        self.dump_scene_color_path = scene_color_path;
        self.dump_presented_path = presented_path;
        self.dump_frame = frame;
    }

    /// Dump the currently presented swapchain image to PNG for diagnostics/evidence.
    ///
    /// Returns `Ok(true)` if dumped, `Ok(false)` if presentation view unavailable.
    /// Swapchain images are externally-owned/untracked; pass PresentSrc layout.
    pub fn dump_presented_png(&self, path: impl AsRef<std::path::Path>) -> Result<bool, String> {
        let idx = self.context.swapchain_image_index as usize;
        let Some(view) = self.context.presentation_texture_views.get(idx) else {
            return Ok(false);
        };
        let texture = view.texture().clone();
        self.dump_texture_png(
            &texture,
            "presented",
            path,
            Some(crate::rhi::TextureLayout::PresentSrc),
        )
    }

    fn dump_texture_png(
        &self,
        texture: &crate::rhi::Texture,
        name: &str,
        path: impl AsRef<std::path::Path>,
        layout: Option<crate::rhi::TextureLayout>,
    ) -> Result<bool, String> {
        let width = texture.width();
        let height = texture.height();
        let format = texture.format();
        let mut bytes = match layout {
            Some(layout) => self
                .device
                .download_texture_with_layout(texture, 0, 0, layout)
                .map_err(|e| format!("download {name}: {e}"))?,
            None => self
                .device
                .download_texture(texture, 0, 0)
                .map_err(|e| format!("download {name}: {e}"))?,
        };
        let expected = (width as usize) * (height as usize) * 4;
        if bytes.len() < expected {
            return Err(format!(
                "download {name}: got {} bytes, expected at least {expected} for {width}x{height}",
                bytes.len()
            ));
        }
        bytes.truncate(expected);
        // Normalize to RGBA8 for PNG output.
        match format {
            crate::rhi::Format::B8G8R8A8_UNORM | crate::rhi::Format::B8G8R8A8_SRGB => {
                for px in bytes.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
            }
            crate::rhi::Format::RGBA8_UNORM => {}
            _ => {
                return Err(format!(
                    "dump {name}: unsupported format {format:?} for PNG dump (add conversion if needed)"
                ));
            }
        }
        let img = image::RgbaImage::from_raw(width, height, bytes)
            .ok_or_else(|| format!("dump {name}: failed to build RGBA image"))?;
        img.save(path.as_ref())
            .map_err(|e| format!("dump {name} to {:?}: {e}", path.as_ref()))?;
        Ok(true)
    }

    /// Get swapchain
    pub fn swapchain(&self) -> &SwapChain {
        &self.context.swapchain
    }

    /// Stop the renderer
    pub fn stop(&mut self) {
        self.running = false;
    }

    /// Start the renderer
    pub fn start(&mut self) {
        self.running = true;
        self.last_frame_time = Instant::now();
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Wait for the GPU to finish before the device is torn down underneath it.
        //
        // Bug №288: this used to `.expect("device wait_idle not implemented")`.
        // Two defects in one line. The message was stale and wrong — `wait_idle`
        // has been implemented for some time — so a genuine failure reported a
        // reason that pointed nowhere. And panicking in `Drop` is worse than the
        // condition it reports: a device that failed to go idle is already in a
        // bad state, and unwinding out of a destructor while the GPU may still be
        // reading destroyed objects turns a recoverable shutdown into an abort.
        //
        // Nothing useful can be done about it here, but reporting is better than
        // aborting, and it keeps the real cause in the output.
        if let Err(e) = self.device.wait_idle() {
            eprintln!("[render] device_wait_idle failed during shutdown: {e}");
        }

        // Bug №295: presentation is torn down here, explicitly, before the fields
        // drop.
        //
        // `device` is declared first, and Rust drops struct fields in declaration
        // order — so the device was destroyed before the swapchain that belongs to
        // it. Destroying a swapchain after its device has gone does not clean
        // anything up; the validation layer counts its three image views, its fence
        // and the swapchain itself as leaked on every exit, which is 5 of the objects
        // that were reported missing even with no resize involved.
        //
        // Relying on field order would be the same bug waiting for the next
        // reordering, so the order is stated instead of inherited.
        self.presentation = None;
    }
}

/// Whether a resize request would change the presented image size.
///
/// `None` means there is no presentation chain yet, so even a request that
/// matches the context's desired size has to create one.
fn swapchain_extent_matches(
    current: Option<crate::rhi::types::Extent2D>,
    width: u32,
    height: u32,
) -> bool {
    current.is_some_and(|extent| extent.width == width && extent.height == height)
}

#[cfg(test)]
mod frame_cancel_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Instant;

    use super::*;
    use crate::rhi::backend::common::BackendResource;
    use crate::rhi::{Device, GraphicsApi, PhysicalDevice, PhysicalDeviceType, Queue, QueueFlags};

    /// A backend with no GPU: the default RHI implementations already hand out
    /// CPU-side resources, so only `wait_idle` needs to be observable.
    struct CountingBackend {
        idle_waits: Arc<AtomicUsize>,
    }

    impl BackendResource for CountingBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }

        fn wait_idle(&self) -> crate::rhi::error::RhiResult<()> {
            self.idle_waits.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    fn test_renderer() -> (Renderer, Arc<AtomicUsize>) {
        let idle_waits = Arc::new(AtomicUsize::new(0));
        let queue = Queue {
            family_index: 0,
            index: 0,
            flags: QueueFlags::GRAPHICS,
        };
        let device = Arc::new(Device::from_parts(
            PhysicalDevice {
                name: "cancel test".into(),
                vendor_id: 0,
                device_id: 0,
                device_type: PhysicalDeviceType::Cpu,
                features: Default::default(),
                limits: Default::default(),
                memory_properties: Default::default(),
                queue_families: Vec::new(),
            },
            vec![queue.clone()],
            Box::new(CountingBackend {
                idle_waits: idle_waits.clone(),
            }),
        ));
        let context = RenderContext::headless(device.clone());
        let renderer = Renderer {
            device,
            _graphics_queue: queue.clone(),
            _present_queue: queue,
            render_graph: RenderGraph::new(),
            context,
            settings: RendererSettings::default(),
            config: RendererConfig::default(),
            last_frame_time: Instant::now(),
            running: true,
            frame_begun: false,
            frame_image_index: 0,
            stats: super::super::RenderStats::new(),
            last_execution_summary: String::new(),
            last_execution_health: (Vec::new(), Vec::new(), Vec::new()),
            presentation: None,
            dump_scene_color_path: None,
            dump_presented_path: None,
            dump_frame: None,
            render_frame_index: 0,
        };
        (renderer, idle_waits)
    }

    /// The uploads in main run after `begin_frame`; that is only safe when
    /// every earlier submission has finished, not just the one in this slot.
    #[test]
    fn beginning_a_frame_waits_for_all_in_flight_work() {
        let (mut renderer, idle_waits) = test_renderer();
        let mut scene = Scene::new("begin");
        let before = idle_waits.load(Ordering::SeqCst);
        assert!(renderer.begin_frame(&mut scene));
        assert_eq!(
            idle_waits.load(Ordering::SeqCst),
            before + 1,
            "shared host-visible buffers need every in-flight frame finished"
        );
    }

    /// A minimised window reports zero; Vulkan rejects a zero-extent
    /// swapchain, so the last valid frame size must stay.
    #[test]
    fn a_zero_sized_resize_is_ignored() {
        let (mut renderer, _idle_waits) = test_renderer();
        renderer.context.resolution = crate::rhi::types::Extent2D::new(640, 480);
        renderer.resize(0, 0);
        assert_eq!(
            (
                renderer.context.resolution.width,
                renderer.context.resolution.height
            ),
            (640, 480),
            "a zero extent must not become a 1x1 frame"
        );
    }

    /// Cancelling must give the frame back: a cancelled attempt is not a
    /// rendered frame, and the frame clock must not advance for it.
    #[test]
    fn cancelling_a_begun_frame_restores_the_counters() {
        let (mut renderer, _idle_waits) = test_renderer();
        let mut scene = Scene::new("cancel");
        let stats_before = (renderer.stats.frame_number, renderer.stats.total_frames);
        let context_before = renderer.context.frame_number;

        assert!(renderer.begin_frame(&mut scene));
        assert!(renderer.frame_begun);
        assert_eq!(renderer.context.frame_number, context_before + 1);

        renderer.cancel_frame();

        assert!(!renderer.frame_begun);
        assert_eq!(
            (renderer.stats.frame_number, renderer.stats.total_frames),
            stats_before,
            "a cancelled frame must not stay counted as rendered"
        );
        assert_eq!(
            renderer.context.frame_number, context_before,
            "the frame clock must not advance for a frame that was never recorded"
        );

        // Cancelling twice must not roll the counters back twice.
        renderer.cancel_frame();
        assert_eq!(renderer.context.frame_number, context_before);
    }

    /// Cached framebuffers key on the generation. A rebuild that fails still
    /// runs `refresh_presentation_state`, which retires and recreates the
    /// typed views, so the generation has to move on that path too - one
    /// helper for both outcomes is what keeps them in step.
    #[test]
    fn advancing_the_generation_invalidates_previous_presentation_views() {
        let (mut renderer, _idle_waits) = test_renderer();
        let before = renderer.context.swapchain_generation;
        renderer.advance_swapchain_generation();
        assert_eq!(
            renderer.context.swapchain_generation,
            before.wrapping_add(1),
            "a failed rebuild must invalidate the caches like a successful one"
        );

        renderer.context.swapchain_generation = u64::MAX;
        renderer.advance_swapchain_generation();
        assert_eq!(
            renderer.context.swapchain_generation, 0,
            "the generation wraps instead of overflowing"
        );
    }

    /// Bug №1066: a chain rebuild must retire the typed views over the old
    /// images before it hands the chain to the backend. On D3D12 each view
    /// holds a COM reference to its back buffer and DXGI refuses
    /// `ResizeBuffers` while one is alive, so the release cannot sit behind
    /// "there is a chain to rebuild": the first thing a rebuild does is let
    /// the old views go.
    #[test]
    fn a_rebuild_retires_the_typed_presentation_views_first() {
        let (mut renderer, _idle_waits) = test_renderer();
        let texture = crate::rhi::Texture::new(crate::rhi::TextureDesc::default());
        let view = texture.create_view(crate::rhi::TextureViewDesc {
            texture: texture.clone(),
            ..Default::default()
        });
        renderer.context.set_presentation_texture_views(vec![view]);
        assert!(
            !renderer.context.presentation_texture_views.is_empty(),
            "the fixture must start with a published view"
        );

        renderer.rebuild_presentation("test");

        assert!(
            renderer.context.presentation_texture_views.is_empty(),
            "the old chain's typed views outlived the rebuild attempt"
        );
    }
}

#[cfg(test)]
mod swapchain_resize_tests {
    use crate::rhi::types::Extent2D;

    use super::swapchain_extent_matches;

    #[test]
    fn a_repeated_resize_at_the_same_size_needs_no_swapchain_rebuild() {
        assert!(swapchain_extent_matches(
            Some(Extent2D::new(1600, 900)),
            1600,
            900
        ));
        assert!(
            !swapchain_extent_matches(None, 1600, 900),
            "no chain exists yet; a resize must create one"
        );
        assert!(!swapchain_extent_matches(
            Some(Extent2D::new(1600, 900)),
            1601,
            900
        ));
        assert!(!swapchain_extent_matches(
            Some(Extent2D::new(1600, 900)),
            1600,
            901
        ));
    }
}
