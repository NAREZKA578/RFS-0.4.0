//! Command submission, drawing and compute dispatch for the D3D12 device.

use super::*;

impl D3D12Device {
    pub(super) fn as_raw(&self) -> *const () {
        (self.device.0.as_raw()) as *const ()
    }

    pub(super) fn backend_type(&self) -> GraphicsApi {
        GraphicsApi::Direct3D12
    }

    /// The M2 seam (Баг№706): recorded `Command`s replay on a real graphics
    /// command list. Same sequential shape the copy paths own (a one-allocator
    /// reset, record, close, `ExecuteCommandLists`, fence wait) — a recorded
    /// list and a copy are one path here until a frame ring replaces the
    /// waits. The translation itself lives in `record.rs`, next to the
    /// D3D11/Vulkan translators.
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
        // D4: temporary RTV/DSV slots are only released after the submit.
        // The clear descriptor is read by the GPU when the list executes, so
        // rewinding at record time let a second clear in the same list
        // overwrite the first clear's descriptor before it ran. Collecting
        // them here and rewinding after `submit_sequential` (which waits for
        // the GPU) keeps every slot alive for exactly as long as it is read.
        let mut deferred: Vec<(super::super::descriptor::DescriptorKind, usize)> = Vec::new();
        let outcome = self.submit_tracked(|list, tracker| {
            super::super::record::record(list, self, tracker, commands, &mut deferred)
        });
        for (kind, slot) in deferred {
            self.heaps.rewind(kind, slot, 1);
        }
        // D2: the tracker a successfully recorded list ended with is committed
        // by `submit_tracked` only once the list actually executed; a failed
        // Close leaves the device's belief untouched.
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_framebuffer_indexed(
        &self,
        framebuffer: &Framebuffer,
        pipeline: &crate::pipeline::GraphicsPipeline,
        sets: &[&crate::descriptor::DescriptorSet],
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
        let desc = framebuffer.desc();
        let mut commands = vec![Command::BeginRenderPass(RenderPassBeginInfo {
            render_pass: desc.render_pass.clone(),
            framebuffer: framebuffer.clone(),
            render_area: Rect2D {
                offset: Offset2D { x: 0, y: 0 },
                extent: Extent2D {
                    width: desc.width,
                    height: desc.height,
                },
            },
            clear_values: clear_values.to_vec(),
        })];
        commands.push(Command::BindGraphicsPipeline(pipeline.clone()));
        if !sets.is_empty() {
            commands.push(Command::BindDescriptorSets {
                pipeline: pipeline.clone(),
                first_set: 0,
                sets: sets.iter().map(|set| (*set).clone()).collect(),
            });
        }
        if let Some((buffer, slot)) = vertex_buffer {
            commands.push(Command::BindVertexBuffers {
                first_binding: slot,
                buffers: vec![(buffer.clone(), 0)],
            });
        }
        if let Some((buffer, _slot)) = index_buffer {
            commands.push(Command::BindIndexBuffer {
                buffer: buffer.clone(),
                offset: 0,
                index_type,
            });
        }
        if index_buffer.is_some() {
            commands.push(Command::DrawIndexed {
                index_count,
                instance_count,
                first_index,
                vertex_offset,
                first_instance,
            });
        } else {
            commands.push(Command::Draw {
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
            });
        }
        commands.push(Command::EndRenderPass);
        self.submit_commands(&commands)
    }

    pub(super) fn dispatch_compute(
        &self,
        pipeline: &crate::pipeline::compute::ComputePipeline,
        sets: &[&crate::descriptor::DescriptorSet],
        group_count_x: u32,
        group_count_y: u32,
        group_count_z: u32,
    ) -> RhiResult<()> {
        let Some(backend) = pipeline.backend() else {
            return Err(RhiError::BackendError(
                "compute pipeline has no GPU backing".into(),
            ));
        };
        let entry = match self.lookup(backend.handle, "compute pipeline")? {
            D3DObject::ComputePipeline(entry) => entry,
            _ => {
                return Err(RhiError::InternalError(
                    "a compute pipeline handle lost its kind".into(),
                ))
            }
        };
        // One entry per set, in the caller's order: the root parameter is the
        // set's original index. An empty set (one that uses neither heap) must
        // leave a hole, not shift every later table down one parameter.
        let mut planned: Vec<Option<(super::super::descriptor::DescriptorKind, usize)>> =
            Vec::with_capacity(sets.len());
        for set in sets {
            let Some(set_gpu) = set.backend() else {
                return Err(RhiError::BackendError(
                    "bound descriptor set has no GPU backing".into(),
                ));
            };
            let set_entry = self.set_entry(set_gpu.handle)?;
            planned.push(if let Some(base) = set_entry.block_base() {
                Some((super::super::descriptor::DescriptorKind::CbvSrvUav, base))
            } else {
                set_entry
                    .sampler_block_base()
                    .map(|base| (super::super::descriptor::DescriptorKind::Sampler, base))
            });
        }
        let plan = root_table_plan(&planned);
        self.submit_sequential(|list| {
            // SAFETY: the list is freshly reset and recording; every bound
            // object is a live device object and the tables point into the
            // shader-visible heaps the same device owns.
            unsafe {
                list.SetDescriptorHeaps(&[
                    Some(self.heaps.cbv_srv_uav_heap().clone()),
                    Some(self.heaps.sampler_heap().clone()),
                ]);
                list.SetComputeRootSignature(&entry.root_signature.0);
                list.SetPipelineState(&entry.pso.0);
                for (parameter, (kind, base), _set_index) in &plan {
                    let table = self.heaps.gpu(*kind, *base)?;
                    list.SetComputeRootDescriptorTable(*parameter, table);
                }
                list.Dispatch(group_count_x, group_count_y, group_count_z);
            }
            Ok(())
        })
    }
}

/// Plan the compute root-table binds of a list of descriptor sets.
///
/// Each entry is `(root parameter, (heap kind, heap block base), set index)`.
/// The parameter is the set's original index: a set that binds neither heap
/// (an empty layout) leaves a hole instead of shifting every later table onto
/// the wrong parameter.
pub(crate) fn root_table_plan<T: Copy>(
    sets: &[Option<(T, usize)>],
) -> Vec<(u32, (T, usize), usize)> {
    sets.iter()
        .enumerate()
        .filter_map(|(index, plan)| plan.map(|plan| (index as u32, plan, index)))
        .collect()
}
