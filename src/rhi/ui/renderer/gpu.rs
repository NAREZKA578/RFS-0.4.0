//! GPU objects owned by the renderer, and the facts a sampled-image barrier
//! is recorded from.

use crate::descriptor::{DescriptorSet, DescriptorSetLayout};
use crate::pipeline::GraphicsPipeline;
use crate::resource::{Buffer, TextureLayout};
use crate::types::{AccessFlags, PipelineStage};

/// GPU resources owned by the renderer.
pub(super) struct UiGpu {
    pub(super) pipeline: GraphicsPipeline,
    // Bug №788: kept alive so the descriptor set's layout outlives the set —
    // teardown order reads it even though no code path dereferences it. Kept
    // per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(super) descriptor_layout: DescriptorSetLayout,
    pub(super) descriptor_set: DescriptorSet,
    /// Textured pipeline, for glyphs and images. `None` when no text SPIR-V was
    /// supplied, in which case text is reported as skipped instead of crashing.
    pub(super) text_pipeline: Option<GraphicsPipeline>,
    pub(super) text_descriptor_layout: Option<DescriptorSetLayout>,
    pub(super) text_descriptor_set: Option<DescriptorSet>,
    /// Full-colour image pipeline. `None` until an image SPIR-V is supplied
    /// through [`super::UiRenderer::load_image_shader`]; images then fall back to the
    /// text (coverage) pipeline, which is what the renderer did before images
    /// had a pipeline of their own.
    pub(super) image_pipeline: Option<GraphicsPipeline>,
    pub(super) uniform_buffer: Buffer,
    pub(super) vertex_buffer: Buffer,
    pub(super) index_buffer: Buffer,
    pub(super) vertex_capacity: usize,
    pub(super) index_capacity: usize,
}

/// The facts a sampled-image barrier needs, from the layout the backend
/// currently holds (bug №650, variant Б).
///
/// Returns the `(old_layout, src_stage, src_access)` trio to record the move
/// into `ShaderReadOnlyOptimal`, or `None` when recording anything would itself
/// be wrong:
///
///  - `Some(ShaderReadOnlyOptimal)` — the image already *is* in the layout the
///    sampler declares (an upload of a sampleable image ends there on its own,
///    tracker noted). A barrier would have to name a layout the image is not
///    in — exactly the `VUID-vkCmdPipelineBarrier-oldLayout-01152` report the
///    old constant-layout code produced, with its cause in the upload and the
///    blame landing at the barrier.
///  - `Some(PresentSrc | General | Preinitialized)` — the tracker holds a
///    layout the UI does not produce; sampling such an image is not a designed
///    case here, and emitting a barrier would be a guess wearing the tracker's
///    authority. Refusing is the loud, honest step: the descriptor-conformance
///    check names the mismatch with the truth rather than this code inventing
///    one.
///
/// `None` as *input* means the backend has no layout tracker for this image at
/// all: nothing truer exists to ask, so the historical `TransferDstOptimal`
/// guess stands, as on any backend that reports untracked images.
pub(super) fn sample_transition_barrier(
    layout: Option<TextureLayout>,
) -> Option<(TextureLayout, PipelineStage, AccessFlags)> {
    match layout {
        Some(TextureLayout::ShaderReadOnlyOptimal) => None,
        None => Some((
            TextureLayout::TransferDstOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_WRITE,
        )),
        // From `Undefined` the contents are undefined: no producer to
        // synchronise with, and a barrier from `Undefined` takes no source
        // access.
        Some(TextureLayout::Undefined) => Some((
            TextureLayout::Undefined,
            PipelineStage::TOP_OF_PIPE,
            AccessFlags::NONE,
        )),
        Some(TextureLayout::TransferDstOptimal) => Some((
            TextureLayout::TransferDstOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_WRITE,
        )),
        Some(TextureLayout::TransferSrcOptimal) => Some((
            TextureLayout::TransferSrcOptimal,
            PipelineStage::TRANSFER,
            AccessFlags::TRANSFER_READ,
        )),
        Some(TextureLayout::ColorAttachmentOptimal) => Some((
            TextureLayout::ColorAttachmentOptimal,
            PipelineStage::COLOR_ATTACHMENT_OUTPUT,
            AccessFlags::COLOR_ATTACHMENT_WRITE,
        )),
        Some(
            layout @ (TextureLayout::DepthStencilAttachmentOptimal
            | TextureLayout::DepthAttachmentOptimal
            | TextureLayout::StencilAttachmentOptimal),
        ) => Some((
            layout,
            PipelineStage::LATE_FRAGMENT_TESTS,
            AccessFlags::DEPTH_STENCIL_ATTACHMENT_WRITE,
        )),
        Some(
            layout @ (TextureLayout::DepthStencilReadOnlyOptimal
            | TextureLayout::DepthReadOnlyOptimal
            | TextureLayout::StencilReadOnlyOptimal),
        ) => Some((
            layout,
            PipelineStage::EARLY_FRAGMENT_TESTS,
            AccessFlags::DEPTH_STENCIL_ATTACHMENT_READ,
        )),
        // PresentSrc / General / Preinitialized — see above.
        Some(_) => None,
    }
}
