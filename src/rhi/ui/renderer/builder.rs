//! Geometry batching for one UI frame: turns quads, lines and glyphs into
//! vertex/index streams grouped by scissor and pipeline.

use super::batching::{UiDrawBatch, UiTextDraw};
use super::types::UiVertex;

/// Builder state for one frame.
pub(super) struct UiBuilder {
    pub(super) batches: Vec<UiDrawBatch>,
    current: UiDrawBatch,
    /// Glyph quads. Kept apart from `batches` because they are drawn with the
    /// textured pipeline and its own descriptor set; interleaving them into one
    /// buffer would mean rebinding the pipeline mid-stream for no benefit.
    pub(super) text_batches: Vec<UiDrawBatch>,
    text_current: UiDrawBatch,
    /// Image quads as they arrive, with their texture id and the scissor in
    /// force at the time. Kept flat rather than pre-grouped: images for one
    /// texture may be interleaved with others, and grouping on arrival would
    /// start a new draw every time the id changed. Grouped once, in
    /// first-appearance order, when the build is assembled.
    #[allow(clippy::type_complexity)] // the quad tuple is the renderer's own record
    images: Vec<(u64, Option<(i32, i32, u32, u32)>, [UiVertex; 4], u64)>,
    pub(super) transform: [f32; 6],
    pub(super) transform_stack: Vec<[f32; 6]>,
    pub(super) scissor: Option<(i32, i32, u32, u32)>,
    pub(super) scissor_stack: Vec<Option<(i32, i32, u32, u32)>>,
    /// Vertices the current frame would need, tracked so buffers can grow once
    /// up front rather than being reallocated mid-batch.
    pub(super) vertex_total: usize,
    pub(super) index_total: usize,
    pub(super) skipped: u32,
    /// Logical-to-physical factor applied to every emitted coordinate.
    ///
    /// 1.0 is the identity and the default, so a caller that never sets it
    /// draws exactly where it says. Sizes, positions, line thickness and
    /// scissor rects scale; texture UVs do not, because they address the
    /// source image, not the screen.
    pub(super) scale: f32,
    /// Monotone counter that stamps every batch, glyph run and image quad with
    /// its place in the command stream; the draw streams are merged by it.
    next_order: u64,
}

impl UiBuilder {
    pub(super) fn new() -> Self {
        Self {
            batches: Vec::new(),
            current: UiDrawBatch::default(),
            text_batches: Vec::new(),
            text_current: UiDrawBatch::default(),
            images: Vec::new(),
            transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            transform_stack: Vec::new(),
            scissor: None,
            scissor_stack: Vec::new(),
            vertex_total: 0,
            index_total: 0,
            skipped: 0,
            scale: 1.0,
            next_order: 0,
        }
    }

    /// The DPI factor, sanitised: a zero or non-finite scale would collapse or
    /// poison the whole frame, so it reads as the identity instead.
    pub(super) fn scale(&self) -> f32 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        }
    }

    /// Append one glyph quad.
    ///
    /// `atlas_rect` arrives as texels from the layout; the caller converts to
    /// UVs because only it knows the atlas dimensions. A zero-area glyph —
    /// a space, or a combining mark — emits nothing rather than a degenerate
    /// triangle that still costs a draw.
    fn glyph(&mut self, x: f32, y: f32, w: f32, h: f32, uv: [f32; 4], color: [f32; 4]) {
        if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
            return;
        }
        if !(x.is_finite() && y.is_finite()) {
            return;
        }
        if !(color.iter().all(|c| c.is_finite())) {
            return;
        }
        let s = self.scale();
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);

        if self.text_current.scissor != self.scissor {
            self.flush_text();
            self.text_current.scissor = self.scissor;
        }

        let base = self.text_current.vertices.len() as u32;
        // The transform can overflow a coordinate to infinity (or produce NaN
        // from inf - inf). Resolve every corner first: a half-written quad in
        // the buffer is worse than no quad, and a non-finite position is not
        // rejected by the driver.
        let mut positions = [[0.0f32; 2]; 4];
        for ((cx, cy), slot) in [(x, y), (x + w, y), (x + w, y + h), (x, y + h)]
            .into_iter()
            .zip(positions.iter_mut())
        {
            let p = self.apply(cx, cy);
            if !p[0].is_finite() || !p[1].is_finite() {
                return;
            }
            *slot = p;
        }
        for (i, position) in positions.into_iter().enumerate() {
            // Corners run TL, TR, BR, BL and the rect is likewise TL, TR, BR,
            // BL, so the UV corner index matches without a lookup table.
            let uv_corner = match i {
                0 => [uv[0], uv[1]],
                1 => [uv[2], uv[1]],
                2 => [uv[2], uv[3]],
                _ => [uv[0], uv[3]],
            };
            self.text_current.vertices.push(UiVertex {
                position,
                tex_coords: uv_corner,
                color,
                params: [0.0; 4],
            });
        }
        self.text_current.indices.extend_from_slice(&[
            base,
            base + 1,
            base + 2,
            base,
            base + 2,
            base + 3,
        ]);

        self.vertex_total += 4;
        self.index_total += 6;
    }

    fn flush_text(&mut self) {
        if !self.text_current.indices.is_empty() {
            self.text_batches
                .push(std::mem::take(&mut self.text_current));
        }
        self.text_current.scissor = self.scissor;
    }

    pub(super) fn flush_all(&mut self) {
        self.flush();
        self.flush_text();
    }

    /// Emit every glyph of `draw` as a textured quad.
    ///
    /// The layout carries texel rectangles; they become UVs here, where the
    /// atlas dimensions are finally known.
    pub(super) fn text(&mut self, draw: &UiTextDraw<'_>) {
        let inv_w = if draw.atlas_width.is_finite() && draw.atlas_width > 0.0 {
            1.0 / draw.atlas_width
        } else {
            // A zero-sized atlas would divide by zero and put infinities into
            // every UV, sampling garbage. Dropping the text is the honest
            // outcome: there is nothing to sample.
            return;
        };
        let inv_h = if draw.atlas_height.is_finite() && draw.atlas_height > 0.0 {
            1.0 / draw.atlas_height
        } else {
            return;
        };

        // Text is emitted after the command walk, so the builder's live
        // clip/transform no longer describe where this run was issued. Apply
        // the ones captured with it, and restore afterwards so the next run
        // starts from the same state as before.
        let saved_scissor = self.scissor;
        let saved_transform = self.transform;
        // Each text run is its own batch: runs queued at different places in
        // the frame are not contiguous, and merging them would draw the later
        // one at the earlier one's place.
        self.flush_text();
        self.text_current.order = draw.order;
        self.scissor = draw.scissor;
        self.transform = draw.transform;

        for glyph in draw.layout.glyphs() {
            let r = glyph.glyph.atlas_rect;
            if !(r.iter().all(|v| v.is_finite())) {
                continue;
            }
            let uv = [r[0] * inv_w, r[1] * inv_h, r[2] * inv_w, r[3] * inv_h];
            self.glyph(
                glyph.position[0],
                glyph.position[1],
                glyph.glyph.size[0],
                glyph.glyph.size[1],
                uv,
                draw.color,
            );
        }

        self.scissor = saved_scissor;
        self.transform = saved_transform;
    }

    fn apply(&self, x: f32, y: f32) -> [f32; 2] {
        let m = &self.transform;
        [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
    }

    /// Append an axis-aligned quad. Winding is irrelevant because the pipeline
    /// culls nothing, but the order is kept consistent anyway.
    pub(super) fn quad(&mut self, x: f32, y: f32, w: f32, h: f32, color: [f32; 4]) {
        self.quad_rounded(x, y, w, h, color, 0.0);
    }

    /// [`Self::quad`] with an SDF corner radius. The radius rides in the vertex
    /// parameters and is clamped to half the smaller edge, so a radius larger
    /// than the shape cannot invert it.
    pub(super) fn quad_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: [f32; 4],
        radius: f32,
    ) {
        self.quad_sdf(x, y, w, h, color, radius, 0.0);
    }

    /// A rounded outline as one SDF ring quad: the shader keeps only the band
    /// between the outer edge and an inner one inset by `thickness`.
    #[allow(clippy::too_many_arguments)] // the quad's four edges, colour, radius, band
    pub(super) fn quad_outline_rounded(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        thickness: f32,
        color: [f32; 4],
        radius: f32,
    ) {
        self.quad_sdf(x, y, w, h, color, radius, thickness);
    }

    #[allow(clippy::too_many_arguments)] // the quad's four edges, colour, radius, band
    fn quad_sdf(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        color: [f32; 4],
        radius: f32,
        thickness: f32,
    ) {
        // A non-finite component here is not merely cosmetic: these values go
        // straight into the uploaded vertex buffer, and a NaN position makes the
        // whole primitive discard on some drivers while a NaN colour can
        // propagate through blending for every primitive that follows.
        //
        // Every check is a positive test on purpose. Written as `!(w > 0.0)` the
        // NaN case is handled too, but only implicitly, and the intent is not
        // visible to a reader.
        let finite = |v: f32| v.is_finite();
        let positive = |v: f32| v.is_finite() && v > 0.0;

        if !finite(x) || !finite(y) || !positive(w) || !positive(h) {
            return;
        }
        if !(color.iter().all(|c| c.is_finite())) {
            return;
        }
        let s = self.scale();
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);
        let radius = if radius.is_finite() {
            radius.max(0.0) * s
        } else {
            0.0
        }
        .min(w * 0.5)
        .min(h * 0.5);

        // A change of scissor starts a new batch, so that recording can emit
        // `SetScissor` only where it actually differs.
        if self.current.scissor != self.scissor {
            self.flush();
            self.current.scissor = self.scissor;
        }
        // The batch takes its place in the frame from its first primitive.
        if self.current.indices.is_empty() {
            self.current.order = self.take_order();
        }

        let base = self.current.vertices.len() as u32;
        let corners = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)];
        // Normalised quad coordinates: the SDF shader reconstructs the local
        // pixel position from them and the half-size in `params`.
        let local = [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]];
        // Transform all corners before writing any: the transform can overflow
        // a position to infinity, and a non-finite vertex would reach the
        // buffer (the driver does not reject it) while the rest of the quad
        // stayed half-written.
        let mut positions = [[0.0f32; 2]; 4];
        for ((cx, cy), slot) in corners.into_iter().zip(positions.iter_mut()) {
            let p = self.apply(cx, cy);
            if !p[0].is_finite() || !p[1].is_finite() {
                return;
            }
            *slot = p;
        }
        for (position, uv) in positions.into_iter().zip(local) {
            self.current.vertices.push(UiVertex {
                position,
                tex_coords: uv,
                color,
                params: [w * 0.5, h * 0.5, radius, thickness],
            });
        }
        self.current.indices.extend_from_slice(&[
            base,
            base + 1,
            base + 2,
            base,
            base + 2,
            base + 3,
        ]);

        self.vertex_total += 4;
        self.index_total += 6;
    }

    /// An image quad, sampled from `uv_min` to `uv_max` of `texture_id`.
    ///
    /// The same finite/positive guards as [`Self::quad`], for the same reason:
    /// a NaN position discards the primitive on some drivers and a NaN colour
    /// propagates through blending into every primitive after it. The UV rect is
    /// checked too, because an inverted or non-finite UV is not clamped away by
    /// the sampler and would sample across the whole texture.
    #[allow(clippy::too_many_arguments)] // quad geometry carries its four edges
    pub(super) fn image_quad(
        &mut self,
        texture_id: u64,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        uv_min: [f32; 2],
        uv_max: [f32; 2],
        color: [f32; 4],
    ) {
        let positive = |v: f32| v.is_finite() && v > 0.0;
        if !x.is_finite() || !y.is_finite() || !positive(w) || !positive(h) {
            return;
        }
        if !color.iter().all(|c| c.is_finite()) {
            return;
        }
        if !uv_min.iter().all(|c| c.is_finite()) || !uv_max.iter().all(|c| c.is_finite()) {
            return;
        }
        // An image that samples nothing is dropped, not drawn transparent: the
        // caller asked for a picture and there is no picture, and a zero-area
        // primitive still costs a draw.
        if !positive(uv_max[0] - uv_min[0]) || !positive(uv_max[1] - uv_min[1]) {
            return;
        }
        let s = self.scale();
        let (x, y, w, h) = (x * s, y * s, w * s, h * s);

        let corners = [
            (x, y, uv_min),
            (x + w, y, [uv_max[0], uv_min[1]]),
            (x + w, y + h, uv_max),
            (x, y + h, [uv_min[0], uv_max[1]]),
        ];
        let mut quad = [UiVertex::default(); 4];
        for (slot, (cx, cy, uv)) in quad.iter_mut().zip(corners) {
            let position = self.apply(cx, cy);
            // Same guard as the geometry path: an overflowing transform must
            // drop the whole quad, not write an infinite vertex.
            if !position[0].is_finite() || !position[1].is_finite() {
                return;
            }
            *slot = UiVertex {
                position,
                tex_coords: uv,
                color,
                params: [0.0; 4],
            };
        }

        // The open geometry batch ends here: primitives after this image must
        // not be merged into a batch that is drawn before it.
        self.flush();
        let order = self.take_order();
        self.images.push((texture_id, self.scissor, quad, order));
        self.vertex_total += 4;
        self.index_total += 6;
    }

    /// The next place in the frame's command stream.
    pub(super) fn take_order(&mut self) -> u64 {
        let order = self.next_order;
        self.next_order += 1; // u64: a frame would need 2^64 items to wrap
        order
    }

    /// Groups the queued image quads into contiguous runs and hands back the draw
    /// batches in command order.
    ///
    /// Deliberately *runs*, not "every quad of this texture". Merging non-adjacent
    /// images of one texture into a single group would draw them together and
    /// push whatever was between them later, which silently changes the stacking
    /// of overlapping images from different textures. A few extra descriptor
    /// binds is a fair price for drawing in the order the caller asked for.
    pub(super) fn flush_images(&mut self) -> Vec<(u64, UiDrawBatch)> {
        let pending = std::mem::take(&mut self.images);
        let mut groups: Vec<(u64, UiDrawBatch)> = Vec::new();
        let mut last_order: Option<u64> = None;
        for (texture_id, scissor, quad, order) in pending {
            // Only runs that are contiguous in the command stream may share a
            // draw: merging across an intervening geometry/text batch would
            // draw the later image before what came between them.
            let extends_last = groups.last().is_some_and(|(id, _)| *id == texture_id)
                && groups.last().is_some_and(|(_, b)| b.scissor == scissor)
                && last_order.is_some_and(|previous| previous + 1 == order);
            last_order = Some(order);
            if !extends_last {
                groups.push((
                    texture_id,
                    UiDrawBatch {
                        vertices: Vec::new(),
                        indices: Vec::new(),
                        scissor,
                        order,
                    },
                ));
            }
            if let Some((_, batch)) = groups.last_mut() {
                let base = batch.vertices.len() as u32;
                batch.vertices.extend_from_slice(&quad);
                batch.indices.extend_from_slice(&[
                    base,
                    base + 1,
                    base + 2,
                    base,
                    base + 2,
                    base + 3,
                ]);
            }
        }
        groups
    }

    /// Axis-aligned outline drawn as four thin quads.
    pub(super) fn outline(&mut self, x: f32, y: f32, w: f32, h: f32, t: f32, color: [f32; 4]) {
        if !(w.is_finite() && h.is_finite() && t.is_finite()) {
            return;
        }
        if !(w > 0.0 && h > 0.0 && t > 0.0) {
            return;
        }
        // A border thicker than the shape it outlines would draw outside it.
        let t = t.min(w).min(h);
        self.quad(x, y, w, t, color);
        self.quad(x, y + h - t, w, t, color);
        self.quad(x, y + t, t, h - 2.0 * t, color);
        self.quad(x + w - t, y + t, t, h - 2.0 * t, color);
    }

    /// A line of finite thickness, as a quad around the segment.
    pub(super) fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, t: f32, color: [f32; 4]) {
        if !(t.is_finite() && t > 0.0) {
            return;
        }
        if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()) {
            return;
        }
        // Same guard as the quad primitives: a NaN colour propagates through
        // blending into every primitive after it.
        if !color.iter().all(|c| c.is_finite()) {
            return;
        }
        let s = self.scale();
        let (x1, y1, x2, y2, t) = (x1 * s, y1 * s, x2 * s, y2 * s, t * s);
        let dx = x2 - x1;
        let dy = y2 - y1;
        let len = (dx * dx + dy * dy).sqrt();
        if !(len.is_finite() && len > 0.0) {
            return;
        }
        // A change of scissor starts a new batch, exactly as in `quad_sdf`:
        // a line drawn after `ScissorBegin` must not land in a batch that is
        // recorded under the old clip.
        if self.current.scissor != self.scissor {
            self.flush();
            self.current.scissor = self.scissor;
        }
        // The batch takes its place in the frame from its first primitive.
        if self.current.indices.is_empty() {
            self.current.order = self.take_order();
        }
        // Normal to the segment, halved so the quad straddles the line.
        let (nx, ny) = (-dy / len * t * 0.5, dx / len * t * 0.5);
        // Transform all four corners before writing any: a non-finite corner
        // (a coordinate that overflows the transform) must drop the whole
        // primitive, not leave half a quad in the buffer.
        let corners = [
            (x1 + nx, y1 + ny),
            (x2 + nx, y2 + ny),
            (x2 - nx, y2 - ny),
            (x1 - nx, y1 - ny),
        ];
        let mut positions = [[0.0f32; 2]; 4];
        for (slot, (px, py)) in positions.iter_mut().zip(corners) {
            if !px.is_finite() || !py.is_finite() {
                return;
            }
            let p = self.apply(px, py);
            if !p[0].is_finite() || !p[1].is_finite() {
                return;
            }
            *slot = p;
        }
        let base = self.current.vertices.len() as u32;
        for position in positions {
            self.current.vertices.push(UiVertex {
                position,
                tex_coords: [0.0, 0.0],
                color,
                params: [0.0; 4],
            });
        }
        self.current.indices.extend_from_slice(&[
            base,
            base + 1,
            base + 2,
            base,
            base + 2,
            base + 3,
        ]);
        self.vertex_total += 4;
        self.index_total += 6;
    }

    /// Clamp a scissor to the target and convert to the integer form the
    /// command takes. `None` when nothing would be visible.
    pub(super) fn clamp_scissor(
        rect: (f32, f32, f32, f32),
        width: u32,
        height: u32,
    ) -> Option<(i32, i32, u32, u32)> {
        let (x, y, w, h) = rect;
        if !(w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0) {
            return None;
        }
        if !(x.is_finite() && y.is_finite()) {
            return None;
        }
        let x0 = x.max(0.0).floor().min(width as f32) as i32;
        let y0 = y.max(0.0).floor().min(height as f32) as i32;
        let x1 = (x + w).max(0.0).ceil().min(width as f32) as i32;
        let y1 = (y + h).max(0.0).ceil().min(height as f32) as i32;
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        Some((x0, y0, (x1 - x0) as u32, (y1 - y0) as u32))
    }

    /// Whether a batch's scissor leaves anything on screen. A zero-extent
    /// scissor hides every fragment; the draw is dropped instead of being
    /// recorded with a degenerate rect.
    pub(super) fn batch_visible(scissor: Option<(i32, i32, u32, u32)>) -> bool {
        !matches!(scissor, Some((_, _, 0, _)) | Some((_, _, _, 0)))
    }

    /// Intersect the parent scissor with a child one.
    ///
    /// `None` means "the whole target" only as the *initial* state; a child
    /// that clamps to nothing must become a zero-area scissor, never `None`,
    /// or the nested region would silently turn clipping off and draw over the
    /// whole frame. Nested scissors intersect like on a canvas: a child can
    /// only make the visible region smaller, never larger.
    pub(super) fn intersect_scissor(
        parent: Option<(i32, i32, u32, u32)>,
        child: Option<(i32, i32, u32, u32)>,
    ) -> Option<(i32, i32, u32, u32)> {
        match (parent, child) {
            (None, child) => child.or(Some((0, 0, 0, 0))),
            (Some(_), None) => Some((0, 0, 0, 0)),
            (Some((px, py, pw, ph)), Some((cx, cy, cw, ch))) => {
                let x0 = px.max(cx);
                let y0 = py.max(cy);
                let x1 = (px + pw as i32).min(cx + cw as i32);
                let y1 = (py + ph as i32).min(cy + ch as i32);
                Some((x0, y0, (x1 - x0).max(0) as u32, (y1 - y0).max(0) as u32))
            }
        }
    }

    pub(super) fn flush(&mut self) {
        if !self.current.indices.is_empty() {
            self.batches.push(std::mem::take(&mut self.current));
        }
        // `take` resets the batch, including its scissor, so restore it.
        self.current.scissor = self.scissor;
    }
}
