//! Command submission and the command-building entry points (compute
//! dispatch and direct framebuffer draws).

use super::VulkanLogicalDeviceResource;
use crate::backend::vulkan::record;
use crate::command::pass::render::Framebuffer;
use crate::descriptor::DescriptorSet;
use crate::error::{RhiError, RhiResult};
use crate::pipeline::compute::ComputePipeline;
use crate::pipeline::GraphicsPipeline;
use crate::resource::Buffer;
use crate::types::{ClearValue, Extent2D, IndexType, Offset2D, Rect2D, Viewport};
use ash::vk;
use ash::vk::Handle;

impl VulkanLogicalDeviceResource {
    pub(super) fn dispatch_compute(
        &self,
        pipeline: &ComputePipeline,
        sets: &[&DescriptorSet],
        group_count_x: u32,
        group_count_y: u32,
        group_count_z: u32,
    ) -> RhiResult<()> {
        let Some(backend) = pipeline.backend() else {
            return Err(RhiError::BackendError(
                "compute pipeline has no GPU backing".into(),
            ));
        };
        let vk_pipeline = vk::Pipeline::from_raw(backend.handle);
        let vk_layout = vk::PipelineLayout::from_raw(backend.memory);
        let vk_sets: Option<Vec<vk::DescriptorSet>> = sets
            .iter()
            .map(|s| s.backend().map(|g| vk::DescriptorSet::from_raw(g.handle)))
            .collect();
        let vk_sets = vk_sets.ok_or_else(|| {
            RhiError::BackendError("bound descriptor set has no GPU backing".into())
        })?;

        self.submit_one_shot(|cb| {
            // SAFETY: cb valid and in recording state (owned by this device); vk_pipeline/vk_layout/
            // vk_sets are live handles created on this device; barrier describes compute->compute/transfer hazard.
            unsafe {
                self.device
                    .cmd_bind_pipeline(cb, vk::PipelineBindPoint::COMPUTE, vk_pipeline);
                if !vk_sets.is_empty() {
                    self.device.cmd_bind_descriptor_sets(
                        cb,
                        vk::PipelineBindPoint::COMPUTE,
                        vk_layout,
                        0,
                        &vk_sets,
                        &[],
                    );
                }
                self.device
                    .cmd_dispatch(cb, group_count_x, group_count_y, group_count_z);
                let barrier = vk::MemoryBarrier {
                    src_access_mask: vk::AccessFlags::SHADER_WRITE,
                    dst_access_mask: vk::AccessFlags::SHADER_READ | vk::AccessFlags::TRANSFER_READ,
                    ..Default::default()
                };
                self.device.cmd_pipeline_barrier(
                    cb,
                    vk::PipelineStageFlags::COMPUTE_SHADER,
                    vk::PipelineStageFlags::COMPUTE_SHADER | vk::PipelineStageFlags::TRANSFER,
                    vk::DependencyFlags::empty(),
                    &[barrier],
                    &[],
                    &[],
                );
            }
            Ok(())
        })
    }

    pub(super) fn submit_commands(
        &self,
        commands: &[crate::command::commands::Command],
    ) -> RhiResult<()> {
        if commands.is_empty() {
            return Err(RhiError::BackendError(
                "refusing to submit an empty command list: the recording produced nothing, \
                 which almost always means the encoder dropped the commands"
                    .into(),
            ));
        }
        // Record FIRST, note AFTER: the note is a statement about the future
        // (see `note_layout_transitions`), and a barrier that asks the tracker
        // for its old layout during recording must see the state as it was
        // before this frame, not the one this very frame is about to produce.
        let result = self.submit_frame(|cb| record::record(self, cb, commands));
        if result.is_ok() {
            self.note_layout_transitions(commands);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_framebuffer_indexed(
        &self,
        framebuffer: &Framebuffer,
        pipeline: &GraphicsPipeline,
        sets: &[&DescriptorSet],
        vertex_buffer: Option<(&Buffer, u32)>,
        index_buffer: Option<(&Buffer, u32)>,
        index_type: IndexType,
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
        index_count: u32,
        first_index: u32,
        vertex_offset: i32,
        clear_values: &[ClearValue],
    ) -> RhiResult<()> {
        // Bug №203/№248: this used to inline every `cmd_*` call here, which
        // left `CommandEncoder` recording a list nothing could replay — the RHI
        // command path was decorative and this function was the only real
        // implementation. It now builds the command list and hands it to the
        // same translator any other caller would use, so there is one
        // implementation rather than two that can drift.
        let width = framebuffer.desc().width.max(1);
        let height = framebuffer.desc().height.max(1);

        let mut commands: Vec<crate::command::commands::Command> =
            Vec::with_capacity(8 + usize::from(index_buffer.is_some()));

        commands.push(crate::command::commands::Command::BeginRenderPass(
            crate::command::pass::render::RenderPassBeginInfo {
                render_pass: framebuffer.desc().render_pass.clone(),
                framebuffer: framebuffer.clone(),
                render_area: Rect2D {
                    offset: Offset2D { x: 0, y: 0 },
                    extent: Extent2D { width, height },
                },
                clear_values: clear_values.to_vec(),
            },
        ));

        commands.push(crate::command::commands::Command::BindGraphicsPipeline(
            pipeline.clone(),
        ));

        commands.push(crate::command::commands::Command::SetViewport(Viewport {
            x: 0.0,
            y: 0.0,
            width: width as f32,
            height: height as f32,
            min_depth: 0.0,
            max_depth: 1.0,
        }));
        commands.push(crate::command::commands::Command::SetScissor(Rect2D {
            offset: Offset2D { x: 0, y: 0 },
            extent: Extent2D { width, height },
        }));

        if !sets.is_empty() {
            commands.push(crate::command::commands::Command::BindDescriptorSets {
                pipeline: pipeline.clone(),
                first_set: 0,
                sets: sets.iter().map(|s| (*s).clone()).collect(),
            });
        }

        if let Some((buffer, offset)) = vertex_buffer {
            commands.push(crate::command::commands::Command::BindVertexBuffers {
                first_binding: 0,
                buffers: vec![(buffer.clone(), offset as u64)],
            });
        }
        if let Some((buffer, offset)) = index_buffer {
            commands.push(crate::command::commands::Command::BindIndexBuffer {
                buffer: buffer.clone(),
                offset: offset as u64,
                index_type,
            });
        }

        if index_buffer.is_some() {
            commands.push(crate::command::commands::Command::DrawIndexed {
                index_count,
                instance_count,
                first_index,
                vertex_offset,
                first_instance,
            });
        } else {
            commands.push(crate::command::commands::Command::Draw {
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
            });
        }

        commands.push(crate::command::commands::Command::EndRenderPass);

        // Bug #643: a legacy direct draw is one-shot work. It has no
        // presentation of its own, so it must not take the frame's semaphores
        // — the same rule every other one-shot path follows.
        let result = self.submit_one_shot(|cb| record::record(self, cb, &commands));
        // A render pass moves its attachments to their `final_layout`; the
        // tracker learns that only after the submit succeeded.
        if result.is_ok() {
            self.note_layout_transitions(&commands);
        }
        result
    }
}
