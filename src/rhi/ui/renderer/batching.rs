//! Batching for one UI frame: the three draw streams, their spans, and the
//! merge that restores the caller's draw order across pipelines.

use super::types::UiVertex;
use crate::ui::text::UiTextLayout;

/// Consecutive draws that share one scissor rectangle.
#[derive(Debug, Clone, Default)]
pub(super) struct UiDrawBatch {
    pub(super) vertices: Vec<UiVertex>,
    pub(super) indices: Vec<u32>,
    pub(super) scissor: Option<(i32, i32, u32, u32)>,
    /// Position of the batch's first primitive in the frame's command stream.
    /// The three draw streams are merged by it, so a panel drawn after a label
    /// stays after it instead of being reordered into "all geometry first".
    pub(super) order: u64,
}

/// The two draw streams of a frame.
///
/// They are flattened into the same vertex and index buffers but drawn with
/// different pipelines, so they stay separate until the buffers are assembled.
#[derive(Debug, Clone, Default)]
pub(super) struct UiDrawBatches {
    pub(super) geometry: Vec<UiDrawBatch>,
    pub(super) text: Vec<UiDrawBatch>,
    /// Image quads, grouped by the texture they sample. One group per texture
    /// rather than one per image, because the textured pipeline binds exactly
    /// one texture and switching it costs a descriptor write and a bind - but
    /// several images from the same atlas region are free to share.
    pub(super) images: Vec<(u64, UiDrawBatch)>,
}

/// What one pass over the input produced, before anything is uploaded.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct UiBuildStats {
    pub(super) commands: u32,
    pub(super) elements: u32,
    // Bug №788: counted alongside `commands`/`elements` — nothing prints the
    // geometry counters yet. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(super) vertices: u32,
    #[allow(dead_code)]
    pub(super) indices: u32,
    /// Commands that produced no geometry because the feature is not built yet.
    pub(super) skipped: u32,
}

/// A run of draws that share one scissor rectangle, in the flattened buffers.
///
/// `(first_index, index_count, scissor)`; the scissor is `None` when the batch
/// is unclipped and the whole target applies.
pub(super) type UiSpan = (u32, u32, Option<(i32, i32, u32, u32)>);

/// A draw span with its place in the frame's command stream.
pub(super) type OrderedSpan = (u64, UiSpan);

/// One draw run after the three streams are merged, in command order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UiRun {
    Geometry(UiSpan),
    Text(UiSpan),
    /// `(descriptor group index, span)`.
    Image(usize, UiSpan),
}

/// Merge the geometry, text and image runs by the order their commands were
/// issued in.
///
/// The streams stay separate because they use different pipelines, but their
/// draw order is the caller's order: drawing "all geometry, then all text,
/// then all images" puts every image over every label no matter what was
/// asked for.
pub(super) fn merged_runs(
    geometry: &[OrderedSpan],
    text: &[OrderedSpan],
    images: &[(usize, OrderedSpan)],
) -> Vec<(u64, UiRun)> {
    let mut runs: Vec<(u64, UiRun)> =
        Vec::with_capacity(geometry.len() + text.len() + images.len());
    runs.extend(
        geometry
            .iter()
            .map(|&(order, span)| (order, UiRun::Geometry(span))),
    );
    runs.extend(text.iter().map(|&(order, span)| (order, UiRun::Text(span))));
    runs.extend(
        images
            .iter()
            .map(|&(group, (order, span))| (order, UiRun::Image(group, span))),
    );
    runs.sort_by_key(|(order, _)| *order);
    runs
}

/// A run of text plus the font it is set in, resolved to glyph quads, and the
/// clip/transform that were in force where the command was issued.
///
/// The clip is carried because text is queued during the command walk and
/// emitted after it: by then the builder's scissor has been popped by a later
/// `ScissorEnd`, so reading it at emission time would silently drop the clip.
pub(super) struct UiTextDraw<'a> {
    pub(super) layout: &'a UiTextLayout,
    pub(super) color: [f32; 4],
    pub(super) atlas_width: f32,
    pub(super) atlas_height: f32,
    pub(super) scissor: Option<(i32, i32, u32, u32)>,
    pub(super) transform: [f32; 6],
    /// The command's place in the frame, carried from where it was queued.
    pub(super) order: u64,
}

/// One queued text run: the laid-out glyphs and the state to emit them under.
#[derive(Debug, Clone)]
pub(super) struct UiQueuedText {
    pub(super) layout: UiTextLayout,
    pub(super) color: [f32; 4],
    pub(super) scissor: Option<(i32, i32, u32, u32)>,
    pub(super) transform: [f32; 6],
    /// Assigned when the command was seen, not when the glyphs are emitted:
    /// text is emitted at the end of the walk, and its place in the frame is
    /// the place it was queued at.
    pub(super) order: u64,
}
