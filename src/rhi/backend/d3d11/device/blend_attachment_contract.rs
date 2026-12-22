//! D3D11's blend state has eight render-target slots.
//!
//! A ninth attachment used to be silently dropped by `take(8)`: the pipeline
//! was created and the extra target was never written. The count check is a
//! pure function so both sides of the boundary are pinned here.

use super::pipelines::check_blend_attachments;

#[test]
fn eight_attachments_fit_and_a_ninth_is_refused() {
    assert!(check_blend_attachments(0).is_ok());
    assert!(check_blend_attachments(8).is_ok());
    let error = check_blend_attachments(9).expect_err("a ninth slot does not exist");
    let text = error.to_string();
    assert!(
        text.contains('9') && text.contains('8'),
        "the refusal names the declared count and the slot limit, got: {text}"
    );
}
