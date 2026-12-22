//! Command submission and recording: compute dispatch, the recorded draw,
//! and the idle wait that polls an event query through the raw `HRESULT`.

use crate::command::commands::Command;
use crate::command::pass::render::{Framebuffer, RenderPassBeginInfo};
use crate::descriptor::DescriptorSet;
use crate::error::{RhiError, RhiResult};
use crate::pipeline::compute::ComputePipeline;
use crate::pipeline::graphics::GraphicsPipeline;
use crate::resource::Buffer;
use crate::types::{ClearValue, Extent2D, IndexType, Offset2D, Rect2D};

use windows::core::{Interface, HRESULT};
use windows::Win32::Foundation::S_FALSE;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Asynchronous, ID3D11Query, D3D11_QUERY_DESC, D3D11_QUERY_EVENT,
};

use super::{D3D11Device, D3DObject};

impl D3D11Device {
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
        let cs = self.with_object(backend.handle, "compute pipeline", |object| {
            let D3DObject::ComputePipeline(entry) = object else {
                return Err(RhiError::InternalError(
                    "a compute pipeline handle lost its kind".into(),
                ));
            };
            Ok(entry.cs.clone())
        })?;
        let ctx = &self.context.0;
        unsafe {
            ctx.CSSetShader(Some(&cs.0), None);
            for set in sets {
                let Some(set_gpu) = set.backend() else {
                    return Err(RhiError::BackendError(
                        "bound descriptor set has no GPU backing".into(),
                    ));
                };
                let writes = self.sets.lock().unwrap();
                let Some(list) = writes.get(&set_gpu.handle) else {
                    continue;
                };
                for write in list {
                    self.bind_compute_slot(ctx, write)?;
                }
            }
            ctx.Dispatch(group_count_x, group_count_y, group_count_z);
        }
        Ok(())
    }

    pub(super) fn wait_idle(&self) -> RhiResult<()> {
        let context = &self.context.0;
        unsafe { context.Flush() };

        // The idle claim is only as good as its measurement. `Flush` only says
        // the driver accepted the batch; the GPU can still be running it. An
        // event query issued after the flush fires exactly when all queued
        // work has drained (D3D11 completes event queries in submission
        // order), so polling it turns "accepted" into "finished".
        let desc = D3D11_QUERY_DESC {
            Query: D3D11_QUERY_EVENT,
            MiscFlags: 0,
        };
        let mut query: Option<ID3D11Query> = None;
        unsafe { self.device.0.CreateQuery(&desc, Some(&mut query)) }.map_err(|e| {
            RhiError::InternalError(format!("d3d11 wait_idle: create event query: {e}"))
        })?;
        let query = query.ok_or_else(|| {
            RhiError::InternalError("d3d11 wait_idle: no event query returned".into())
        })?;
        let asynchronous: &ID3D11Asynchronous = &query;
        unsafe { context.End(asynchronous) };

        // The `windows` shim flattens `GetData`'s `HRESULT` onto a `Result`,
        // which erases exactly the distinction this wait lives on: `S_OK`
        // ("idle") and `S_FALSE` ("still working") are both successes. The
        // raw vtable call keeps the `HRESULT`, so pending can never read as
        // done (bug №740).
        let mut polls: u32 = 0;
        loop {
            let hr: HRESULT = unsafe {
                (Interface::vtable(context).GetData)(
                    context.as_raw(),
                    asynchronous.as_raw(),
                    core::ptr::null_mut(),
                    0,
                    0,
                )
            };
            match event_query_state(hr) {
                EventQueryState::Ready => return Ok(()),
                EventQueryState::Failed => {
                    return Err(RhiError::InternalError(format!(
                        "d3d11 wait_idle: event query failed: {hr:?}"
                    )))
                }
                EventQueryState::Pending => {}
            }
            polls += 1;
            if polls < 64 {
                core::hint::spin_loop();
            } else if polls < 1024 {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }

    pub(super) fn submit_commands(&self, commands: &[Command]) -> RhiResult<()> {
        let mut recorder = crate::backend::d3d11::record::Recorder::new();
        for command in commands {
            recorder.execute(self, command)?;
        }
        Ok(())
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
}

/// The three outcomes `GetData` can report for an event query.
///
/// Keeping the raw `HRESULT` language in one classifier is the guard for the
/// wait itself: `S_FALSE` ("the event has not fired yet") must never flatten
/// into "idle" (the shim's `Result`-shaped `GetData` would do exactly that),
/// and a device-level failure must surface as an error, not as a silent Ok.
pub(super) enum EventQueryState {
    Pending,
    Ready,
    Failed,
}

pub(super) fn event_query_state(hr: HRESULT) -> EventQueryState {
    if hr == S_FALSE {
        EventQueryState::Pending
    } else if hr.is_err() {
        EventQueryState::Failed
    } else {
        EventQueryState::Ready
    }
}
