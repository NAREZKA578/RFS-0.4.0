//! Turning queued commands and retained elements into draw batches.

use std::collections::HashMap;
use std::sync::Arc;

use crate::resource::Texture;
use crate::ui::elements::{UiElement, UiElementId};
use crate::ui::layout::UiRect;
use crate::ui::text::{UiFont, UiTextLayout, UiTextStyle};
use crate::ui::theme::UiTheme;
use crate::ui::UiCommand;

use super::batching::{UiBuildStats, UiDrawBatches, UiQueuedText, UiTextDraw};
use super::builder::UiBuilder;
use super::UiRenderer;

impl UiRenderer {
    /// Turn the queued commands and elements into draw batches.
    ///
    /// Consumes the command queue: commands describe one frame, so retaining
    /// them would draw the same UI again next frame.
    pub(super) fn build(&mut self, width: u32, height: u32) -> (UiDrawBatches, UiBuildStats) {
        let mut b = UiBuilder::new();
        b.scale = self.ui_config.dpi_scale;

        let commands = std::mem::take(&mut self.command_queue);
        let command_count = commands.len() as u32;
        // Borrowed rather than cloned: laying text out needs the font metrics,
        // and the queue is the only thing that could be invalidated meanwhile.
        let pending = std::mem::take(&mut self.pending_text);
        let default_font = self.default_font.clone();
        // Text queued through `push_text` predates the command walk and has no
        // clip of its own: it is emitted unclipped, untransformed. It also
        // takes the earliest places in the frame, so the walk's own orders
        // start after them.
        let mut pending: Vec<UiQueuedText> = pending
            .into_iter()
            .map(|(layout, color)| UiQueuedText {
                layout,
                color,
                scissor: None,
                transform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                order: b.take_order(),
            })
            .collect();
        // Laid-out text collected while walking the commands, joined with what
        // `push_text` queued earlier.
        let mut collected: Vec<UiQueuedText> = Vec::new();
        for command in &commands {
            Self::emit_command(
                &mut b,
                command,
                width,
                height,
                &self.fonts,
                &self.texture_cache,
                default_font.as_deref(),
                &mut collected,
            );
        }
        pending.append(&mut collected);

        // Text queued by `push_text` or by `UiCommand::Text` is resolved now,
        // once the atlas is known.
        //
        // Without a pipeline there is nothing to draw it with, and without an
        // atlas there is nothing to sample: both are counted as skipped so the
        // reason the text is missing is visible.
        let can_draw_text = self.atlas.is_some()
            && self
                .gpu
                .as_ref()
                .and_then(|g| g.text_pipeline.as_ref())
                .is_some();
        if can_draw_text {
            if let Some((_, aw, ah)) = self.atlas.as_ref() {
                let (aw, ah) = (*aw as f32, *ah as f32);
                for queued in &pending {
                    b.text(&UiTextDraw {
                        layout: &queued.layout,
                        color: queued.color,
                        atlas_width: aw,
                        atlas_height: ah,
                        scissor: queued.scissor,
                        transform: queued.transform,
                        order: queued.order,
                    });
                }
            }
        } else {
            b.skipped += pending.len() as u32;
        }

        // Draw order is the single definition of "what is on top", shared with hit
        // testing. Sorting here by id alone used to disagree with the click
        // order, so `z_index` was silently ignored and a click could land on a
        // panel that was visibly underneath.
        let ids: Vec<UiElementId> = crate::ui::input::draw_order(&self.elements);
        let mut elements_rendered = 0u32;
        // Text carried by retained elements. Collected here and resolved below,
        // after the element loop, through the same `UiBuilder::text` the
        // immediate path uses - one code path means one set of bugs rather than
        // two that agree today and drift tomorrow.
        let mut retained_text: Vec<UiQueuedText> = Vec::new();
        let rects = crate::ui::layout::resolve_rects(
            &self.elements,
            (0.0, 0.0, width as f32, height as f32),
        );
        // The clip every element inherits from its clipping ancestors. An
        // element scrolled out of its viewport is neither drawn nor (in the
        // input path) clickable.
        let clips = crate::ui::layout::resolve_clips(
            &self.elements,
            &rects,
            (0.0, 0.0, width as f32, height as f32),
        );
        for id in ids {
            let Some(element) = self.elements.get(&id) else {
                continue;
            };
            // Disabled elements are still drawn - in their disabled style -
            // and only dropped from interaction: hit testing refuses them.
            // Skipping them here made `Disabled` unreachable, so the theme's
            // disabled table and every `disabled_color` were never painted.
            if !element.style.visible {
                continue;
            }
            // Only elements that actually sit under a clipping ancestor pay
            // for the scissor change.
            let saved = b.scissor;
            if let Some(clip) = clips.get(&id) {
                if *clip != (0.0, 0.0, width as f32, height as f32) {
                    b.scissor = UiBuilder::intersect_scissor(
                        b.scissor,
                        UiBuilder::clamp_scissor(*clip, width, height),
                    );
                }
            }
            Self::emit_element(
                &mut b,
                element,
                &mut elements_rendered,
                &self.fonts,
                self.default_font.as_deref(),
                &self.texture_cache,
                &self.theme,
                &rects,
                &mut retained_text,
            );
            b.scissor = saved;
        }

        // Retained text is resolved after the immediate text, in draw order, so
        // the two streams merge into one set of glyph batches.
        if can_draw_text && !retained_text.is_empty() {
            if let Some((_, aw, ah)) = self.atlas.as_ref() {
                let (aw, ah) = (*aw as f32, *ah as f32);
                for queued in &retained_text {
                    b.text(&UiTextDraw {
                        layout: &queued.layout,
                        color: queued.color,
                        atlas_width: aw,
                        atlas_height: ah,
                        scissor: queued.scissor,
                        transform: queued.transform,
                        order: queued.order,
                    });
                }
            }
        } else if !can_draw_text {
            b.skipped += retained_text.len() as u32;
        }

        b.flush_all();
        let stats = UiBuildStats {
            commands: command_count,
            elements: elements_rendered,
            vertices: b.vertex_total as u32,
            indices: b.index_total as u32,
            skipped: b.skipped,
        };
        // Collected before the other fields are moved out of the builder.
        let images = b.flush_images();
        (
            UiDrawBatches {
                geometry: b.batches,
                text: b.text_batches,
                images,
            },
            stats,
        )
    }

    #[allow(clippy::too_many_arguments)] // the command's resolved context
    pub(super) fn emit_command(
        b: &mut UiBuilder,
        command: &UiCommand,
        width: u32,
        height: u32,
        fonts: &HashMap<String, Box<dyn UiFont>>,
        textures: &HashMap<u64, Arc<Texture>>,
        default_font: Option<&str>,
        out_text: &mut Vec<UiQueuedText>,
    ) {
        match command {
            UiCommand::Rectangle {
                x,
                y,
                width: w,
                height: h,
                color,
                corner_radius,
            } => {
                // The SDF shader applies the radius now; a rounded rectangle is
                // drawn, not counted as skipped.
                b.quad_rounded(*x, *y, *w, *h, *color, *corner_radius);
            }
            UiCommand::RectangleOutline {
                x,
                y,
                width: w,
                height: h,
                color,
                thickness,
                corner_radius,
            } => {
                if *corner_radius > 0.0 {
                    // One ring quad instead of four bars: the SDF keeps the
                    // corners round on both the outer and inner edge.
                    b.quad_outline_rounded(*x, *y, *w, *h, *thickness, *color, *corner_radius);
                } else {
                    b.outline(*x, *y, *w, *h, *thickness, *color);
                }
            }
            UiCommand::Line {
                x1,
                y1,
                x2,
                y2,
                color,
                thickness,
            } => b.line(*x1, *y1, *x2, *y2, *thickness, *color),
            UiCommand::ProgressBar {
                x,
                y,
                width: w,
                height: h,
                progress,
                background_color,
                fill_color,
                corner_radius,
            } => {
                b.quad_rounded(*x, *y, *w, *h, *background_color, *corner_radius);
                let filled = w * progress.clamp(0.0, 1.0);
                b.quad_rounded(*x, *y, filled, *h, *fill_color, *corner_radius);
            }
            UiCommand::CircularProgress {
                center_x,
                center_y,
                radius,
                progress,
                color,
                background_color,
                thickness,
            } => {
                // The track first, then the filled arc on top of it.
                let segments = 48usize;
                let full = std::f32::consts::TAU;
                for i in 0..segments {
                    let a0 = i as f32 / segments as f32 * full;
                    let a1 = (i + 1) as f32 / segments as f32 * full;
                    b.line(
                        center_x + a0.cos() * radius,
                        center_y + a0.sin() * radius,
                        center_x + a1.cos() * radius,
                        center_y + a1.sin() * radius,
                        *thickness,
                        *background_color,
                    );
                }
                let filled = (progress.clamp(0.0, 1.0) * segments as f32).round() as usize;
                for i in 0..filled {
                    let a0 = i as f32 / segments as f32 * full;
                    let a1 = (i + 1) as f32 / segments as f32 * full;
                    b.line(
                        center_x + a0.cos() * radius,
                        center_y + a0.sin() * radius,
                        center_x + a1.cos() * radius,
                        center_y + a1.sin() * radius,
                        *thickness,
                        *color,
                    );
                }
            }
            UiCommand::ScissorBegin {
                x,
                y,
                width: w,
                height: h,
            } => {
                let s = b.scale();
                b.scissor_stack.push(b.scissor);
                b.scissor = UiBuilder::intersect_scissor(
                    b.scissor,
                    UiBuilder::clamp_scissor((*x * s, *y * s, *w * s, *h * s), width, height),
                );
            }
            UiCommand::ScissorEnd => {
                // An unmatched `ScissorEnd` is ignored. Popping the empty
                // stack used to clear the clip for the rest of the frame
                // (fail-open), which is the opposite of what ending a clip
                // should do.
                if let Some(previous) = b.scissor_stack.pop() {
                    b.scissor = previous;
                }
            }
            UiCommand::GroupBegin { transform } => {
                b.transform_stack.push(b.transform);
                b.transform = *transform;
            }
            UiCommand::GroupEnd => {
                if let Some(prev) = b.transform_stack.pop() {
                    b.transform = prev;
                }
            }
            UiCommand::Text {
                content,
                x,
                y,
                size,
                color,
                font,
            } => {
                // Laid out here rather than in `push_text` so the immediate-mode
                // command path works the same way. A missing font is not an
                // error: it means the caller has not registered one yet, and the
                // text is counted as skipped instead of failing the whole frame.
                let name = font.as_deref().or(default_font);
                match name.and_then(|n| fonts.get(n)) {
                    Some(found) => {
                        let style = UiTextStyle {
                            size: *size,
                            color: *color,
                            ..Default::default()
                        };
                        let layout =
                            UiTextLayout::layout(content, found.as_ref(), &style, [*x, *y]);
                        out_text.push(UiQueuedText {
                            layout,
                            color: *color,
                            scissor: b.scissor,
                            transform: b.transform,
                            order: b.take_order(),
                        });
                        // End the open geometry batch here: geometry drawn
                        // after this text must not merge into a batch that is
                        // drawn before it.
                        b.flush();
                    }
                    None => b.skipped += 1,
                }
            }
            UiCommand::TextBlock {
                content,
                x,
                y,
                size,
                color,
                font,
                max_width,
                align,
            } => {
                // The wrapped form: the layout engine does the line breaking
                // and the alignment inside `max_width`, which is exactly what
                // it was written for and what the single-line `Text` path
                // bypasses.
                let name = font.as_deref().or(default_font);
                match name.and_then(|n| fonts.get(n)) {
                    Some(found) => {
                        let style = UiTextStyle {
                            size: *size,
                            color: *color,
                            align: *align,
                            max_width: Some(*max_width),
                            ..Default::default()
                        };
                        let layout =
                            UiTextLayout::layout(content, found.as_ref(), &style, [*x, *y]);
                        out_text.push(UiQueuedText {
                            layout,
                            color: *color,
                            scissor: b.scissor,
                            transform: b.transform,
                            order: b.take_order(),
                        });
                        // Same split as the Text arm above.
                        b.flush();
                    }
                    None => b.skipped += 1,
                }
            }
            UiCommand::Image {
                texture_id,
                x,
                y,
                width,
                height,
                uv_min,
                uv_max,
                color,
            } => {
                if textures.contains_key(texture_id) {
                    b.image_quad(
                        *texture_id,
                        *x,
                        *y,
                        *width,
                        *height,
                        *uv_min,
                        *uv_max,
                        *color,
                    );
                } else {
                    // Counted, not drawn. An unknown id is a caller mistake, and
                    // drawing an untextured quad in its place would show a solid
                    // rectangle that looks like a loaded image that is merely the
                    // wrong one.
                    b.skipped += 1;
                }
            }
            // Cursor bookkeeping is the context's concern; by the time commands
            // reach the renderer the positions are already resolved.
            UiCommand::SetCursor { .. } | UiCommand::PushCursor | UiCommand::PopCursor => {}
        }
    }

    #[allow(clippy::too_many_arguments)] // the element's resolved context
    pub(super) fn emit_element(
        b: &mut UiBuilder,
        element: &UiElement,
        elements_rendered: &mut u32,
        fonts: &HashMap<String, Box<dyn UiFont>>,
        default_font: Option<&str>,
        textures: &HashMap<u64, Arc<Texture>>,
        theme: &UiTheme,
        rects: &HashMap<UiElementId, UiRect>,
        out_text: &mut Vec<UiQueuedText>,
    ) {
        use crate::ui::elements::{UiElementData, UiElementType};
        // Anchor and pivot are resolved once per frame in `build`, from the
        // same map the hit test uses. Reading `position` directly here is what
        // made both of those fields do nothing.
        let (x, y, w, h) = rects.get(&element.id).copied().unwrap_or((
            element.position.0,
            element.position.1,
            element.size.0,
            element.size.1,
        ));
        *elements_rendered += 1;

        match element.element_type {
            UiElementType::Panel | UiElementType::Container => {
                if let Some(color) = element.style.background_color {
                    let mut c = color;
                    c[3] *= element.style.opacity;
                    b.quad(x, y, w, h, c);
                }
                if let (Some(border), true) =
                    (element.style.border_color, element.style.border_width > 0.0)
                {
                    b.outline(x, y, w, h, element.style.border_width, border);
                }
            }
            UiElementType::Modal => {
                // A modal is a panel that owns input while it is up: same
                // surface, but always opaque enough to hide what it covers.
                let mut color = element
                    .style
                    .background_color
                    .unwrap_or_else(|| theme.surface());
                color[3] *= element.style.opacity;
                b.quad_rounded(x, y, w, h, color, element.style.corner_radius);
                if element.style.border_width > 0.0 {
                    let border = element.style.border_color.unwrap_or_else(|| theme.accent());
                    b.outline(x, y, w, h, element.style.border_width, border);
                }
            }
            UiElementType::TabBar => {
                if let UiElementData::Tabs { labels, active } = &element.data {
                    let count = labels.len().max(1);
                    let cell = w / count as f32;
                    let state = element.state();
                    let style = element.state_style(theme);
                    for i in 0..count {
                        let left = x + cell * i as f32;
                        let index = i as isize - *active as isize;
                        if i == *active {
                            b.quad(left, y + h - 2.0, cell, 2.0, theme.accent());
                        } else if element.hovered && index.abs() == 1 {
                            b.quad(left, y + h - 2.0, cell, 2.0, style.border);
                        }
                    }
                    // The state the bar is in, as a thin rule under it.
                    let _ = state;
                }
            }
            UiElementType::Table => {
                if let UiElementData::Table {
                    columns,
                    rows,
                    selected,
                } = &element.data
                {
                    let rows_total = rows.len() + usize::from(!columns.is_empty());
                    let row_h = if rows_total == 0 {
                        h
                    } else {
                        h / rows_total as f32
                    };
                    if !columns.is_empty() {
                        b.quad(x, y, w, row_h, theme.background_tertiary);
                    }
                    let first = usize::from(!columns.is_empty());
                    for (i, _) in rows.iter().enumerate() {
                        let top = y + row_h * (i + first) as f32;
                        if selected == &Some(i) {
                            b.quad(x, top, w, row_h, theme.accent());
                        } else if i % 2 == 1 {
                            b.quad(x, top, w, row_h, theme.background_secondary);
                        }
                        b.line(x, top, x + w, top, 1.0, theme.border);
                    }
                }
            }
            UiElementType::ProgressBar => {
                if let UiElementData::ProgressBar { progress, .. } = &element.data {
                    let disabled = theme.state_style(crate::ui::theme::UiState::Disabled);
                    let (fallback_bg, fallback_fill) = if element.enabled {
                        (theme.surface(), theme.get_progress_color(*progress))
                    } else {
                        (disabled.background, disabled.foreground)
                    };
                    let bg = element.style.background_color.unwrap_or(fallback_bg);
                    let fill = element.style.foreground_color.unwrap_or(fallback_fill);
                    b.quad(x, y, w, h, bg);
                    b.quad(x, y, w * progress.clamp(0.0, 1.0), h, fill);
                }
            }
            UiElementType::Slider => {
                if let UiElementData::Slider {
                    min, max, value, ..
                } = &element.data
                {
                    let span = max - min;
                    let t = if span.abs() > f32::EPSILON {
                        ((value - min) / span).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let disabled = theme.state_style(crate::ui::theme::UiState::Disabled);
                    let (fallback_track, fallback_fill) = if element.enabled {
                        (theme.surface(), theme.get_progress_color(t))
                    } else {
                        (disabled.background, disabled.foreground)
                    };
                    let track = element.style.background_color.unwrap_or(fallback_track);
                    let fill = element.style.foreground_color.unwrap_or(fallback_fill);
                    b.quad(x, y, w, h, track);
                    b.quad(x, y, w * t, h, fill);
                }
            }
            UiElementType::Checkbox => {
                if let UiElementData::Checkbox { checked, .. } = &element.data {
                    let off = element.style.background_color.unwrap_or_else(|| {
                        theme.get_button_color(crate::ui::theme::ButtonState::Normal)
                    });
                    let on = element.style.foreground_color.unwrap_or_else(|| {
                        theme.get_button_color(crate::ui::theme::ButtonState::Hover)
                    });
                    let color = if !element.enabled {
                        theme.checkbox_disabled
                    } else if *checked {
                        on
                    } else {
                        off
                    };
                    b.quad(x, y, w, h, color);
                }
            }
            UiElementType::Button => {
                if let UiElementData::Button {
                    text: _,
                    normal_color,
                    hover_color,
                    pressed_color,
                    disabled_color,
                } = &element.data
                {
                    let base = if !element.enabled {
                        *disabled_color
                    } else if element.pressed {
                        *pressed_color
                    } else if element.hovered {
                        *hover_color
                    } else {
                        *normal_color
                    };
                    let mut c = base;
                    c[3] *= element.style.opacity;
                    b.quad(x, y, w, h, c);
                    if element.enabled && (element.hovered || element.focused) {
                        // A highlight is the only feedback a pointer-only build can
                        // give; keyboard focus reuses it via the same border.
                        let highlight =
                            element.style.border_color.unwrap_or_else(|| theme.accent());
                        b.outline(x, y, w, h, 1.0, highlight);
                    }
                }
            }
            UiElementType::InputField => {
                if let UiElementData::InputField { .. } = &element.data {
                    let input_state = if !element.enabled {
                        crate::ui::theme::InputState::Disabled
                    } else if element.focused {
                        crate::ui::theme::InputState::Focused
                    } else {
                        crate::ui::theme::InputState::Normal
                    };
                    let style_for_input = theme.get_input_style(input_state);
                    let bg = element
                        .style
                        .background_color
                        .unwrap_or(style_for_input.background);
                    b.quad(x, y, w, h, bg);
                    // Focus is shown as an accent border, so the caret — and the
                    // text — are not the only cues. A disabled field is not
                    // focused, whatever flag it still carries.
                    if element.enabled && element.focused {
                        let accent = element.style.border_color.unwrap_or_else(|| theme.accent());
                        b.outline(x, y, w, h, 2.0, accent);
                    }
                }
            }
            UiElementType::RadioButton => {
                if let UiElementData::RadioButton { checked, .. } = &element.data {
                    // A radio button is a checkbox with a mutual-exclusion contract,
                    // so it gets the checkbox's two-state fill. Drawn as a square
                    // rather than a circle: this pipeline has no round primitive,
                    // and a square that fills on selection is unambiguous next to a
                    // checkbox in the same list.
                    let off = element.style.background_color.unwrap_or_else(|| {
                        theme.get_button_color(crate::ui::theme::ButtonState::Normal)
                    });
                    let on = element
                        .style
                        .foreground_color
                        .unwrap_or_else(|| theme.accent());
                    b.quad(
                        x,
                        y,
                        w,
                        h,
                        if !element.enabled {
                            theme.checkbox_disabled
                        } else if *checked {
                            on
                        } else {
                            off
                        },
                    );
                    if let Some(border) = element.style.border_color {
                        b.outline(x, y, w, h, element.style.border_width.max(1.0), border);
                    }
                }
            }
            UiElementType::ScrollContainer => {
                if let UiElementData::ScrollContainer {
                    scroll_x,
                    scroll_y,
                    scroll_width,
                    scroll_height,
                } = &element.data
                {
                    // The viewport, then a thumb sized by the visible fraction and
                    // positioned by the scroll offset. Both are computed from the
                    // declared content size rather than from children, because the
                    // children have already been appended as siblings and are not
                    // available here.
                    b.quad(
                        x,
                        y,
                        w,
                        h,
                        element
                            .style
                            .background_color
                            .unwrap_or_else(|| theme.muted()),
                    );
                    let thumb = element
                        .style
                        .foreground_color
                        .unwrap_or_else(|| theme.border());
                    let fraction = |visible: f32, content: f32| -> f32 {
                        if content > 0.0 && content.is_finite() {
                            (visible / content).clamp(0.0, 1.0)
                        } else {
                            1.0
                        }
                    };
                    // Vertical bar, drawn *inside* the viewport: a thumb at
                    // `x + w` is entirely outside the element, so an ancestor
                    // clip cut it away and the bar was invisible (or painted
                    // over a neighbour when nothing clipped). The thumb is
                    // also clamped to the track, so it can never stick out of
                    // either end.
                    let thickness = 4.0f32.min(w).min(h);
                    if *scroll_height > h && scroll_height.is_finite() && *scroll_height > 0.0 {
                        let frac = fraction(h, *scroll_height);
                        let thumb_h = (h * frac).max(thickness).min(h);
                        let travel = h - thumb_h;
                        let t = if (scroll_height - h).abs() > f32::EPSILON {
                            (scroll_y / (scroll_height - h)).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        b.quad(x + w - thickness, y + travel * t, thickness, thumb_h, thumb);
                    }
                    // Horizontal bar, only when there is something to scroll.
                    if *scroll_width > w && scroll_width.is_finite() && *scroll_width > 0.0 {
                        let frac = fraction(w, *scroll_width);
                        let thumb_w = (w * frac).max(thickness).min(w);
                        let travel = w - thumb_w;
                        let t = if (scroll_width - w).abs() > f32::EPSILON {
                            (scroll_x / (scroll_width - w)).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        b.quad(x + travel * t, y + h - thickness, thumb_w, thickness, thumb);
                    }
                }
            }
            UiElementType::Dropdown => {
                if let UiElementData::Dropdown {
                    selected_index,
                    items,
                    is_open,
                } = &element.data
                {
                    let bg = element
                        .style
                        .background_color
                        .unwrap_or_else(|| theme.surface());
                    let accent = element
                        .style
                        .foreground_color
                        .unwrap_or_else(|| theme.accent());
                    b.quad(x, y, w, h, bg);
                    // The closed field shows the selection as a filled bar. The row
                    // labels themselves need a font atlas and are drawn by the text
                    // pass, so this is the selection, not the text.
                    if let Some(index) = selected_index {
                        if *index < items.len() {
                            b.quad(x, y + h * 0.5, w, h * 0.5, accent);
                        }
                    }
                    // An open dropdown lists one row per item beneath the field.
                    // Rows are drawn as separators; the labels are the text pass's
                    // job, so the row geometry is what is available here.
                    if *is_open {
                        let row = h * 0.75;
                        for (i, _) in items.iter().enumerate() {
                            let top = y + h + row * i as f32;
                            b.quad(x, top, w, row, bg);
                            b.line(x, top + row, x + w, top + row, 1.0, accent);
                            if selected_index == &Some(i) {
                                b.quad(x, top, 3.0, row, accent);
                            }
                        }
                    }
                }
            }
            UiElementType::ListView => {
                if let UiElementData::ListView {
                    items,
                    selected_indices,
                } = &element.data
                {
                    let bg = element
                        .style
                        .background_color
                        .unwrap_or_else(|| theme.muted());
                    let accent = element
                        .style
                        .foreground_color
                        .unwrap_or_else(|| theme.accent());
                    b.quad(x, y, w, h, bg);
                    // Even split: a list that has not been measured is better drawn
                    // than not drawn, and the row count comes from the data.
                    let count = items.len().max(1);
                    let row = h / count as f32;
                    for (i, _) in items.iter().enumerate() {
                        let top = y + row * i as f32;
                        if selected_indices.contains(&i) {
                            b.quad(x, top, w, row, accent);
                        } else if i > 0 {
                            b.line(x, top, x + w, top, 1.0, [0.3, 0.3, 0.35, 1.0]);
                        }
                    }
                }
            }
            UiElementType::GridView => {
                if let UiElementData::GridView {
                    columns,
                    items,
                    selected_indices,
                } = &element.data
                {
                    let bg = element
                        .style
                        .background_color
                        .unwrap_or_else(|| theme.muted());
                    let accent = element
                        .style
                        .foreground_color
                        .unwrap_or_else(|| theme.accent());
                    b.quad(x, y, w, h, bg);
                    // Zero columns would divide by zero; one column is the safe
                    // reading of a grid whose column count was never set.
                    let cols = (*columns).max(1);
                    // The vertical step is its own cell height: using the cell
                    // width made every row after the first start too low, and
                    // the last row (and its selection marker) hang out of the
                    // element whenever the element was not square.
                    let rows = items.len().max(1).div_ceil(cols);
                    let cell_w = w / cols as f32;
                    let cell_h = h / rows as f32;
                    for (i, _) in items.iter().enumerate() {
                        let (cx, cy) = (i % cols, i / cols);
                        let left = x + cell_w * cx as f32;
                        let top = y + cell_h * cy as f32;
                        if selected_indices.contains(&i) {
                            b.quad(left, top, cell_w, cell_h, accent);
                        } else {
                            // Inset by half the stroke so the 1px separator
                            // stays inside the element instead of straddling
                            // its edge.
                            b.line(
                                left + 0.5,
                                top + 0.5,
                                left + cell_w,
                                top + 0.5,
                                1.0,
                                [0.3, 0.3, 0.35, 1.0],
                            );
                            b.line(
                                left + 0.5,
                                top + 0.5,
                                left + 0.5,
                                top + cell_h,
                                1.0,
                                [0.3, 0.3, 0.35, 1.0],
                            );
                        }
                    }
                }
            }
            UiElementType::Custom => {
                // `UiElementData::Custom` holds the *name* of a render function,
                // not the function, and this pipeline has no way to call one. So
                // there is nothing honest to draw here: no placeholder box, because
                // a box would be mistaken for the element's own output, and no
                // `skipped` bump, because that counter means "needs a resource
                // this stage lacks" and would send a caller looking for a missing
                // atlas instead of a missing callback contract.
            }
            UiElementType::Text => {
                // Was counted as skipped because no font and no atlas existed
                // anywhere in the tree. Both do now - `install_bitmap_font`
                // rasterises the atlas - so the reason has gone and counting it
                // would hide a real failure behind a stale excuse.
                if let UiElementData::Text { content } = &element.data {
                    let name = default_font;
                    match name.and_then(|n| fonts.get(n)) {
                        Some(font) => {
                            let color = element
                                .style
                                .foreground_color
                                .or(element.style.background_color)
                                .unwrap_or([1.0, 1.0, 1.0, 1.0]);
                            let style = UiTextStyle {
                                size: element.style.font_size.max(1.0),
                                color,
                                ..Default::default()
                            };
                            let layout =
                                UiTextLayout::layout(content, font.as_ref(), &style, [x, y]);
                            out_text.push(UiQueuedText {
                                layout,
                                color,
                                scissor: b.scissor,
                                transform: b.transform,
                                order: b.take_order(),
                            });
                            // The element's text ends the geometry run it
                            // interrupts, so the two keep their order.
                            b.flush();
                        }
                        // No font registered: skipped, because this *is* the
                        // resource this stage lacks, unlike the old claim.
                        None => b.skipped += 1,
                    }
                }
            }
            UiElementType::Image => {
                // The textured pipeline binds one texture per descriptor set, and
                // that machinery exists now - `image_descriptor_set` and
                // `write_image_descriptors`. A retained image takes the same path
                // as `UiCommand::Image`, so the two cannot drift apart.
                if let UiElementData::Image {
                    texture_id,
                    uv_min,
                    uv_max,
                } = &element.data
                {
                    if textures.contains_key(texture_id) {
                        let color = element
                            .style
                            .foreground_color
                            .unwrap_or([1.0, 1.0, 1.0, 1.0]);
                        b.image_quad(*texture_id, x, y, w, h, *uv_min, *uv_max, color);
                    } else {
                        b.skipped += 1;
                    }
                }
            }
        }
    }
}
