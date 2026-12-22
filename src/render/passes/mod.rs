//! Render Passes Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

pub mod base;
pub mod cluster;
pub mod depth_target;
pub mod forward;
pub mod fxaa;
pub mod geometry;
pub mod mirror;
pub mod particle_composite;
pub mod particles;
pub mod postprocess_bloom;
pub mod present_scene_color;
pub mod shadow;
pub mod transparent;
pub mod ui;
pub mod water;
pub use cluster::ClusterPass;
pub use depth_target::DepthTarget;
pub use forward::ForwardPass;
pub use fxaa::FxaaPass;
pub use geometry::GeometryPass;
pub use mirror::MirrorPass;
pub use particle_composite::ParticleCompositePass;
pub use particles::ParticlePass;
pub use postprocess_bloom::PostProcessBloomPass;
pub use present_scene_color::PresentSceneColorPass;
pub use shadow::ShadowPass;
pub use transparent::TransparentPass;
pub use ui::{UIConfig, UIPass};
pub use water::WaterPass;

use crate::rhi::sync::barrier::TextureBarrier;
use crate::rhi::{AccessFlags, TextureLayout, TextureView};

/// The transition a "readable" shared-depth colour attachment needs before its
/// render pass starts.
///
/// The readable render-pass variants declare `ShaderReadOnlyOptimal` as the
/// colour attachment's *initial* layout, but the pass before it may have left
/// the image anywhere: the tracker only knows what was submitted, so the
/// variant cannot be chosen from it. The barrier asks the backend for the
/// actual old layout (`auto_layout`); `ColorAttachmentOptimal` is only the
/// fallback for an image the backend does not track.
pub(crate) fn shared_color_transition(
    view: Option<&TextureView>,
    readable: bool,
) -> Vec<TextureBarrier> {
    if !readable {
        return Vec::new();
    }
    let Some(view) = view else {
        return Vec::new();
    };
    vec![TextureBarrier {
        texture: view.texture().clone(),
        src_access: AccessFlags::COLOR_ATTACHMENT_WRITE | AccessFlags::SHADER_READ,
        dst_access: AccessFlags::COLOR_ATTACHMENT_READ | AccessFlags::SHADER_READ,
        old_layout: TextureLayout::ColorAttachmentOptimal,
        new_layout: TextureLayout::ShaderReadOnlyOptimal,
        auto_layout: true,
        ..Default::default()
    }]
}

#[cfg(test)]
mod tests {
    use super::shared_color_transition;
    use crate::rhi::{Format, Texture, TextureDesc, TextureLayout, TextureUsage};

    fn view() -> crate::rhi::TextureView {
        Texture::new(TextureDesc {
            width: 8,
            height: 8,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format: Format::RGBA8_UNORM,
            usage: TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED,
            ..Default::default()
        })
        .create_default_view()
    }

    /// A readable shared-depth pass starts in `SHADER_READ_ONLY`; the image
    /// has to be moved there from wherever its producer left it, with the old
    /// layout taken from the tracker rather than guessed.
    #[test]
    fn a_readable_shared_pass_gets_a_tracked_transition() {
        let view = view();
        let barriers = shared_color_transition(Some(&view), true);
        assert_eq!(barriers.len(), 1);
        let barrier = &barriers[0];
        assert_eq!(barrier.new_layout, TextureLayout::ShaderReadOnlyOptimal);
        assert_eq!(barrier.old_layout, TextureLayout::ColorAttachmentOptimal);
        assert!(
            barrier.auto_layout,
            "the actual old layout must come from the backend tracker"
        );

        // The non-readable variant starts in the attachment layout: no
        // transition, and no barrier for a missing view either.
        assert!(shared_color_transition(Some(&view), false).is_empty());
        assert!(shared_color_transition(None, true).is_empty());
    }
}
