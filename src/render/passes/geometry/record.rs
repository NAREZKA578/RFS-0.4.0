//! Command recording: the `RenderPass` implementation of the geometry pass.

use std::collections::HashMap;

use crate::render::core::RenderContext;
use crate::render::graph::node::{PassDependency, PassOutcome, RenderPass};
use crate::render::graph::resource::GraphResource;
use crate::render::scene::components::MaterialComponent;
use crate::render::scene::Scene;
use crate::rhi::command::commands::Command;
use crate::rhi::command::pass::render::RenderPassBeginInfo;
use crate::rhi::{CommandEncoder, Extent2D, Offset2D, Rect2D, Viewport};

use super::uniforms::CLEAR_COLOR;
use super::GeometryPass;

impl RenderPass for GeometryPass {
    fn name(&self) -> &str {
        &self.name
    }

    fn dependencies(&self) -> &[PassDependency] {
        &self.dependencies
    }

    fn outputs(&self) -> &[String] {
        &self.outputs
    }

    fn is_enabled(&self) -> bool {
        self.enabled && self.state.is_some()
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn execute(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &mut RenderContext,
        scene: &mut Scene,
        resources: &HashMap<String, GraphResource>,
    ) -> PassOutcome {
        // Bug №653: the pass reports what it did, so the graph can tell "was
        // called" from "contributed to the frame". Every early exit below
        // names its reason, because a name on the list cannot tell "no items"
        // from "no framebuffer".
        //
        // Held only for the duration of recording: the state is shared with the
        // caller, and holding the lock across the graph's other passes would
        // serialise them behind this one for no reason.
        let Some(shared) = self.state.as_ref() else {
            eprintln!("[geometry] early exit: state is None");
            return PassOutcome::skipped("state is None");
        };
        let Ok(mut state) = shared.lock() else {
            eprintln!("[geometry] early exit: state lock poisoned");
            return PassOutcome::skipped("state lock poisoned");
        };
        // The sky is not an item: a pass that has the sky pipeline still has
        // something to draw with an empty item list (forward+ mode leaves
        // geometry only the sky).
        if state.items.is_empty() && self.sky_pipeline.is_none() {
            eprintln!("[geometry] early exit: no items");
            return PassOutcome::skipped("no items");
        }
        // Bug #802: auto-wire cluster buffers from graph resources on the active
        // production geometry presentation path. GeometryPass does not yet consume
        // clusters in its shaders, but holding the handles makes producer->consumer
        // wiring real on this path; full end-to-end consumption remains residual.
        if state.cluster_lights_buffer.is_none() || state.cluster_indices_buffer.is_none() {
            let lights = resources
                .get("cluster_lights")
                .and_then(|r| r.buffer.clone());
            let indices = resources
                .get("clusters")
                .or_else(|| resources.get("cluster_indices"))
                .and_then(|r| r.buffer.clone());
            let counts = resources
                .get("cluster_counts")
                .and_then(|r| r.buffer.clone());
            if let (Some(lights), Some(indices)) = (lights, indices) {
                state.cluster_lights_buffer = Some(lights);
                state.cluster_indices_buffer = Some(indices);
                if state.cluster_counts_buffer.is_none() {
                    state.cluster_counts_buffer = counts;
                }
            }
        }
        let Some(framebuffer) = Self::resolve_target(&mut state, context, resources) else {
            eprintln!(
                "[geometry] early exit: resolve_target failed \
                 (image_index={}, presentation_format={:?}, resolution={}x{})",
                context.swapchain_image_index,
                context.presentation_format,
                context.resolution.width,
                context.resolution.height
            );
            return PassOutcome::skipped("no target framebuffer");
        };
        let framebuffer = framebuffer.clone();

        // The target size is read from the live framebuffer every frame, never from
        // state captured at `create`. Three reasons, all learned the hard way:
        //
        //  - A size fixed at creation is wrong as soon as the window resizes or
        //    the window moves to a monitor with another scale factor. The window
        //    is created with a *logical* size while the swapchain holds *physical*
        //    pixels, so at 125% scaling a 1280x720 window yields a 1600x900
        //    swapchain and a frozen 1280x720 viewport covers only the corner.
        //  - The extent has to be the one the framebuffer was built from, or the
        //    viewport and the attachments disagree. The framebuffer's own
        //    descriptor is exactly that size, and it is the same value
        //    `record.rs` falls back to when no render area was recorded, so the
        //    two agree by construction.
        //  - Offscreen rendering has no presentation extent and a headless
        //    context may have no resolution either, so those cannot be the
        //    primary source: a pass that trusted them drew nothing at all.
        let desc = framebuffer.desc();
        let (fb_width, fb_height) = (desc.width, desc.height);
        let extent = context.presentation_extent;
        let (width, height) = if fb_width != 0 && fb_height != 0 {
            (fb_width, fb_height)
        } else if extent.width != 0 && extent.height != 0 {
            (extent.width, extent.height)
        } else {
            (context.resolution.width, context.resolution.height)
        };
        if width == 0 || height == 0 {
            // Nothing to draw into. Recording a zero-sized viewport would be
            // meaningless at best, and a framebuffer whose attachments are
            // zero-sized cannot be created at all.
            eprintln!(
                "[geometry] early exit: no drawable extent (framebuffer {fb_width}x{fb_height}, \
                 presentation {}x{}, resolution {}x{})",
                extent.width, extent.height, context.resolution.width, context.resolution.height
            );
            return PassOutcome::skipped("no drawable extent");
        }

        let mut commands = std::mem::take(&mut self.command_scratch);
        commands.clear();
        // Begin+viewport+scissor+end = 4, sky = 3 when present, per item up to 5
        // (bind pipeline + bind sets + bind VB + bind IB + draw indexed).
        let sky_cmds = if self.sky_pipeline.is_some() { 3 } else { 0 };
        commands.reserve(4 + sky_cmds + state.items.len() * 5 + 1);
        // One clear value per attachment, in attachment order. A depth
        // attachment with a clear load operation but no matching clear value
        // is invalid, so the depth attachment needs one too: far plane, which
        // makes every fragment pass the `Less` test on the first frame.
        let has_depth = Self::render_pass_has_depth(&state.render_pass);
        let mut clear_values = Vec::with_capacity(if has_depth { 2 } else { 1 });
        clear_values.push(crate::rhi::ClearValue::color(
            CLEAR_COLOR[0],
            CLEAR_COLOR[1],
            CLEAR_COLOR[2],
            1.0,
        ));
        if has_depth {
            clear_values.push(crate::rhi::ClearValue::depth_stencil(1.0, 0));
        }
        commands.push(Command::BeginRenderPass(RenderPassBeginInfo {
            render_pass: state.render_pass.clone(),
            framebuffer: framebuffer.clone(),
            render_area: Rect2D {
                offset: Offset2D { x: 0, y: 0 },
                extent: Extent2D { width, height },
            },
            // Mid grey, so an unlit surface is distinguishable from a cleared
            // black one.
            clear_values,
        }));

        commands.push(Command::SetViewport(Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));
        commands.push(Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D { width, height },
        }));

        // The sky is one fullscreen triangle drawn before every item. It has
        // no vertex buffer and no depth state, so the items below simply paint
        // over it; the water is opaque in this slice, so no blending is
        // involved either. It borrows item zero's descriptor set: the sky only
        // reads the camera basis, which every item's uniform buffer carries.
        if let Some(sky) = self.sky_pipeline.as_ref() {
            if let Some(descriptor_set) = state.descriptor_sets.first() {
                commands.push(Command::BindGraphicsPipeline(sky.clone()));
                commands.push(Command::BindDescriptorSets {
                    pipeline: sky.clone(),
                    first_set: 0,
                    sets: vec![descriptor_set.clone()],
                });
                commands.push(Command::Draw {
                    vertex_count: 3,
                    instance_count: 1,
                    first_vertex: 0,
                    first_instance: 0,
                });
            }
        }

        // Water is drawn after every solid, even though this slice writes it
        // as an opaque surface: the submerged part of a hull must be covered
        // by the water in front of it. Sorting here, rather than in
        // `items_for_scene`, keeps one draw order for both the water-aware and
        // the plain geometry constructors. The sort is stable, so two water
        // items keep the scene's order.
        let mut draw_order = std::mem::take(&mut state.draw_order);
        draw_order.clear();
        draw_order.extend(state.items.iter().enumerate().map(|(index, item)| {
            let is_water = item
                .entity_id
                .and_then(|id| scene.get_entity(id))
                .and_then(|entity| entity.get_component::<MaterialComponent>())
                .is_some_and(|material| material.get_water().is_some());
            (index, is_water)
        }));
        draw_order.sort_by_key(|(_, is_water)| *is_water);

        // Bug №654: the descriptor set is bound **per item**, immediately
        // before that item's draw.
        //
        // It used to be bound once for the whole pass, and the set pointed at
        // one uniform buffer holding one MVP — so every item was drawn with
        // the same matrix and `GeometryItem::model` was inert. The model
        // matrix is part of the MVP now, and the MVP lives in the item's own
        // uniform buffer, so the set has to change with the item.
        let mut bound_water: Option<bool> = None;
        for &(index, is_water) in &draw_order {
            let item = &state.items[index];
            let Some(descriptor_set) = state.descriptor_sets.get(index) else {
                crate::error!(
                    "geometry",
                    "no descriptor set for item {:?}: the pass has {} sets for {} items",
                    item.name,
                    state.descriptor_sets.len(),
                    state.items.len()
                );
                continue;
            };

            // A scene can mark water without the pass having a water shader —
            // the plain `create` constructors and the examples do exactly
            // that. Fall back to the geometry pipeline rather than skipping
            // the item.
            let (pipeline, water) = if is_water {
                if let Some(water_pipeline) = self.water_pipeline.as_ref() {
                    (water_pipeline.clone(), true)
                } else {
                    (state.pipeline.clone(), false)
                }
            } else {
                (state.pipeline.clone(), false)
            };
            if bound_water != Some(water) {
                commands.push(Command::BindGraphicsPipeline(pipeline.clone()));
                bound_water = Some(water);
            }

            commands.push(Command::BindDescriptorSets {
                pipeline: pipeline.clone(),
                first_set: 0,
                sets: vec![descriptor_set.clone()],
            });
            commands.push(Command::BindVertexBuffers {
                first_binding: 0,
                buffers: vec![((*item.vertex_buffer).clone(), 0)],
            });
            commands.push(Command::BindIndexBuffer {
                buffer: (*item.index_buffer).clone(),
                offset: 0,
                // The item carries the *render layer's* index type, which
                // includes 8-bit; the RHI has no such type, so such a mesh is
                // skipped rather than bound with the wrong stride — the
                // geometry would be read at the wrong offsets.
                index_type: match item.index_type {
                    crate::render::meshes::IndexType::U16 => crate::rhi::IndexType::U16,
                    crate::render::meshes::IndexType::U32 => crate::rhi::IndexType::U32,
                    crate::render::meshes::IndexType::U8 => {
                        crate::warn!("geometry", "{}: 8-bit indices are not supported", item.name);
                        continue;
                    }
                },
            });
            commands.push(Command::DrawIndexed {
                index_count: item.index_count,
                instance_count: 1,
                first_index: 0,
                vertex_offset: 0,
                first_instance: 0,
            });
        }
        state.draw_order = draw_order;

        commands.push(Command::EndRenderPass);

        let mut record_failed = false;
        for command in commands.drain(..) {
            // `record` reports whether the command was kept; a rejected one
            // means the encoder is not recording, which is a programming error
            // rather than something to retry.
            if !encoder.record(command) {
                crate::error!(
                    "geometry",
                    "a command was rejected: the encoder is not recording"
                );
                record_failed = true;
                break;
            }
        }
        if record_failed {
            commands.clear();
            self.command_scratch = commands;
            return PassOutcome::skipped("the encoder rejected a command");
        }
        self.command_scratch = commands;
        PassOutcome::recorded()
    }
}
