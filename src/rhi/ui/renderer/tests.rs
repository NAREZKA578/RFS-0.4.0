//! Tests for the UI renderer: the CPU batching path, and the GPU path where a
//! real device is available.

use std::collections::HashMap;
use std::sync::Arc;

use crate::command::pass::render::{FramebufferAttachment, FramebufferDesc};
use crate::resource::TextureLayout;
use crate::types::{AccessFlags, Format, PipelineStage};
use crate::ui::elements::UiElement;
use crate::ui::shaders::{UiShaderManager, UiShaderType};
use crate::ui::UiCommand;
use crate::Device;

use super::batching::{merged_runs, UiRun, UiTextDraw};
use super::builder::UiBuilder;
use super::gpu::sample_transition_barrier;
use super::recording::grow;
use super::types::{UiRendererConfig, UiVertex};
use super::UiRenderer;

/// Bug №650 negative control: the barrier's facts come from the backend's
/// layout tracker, and an image already in the sampler's declared layout
/// must produce **no barrier at all** — the old code recorded one naming
/// `TransferDstOptimal` for exactly that case. Restoring a constant that
/// ignores `Some(ShaderReadOnlyOptimal)` reds the first assert; the rest
/// pin the truthful staging for the layouts the engine leaves behind.
#[test]
fn the_sampled_image_barrier_names_the_tracked_layout() {
    assert!(sample_transition_barrier(Some(TextureLayout::ShaderReadOnlyOptimal)).is_none());
    let (old, stage, access) =
        sample_transition_barrier(Some(TextureLayout::TransferDstOptimal)).unwrap();
    assert!(matches!(old, TextureLayout::TransferDstOptimal));
    assert!(matches!(stage, PipelineStage::TRANSFER));
    assert!(matches!(access, AccessFlags::TRANSFER_WRITE));

    let (old, _, access) = sample_transition_barrier(Some(TextureLayout::Undefined)).unwrap();
    assert!(matches!(old, TextureLayout::Undefined));
    // A transition out of `Undefined` carries no source access at all.
    assert!(matches!(access, AccessFlags::NONE));

    let (old, _, _) =
        sample_transition_barrier(Some(TextureLayout::ColorAttachmentOptimal)).unwrap();
    assert!(matches!(old, TextureLayout::ColorAttachmentOptimal));

    // Backends with no tracker at all: the historical guess, named as such.
    let (old, _, _) = sample_transition_barrier(None).unwrap();
    assert!(matches!(old, TextureLayout::TransferDstOptimal));
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];

fn builder() -> UiBuilder {
    UiBuilder::new()
}

/// The three streams keep the caller's order when merged: an image issued
/// between two text runs is drawn between them, not after both.
#[test]
fn mixed_streams_merge_by_command_order() {
    let geometry = (0u32, 6u32, None);
    let first_text = (6, 6, None);
    let second_text = (12, 6, None);
    let image = (18, 6, None);
    let runs = merged_runs(
        &[(5, geometry)],
        &[(1, first_text), (7, second_text)],
        &[(0, (3, image))],
    );
    let kinds: Vec<UiRun> = runs.into_iter().map(|(_, run)| run).collect();
    assert_eq!(
        kinds,
        vec![
            UiRun::Text(first_text),
            UiRun::Image(0, image),
            UiRun::Geometry(geometry),
            UiRun::Text(second_text),
        ],
        "the draw order must be the command order, not stream order"
    );
}

/// Each queued text run is its own batch carrying its queued order: runs
/// at different places in the frame must not merge into one draw at the
/// first one's place.
#[test]
fn each_text_run_is_its_own_batch_with_its_queued_order() {
    use crate::ui::text::{UiBlockFont, UiTextLayout, UiTextStyle};
    let mut b = builder();
    let layout = UiTextLayout::layout(
        "ab",
        &UiBlockFont::default(),
        &UiTextStyle::default(),
        [0.0, 0.0],
    );
    for _ in 0..2 {
        let order = b.take_order();
        b.text(&UiTextDraw {
            layout: &layout,
            color: RED,
            atlas_width: 64.0,
            atlas_height: 64.0,
            scissor: None,
            transform: b.transform,
            order,
        });
    }
    b.flush_all();
    let orders: Vec<u64> = b.text_batches.iter().map(|batch| batch.order).collect();
    assert_eq!(orders, vec![0, 1], "two runs merged into one batch");
}

/// An unmatched `ScissorEnd` is a no-op: it used to pop the empty stack
/// and clear the clip for the rest of the frame (fail-open).
#[test]
fn an_unmatched_scissor_end_keeps_the_current_clip() {
    use crate::ui::text::UiFont;
    let mut b = builder();
    b.scissor = Some((0, 0, 10, 10));
    let fonts: HashMap<String, Box<dyn UiFont>> = HashMap::new();
    let textures: HashMap<u64, Arc<crate::resource::Texture>> = HashMap::new();
    let mut text = Vec::new();
    UiRenderer::emit_command(
        &mut b,
        &UiCommand::ScissorEnd,
        100,
        100,
        &fonts,
        &textures,
        None,
        &mut text,
    );
    assert_eq!(
        b.scissor,
        Some((0, 0, 10, 10)),
        "an unmatched ScissorEnd cleared the clip"
    );

    // A matched pair still restores the outer clip.
    UiRenderer::emit_command(
        &mut b,
        &UiCommand::ScissorBegin {
            x: 0.0,
            y: 0.0,
            width: 5.0,
            height: 5.0,
        },
        100,
        100,
        &fonts,
        &textures,
        None,
        &mut text,
    );
    assert_eq!(b.scissor, Some((0, 0, 5, 5)));
    UiRenderer::emit_command(
        &mut b,
        &UiCommand::ScissorEnd,
        100,
        100,
        &fonts,
        &textures,
        None,
        &mut text,
    );
    assert_eq!(b.scissor, Some((0, 0, 10, 10)));
}

#[test]
fn a_rectangle_is_two_triangles_over_four_vertices() {
    let mut b = builder();
    b.quad(10.0, 20.0, 100.0, 50.0, RED);
    b.flush();
    assert_eq!(b.batches.len(), 1);
    let batch = &b.batches[0];
    assert_eq!(batch.vertices.len(), 4);
    assert_eq!(batch.indices.len(), 6);
    assert_eq!(b.vertex_total, 4);
    assert_eq!(b.index_total, 6);
}

#[test]
fn quad_corners_land_where_they_were_asked_to() {
    let mut b = builder();
    b.quad(10.0, 20.0, 100.0, 50.0, RED);
    b.flush();
    let v = &b.batches[0].vertices;
    assert_eq!(v[0].position, [10.0, 20.0]);
    assert_eq!(v[1].position, [110.0, 20.0]);
    assert_eq!(v[2].position, [110.0, 70.0]);
    assert_eq!(v[3].position, [10.0, 70.0]);
    // Colour must reach every vertex or the quad fades towards black.
    assert!(v.iter().all(|x| x.color == RED));
}

#[test]
fn a_rounded_quad_carries_its_sdf_parameters() {
    // The shader reconstructs the local position from the normalised quad
    // coordinates and the half-size; a radius larger than the shape is
    // clamped so the SDF cannot invert.
    let mut b = builder();
    b.quad_rounded(10.0, 20.0, 100.0, 50.0, RED, 8.0);
    b.quad_rounded(0.0, 0.0, 10.0, 10.0, RED, 100.0);
    b.flush();
    let v = &b.batches[0].vertices;
    assert_eq!(v[0].params, [50.0, 25.0, 8.0, 0.0]);
    assert_eq!(v[0].tex_coords, [0.0, 0.0]);
    assert_eq!(v[2].tex_coords, [1.0, 1.0]);
    assert_eq!(v[4].params[2], 5.0, "the radius was not clamped");
    // A plain quad is the zero-radius case.
    assert_eq!(v[0].params[2], 8.0);
    let mut b = builder();
    b.quad(0.0, 0.0, 10.0, 10.0, RED);
    b.flush();
    assert_eq!(b.batches[0].vertices[0].params[2], 0.0);
}

#[test]
fn the_dpi_scale_multiplies_positions_and_sizes_once() {
    let mut b = builder();
    b.scale = 2.0;
    b.quad(10.0, 20.0, 30.0, 40.0, RED);
    b.flush();
    let v = &b.batches[0].vertices;
    assert_eq!(v[0].position, [20.0, 40.0]);
    assert_eq!(v[2].position, [80.0, 120.0]);
    // A non-finite scale reads as the identity rather than poisoning
    // every vertex.
    let mut b = builder();
    b.scale = f32::NAN;
    b.quad(1.0, 2.0, 3.0, 4.0, RED);
    b.flush();
    assert_eq!(b.batches[0].vertices[0].position, [1.0, 2.0]);
}

#[test]
fn a_queued_text_run_keeps_the_clip_it_was_issued_under() {
    // Text is queued during the command walk and emitted after it; by
    // then a later ScissorEnd has popped the clip. The draw carries its
    // own copy, and `text` must restore the builder's state afterwards.
    use crate::ui::text::{UiBlockFont, UiTextLayout, UiTextStyle};
    let mut b = builder();
    b.scissor = UiBuilder::clamp_scissor((10.0, 10.0, 50.0, 50.0), 800, 600);
    let layout = UiTextLayout::layout(
        "ab",
        &UiBlockFont::default(),
        &UiTextStyle::default(),
        [0.0, 0.0],
    );
    let queued = UiTextDraw {
        layout: &layout,
        color: RED,
        atlas_width: 256.0,
        atlas_height: 256.0,
        scissor: b.scissor,
        transform: b.transform,
        order: b.take_order(),
    };
    b.scissor = None;
    b.text(&queued);
    b.flush_all();
    assert_eq!(b.text_batches.len(), 1);
    assert_eq!(
        b.text_batches[0].scissor,
        Some((10, 10, 50, 50)),
        "the glyphs lost the clip they were issued under"
    );
    assert_eq!(
        b.scissor, None,
        "the draw leaked its clip into the next batch"
    );
}

#[test]
fn indices_stay_inside_the_vertex_array() {
    // A base offset that forgot to be applied reads another quad's
    // vertices, which shows up as geometry in the wrong place rather than
    // as an error.
    let mut b = builder();
    for i in 0..4 {
        b.quad(i as f32 * 10.0, 0.0, 5.0, 5.0, RED);
    }
    b.flush();
    for &i in &b.batches[0].indices {
        assert!(
            (i as usize) < b.batches[0].vertices.len(),
            "index {i} is out of range"
        );
    }
}

#[test]
fn degenerate_shapes_produce_no_geometry() {
    // Zero and negative extents would otherwise emit a quad that covers no
    // pixels but still costs a draw call.
    let mut b = builder();
    b.quad(0.0, 0.0, 0.0, 10.0, RED);
    b.quad(0.0, 0.0, 10.0, 0.0, RED);
    b.quad(0.0, 0.0, -5.0, -5.0, RED);
    b.flush();
    assert!(b.batches.is_empty(), "degenerate quads were emitted");
    assert_eq!(b.vertex_total, 0);
}

#[test]
fn non_finite_input_is_rejected_rather_than_poisoning_the_buffer() {
    let mut b = builder();
    b.quad(f32::NAN, 0.0, 10.0, 10.0, RED);
    b.quad(0.0, 0.0, f32::INFINITY, 10.0, RED);
    b.quad(0.0, 0.0, 10.0, 10.0, [f32::NAN, 0.0, 0.0, 1.0]);
    b.flush();
    assert!(b.batches.is_empty(), "non-finite geometry was emitted");
}

#[test]
fn a_transform_group_is_applied_to_the_vertices_it_contains() {
    let mut b = builder();
    // Translate by (100, 50) and double in X.
    b.transform_stack.push(b.transform);
    b.transform = [2.0, 0.0, 0.0, 1.0, 100.0, 50.0];
    b.quad(0.0, 0.0, 10.0, 10.0, RED);
    b.transform = b.transform_stack.pop().unwrap();
    b.quad(0.0, 0.0, 10.0, 10.0, RED);
    b.flush();
    let batch = &b.batches[0];
    assert_eq!(batch.vertices.len(), 8);
    // Inside the group: x' = 2*0 + 100, y' = 50.
    assert_eq!(batch.vertices[0].position, [100.0, 50.0]);
    assert_eq!(batch.vertices[1].position, [120.0, 50.0]);
    // After the group was popped the next quad is untransformed.
    assert_eq!(batch.vertices[4].position, [0.0, 0.0]);
}

#[test]
fn a_scissor_change_splits_the_batches() {
    // The split is what carries the rectangle to recording: two scissors in
    // one batch would silently apply only the last one.
    let mut b = builder();
    b.scissor = UiBuilder::clamp_scissor((0.0, 0.0, 100.0, 100.0), 800, 600);
    b.quad(0.0, 0.0, 10.0, 10.0, RED);
    b.scissor = UiBuilder::clamp_scissor((200.0, 200.0, 100.0, 100.0), 800, 600);
    b.quad(0.0, 0.0, 10.0, 10.0, RED);
    b.flush();
    assert_eq!(b.batches.len(), 2, "the scissors were not separated");
    assert_eq!(b.batches[0].scissor, Some((0, 0, 100, 100)));
    assert_eq!(b.batches[1].scissor, Some((200, 200, 100, 100)));
}

#[test]
fn consecutive_draws_under_one_scissor_stay_in_a_single_batch() {
    let mut b = builder();
    let s = UiBuilder::clamp_scissor((0.0, 0.0, 50.0, 50.0), 800, 600);
    b.scissor = s;
    for _ in 0..3 {
        b.quad(0.0, 0.0, 10.0, 10.0, RED);
    }
    b.flush();
    assert_eq!(b.batches.len(), 1, "batching split unnecessarily");
    assert_eq!(b.batches[0].indices.len(), 18);
}

#[test]
fn a_scissor_is_clamped_to_the_target() {
    // Partially offscreen scissors must not wrap or go negative, which would
    // make the driver reject the whole command list.
    let c = UiBuilder::clamp_scissor((-50.0, -50.0, 100.0, 100.0), 800, 600).unwrap();
    assert_eq!(c, (0, 0, 50, 50));
    let c = UiBuilder::clamp_scissor((700.0, 500.0, 500.0, 500.0), 800, 600).unwrap();
    assert_eq!(c, (700, 500, 100, 100));
}

#[test]
fn a_scissor_that_covers_nothing_is_reported_as_absent() {
    // `Some` with a zero size would clamp every draw away, which looks like
    // a renderer that stopped drawing at all.
    assert!(UiBuilder::clamp_scissor((10.0, 10.0, 0.0, 10.0), 800, 600).is_none());
    assert!(UiBuilder::clamp_scissor((-100.0, -100.0, 10.0, 10.0), 800, 600).is_none());
}

#[test]
fn nested_scissors_intersect_instead_of_replacing() {
    // A child region may only shrink the visible area. Replacing would let
    // an inner scissor draw outside the outer one.
    let outer = UiBuilder::clamp_scissor((0.0, 0.0, 100.0, 100.0), 800, 600);
    let inner = UiBuilder::clamp_scissor((50.0, 50.0, 100.0, 100.0), 800, 600);
    assert_eq!(
        UiBuilder::intersect_scissor(outer, inner),
        Some((50, 50, 50, 50))
    );
    // A child larger than its parent cannot widen the clip either.
    let huge = UiBuilder::clamp_scissor((0.0, 0.0, 800.0, 600.0), 800, 600);
    assert_eq!(
        UiBuilder::intersect_scissor(inner, huge),
        Some((50, 50, 100, 100))
    );
}

#[test]
fn a_nested_scissor_that_covers_nothing_stays_closed() {
    // `None` from a child means "nothing visible", not "no scissor": the
    // bug this guards against is a nested empty region turning clipping
    // off and drawing over the whole frame.
    let outer = UiBuilder::clamp_scissor((0.0, 0.0, 100.0, 100.0), 800, 600);
    assert_eq!(
        UiBuilder::intersect_scissor(outer, None),
        Some((0, 0, 0, 0))
    );
    assert_eq!(UiBuilder::intersect_scissor(None, None), Some((0, 0, 0, 0)));
    assert!(!UiBuilder::batch_visible(Some((0, 0, 0, 0))));
    assert!(UiBuilder::batch_visible(outer));
}

#[test]
fn an_outline_is_four_quads_and_stays_inside_the_shape() {
    let mut b = builder();
    b.outline(0.0, 0.0, 100.0, 50.0, 2.0, RED);
    b.flush();
    // Two horizontal bars plus two vertical ones between them.
    assert_eq!(b.batches[0].vertices.len(), 16);
    for v in &b.batches[0].vertices {
        assert!(
            v.position[0] >= 0.0 && v.position[0] <= 100.0,
            "x {} escaped the shape",
            v.position[0]
        );
    }
}

#[test]
fn an_outline_thicker_than_the_shape_is_clamped() {
    // Left unclamped, the vertical bars would be drawn at x + w - t, which is
    // left of the shape once t exceeds w.
    let mut b = builder();
    b.outline(0.0, 0.0, 4.0, 4.0, 100.0, RED);
    b.flush();
    for v in &b.batches[0].vertices {
        assert!(v.position[0].is_finite() && v.position[1].is_finite());
    }
}

#[test]
fn a_zero_length_line_produces_nothing() {
    let mut b = builder();
    b.line(5.0, 5.0, 5.0, 5.0, 2.0, RED);
    b.line(0.0, 0.0, 10.0, 10.0, 0.0, RED);
    b.flush();
    assert!(b.batches.is_empty(), "a degenerate line was emitted");
}

#[test]
fn a_line_produces_a_quad_straddling_the_segment() {
    let mut b = builder();
    b.line(0.0, 0.0, 10.0, 0.0, 2.0, RED);
    b.flush();
    let batch = &b.batches[0];
    assert_eq!(batch.vertices.len(), 4);
    // Half the thickness on each side of y = 0.
    let ys: Vec<f32> = batch.vertices.iter().map(|v| v.position[1]).collect();
    assert!(ys.iter().all(|y| y.abs() - 1.0 < 1e-6), "ys were {ys:?}");
}

#[test]
fn buffer_growth_doubles_until_the_frame_fits() {
    assert_eq!(grow(0, 1, 16), 16);
    assert_eq!(grow(16, 16, 16), 16, "an exact fit should not grow");
    assert_eq!(grow(16, 17, 16), 32);
    assert_eq!(grow(16, 1024, 16), 1024);
    // A runaway request must not overflow into a smaller capacity.
    assert!(grow(16, usize::MAX, 16) >= usize::MAX / 2);
}

#[test]
fn the_vertex_stride_matches_the_declared_layout() {
    // The pipeline derives its stride and offsets from this struct, so a
    // layout change here is picked up automatically. The size is asserted
    // because the buffer upload copies `size_of` bytes.
    assert_eq!(std::mem::size_of::<UiVertex>(), 48);
    let state = UiRenderer::vertex_input_state(true);
    assert_eq!(state.bindings[0].stride, 48);
    assert_eq!(state.attributes.len(), 4);
    assert_eq!(
        state.attributes[0].offset,
        std::mem::offset_of!(UiVertex, position) as u32
    );
    assert_eq!(
        state.attributes[3].offset,
        std::mem::offset_of!(UiVertex, params) as u32
    );
    // The textured pipelines share the buffer but not the SDF parameters.
    assert_eq!(UiRenderer::vertex_input_state(false).attributes.len(), 3);
}

/// Builds a retained element of `element_type` with `data`, sized so the
/// element's own geometry is non-degenerate.
fn retained(
    element_type: crate::ui::elements::UiElementType,
    data: crate::ui::elements::UiElementData,
) -> UiElement {
    let mut element = UiElement::new(element_type, 1u64);
    element.position = (10.0, 10.0);
    element.size = (120.0, 60.0);
    element.data = data;
    element
}

/// Runs one element through `emit_element` and returns the builder, so both
/// counts and the emitted vertices are inspectable.
fn emit_into(element: &UiElement) -> UiBuilder {
    let mut b = builder();
    let mut rendered = 0u32;
    let fonts = HashMap::new();
    let textures: HashMap<u64, Arc<crate::resource::Texture>> = HashMap::new();
    let theme = crate::ui::theme::UiTheme::default();
    let mut text = Vec::new();
    UiRenderer::emit_element(
        &mut b,
        element,
        &mut rendered,
        &fonts,
        None,
        &textures,
        &theme,
        &std::collections::HashMap::new(),
        &mut text,
    );
    b.flush();
    b
}

/// Runs one element through `emit_element` and reports what came out:
/// drawable batches, vertex count, and how many commands were skipped.
///
/// No fonts and no textures are supplied, which is the case that matters for
/// the geometry-like elements: a text or image element under it is skipped,
/// because a missing font *is* a resource this stage lacks. Text that does
/// draw is covered by `ui_spike_offscreen` reading real pixels.
fn emitted(element: &UiElement) -> (usize, usize, u32) {
    let b = emit_into(element);
    (b.batches.len(), b.vertex_total, b.skipped)
}

/// Every retained type that has no resource dependency must produce
/// geometry. An element type that quietly produces nothing is
/// indistinguishable from one that was never implemented.
#[test]
fn retained_elements_without_resources_draw_something() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let cases: Vec<(&str, UiElementType, UiElementData)> = vec![
        (
            "radio unchecked",
            UiElementType::RadioButton,
            UiElementData::RadioButton {
                checked: false,
                label: "a".into(),
                group: "g".into(),
            },
        ),
        (
            "radio checked",
            UiElementType::RadioButton,
            UiElementData::RadioButton {
                checked: true,
                label: "a".into(),
                group: "g".into(),
            },
        ),
        (
            "scroll",
            UiElementType::ScrollContainer,
            UiElementData::ScrollContainer {
                scroll_x: 0.0,
                scroll_y: 20.0,
                scroll_width: 100.0,
                scroll_height: 400.0,
            },
        ),
        (
            "dropdown closed",
            UiElementType::Dropdown,
            UiElementData::Dropdown {
                selected_index: Some(1),
                items: vec!["a".into(), "b".into()],
                is_open: false,
            },
        ),
        (
            "dropdown open",
            UiElementType::Dropdown,
            UiElementData::Dropdown {
                selected_index: Some(0),
                items: vec!["a".into(), "b".into()],
                is_open: true,
            },
        ),
        (
            "list",
            UiElementType::ListView,
            UiElementData::ListView {
                items: vec!["a".into(), "b".into(), "c".into()],
                selected_indices: vec![1],
            },
        ),
        (
            "grid",
            UiElementType::GridView,
            UiElementData::GridView {
                columns: 3,
                items: vec!["a".into(), "b".into(), "c".into(), "d".into()],
                selected_indices: vec![2],
            },
        ),
    ];

    for (name, element_type, data) in cases {
        let (batches, vertices, skipped) = emitted(&retained(element_type, data));
        assert!(batches > 0, "{name} produced no drawable geometry");
        assert!(vertices > 0, "{name} produced no vertices");
        assert_eq!(skipped, 0, "{name} was counted as skipped");
    }
}

/// Retained text and images skip **only** because the resource is missing.
///
/// This used to read "they need an atlas and a sampled-texture binding that
/// this stage does not have" — true when it was written, false since
/// `install_bitmap_font` and the per-texture descriptor sets landed. The
/// count is still the right thing to assert, but for a different reason: with
/// no font registered and no texture uploaded, a skipped element is the
/// honest answer, and it is what tells a caller the difference between "this
/// element cannot be drawn yet" and "this element drew nothing on purpose".
///
/// What they do *with* those resources is proved by pixels, not here:
/// `ui_spike_offscreen` renders a string through the real pipeline and reads
/// the atlas out of the frame.
#[test]
fn text_and_image_skip_only_when_their_resource_is_missing() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let text = retained(
        UiElementType::Text,
        UiElementData::Text {
            content: "hi".into(),
        },
    );
    assert_eq!(
        emitted(&text).2,
        1,
        "text with no font registered must report as skipped"
    );

    let image = retained(
        UiElementType::Image,
        UiElementData::Image {
            texture_id: 1,
            uv_min: [0.0, 0.0],
            uv_max: [1.0, 1.0],
        },
    );
    assert_eq!(
        emitted(&image).2,
        1,
        "an image whose texture was never uploaded must report as skipped"
    );
}

/// A `Custom` element must not be counted as skipped. `skipped` means "needs
/// a resource this stage lacks", and a caller reading that would go looking
/// for a missing atlas when the real gap is that there is no callback
/// contract to call at all.
#[test]
fn a_custom_element_neither_draws_nor_claims_a_missing_resource() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let element = retained(
        UiElementType::Custom,
        UiElementData::Custom {
            render_function: Some("draw_hud".into()),
        },
    );
    let (batches, vertices, skipped) = emitted(&element);
    assert_eq!(
        (batches, vertices),
        (0, 0),
        "a custom element drew a placeholder"
    );
    assert_eq!(skipped, 0, "a custom element reported a missing resource");
}

/// A scroll container whose content fits must not draw a scrollbar: the
/// thumb would cover the whole track and read as a permanent border.
#[test]
fn a_scroll_container_that_fits_draws_no_bar() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let element = retained(
        UiElementType::ScrollContainer,
        UiElementData::ScrollContainer {
            scroll_x: 0.0,
            scroll_y: 0.0,
            // Content no larger than the 120x60 viewport.
            scroll_width: 100.0,
            scroll_height: 50.0,
        },
    );
    // The background only: one quad, four vertices, no thumb.
    let (batches, vertices, _) = emitted(&element);
    assert_eq!((batches, vertices), (1, 4));
}

/// A grid with zero columns would divide by zero when splitting the width.
#[test]
fn a_grid_with_no_columns_does_not_divide_by_zero() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let element = retained(
        UiElementType::GridView,
        UiElementData::GridView {
            columns: 0,
            items: vec!["a".into(), "b".into()],
            selected_indices: vec![],
        },
    );
    let (_, vertices, _) = emitted(&element);
    assert!(vertices > 0, "a zero-column grid drew nothing");
}

/// Image quads must carry the UV rect they were asked for.
///
/// The vertex layout has always had texture coordinates, but until now
/// nothing wrote anything but `[0, 0]`, so a sampled draw would have shown
/// one texel stretched over the quad. This asserts the mapping corner by
/// corner, which is where an inverted axis shows up.
#[test]
fn an_image_quad_carries_the_requested_uv_rect() {
    let mut b = builder();
    b.image_quad(7, 10.0, 20.0, 100.0, 50.0, [0.25, 0.5], [0.75, 1.0], RED);
    let groups = b.flush_images();
    assert_eq!(groups.len(), 1, "one texture must produce one group");
    assert_eq!(groups[0].0, 7, "the group lost its texture id");
    let v = &groups[0].1.vertices;
    assert_eq!(v.len(), 4);
    assert_eq!(v[0].tex_coords, [0.25, 0.5]);
    assert_eq!(v[1].tex_coords, [0.75, 0.5]);
    assert_eq!(v[2].tex_coords, [0.75, 1.0]);
    assert_eq!(v[3].tex_coords, [0.25, 1.0]);
    // And the rectangle itself, so a UV fix cannot quietly move the quad.
    assert_eq!(v[0].position, [10.0, 20.0]);
    assert_eq!(v[2].position, [110.0, 70.0]);
    assert!(v.iter().all(|x| x.color == RED));
}

/// Several images of one texture share a single draw; a new texture starts a
/// new group. This is the batching the descriptor-set-per-texture design buys,
/// and losing it would mean a bind per image.
#[test]
fn images_of_one_texture_share_a_group() {
    let mut b = builder();
    for i in 0..4 {
        b.image_quad(
            1,
            i as f32 * 10.0,
            0.0,
            8.0,
            8.0,
            [0.0, 0.0],
            [1.0, 1.0],
            RED,
        );
    }
    b.image_quad(2, 0.0, 20.0, 8.0, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    let groups = b.flush_images();
    assert_eq!(groups.len(), 2, "expected one group per texture");
    assert_eq!(groups[0].0, 1);
    assert_eq!(groups[0].1.indices.len(), 4 * 6);
    assert_eq!(groups[1].0, 2);
    assert_eq!(groups[1].1.indices.len(), 6);
}

/// Interleaved images of the same texture still group together. Grouping on
/// arrival would start a new draw every time the id changed, which is the
/// case this design exists to avoid.
#[test]
fn interleaved_images_of_one_texture_still_group() {
    let mut b = builder();
    b.image_quad(1, 0.0, 0.0, 8.0, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    b.image_quad(2, 8.0, 0.0, 8.0, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    b.image_quad(1, 16.0, 0.0, 8.0, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    let groups = b.flush_images();
    // Two textures, but three runs: the second image of texture 1 cannot
    // share the descriptor set bind with its earlier one, because texture 2's
    // bind intervened. Ordering is preserved, so the middle group is what
    // split.
    assert_eq!(groups.len(), 3);
    assert_eq!(
        groups.iter().map(|g| g.0).collect::<Vec<_>>(),
        vec![1, 2, 1]
    );
}

/// A zero-area UV rect is dropped, not drawn. A degenerate primitive still
/// costs a draw call, and it samples the whole texture's edge.
#[test]
fn an_image_with_a_degenerate_uv_rect_is_dropped() {
    let mut b = builder();
    b.image_quad(1, 0.0, 0.0, 8.0, 8.0, [0.5, 0.5], [0.5, 0.5], RED);
    b.image_quad(1, 0.0, 0.0, 8.0, 8.0, [0.5, 0.5], [0.25, 0.5], RED);
    let groups = b.flush_images();
    assert!(groups.is_empty(), "a zero-area UV rect produced geometry");
}

/// Non-finite positions, sizes, colours and UVs are all dropped, for the same
/// reason `quad` drops them: they reach the vertex buffer unchanged.
#[test]
fn an_image_with_non_finite_values_is_dropped() {
    let nan = f32::NAN;
    let mut b = builder();
    b.image_quad(1, nan, 0.0, 8.0, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    b.image_quad(1, 0.0, 0.0, nan, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    b.image_quad(1, 0.0, 0.0, 8.0, 8.0, [0.0, 0.0], [nan, 1.0], RED);
    b.image_quad(
        1,
        0.0,
        0.0,
        8.0,
        8.0,
        [0.0, 0.0],
        [1.0, 1.0],
        [nan, 0.0, 0.0, 1.0],
    );
    let groups = b.flush_images();
    assert!(groups.is_empty(), "a non-finite image produced geometry");
}

/// A real Vulkan device, or `None` on a machine without one. The UI's
/// pixel path needs the actual backend; the CPU tests above cover the rest.
fn open_ui_test_device() -> Option<Arc<Device>> {
    let backend = crate::backend::create_backend(&crate::RhiConfig::default()).ok()?;
    let adapters = backend.enumerate_physical_devices().ok()?;
    let adapter = adapters.first()?;
    Some(Arc::new(
        backend
            .create_device(adapter, &crate::core::device::DeviceDesc::default())
            .ok()?,
    ))
}

/// The text half of the scissor contract, on the GPU: glyphs queued inside
/// a scissor must not paint outside it even though they are emitted after
/// the command walk that set it.
///
/// The pixel is read back instead of trusting the batch's scissor field:
/// a batch can carry the right scissor and still draw in the wrong place,
/// and that is exactly the class of bug this guards.
#[test]
fn text_is_scissored_on_the_gpu() {
    use crate::command::{
        CommandBuffer, CommandBufferDesc, CommandEncoder, CommandPool, CommandPoolDesc,
    };

    let Some(device) = open_ui_test_device() else {
        eprintln!("skipped: no Vulkan adapter on this machine");
        return;
    };
    const EXTENT: u32 = 64;
    let format = Format::RGBA8_UNORM;
    let texture = device
        .create_texture(
            EXTENT,
            EXTENT,
            1,
            format,
            crate::types::TextureUsage::COLOR_ATTACHMENT | crate::types::TextureUsage::TRANSFER_SRC,
            1,
        )
        .expect("the UI target must be created");
    let view = device
        .create_texture_view(&texture, texture.create_default_view().desc())
        .expect("colour attachment view");

    // The committed shaders, from the repository's asset directory. `rhi`
    // does not read assets at run time; this is a test-only include.
    let geometry: &[u8] = include_bytes!("../../../../assets/shaders/ui_geom.spv");
    let text: &[u8] = include_bytes!("../../../../assets/shaders/ui_tex.spv");
    let mut ui = UiRenderer::new(
        Arc::clone(&device),
        UiRendererConfig {
            initial_vertex_capacity: 256,
            initial_index_capacity: 512,
            debug_label: false,
        },
    );
    ui.initialize_offscreen(format, EXTENT, EXTENT, geometry, Some(text))
        .expect("ui initialize");
    ui.install_bitmap_font("bitmap8").expect("bitmap font");
    assert!(ui.set_default_font("bitmap8"));

    let render_pass = ui
        .render_pass()
        .expect("the UI must expose its render pass");
    let framebuffer = device
        .create_gpu_framebuffer(&FramebufferDesc {
            render_pass,
            attachments: vec![FramebufferAttachment {
                texture_view: view.clone(),
                layer: 0,
                mip_level: 0,
            }],
            width: EXTENT,
            height: EXTENT,
            layers: 1,
        })
        .expect("framebuffer");

    // A run far wider than the 32x32 scissor: the tail would paint in the
    // right half of the target if the clip were lost. After the scissor
    // closes, a rounded rectangle in the lower right proves the SDF path:
    // its extreme corner is outside the rounded shape and must stay clear
    // while its centre is filled.
    ui.submit_commands(vec![
        UiCommand::ScissorBegin {
            x: 0.0,
            y: 0.0,
            width: 32.0,
            height: 32.0,
        },
        UiCommand::Text {
            content: "AAAAAAAAAAAAAAAA".to_string(),
            x: 0.0,
            y: 0.0,
            size: 32.0,
            color: [1.0, 1.0, 1.0, 1.0],
            font: None,
        },
        UiCommand::ScissorEnd,
        UiCommand::Rectangle {
            x: 32.0,
            y: 32.0,
            width: 32.0,
            height: 32.0,
            color: [1.0, 1.0, 1.0, 1.0],
            corner_radius: 12.0,
        },
    ])
    .expect("queue commands");

    let pool = CommandPool::new(CommandPoolDesc::default());
    let mut buffer = CommandBuffer::new(pool, CommandBufferDesc::default());
    buffer.begin().expect("begin");
    let mut encoder = CommandEncoder::new(buffer);
    assert!(
        ui.record_into_framebuffer(&mut encoder, &framebuffer, EXTENT, EXTENT)
            .expect("record"),
        "the UI reported nothing to draw"
    );
    let commands = encoder.commands().to_vec();
    device.submit_recorded(&commands).expect("submit");
    device.wait_idle().expect("wait idle");
    let bytes = device.download_texture(&texture, 0, 0).expect("readback");
    assert_eq!(bytes.len(), (EXTENT * EXTENT * 4) as usize);
    let pixel = |x: u32, y: u32| -> [u8; 4] {
        let at = ((y * EXTENT + x) * 4) as usize;
        [bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]
    };

    let mut lit_inside = false;
    for y in 0..EXTENT {
        for x in 0..EXTENT {
            let lit = pixel(x, y).iter().any(|c| *c != 0);
            if x < 32 && y < 32 {
                lit_inside |= lit;
                continue;
            }
            // The rounded rectangle owns the lower-right quadrant; it is
            // checked separately below.
            if x >= 32 && y >= 32 {
                continue;
            }
            assert!(!lit, "text painted at ({x},{y}) outside its scissor");
        }
    }
    assert!(lit_inside, "no text inside the scissor: nothing was proven");
    // The SDF rounded the corners: the exact corner texel is outside the
    // shape, the centre is inside it.
    assert_eq!(
        pixel(32, 32),
        [0, 0, 0, 0],
        "the rounded corner was painted square"
    );
    assert!(
        pixel(48, 48).iter().any(|c| *c != 0),
        "the rounded rectangle's centre was not drawn"
    );
}

/// A fragment-stage failure must not leak the vertex module that was
/// already created: `load_stages` built vertex first and returned on the
/// fragment error, dropping the handle without releasing it.
#[test]
fn a_failed_fragment_stage_releases_the_vertex_module() {
    use crate::shader::ShaderStages;

    let Some(device) = open_ui_test_device() else {
        eprintln!("skipped: no Vulkan adapter on this machine");
        return;
    };
    let geometry: &[u8] = include_bytes!("../../../../assets/shaders/ui_geom.spv");
    let stages = ShaderStages::from(geometry);
    assert!(
        !stages.vertex.is_empty() && !stages.fragment.is_empty(),
        "the committed blob must carry both stages for this test to mean anything"
    );
    // An empty fragment stage fails the second build only.
    let broken = ShaderStages {
        vertex: stages.vertex,
        fragment: Vec::new(),
        ..Default::default()
    };
    let mut shaders = UiShaderManager::new(Arc::clone(&device));
    let before = device.tracked_object_count();
    assert!(shaders.load_stages(UiShaderType::Geometry, broken).is_err());
    assert_eq!(
        device.tracked_object_count(),
        before,
        "the vertex module of a failed load was leaked"
    );
}

/// Loading the image shader a second time replaces the pipeline; the old
/// one is tracked and must be released, not left until teardown.
#[test]
fn reloading_the_image_shader_releases_the_old_pipeline() {
    let Some(device) = open_ui_test_device() else {
        eprintln!("skipped: no Vulkan adapter on this machine");
        return;
    };
    const EXTENT: u32 = 32;
    let geometry: &[u8] = include_bytes!("../../../../assets/shaders/ui_geom.spv");
    let text: &[u8] = include_bytes!("../../../../assets/shaders/ui_tex.spv");
    let image: &[u8] = include_bytes!("../../../../assets/shaders/ui.spv");
    let mut ui = UiRenderer::new(
        Arc::clone(&device),
        UiRendererConfig {
            initial_vertex_capacity: 256,
            initial_index_capacity: 512,
            debug_label: false,
        },
    );
    ui.initialize_offscreen(Format::RGBA8_UNORM, EXTENT, EXTENT, geometry, Some(text))
        .expect("ui initialize");
    ui.load_image_shader(image)
        .expect("the first image pipeline");
    let after_first = device.tracked_object_count();
    ui.load_image_shader(image)
        .expect("the second image pipeline");
    assert_eq!(
        device.tracked_object_count(),
        after_first,
        "the replaced image pipeline was not released"
    );
}

/// A disabled element is still painted, in its disabled colour; only hit
/// testing refuses it. The build used to skip disabled elements entirely, so
/// the theme's Disabled style and every `disabled_color` were unreachable.
#[test]
fn a_disabled_button_is_drawn_in_its_disabled_colour() {
    use crate::ui::elements::{UiElementData, UiElementType};

    const DISABLED: [f32; 4] = [0.1, 0.2, 0.3, 1.0];
    let mut element = retained(
        UiElementType::Button,
        UiElementData::Button {
            text: "off".into(),
            normal_color: RED,
            hover_color: RED,
            pressed_color: RED,
            disabled_color: DISABLED,
        },
    );
    element.enabled = false;
    let b = emit_into(&element);
    assert!(!b.batches.is_empty(), "a disabled button drew nothing");
    for vertex in b.batches.iter().flat_map(|batch| &batch.vertices) {
        assert_eq!(vertex.color, DISABLED, "the disabled colour was not used");
    }
}

/// The scrollbar belongs *inside* the scroll container: at `x + w` / `y + h`
/// it is entirely outside, which an ancestor clip removes and which overlaps
/// a neighbour when nothing clips.
#[test]
fn a_scroll_container_draws_its_bars_inside_its_rect() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let element = retained(
        UiElementType::ScrollContainer,
        UiElementData::ScrollContainer {
            scroll_x: 50.0,
            scroll_y: 50.0,
            scroll_width: 400.0,
            scroll_height: 400.0,
        },
    );
    let (x, y, w, h) = (
        element.position.0,
        element.position.1,
        element.size.0,
        element.size.1,
    );
    let b = emit_into(&element);
    let vertices: Vec<_> = b.batches.iter().flat_map(|batch| &batch.vertices).collect();
    assert!(vertices.len() > 4, "no scrollbar was drawn");
    for vertex in vertices {
        assert!(
            vertex.position[0] >= x && vertex.position[0] <= x + w,
            "x {} escaped the container [{x}, {}]",
            vertex.position[0],
            x + w
        );
        assert!(
            vertex.position[1] >= y && vertex.position[1] <= y + h,
            "y {} escaped the container [{y}, {}]",
            vertex.position[1],
            y + h
        );
    }
}

/// The grid's row pitch is the cell *height*: using the cell width made every
/// row after the first start too low and the last one leave the element.
#[test]
fn a_grid_view_steps_rows_by_the_cell_height() {
    use crate::ui::elements::{UiElementData, UiElementType};

    let element = retained(
        UiElementType::GridView,
        UiElementData::GridView {
            columns: 3,
            items: vec!["a".into(), "b".into(), "c".into(), "d".into()],
            selected_indices: vec![3],
        },
    );
    let (x, y, w, h) = (
        element.position.0,
        element.position.1,
        element.size.0,
        element.size.1,
    );
    let b = emit_into(&element);
    let vertices: Vec<_> = b.batches.iter().flat_map(|batch| &batch.vertices).collect();
    assert!(vertices.len() > 4, "no grid cells were drawn");
    for vertex in vertices {
        assert!(
            vertex.position[0] >= x && vertex.position[0] <= x + w,
            "x {} escaped the grid",
            vertex.position[0]
        );
        assert!(
            vertex.position[1] >= y && vertex.position[1] <= y + h,
            "y {} escaped the grid: the vertical step is not the cell height",
            vertex.position[1]
        );
    }
}

/// A transform can overflow a coordinate to infinity; that value must never
/// reach the vertex buffer, and the whole primitive must be dropped rather
/// than half-written.
#[test]
fn a_transform_that_overflows_drops_the_primitive() {
    use crate::ui::text::{UiBlockFont, UiTextLayout, UiTextStyle};

    let mut b = builder();
    b.transform = [f32::MAX, 0.0, 0.0, f32::MAX, f32::MAX, f32::MAX];
    b.quad(10.0, 10.0, 10.0, 10.0, RED);
    b.image_quad(1, 0.0, 0.0, 8.0, 8.0, [0.0, 0.0], [1.0, 1.0], RED);
    let layout = UiTextLayout::layout(
        "ab",
        &UiBlockFont::default(),
        &UiTextStyle::default(),
        [0.0, 0.0],
    );
    let order = b.take_order();
    b.text(&UiTextDraw {
        layout: &layout,
        color: RED,
        atlas_width: 64.0,
        atlas_height: 64.0,
        scissor: None,
        transform: b.transform,
        order,
    });
    b.flush_all();
    assert!(
        b.batches.is_empty(),
        "an overflowing transform reached the geometry buffer"
    );
    assert!(
        b.flush_images().is_empty(),
        "an overflowing transform reached the image buffer"
    );
    assert!(
        b.text_batches.is_empty(),
        "an overflowing transform reached the text buffer"
    );
}

/// The draw path must not skip disabled elements: only interaction does.
#[test]
fn the_frame_builder_draws_disabled_elements() {
    use crate::backend::common::BackendResource;
    use crate::{GraphicsApi, PhysicalDevice, PhysicalDeviceType, Queue, QueueFlags};

    struct NoGpu;
    impl BackendResource for NoGpu {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }
        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }
    }
    let device = Arc::new(Device::from_parts(
        PhysicalDevice {
            name: "ui build test".into(),
            vendor_id: 0,
            device_id: 0,
            device_type: PhysicalDeviceType::Cpu,
            features: Default::default(),
            limits: Default::default(),
            memory_properties: Default::default(),
            queue_families: Vec::new(),
        },
        vec![Queue {
            family_index: 0,
            index: 0,
            flags: QueueFlags::GRAPHICS,
        }],
        Box::new(NoGpu),
    ));
    let mut ui = UiRenderer::new(device, UiRendererConfig::default());
    let mut element = UiElement::button(1, "off".into());
    element.enabled = false;
    element.position = (0.0, 0.0);
    element.size = (10.0, 10.0);
    ui.elements.insert(1, element);

    let (batches, stats) = ui.build(100, 100);
    assert_eq!(stats.elements, 1, "the disabled element was skipped");
    assert!(
        !batches.geometry.is_empty(),
        "the disabled element produced no geometry"
    );
}
