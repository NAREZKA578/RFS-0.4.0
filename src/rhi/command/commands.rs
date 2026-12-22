//! Command Definitions
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::pass::render::RenderPassBeginInfo;
use crate::descriptor::set::DescriptorSet;
use crate::pipeline::{ComputePipeline, GraphicsPipeline};
use crate::resource::acceleration::AccelerationStructureBuildInfo;
use crate::resource::{Buffer, Texture, TextureView};
use crate::sync::barrier::{BufferCopy, BufferTextureCopy, PipelineBarrier};
use crate::types::*;

/// Command enum (placeholder for all commands)
#[derive(Debug, Clone)]
pub enum Command {
    // Pipeline
    BindGraphicsPipeline(GraphicsPipeline),
    BindComputePipeline(ComputePipeline),

    // Descriptor Sets
    //
    // The pipeline is carried alongside the sets because the `vk::PipelineLayout`
    // lives on the pipeline handle. Recording only the sets left the translator
    // with nowhere to read the layout from, and substituting a null layout is
    // a driver-level crash rather than a diagnosable error.
    BindDescriptorSets {
        pipeline: GraphicsPipeline,
        first_set: u32,
        sets: Vec<DescriptorSet>,
    },

    /// Bind descriptor sets for a compute pipeline.
    ///
    /// A separate variant from [`Command::BindDescriptorSets`] because the
    /// pipeline is a different type: a compute pipeline and a graphics
    /// pipeline are not the same object, and the Vulkan call needs the compute
    /// bind point. The layout comes from the pipeline in the same way as the
    /// graphics one — from the field beside the handle.
    BindComputeDescriptorSets {
        pipeline: ComputePipeline,
        first_set: u32,
        sets: Vec<DescriptorSet>,
    },

    // Vertex/Index Buffers
    BindVertexBuffers {
        first_binding: u32,
        buffers: Vec<(Buffer, u64)>,
    },
    BindIndexBuffer {
        buffer: Buffer,
        offset: u64,
        index_type: IndexType,
    },

    // Viewport/Scissor
    SetViewport(Viewport),
    SetScissor(Scissor),

    // Draw/Dispatch
    Draw {
        vertex_count: u32,
        instance_count: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    DrawIndexed {
        index_count: u32,
        instance_count: u32,
        first_index: u32,
        vertex_offset: i32,
        first_instance: u32,
    },
    Dispatch {
        x: u32,
        y: u32,
        z: u32,
    },

    // Clear
    ClearColor {
        texture: TextureView,
        value: ClearValue,
        rects: Vec<Rect2D>,
    },
    ClearDepthStencil {
        texture: TextureView,
        depth: f32,
        stencil: u32,
        rects: Vec<Rect2D>,
    },

    // Copy
    CopyBuffer {
        src: Buffer,
        dst: Buffer,
        regions: Vec<BufferCopy>,
    },
    CopyBufferToTexture {
        src: Buffer,
        dst: Texture,
        regions: Vec<BufferTextureCopy>,
    },

    // Barriers
    PipelineBarrier(PipelineBarrier),

    // Render Pass
    BeginRenderPass(RenderPassBeginInfo),
    EndRenderPass,
    NextSubpass,

    // Debug
    BeginDebugLabel {
        label: String,
        color: [f32; 4],
    },
    EndDebugLabel,

    // Ray Tracing
    DispatchRays {
        width: u32,
        height: u32,
        depth: u32,
    },
    /// CPU-side acceleration-structure build descriptor.
    ///
    /// Bug №123 residual: this carries descriptor shape only. No backend owns
    /// GPU AS objects, validates device addresses/scratch sizes/build ranges,
    /// or executes build/refit/compaction/copy/serialization.
    BuildAccelerationStructure(AccelerationStructureBuildInfo),
}

impl Command {
    /// Cheap command validation for obviously invalid bounds/parameters (Bug №229).
    ///
    /// This is intentionally lightweight: it catches overflow and clearly invalid
    /// scissor/viewport/dispatch/draw bounds without attempting full device-limit
    /// validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        let checked_add_u32 = |a: u32, b: u32, what: &str| -> crate::error::RhiResult<()> {
            if a.checked_add(b).is_none() {
                return Err(RhiError::ValidationError(format!(
                    "{what} overflows u32 bounds"
                )));
            }
            Ok(())
        };
        let checked_add_u64 = |a: u64, b: u64, what: &str| -> crate::error::RhiResult<()> {
            if a.checked_add(b).is_none() {
                return Err(RhiError::ValidationError(format!(
                    "{what} overflows u64 bounds"
                )));
            }
            Ok(())
        };

        match self {
            Command::SetViewport(vp) => {
                if !vp.width.is_finite()
                    || !vp.height.is_finite()
                    || vp.width <= 0.0
                    || vp.height <= 0.0
                {
                    return Err(RhiError::ValidationError(format!(
                        "viewport width/height must be finite and > 0 (got {}x{})",
                        vp.width, vp.height
                    )));
                }
                if !vp.min_depth.is_finite() || !vp.max_depth.is_finite() {
                    return Err(RhiError::ValidationError(
                        "viewport depth range must be finite".into(),
                    ));
                }
                if vp.min_depth < 0.0 || vp.max_depth > 1.0 || vp.min_depth > vp.max_depth {
                    return Err(RhiError::ValidationError(format!(
                        "viewport depth range must satisfy 0<=min<=max<=1 (got {}..{})",
                        vp.min_depth, vp.max_depth
                    )));
                }
            }
            Command::SetScissor(sc) => {
                if sc.extent.width == 0 || sc.extent.height == 0 {
                    return Err(RhiError::ValidationError(format!(
                        "scissor extent must be > 0 (got {}x{})",
                        sc.extent.width, sc.extent.height
                    )));
                }
                let w = i32::try_from(sc.extent.width).map_err(|_| {
                    RhiError::ValidationError("scissor width exceeds i32 bounds".into())
                })?;
                let h = i32::try_from(sc.extent.height).map_err(|_| {
                    RhiError::ValidationError("scissor height exceeds i32 bounds".into())
                })?;
                let right = sc.offset.x.checked_add(w).ok_or_else(|| {
                    RhiError::ValidationError("scissor offset+extent overflows i32 bounds".into())
                })?;
                let bottom = sc.offset.y.checked_add(h).ok_or_else(|| {
                    RhiError::ValidationError("scissor offset+extent overflows i32 bounds".into())
                })?;
                if right <= 0 || bottom <= 0 {
                    return Err(RhiError::ValidationError(format!(
                        "scissor offset+extent must be > 0 (got right={right}, bottom={bottom})"
                    )));
                }
            }
            Command::Draw {
                vertex_count,
                instance_count,
                first_vertex,
                first_instance,
            } => {
                checked_add_u32(
                    *first_vertex,
                    *vertex_count,
                    "draw first_vertex+vertex_count",
                )?;
                checked_add_u32(
                    *first_instance,
                    *instance_count,
                    "draw first_instance+instance_count",
                )?;
            }
            Command::DrawIndexed {
                index_count,
                instance_count,
                first_index,
                first_instance,
                ..
            } => {
                checked_add_u32(
                    *first_index,
                    *index_count,
                    "draw_indexed first_index+index_count",
                )?;
                checked_add_u32(
                    *first_instance,
                    *instance_count,
                    "draw_indexed first_instance+instance_count",
                )?;
            }
            Command::Dispatch { .. } => {
                // Zero dispatches are legal no-ops in Vulkan; group counts are u32 and
                // device-limit checks require backend/device context not available here.
            }
            Command::DispatchRays { .. } => {
                // Zero ray-dispatch dimensions are legal no-ops at this validation level;
                // device-limit checks require backend/device context.
            }
            Command::BuildAccelerationStructure(info) => {
                // Cheap CPU-side structural validation only (Bug №123 residual):
                // no device-address/scratch-size/build-range/backend compatibility checks.
                info.validate()?;
            }
            Command::BindVertexBuffers { buffers, .. } => {
                for (buffer, offset) in buffers {
                    buffer.desc().validate()?;
                    checked_add_u64(*offset, 0, "vertex buffer offset")?;
                    if *offset > buffer.desc().size {
                        return Err(RhiError::ValidationError(format!(
                            "vertex buffer offset {offset} exceeds buffer size {}",
                            buffer.desc().size
                        )));
                    }
                }
            }
            Command::BindIndexBuffer { buffer, offset, .. } => {
                buffer.desc().validate()?;
                if *offset > buffer.desc().size {
                    return Err(RhiError::ValidationError(format!(
                        "index buffer offset {offset} exceeds buffer size {}",
                        buffer.desc().size
                    )));
                }
            }
            Command::CopyBuffer { src, dst, regions } => {
                src.desc().validate()?;
                dst.desc().validate()?;
                for r in regions {
                    if r.size == 0 {
                        return Err(RhiError::ValidationError(
                            "buffer copy region size must be > 0".into(),
                        ));
                    }
                    let src_end = checked_add_u64(r.src_offset, r.size, "copy src_offset+size")
                        .map(|_| r.src_offset.checked_add(r.size).unwrap())?;
                    let dst_end = checked_add_u64(r.dst_offset, r.size, "copy dst_offset+size")
                        .map(|_| r.dst_offset.checked_add(r.size).unwrap())?;
                    if src_end > src.desc().size {
                        return Err(RhiError::ValidationError(format!(
                            "buffer copy src range {}..{} exceeds src size {}",
                            r.src_offset,
                            src_end,
                            src.desc().size
                        )));
                    }
                    if dst_end > dst.desc().size {
                        return Err(RhiError::ValidationError(format!(
                            "buffer copy dst range {}..{} exceeds dst size {}",
                            r.dst_offset,
                            dst_end,
                            dst.desc().size
                        )));
                    }
                }
            }
            Command::CopyBufferToTexture { src, dst, regions } => {
                src.desc().validate()?;
                if !dst.desc().is_valid() {
                    return Err(RhiError::ValidationError(
                        "copy_buffer_to_texture destination texture description is invalid".into(),
                    ));
                }
                for r in regions {
                    // Bug №125: centralize structural BufferTextureCopy validation.
                    r.validate(src, dst)?;
                }
            }
            Command::BeginRenderPass(info) => {
                if info.render_area.extent.width == 0 || info.render_area.extent.height == 0 {
                    return Err(RhiError::ValidationError(format!(
                        "render_area extent must be > 0 (got {}x{})",
                        info.render_area.extent.width, info.render_area.extent.height
                    )));
                }
                let w = i32::try_from(info.render_area.extent.width).map_err(|_| {
                    RhiError::ValidationError("render_area width exceeds i32 bounds".into())
                })?;
                let h = i32::try_from(info.render_area.extent.height).map_err(|_| {
                    RhiError::ValidationError("render_area height exceeds i32 bounds".into())
                })?;
                let right = info.render_area.offset.x.checked_add(w).ok_or_else(|| {
                    RhiError::ValidationError(
                        "render_area offset+extent overflows i32 bounds".into(),
                    )
                })?;
                let bottom = info.render_area.offset.y.checked_add(h).ok_or_else(|| {
                    RhiError::ValidationError(
                        "render_area offset+extent overflows i32 bounds".into(),
                    )
                })?;
                if right <= 0 || bottom <= 0 {
                    return Err(RhiError::ValidationError(format!(
                        "render_area offset+extent must be > 0 (got right={right}, bottom={bottom})"
                    )));
                }
                // Clear values are positional (clear_values[i] describes
                // attachment i), and the backends trust that: Vulkan hands the
                // list to vkCmdBeginRenderPass as-is, and a missing entry for a
                // Clear attachment reads past the array. Check the pairing
                // here, once, for every backend.
                let attachments = &info.render_pass.desc().attachments;
                if info.clear_values.len() > attachments.len() {
                    return Err(RhiError::ValidationError(format!(
                        "the pass has {} attachments but {} clear values were given",
                        attachments.len(),
                        info.clear_values.len()
                    )));
                }
                for (index, attachment) in attachments.iter().enumerate() {
                    let clears = attachment.load_op == crate::command::pass::render::LoadOp::Clear
                        || attachment.stencil_load_op
                            == crate::command::pass::render::LoadOp::Clear;
                    if !clears {
                        continue;
                    }
                    let Some(value) = info.clear_values.get(index) else {
                        return Err(RhiError::ValidationError(format!(
                            "attachment {index} loads with Clear, but there is no clear \
                             value at that position"
                        )));
                    };
                    let is_depth = attachment.format.is_depth() || attachment.format.is_stencil();
                    let matches = match value {
                        ClearValue::Color { .. } => !is_depth,
                        ClearValue::DepthStencil { .. } => is_depth,
                    };
                    if !matches {
                        return Err(RhiError::ValidationError(format!(
                            "attachment {index} ({:?}) loads with Clear, but clear value \
                             {index} is of the wrong kind",
                            attachment.format
                        )));
                    }
                }
            }
            Command::ClearColor { rects, .. } => {
                for (i, r) in rects.iter().enumerate() {
                    if r.extent.width == 0 || r.extent.height == 0 {
                        return Err(RhiError::ValidationError(format!(
                            "clear_color rect[{i}] extent must be > 0 (got {}x{})",
                            r.extent.width, r.extent.height
                        )));
                    }
                    let w = i32::try_from(r.extent.width).map_err(|_| {
                        RhiError::ValidationError(format!(
                            "clear_color rect[{i}] width exceeds i32 bounds"
                        ))
                    })?;
                    let h = i32::try_from(r.extent.height).map_err(|_| {
                        RhiError::ValidationError(format!(
                            "clear_color rect[{i}] height exceeds i32 bounds"
                        ))
                    })?;
                    if r.offset.x.checked_add(w).is_none() || r.offset.y.checked_add(h).is_none() {
                        return Err(RhiError::ValidationError(format!(
                            "clear_color rect[{i}] offset+extent overflows i32 bounds"
                        )));
                    }
                }
            }
            Command::ClearDepthStencil { rects, .. } => {
                for (i, r) in rects.iter().enumerate() {
                    if r.extent.width == 0 || r.extent.height == 0 {
                        return Err(RhiError::ValidationError(format!(
                            "clear_depth_stencil rect[{i}] extent must be > 0 (got {}x{})",
                            r.extent.width, r.extent.height
                        )));
                    }
                    let w = i32::try_from(r.extent.width).map_err(|_| {
                        RhiError::ValidationError(format!(
                            "clear_depth_stencil rect[{i}] width exceeds i32 bounds"
                        ))
                    })?;
                    let h = i32::try_from(r.extent.height).map_err(|_| {
                        RhiError::ValidationError(format!(
                            "clear_depth_stencil rect[{i}] height exceeds i32 bounds"
                        ))
                    })?;
                    if r.offset.x.checked_add(w).is_none() || r.offset.y.checked_add(h).is_none() {
                        return Err(RhiError::ValidationError(format!(
                            "clear_depth_stencil rect[{i}] offset+extent overflows i32 bounds"
                        )));
                    }
                }
            }
            Command::PipelineBarrier(barrier) => {
                for b in &barrier.buffer_barriers {
                    b.validate()?;
                }
                for b in &barrier.texture_barriers {
                    b.validate()?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}
