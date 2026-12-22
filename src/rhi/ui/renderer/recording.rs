//! Recording a frame: flattening the batches, uploading geometry, and turning
//! the draw streams back into commands in the caller's order.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use crate::command::commands::Command;
use crate::command::encoder::CommandEncoder;
use crate::command::pass::render::{
    Framebuffer, FramebufferAttachment, FramebufferDesc, RenderPassBeginInfo,
};
use crate::descriptor::DescriptorSet;
use crate::resource::{Texture, TextureLayout, TextureView};
use crate::sync::barrier::TextureBarrier;
use crate::types::{AccessFlags, Extent2D, IndexType, Offset2D, PipelineStage, Rect2D, Viewport};
use crate::ui::{UiError, UiResult};

use super::batching::{merged_runs, OrderedSpan, UiRun, UiSpan};
use super::builder::UiBuilder;
use super::gpu::{sample_transition_barrier, UiGpu};
use super::types::{
    UiRenderStats, UiRenderTarget, UiVertex, MIN_INDEX_CAPACITY, MIN_VERTEX_CAPACITY,
};
use super::UiRenderer;

impl UiRenderer {
    /// Record the frame's UI into `encoder`.
    ///
    /// Returns whether any draw was recorded.
    ///
    /// # Why this cannot honour a target yet
    ///
    /// `target` identifies the image by raw `u64` handles, and a framebuffer
    /// cannot be built from those: `TextureView` owns the `Texture` it came
    /// from, so the RHI keeps no way to rebuild one from a handle. This used to
    /// accept the target, ignore it, and return `Ok(true)` - so the pass printed
    /// "first frame recorded" every launch while recording **no render pass at
    /// all**, and the validator duly complained twice per frame. A caller was
    /// told the UI drew when nothing was submitted.
    ///
    /// So the two outcomes are now kept apart instead of being one: no target
    /// means nothing was drawn and says so, and a target that cannot be
    /// honoured is an error naming what is missing. Carrying the typed
    /// `TextureView` through `RenderContext` is what turns the second into the
    /// first - see `record_into_framebuffer` for the working shape.
    pub fn record(
        &mut self,
        _encoder: &mut CommandEncoder,
        target: Option<&UiRenderTarget>,
    ) -> UiResult<bool> {
        let Some(target) = target else {
            // Bug #986: no-target/headless path must still consume pending input
            // and command queue to avoid stale state accumulating between frames.
            let (w, h) = (self.ui_config.screen_width, self.ui_config.screen_height);
            let events = std::mem::take(&mut self.pending_input);
            self.interaction = crate::ui::input::update(
                &mut self.elements,
                &mut self.input,
                &events,
                (0.0, 0.0, w as f32, h as f32),
            );
            if self.needs_rebuild || !events.is_empty() {
                // Consume command queue/pending text by building; no GPU target to draw into.
                let _ = self.build(w, h);
                // Force next real-target frame to rebuild/upload from current state.
                self.needs_rebuild = true;
                self.last_geometry_hash = None;
            }
            return Ok(false);
        };

        Err(UiError::BackendError(format!(
            "UI cannot record into swapchain image {} (view {}, {}x{}): a framebuffer needs a \
             typed TextureView, and RenderContext passes raw handles. Pass the typed view \
             through and build the framebuffer as `record_into_framebuffer` does.",
            target.image, target.view, target.width, target.height
        )))
    }

    /// Record this frame's UI into a swapchain image, given its typed view.
    ///
    /// This is the working presentation path. [`Self::record`] cannot honour a
    /// target because a framebuffer needs the typed view, and an offscreen target
    /// is the only kind whose pixels can be read back, so a caller that holds the
    /// typed view passes it here instead of a raw handle.
    ///
    /// The framebuffer is cached per image view, and one is built the first time
    /// each image is drawn into. Reusing a single framebuffer across the chain
    /// would send every frame into whichever image was acquired first; rebuilding
    /// one every frame would allocate a Vulkan object per frame for nothing.
    pub fn record_into_view(
        &mut self,
        encoder: &mut CommandEncoder,
        view: &TextureView,
        width: u32,
        height: u32,
        swapchain_generation: u64,
    ) -> UiResult<bool> {
        // The key is the view's identity, not just its slot: a swapchain rebuild
        // releases the old views and the backend reuses their slots, so the
        // same `handle` comes back for a destroyed `VkImageView`. Keying on the
        // handle alone served a framebuffer built on freed memory, which
        // validation reports as `pAttachments[0] ... is invalid` at the next
        // `vkCmdBeginRenderPass` (and as a lost device under the driver).
        // The swapchain generation is the caller's fact and changes on every
        // rebuild, so it is part of the key whether or not the backend stamps
        // generations on views.
        let handle = view.backend().map(|b| b.handle).unwrap_or(0);
        let key = (handle, swapchain_generation, width, height);
        if !self.presentation_framebuffers.contains_key(&key) {
            // Bug #985: the same view slot with a different extent means the
            // cached framebuffer is stale.
            let stale: Vec<(u64, u64, u32, u32)> = self
                .presentation_framebuffers
                .keys()
                .filter(|(h, _, _, _)| *h == handle)
                .copied()
                .collect();
            for stale_key in stale {
                if let Some(fb) = self.presentation_framebuffers.remove(&stale_key) {
                    self.device.release_framebuffer(&fb);
                }
            }
            let render_pass = self.render_pass().ok_or(UiError::RendererNotInitialized)?;
            let framebuffer = self
                .device
                .create_gpu_framebuffer(&FramebufferDesc {
                    render_pass,
                    attachments: vec![FramebufferAttachment {
                        texture_view: view.clone(),
                        layer: 0,
                        mip_level: 0,
                    }],
                    width,
                    height,
                    layers: 1,
                })
                .map_err(|e| UiError::BackendError(format!("UI framebuffer: {e}")))?;
            self.presentation_framebuffers.insert(key, framebuffer);
        }

        // Taken out and put back rather than borrowed: `record_into_framebuffer`
        // needs `&mut self`, and the framebuffer lives in `self`.
        let framebuffer = self
            .presentation_framebuffers
            .remove(&key)
            .ok_or(UiError::RendererNotInitialized)?;
        let recorded = self.record_into_framebuffer(encoder, &framebuffer, width, height);
        self.presentation_framebuffers.insert(key, framebuffer);
        recorded
    }

    /// Record the frame's UI into a caller-built framebuffer.
    ///
    /// # Why this exists
    ///
    /// [`Self::record`] identifies its target by raw image/view handles, which
    /// only a swapchain can supply — the RHI keeps no handle accessor on
    /// `Texture` or `TextureView`. An offscreen target therefore cannot be
    /// described to `record` at all, and offscreen is the only way to *verify*
    /// that the UI drew anything: a presentation pass ends the frame in
    /// `PresentSrc`, and `download_texture` cannot read that layout.
    ///
    /// Without this method, "did the UI render" can only be inferred from a
    /// recorded draw call and a silent validation layer — which is exactly the
    /// evidence that let a correctly-recorded, never-rasterised draw pass for a
    /// working one. Mirroring `GeometryPass::set_framebuffer`, which already
    /// serves that purpose for geometry, keeps the two passes honest in the same
    /// way.
    ///
    /// The framebuffer must have been built against this renderer's render pass,
    /// which [`Self::initialize_offscreen`] arranges.
    pub fn record_into_framebuffer(
        &mut self,
        encoder: &mut CommandEncoder,
        framebuffer: &Framebuffer,
        width: u32,
        height: u32,
    ) -> UiResult<bool> {
        self.record_internal(encoder, Some(framebuffer), Some((width, height)))
    }

    fn record_internal(
        &mut self,
        encoder: &mut CommandEncoder,
        framebuffer: Option<&Framebuffer>,
        extent: Option<(u32, u32)>,
    ) -> UiResult<bool> {
        let (width, height) =
            extent.unwrap_or((self.ui_config.screen_width, self.ui_config.screen_height));

        if !self.initialized {
            return Err(UiError::RendererNotInitialized);
        }

        // The projection is sized by `update_size` when the window changes;
        // `record_internal` only consumes the extent it is given. A permanently
        // `None` target used to make the resize branch here unreachable.

        // Input first, so the flags the pass paints from describe this frame's input.
        // Applying it here rather than on arrival is the documented contract of
        // `input::update`: a press and a release inside one frame must not leave
        // an element stuck in a state the final cursor position contradicts.
        let events = std::mem::take(&mut self.pending_input);
        self.interaction = crate::ui::input::update(
            &mut self.elements,
            &mut self.input,
            &events,
            (0.0, 0.0, width as f32, height as f32),
        );

        // Bug #801: rebuild/flatten/hash only when something affecting UI output
        // changed. Input events may mutate hover/pressed state, so they count.
        let rebuild = self.needs_rebuild || !events.is_empty();
        let (vertex_count, index_count, geometry_spans, text_spans, image_spans, build, fresh_hash) =
            if rebuild {
                let (batches, build) = self.build(width, height);

                // Flatten both streams into one pair of buffers. Scissors are re-emitted
                // at the batch boundaries below, so the split is what carries them, not
                // the upload.
                let mut vertices: Vec<UiVertex> = Vec::new();
                let mut indices: Vec<u32> = Vec::new();
                let mut geometry_spans: Vec<OrderedSpan> =
                    Vec::with_capacity(batches.geometry.len());
                let mut text_spans: Vec<OrderedSpan> = Vec::with_capacity(batches.text.len());

                for batch in &batches.geometry {
                    if !UiBuilder::batch_visible(batch.scissor) {
                        continue;
                    }
                    let first = indices.len() as u32;
                    let base = vertices.len() as u32;
                    for &i in &batch.indices {
                        indices.push(base + i);
                    }
                    vertices.extend_from_slice(&batch.vertices);
                    geometry_spans.push((
                        batch.order,
                        (first, batch.indices.len() as u32, batch.scissor),
                    ));
                }
                // Text starts after the geometry so its indices need no rebasing against
                // a second vertex array.
                for batch in &batches.text {
                    if !UiBuilder::batch_visible(batch.scissor) {
                        continue;
                    }
                    let first = indices.len() as u32;
                    let base = vertices.len() as u32;
                    for &i in &batch.indices {
                        indices.push(base + i);
                    }
                    vertices.extend_from_slice(&batch.vertices);
                    text_spans.push((
                        batch.order,
                        (first, batch.indices.len() as u32, batch.scissor),
                    ));
                }

                // Images come last, one group per texture, each with its own descriptor
                // set. The texture id travels with the span because the draw has to bind
                // the set that samples it.
                let mut image_spans: Vec<(u64, u64, UiSpan)> =
                    Vec::with_capacity(batches.images.len());
                for (texture_id, batch) in &batches.images {
                    if !self.texture_cache.contains_key(texture_id)
                        || !UiBuilder::batch_visible(batch.scissor)
                    {
                        continue;
                    }
                    let first = indices.len() as u32;
                    let base = vertices.len() as u32;
                    for &i in &batch.indices {
                        indices.push(base + i);
                    }
                    vertices.extend_from_slice(&batch.vertices);
                    image_spans.push((
                        batch.order,
                        *texture_id,
                        (first, batch.indices.len() as u32, batch.scissor),
                    ));
                }
                image_spans.retain(|(_, _, span)| span.1 > 0);

                let vertex_count = vertices.len();
                let index_count = indices.len();
                let fresh_hash = hash_geometry(&vertices, &indices);
                self.cached_vertices = vertices;
                self.cached_indices = indices;
                self.cached_geometry_spans = geometry_spans.clone();
                self.cached_text_spans = text_spans.clone();
                self.cached_image_spans = image_spans.clone();
                self.cached_build = build;
                self.needs_rebuild = false;
                (
                    vertex_count,
                    index_count,
                    geometry_spans,
                    text_spans,
                    image_spans,
                    build,
                    Some(fresh_hash),
                )
            } else {
                (
                    self.cached_vertices.len(),
                    self.cached_indices.len(),
                    self.cached_geometry_spans.clone(),
                    self.cached_text_spans.clone(),
                    self.cached_image_spans.clone(),
                    self.cached_build,
                    None,
                )
            };

        // Resolve image groups and collect first-use layout transitions in one
        // pass. Sampler descriptors declare `ShaderReadOnlyOptimal`, but an
        // uploaded/cleared image arrives in `TransferDstOptimal`; move it once
        // before the render pass begins. Descriptor sets are resolved here too,
        // before `gpu` is borrowed immutably for recording.
        let mut sample_transitions: Vec<Texture> = Vec::new();
        let mut image_groups: Vec<(DescriptorSet, Vec<OrderedSpan>)> = Vec::new();
        let mut last_image_id: Option<u64> = None;
        for (order, texture_id, span) in image_spans.iter().copied() {
            if !self.transitioned_images.contains(&texture_id) {
                if let Some(texture) = self.texture_cache.get(&texture_id) {
                    // A CPU-only texture has no image to move.
                    if texture.backend().is_some() {
                        sample_transitions.push((**texture).clone());
                        self.transitioned_images.insert(texture_id);
                    }
                }
            }

            // Consecutive spans of the same texture reuse the last group; the
            // descriptor set was already resolved and written on first sight.
            if last_image_id == Some(texture_id) {
                if let Some((_, spans)) = image_groups.last_mut() {
                    spans.push((order, span));
                    continue;
                }
            }
            let set = self.image_descriptor_set(texture_id)?;
            if !self.image_descriptor_sets_written.contains(&texture_id) {
                self.write_image_descriptors(&set, texture_id)?;
                self.image_descriptor_sets_written.insert(texture_id);
            }
            last_image_id = Some(texture_id);
            image_groups.push((set, vec![(order, span)]));
        }

        if index_count == 0 {
            self.stats = UiRenderStats {
                commands_processed: build.commands,
                elements_rendered: build.elements,
                skipped: build.skipped,
                ..Default::default()
            };
            // Nothing to draw is not a failure: a frame with an empty HUD is
            // legitimate, and there is nothing to submit.
            return Ok(false);
        }

        let Some(pass) = self.pass.as_ref() else {
            return Err(UiError::RendererNotInitialized);
        };
        if self.gpu.is_none() {
            return Err(UiError::RendererNotInitialized);
        }

        // Taken out before the buffer growth below, which needs `&mut self`
        // while a borrow of `self.pass` would still be alive.
        let projection = pass.projection();
        let render_pass = pass.render_pass().clone();

        // Grow before uploading: the bound buffers must cover the whole frame.
        self.upload_geometry(vertex_count, index_count)?;

        // Bug №835/#801: write text descriptors before taking a long-lived immutable
        // borrow of `self.gpu` for command recording. Skip rewrite when unchanged.
        if !text_spans.is_empty() && !self.text_descriptors_written {
            let text_info = {
                let gpu = self.gpu.as_ref().ok_or(UiError::RendererNotInitialized)?;
                (gpu.text_pipeline.clone(), gpu.text_descriptor_set.clone())
            };
            if let (Some(pipeline), Some(set)) = text_info {
                if let Some((texture, _, _)) = self.atlas.clone() {
                    self.write_text_descriptors(&pipeline, &set, &texture)?;
                    self.text_descriptors_written = true;
                }
            }
        }

        let (geometry_changed, geometry_hash) = match fresh_hash {
            Some(h) => (self.last_geometry_hash != Some(h), Some(h)),
            None if self.last_geometry_hash.is_some() => (false, None),
            None => {
                let h = hash_geometry(&self.cached_vertices, &self.cached_indices);
                (self.last_geometry_hash != Some(h), Some(h))
            }
        };
        let projection_changed = self.last_projection != Some(projection);

        let gpu = self.gpu.as_ref().ok_or(UiError::RendererNotInitialized)?;
        if projection_changed {
            self.device
                .upload_buffer(&gpu.uniform_buffer, &projection)
                .map_err(|e| UiError::BackendError(format!("UI uniform upload: {e}")))?;
            self.last_projection = Some(projection);
        }
        if geometry_changed {
            self.device
                .upload_buffer(&gpu.vertex_buffer, &self.cached_vertices)
                .map_err(|e| UiError::BackendError(format!("UI vertex upload: {e}")))?;
            self.device
                .upload_buffer(&gpu.index_buffer, &self.cached_indices)
                .map_err(|e| UiError::BackendError(format!("UI index upload: {e}")))?;
            if let Some(h) = geometry_hash {
                self.last_geometry_hash = Some(h);
            }
        }

        // One-shot dump of what is actually uploaded. A correct pass, viewport,
        // scissor and draw that rasterise nothing are the signature of degenerate
        // or zeroed vertex/index data, and that is only visible in the bytes.
        if std::env::var_os("UI_SPIKE_DUMP").is_some()
            && !DUMP_DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            eprintln!(
                "[ui] upload: {} verts, {} indices",
                self.cached_vertices.len(),
                self.cached_indices.len()
            );
            for (i, v) in self.cached_vertices.iter().take(4).enumerate() {
                eprintln!(
                    "  v[{i}] pos=({:.3},{:.3}) uv=({:.3},{:.3}) color=({:.2},{:.2},{:.2},{:.2})",
                    v.position[0],
                    v.position[1],
                    v.tex_coords[0],
                    v.tex_coords[1],
                    v.color[0],
                    v.color[1],
                    v.color[2],
                    v.color[3]
                );
            }
            eprintln!(
                "  i[..] = {:?}",
                &self.cached_indices[..self.cached_indices.len().min(6)]
            );
            // Which buffers are actually bound, and what reached the mapped
            // memory. If the upload never lands, every vertex is (0,0), the quad
            // collapses to a point and nothing rasterises - with no validation
            // error, because nothing Vulkan sees is actually invalid.
            if let Some(gpu) = self.gpu.as_ref() {
                if let Some(bytes) = self.device.buffer_data(&gpu.vertex_buffer) {
                    let head: Vec<String> = bytes[..16.min(bytes.len())]
                        .iter()
                        .map(|b| b.to_string())
                        .collect();
                    eprintln!("  vbuf[0..16] bytes = [{}]", head.join(", "));
                }
                if let Some(bytes) = self.device.buffer_data(&gpu.index_buffer) {
                    let idx: Vec<u32> = bytes[..8.min(bytes.len())]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                        .collect();
                    eprintln!("  ibuf[..2] indices = {idx:?}");
                }
            }
            // Positions are in pixels; the vertex shader expects clip space. A
            // wrong projection puts every vertex outside the frustum, which
            // rasterises nothing and raises no validation error at all.
            eprintln!(
                "  projection = [{}]",
                projection
                    .iter()
                    .map(|v| format!("{v:.5}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }

        let mut commands: Vec<Command> =
            Vec::with_capacity(20 + geometry_spans.len() + text_spans.len());
        if self.config.debug_label {
            commands.push(Command::BeginDebugLabel {
                label: "ui".into(),
                color: [0.0, 0.85, 0.35, 1.0],
            });
        }

        // Move the newly sampled images to `ShaderReadOnlyOptimal` before the
        // pass opens. Which layout each image is in is the backend's fact, not
        // an assumption here: an upload of a sampleable image already ends in
        // `ShaderReadOnlyOptimal` (nothing left to move), a cleared one is in
        // `TransferDstOptimal` and needs the write→read move. Emitted outside
        // the render pass on purpose: a sampled image is not an attachment, so
        // it can change layout here without a subpass dependency.
        for texture in &sample_transitions {
            if let Some((old_layout, src_stage, src_access)) =
                sample_transition_barrier(self.device.texture_layout(texture))
            {
                commands.push(Command::PipelineBarrier(
                    crate::sync::barrier::PipelineBarrier {
                        src_stage,
                        dst_stage: PipelineStage::FRAGMENT_SHADER,
                        memory_barriers: Vec::new(),
                        buffer_barriers: Vec::new(),
                        texture_barriers: vec![TextureBarrier {
                            texture: texture.clone(),
                            src_access,
                            dst_access: AccessFlags::SHADER_READ,
                            old_layout,
                            new_layout: TextureLayout::ShaderReadOnlyOptimal,
                            ..Default::default()
                        }],
                    },
                ));
            }
        }

        // Without a framebuffer there is no image to draw into. The state
        // bindings are still recorded so the caller can tell the work was
        // produced. Both presentation and offscreen callers now arrive through
        // a typed `Framebuffer`: `record_into_view` builds the swapchain one and
        // `record_into_framebuffer` accepts the offscreen one. The old raw-handle
        // target branch could never run and is gone.
        let framebuffer = framebuffer.cloned();

        if let Some(framebuffer) = &framebuffer {
            commands.push(Command::BeginRenderPass(RenderPassBeginInfo {
                render_pass,
                framebuffer: framebuffer.clone(),
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: Extent2D { width, height },
                },
                // One clear value, one attachment.
                //
                // The presentation/overlay pass uses LoadOp::Load (it composites over
                // the 3D/composed frame), so this value is ignored there. The offscreen
                // readback pass uses LoadOp::Clear, where VUID-VkRenderPassBeginInfo-
                // clearValueCount-00902 requires a matching clear value. Providing it
                // in both cases keeps the record path uniform and safe.
                //
                // Transparent black avoids a visible wash for the clear case and is
                // harmless for Load.
                clear_values: vec![crate::primitives::ClearValue::color(0.0, 0.0, 0.0, 0.0)],
            }));
        }

        commands.push(Command::SetViewport(Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));

        // The buffers are shared by both streams; only the pipeline and its
        // descriptor set change between them.
        let bind_buffers = |commands: &mut Vec<Command>| {
            commands.push(Command::BindVertexBuffers {
                first_binding: 0,
                buffers: vec![(gpu.vertex_buffer.clone(), 0)],
            });
            commands.push(Command::BindIndexBuffer {
                buffer: gpu.index_buffer.clone(),
                offset: 0,
                index_type: IndexType::U32,
            });
        };

        let mut draw_calls = 0u32;
        let draw_span = |commands: &mut Vec<Command>,
                         span: UiSpan,
                         previous: &mut Option<Option<(i32, i32, u32, u32)>>,
                         draw_calls: &mut u32| {
            let (first_index, count, scissor) = span;
            let scissor = scissor.unwrap_or((0, 0, width, height));
            // Only emit when it differs: a redundant `SetScissor` between
            // draws with the same rect is pure driver work.
            if *previous != Some(Some(scissor)) {
                commands.push(Command::SetScissor(crate::types::Scissor {
                    offset: Offset2D {
                        x: scissor.0,
                        y: scissor.1,
                    },
                    extent: Extent2D {
                        width: scissor.2,
                        height: scissor.3,
                    },
                }));
                *previous = Some(Some(scissor));
            }
            commands.push(Command::DrawIndexed {
                index_count: count,
                instance_count: 1,
                first_index,
                vertex_offset: 0,
                first_instance: 0,
            });
            *draw_calls += 1;
        };

        // The three streams are separate only because they use different
        // pipelines; they are drawn back in the order the commands were
        // issued. Drawing "all geometry, then all text, then all images"
        // ignored the UiCommand order: a menu's image background landed on
        // top of its labels, a HUD texture covered the objectives and a panel
        // drawn after a text run went underneath it.
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Bound {
            Nothing,
            Geometry,
            Text,
            Image(usize),
        }
        let mut image_runs: Vec<(usize, OrderedSpan)> = Vec::new();
        for (group, (_, spans)) in image_groups.iter().enumerate() {
            for &(order, span) in spans {
                image_runs.push((group, (order, span)));
            }
        }
        let runs = merged_runs(&geometry_spans, &text_spans, &image_runs);

        let text_target = match (
            gpu.text_pipeline.as_ref(),
            gpu.text_descriptor_set.as_ref(),
            self.atlas.as_ref(),
        ) {
            (Some(pipeline), Some(set), Some(_)) => Some((pipeline, set)),
            _ => None,
        };
        // Prefer the full-colour image pipeline. Fall back to the text
        // (coverage) pipeline for callers that never loaded an image shader,
        // which is what every caller did before images had their own stage.
        let image_pipeline = gpu.image_pipeline.as_ref().or(gpu.text_pipeline.as_ref());
        let mut previous: Option<Option<(i32, i32, u32, u32)>> = None;
        let mut bound = Bound::Nothing;
        for (_, run) in runs {
            match run {
                UiRun::Geometry(span) => {
                    if bound != Bound::Geometry {
                        commands.push(Command::BindGraphicsPipeline(gpu.pipeline.clone()));
                        commands.push(Command::BindDescriptorSets {
                            pipeline: gpu.pipeline.clone(),
                            first_set: 0,
                            sets: vec![gpu.descriptor_set.clone()],
                        });
                        bind_buffers(&mut commands);
                        previous = None;
                        bound = Bound::Geometry;
                    }
                    draw_span(&mut commands, span, &mut previous, &mut draw_calls);
                }
                UiRun::Text(span) => {
                    let Some((pipeline, set)) = text_target else {
                        // Unreachable in practice: `build` only emits text
                        // batches when an atlas and a text pipeline both
                        // exist. Dropped rather than drawn with the
                        // untextured pipeline, which would show every glyph
                        // as a solid block.
                        eprintln!("[ui] text geometry without a pipeline or atlas; dropped");
                        continue;
                    };
                    if bound != Bound::Text {
                        // Descriptors written before the long-lived `gpu` borrow (Bug №835).
                        commands.push(Command::BindGraphicsPipeline(pipeline.clone()));
                        commands.push(Command::BindDescriptorSets {
                            pipeline: pipeline.clone(),
                            first_set: 0,
                            sets: vec![set.clone()],
                        });
                        bind_buffers(&mut commands);
                        previous = None;
                        bound = Bound::Text;
                    }
                    draw_span(&mut commands, span, &mut previous, &mut draw_calls);
                }
                UiRun::Image(group, span) => {
                    let Some(pipeline) = image_pipeline else {
                        // Same reasoning as the text arm: image geometry
                        // without a textured pipeline has nowhere to go.
                        eprintln!("[ui] image geometry without a textured pipeline; dropped");
                        continue;
                    };
                    if bound != Bound::Image(group) {
                        let (set, _) = &image_groups[group];
                        commands.push(Command::BindGraphicsPipeline(pipeline.clone()));
                        commands.push(Command::BindDescriptorSets {
                            pipeline: pipeline.clone(),
                            first_set: 0,
                            sets: vec![set.clone()],
                        });
                        bind_buffers(&mut commands);
                        previous = None;
                        bound = Bound::Image(group);
                    }
                    draw_span(&mut commands, span, &mut previous, &mut draw_calls);
                }
            }
        }

        // Keyed on whether a render pass was actually *opened*, not on whether a
        // target handle was supplied.
        //
        // An earlier refactor briefly tested a target option that had become
        // permanently `None`, so `EndRenderPass` was never emitted. The render
        // pass stayed open, which makes `vkEndCommandBuffer` invalid
        // (VUID-00060), so the driver discarded the entire command buffer —
        // every draw in the frame vanished, with no error unless validation was
        // running. It was not.
        if framebuffer.is_some() {
            commands.push(Command::EndRenderPass);
        }
        if self.config.debug_label {
            commands.push(Command::EndDebugLabel);
        }

        // One-shot command dump, gated so it never spams a running frame loop.
        // Validation reported `VUID-vkCmdDrawIndexed-renderpass` in the windowed
        // path — the draw landed outside an active render pass — and the recorded
        // order is the only way to tell a misplaced Begin/End from a missing one.
        if std::env::var_os("UI_SPIKE_DUMP").is_some()
            && !DUMP_ORDER_DONE.swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            let names: Vec<&str> = commands.iter().map(command_name).collect();
            eprintln!("[ui] recorded order: {names:?}");
        }

        for command in commands {
            if !encoder.record(command) {
                return Err(UiError::BackendError(
                    "the command encoder rejected a UI command: it is not recording".into(),
                ));
            }
        }

        self.stats = UiRenderStats {
            commands_processed: build.commands,
            elements_rendered: build.elements,
            vertices: vertex_count as u32,
            triangles: (index_count / 3) as u32,
            batches: (geometry_spans.len() + text_spans.len()) as u32,
            draw_calls,
            skipped: build.skipped,
        };
        self.frame_number += 1;
        Ok(true)
    }

    /// Grow the vertex and index buffers if this frame does not fit.
    ///
    /// Growth is checked once, before uploading, and doubles until the frame
    /// fits. Reallocating mid-record would leave the bound buffers sized for
    /// part of the frame.
    fn upload_geometry(&mut self, vertex_count: usize, index_count: usize) -> UiResult<()> {
        let needs_vertex = vertex_count > self.gpu.as_ref().map_or(0, |g| g.vertex_capacity);
        let needs_index = index_count > self.gpu.as_ref().map_or(0, |g| g.index_capacity);
        if !needs_vertex && !needs_index {
            return Ok(());
        }

        let old = self.gpu.take().ok_or(UiError::RendererNotInitialized)?;
        let vertex_capacity = grow(old.vertex_capacity, vertex_count, MIN_VERTEX_CAPACITY);
        let index_capacity = grow(old.index_capacity, index_count, MIN_INDEX_CAPACITY);

        let (vertex_buffer, index_buffer) =
            match self.build_buffers(vertex_capacity, index_capacity) {
                Ok(buffers) => buffers,
                Err(e) => {
                    // The old buffers are still valid: put the working set
                    // back. Leaving `gpu` at None made every later record fail
                    // with RendererNotInitialized for the rest of the session,
                    // and leaked the objects the old set owned.
                    self.gpu = Some(old);
                    return Err(e);
                }
            };
        // Release replaced buffers now; dropping handles would leak backend objects.
        self.device.release_buffer(&old.vertex_buffer);
        self.device.release_buffer(&old.index_buffer);
        self.gpu = Some(UiGpu {
            vertex_buffer,
            index_buffer,
            vertex_capacity,
            index_capacity,
            ..old
        });
        // New buffers are empty; force reupload on next draw.
        self.last_geometry_hash = None;
        Ok(())
    }
}

fn hash_geometry(vertices: &[UiVertex], indices: &[u32]) -> u64 {
    let mut hasher = DefaultHasher::new();
    vertices.len().hash(&mut hasher);
    indices.len().hash(&mut hasher);
    // UiVertex is #[repr(C)] POD (f32 fields only, no padding). Hash raw bytes for speed.
    let vbytes = unsafe {
        std::slice::from_raw_parts(
            vertices.as_ptr() as *const u8,
            std::mem::size_of_val(vertices),
        )
    };
    hasher.write(vbytes);
    let ibytes = unsafe {
        std::slice::from_raw_parts(
            indices.as_ptr() as *const u8,
            std::mem::size_of_val(indices),
        )
    };
    hasher.write(ibytes);
    hasher.finish()
}

pub(super) fn grow(current: usize, needed: usize, minimum: usize) -> usize {
    let mut capacity = current.max(minimum);
    while capacity < needed {
        capacity = capacity.saturating_mul(2);
    }
    capacity
}

/// One-shot gate for the `UI_SPIKE_DUMP` command-order dump.
static DUMP_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// One-shot gate for the `UI_SPIKE_DUMP` command-order dump.
static DUMP_ORDER_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A short label for a recorded command, used only by the debug dump.
fn command_name(command: &Command) -> &'static str {
    match command {
        Command::BeginRenderPass(info) => {
            // The backend honours `render_area` whenever it is non-zero, and
            // rasterisation outside it is discarded outright - so a wrong rect is
            // a silent full-frame wipe, not an error.
            eprintln!(
                "[ui] BeginRenderPass area=({},{} {}x{}) clears={:?}",
                info.render_area.offset.x,
                info.render_area.offset.y,
                info.render_area.extent.width,
                info.render_area.extent.height,
                info.clear_values.len()
            );
            "BeginRenderPass"
        }
        Command::EndRenderPass => "EndRenderPass",
        Command::NextSubpass => "NextSubpass",
        Command::BindGraphicsPipeline(_) => "BindGraphicsPipeline",
        Command::BindDescriptorSets { .. } => "BindDescriptorSets",
        Command::BindVertexBuffers { .. } => "BindVertexBuffers",
        Command::BindIndexBuffer { .. } => "BindIndexBuffer",
        Command::SetViewport(_) => "SetViewport",
        Command::SetScissor(_) => "SetScissor",
        Command::DrawIndexed { .. } => "DrawIndexed",
        Command::Draw { .. } => "Draw",
        Command::PipelineBarrier(_) => "PipelineBarrier",
        Command::BeginDebugLabel { .. } => "BeginDebugLabel",
        Command::EndDebugLabel => "EndDebugLabel",
        _ => "other",
    }
}
