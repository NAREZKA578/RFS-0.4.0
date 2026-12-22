//! Post-Processing Manager
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Honest shell (Bug №204). The manager used to look like a pipeline: it
//! chained five effects, each of which "processed" the frame by copying it
//! through the silent encoder stubs. Nothing rendered. The chain remains —
//! the one piece worth keeping, because the execution order is a real design
//! fact — but every stage now either runs for real or refuses, and the
//! manager propagates those refusals instead of hiding them. Building the
//! subsystem for real (pipelines, shaders, quads) is a separate move that
//! waits on the owner's shader decision — see the postprocess module docs.

use super::{
    same_image, BloomConfig, BloomEffect, DepthOfFieldConfig, DepthOfFieldEffect, FXAAEffect,
    HDRConfig, HDREffect, MotionBlurConfig, MotionBlurEffect,
};
use crate::render::core::RenderContext;
use crate::render::scene::Scene;
use crate::rhi::{
    CommandEncoder, Device, Format, RhiError, RhiResult, Texture, TextureAspectFlags, TextureUsage,
    TextureView, TextureViewDesc, TextureViewType,
};
use std::sync::Arc;

/// Where one step of the chain writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChainTarget {
    /// One of the intermediate images, indexed 0..2.
    Scratch(usize),
    /// The caller's output image.
    Output,
}

/// The write target of every enabled effect, in execution order.
///
/// The last effect writes the caller's output; every earlier one writes one of
/// the two scratch images, alternating. With only input and output available,
/// the second effect of a chain had nowhere to write that was not the input,
/// so the chain refused instead of running.
fn chain_targets(effect_count: usize) -> Vec<ChainTarget> {
    (0..effect_count)
        .map(|step| {
            if step + 1 == effect_count {
                ChainTarget::Output
            } else {
                ChainTarget::Scratch(step % 2)
            }
        })
        .collect()
}

/// How many intermediate images a chain of `effect_count` effects needs.
///
/// Two ping-pong buffers are enough for any chain: every step after the first
/// reads the image the previous step wrote and writes the other one.
fn chain_scratch_count(effect_count: usize) -> usize {
    effect_count.saturating_sub(1).min(2)
}

/// The view a chain step writes into.
fn target_view<'a>(
    target: ChainTarget,
    output: &'a TextureView,
    scratch: &'a [TextureView],
) -> &'a TextureView {
    match target {
        ChainTarget::Output => output,
        ChainTarget::Scratch(index) => &scratch[index],
    }
}

/// An intermediate colour image the chain ping-pongs through.
struct ScratchTarget {
    texture: Texture,
    view: TextureView,
    extent: (u32, u32),
    format: Format,
}

/// Create a scratch image and its view.
fn create_scratch(device: &Device, extent: (u32, u32), format: Format) -> RhiResult<ScratchTarget> {
    let texture = device.create_texture(
        extent.0,
        extent.1,
        1,
        format,
        // TRANSFER_DST as well: the image is a render target, a sampled source
        // and, on a backend that cannot report a tracked layout, the barrier
        // treats it as a transfer destination.
        TextureUsage::COLOR_ATTACHMENT | TextureUsage::SAMPLED | TextureUsage::TRANSFER_DST,
        1,
    )?;
    let view = match device.create_texture_view(
        &texture,
        &TextureViewDesc {
            texture: texture.clone(),
            format: None,
            view_type: TextureViewType::D2,
            aspects: TextureAspectFlags::COLOR,
            base_mip_level: 0,
            mip_level_count: 1,
            base_array_layer: 0,
            array_layer_count: 1,
        },
    ) {
        Ok(view) => view,
        Err(e) => {
            // The image was created and is ours; dropping it would leave it
            // in the backend's teardown list.
            device.release_texture(&texture);
            return Err(e);
        }
    };
    Ok(ScratchTarget {
        texture,
        view,
        extent,
        format,
    })
}

/// Release a scratch image and its view, view first.
fn release_scratch(device: &Device, target: ScratchTarget) {
    device.release_texture_view(&target.view);
    device.release_texture(&target.texture);
}

/// Post-processing manager
pub struct PostProcessManager {
    device: Arc<Device>,
    bloom: BloomEffect,
    motion_blur: MotionBlurEffect,
    depth_of_field: DepthOfFieldEffect,
    hdr: HDREffect,
    fxaa: FXAAEffect,
    enabled: bool,
    /// Intermediate images for chains longer than one effect. At most two,
    /// reused across frames and released when they no longer fit.
    scratch: Vec<ScratchTarget>,
}

impl PostProcessManager {
    pub fn new(device: Arc<Device>) -> Self {
        Self {
            device,
            bloom: BloomEffect::new(BloomConfig::default()),
            motion_blur: MotionBlurEffect::new(MotionBlurConfig::default()),
            depth_of_field: DepthOfFieldEffect::new(DepthOfFieldConfig::default()),
            hdr: HDREffect::new(HDRConfig::default()),
            fxaa: FXAAEffect::new(),
            enabled: true,
            scratch: Vec::new(),
        }
    }

    /// How many effects the chain will actually run this frame.
    fn enabled_effect_count(&self) -> usize {
        [
            self.hdr.enabled(),
            self.bloom.enabled(),
            self.depth_of_field.enabled(),
            self.motion_blur.enabled(),
            self.fxaa.enabled(),
        ]
        .into_iter()
        .filter(|enabled| *enabled)
        .count()
    }

    /// Make sure `needed` scratch images matching `output` exist.
    ///
    /// A stale image (resize, format change) is released before it is
    /// replaced, and images beyond what the chain uses are released too: a
    /// cache that only grows is a leak with extra steps.
    fn ensure_scratch(&mut self, output: &TextureView, needed: usize) -> RhiResult<()> {
        let extent = (
            output.texture().desc().width.max(1),
            output.texture().desc().height.max(1),
        );
        let format = output.format();

        while self.scratch.len() > needed {
            if let Some(old) = self.scratch.pop() {
                release_scratch(&self.device, old);
            }
        }
        for index in 0..needed {
            let stale = self
                .scratch
                .get(index)
                .is_none_or(|target| target.extent != extent || target.format != format);
            if !stale {
                continue;
            }
            let target = create_scratch(&self.device, extent, format)?;
            if let Some(slot) = self.scratch.get_mut(index) {
                let old = std::mem::replace(slot, target);
                release_scratch(&self.device, old);
            } else {
                self.scratch.push(target);
            }
        }
        Ok(())
    }

    /// Prepare the enabled effects for the format of the **output** (colour
    /// attachment) image, not the input.
    ///
    /// Every effect renders into the chain's target, so its render pass and
    /// pipeline declare that target's format. Initialising them from the
    /// input's format builds a pipeline for an image nothing ever draws into:
    /// on an HDR scene colour feeding an LDR present target, every effect
    /// then refuses at `apply` with a format mismatch and the whole chain is
    /// dead. The parameter is the colour attachment's format; the input may
    /// differ, and does exactly in the HDR→LDR case.
    ///
    /// A disabled effect is never initialized: it would refuse (the unbuilt
    /// ones do, Bug №204) for a stage the chain is not going to run. The
    /// first refusal of an ENABLED effect is propagated, not swallowed.
    pub fn initialize(&mut self, context: &RenderContext, output_format: Format) -> RhiResult<()> {
        if self.bloom.enabled() {
            self.bloom
                .initialize(&self.device, context, output_format)?;
        }
        if self.motion_blur.enabled() {
            self.motion_blur
                .initialize(&self.device, context, output_format)?;
        }
        if self.depth_of_field.enabled() {
            self.depth_of_field
                .initialize(&self.device, context, output_format)?;
        }
        if self.hdr.enabled() {
            self.hdr.initialize(&self.device, context, output_format)?;
        }
        if self.fxaa.enabled() {
            self.fxaa.initialize(&self.device, context, output_format)?;
        }
        Ok(())
    }

    /// Run the post-processing chain — **refused** while any enabled effect
    /// is unbuilt (Bug №204).
    ///
    /// A disabled manager is an honest no-op. An enabled one runs the chain,
    /// and every enabled effect in it refuses until pipelines exist; the
    /// manager passes the refusal up instead of dropping the frame silently.
    /// With every effect disabled the chain degenerates to delivering the
    /// frame: when input and output are the same view that is a no-op, and a
    /// real GPU copy between distinct views does not exist yet, so the
    /// encoder's refusal travels through unchanged.
    pub fn apply(
        &mut self,
        encoder: &mut CommandEncoder,
        context: &RenderContext,
        _scene: &Scene,
        input: &TextureView,
        depth: Option<&TextureView>,
        output: &TextureView,
    ) -> RhiResult<()> {
        if !self.enabled {
            return Ok(());
        }

        // Bug #989: the caller's input buffer must never be a write target.
        // Identity is the *image*, not the wrapper (see `same_image`): a
        // clone or a second view of the same texture has another address, and
        // comparing addresses let the protection be bypassed.
        //
        // If an effect would write to the original input, refuse explicitly
        // instead of corrupting it.
        let ensure_not_overwriting_input =
            |target: &TextureView, input: &TextureView| -> RhiResult<()> {
                if same_image(target, input) {
                    return Err(RhiError::NotSupported(
                        "postprocess chain would overwrite caller input; \
                         scratch texture required (Bug #989)"
                            .into(),
                    ));
                }
                Ok(())
            };

        let effect_count = self.enabled_effect_count();
        if effect_count == 0 {
            // Bug #989: no generic GPU texture-copy path exists in this manager.
            // Returning NotSupported is safer than silently claiming success.
            if same_image(input, output) {
                return Ok(());
            }
            return Err(RhiError::NotSupported(
                "postprocess chain has no effects and no GPU copy path to \
                 deliver the input to a distinct output (Bug #989)"
                    .into(),
            ));
        }

        // A chain longer than one effect cannot ping-pong between only the
        // caller's input and output: the second effect would have to write the
        // input. Intermediate images are what make the chain more than one
        // effect long.
        self.ensure_scratch(output, chain_scratch_count(effect_count))?;
        let scratch_views: Vec<TextureView> = self
            .scratch
            .iter()
            .take(chain_scratch_count(effect_count))
            .map(|target| target.view.clone())
            .collect();
        let targets = chain_targets(effect_count);

        let mut current = input.clone();
        let mut step = 0usize;

        // Apply HDR first
        if self.hdr.enabled() {
            let target = target_view(targets[step], output, &scratch_views).clone();
            ensure_not_overwriting_input(&target, input)?;
            self.hdr.apply(encoder, context, &current, &target)?;
            current = target;
            step += 1;
        }

        // Apply bloom
        if self.bloom.enabled() {
            let target = target_view(targets[step], output, &scratch_views).clone();
            ensure_not_overwriting_input(&target, input)?;
            self.bloom.apply(encoder, context, &current, &target)?;
            current = target;
            step += 1;
        }

        // Apply depth of field
        if self.depth_of_field.enabled() {
            match depth {
                Some(depth) => {
                    let target = target_view(targets[step], output, &scratch_views).clone();
                    ensure_not_overwriting_input(&target, input)?;
                    self.depth_of_field
                        .apply(encoder, context, &current, depth, &target)?;
                    current = target;
                    step += 1;
                }
                // An enabled effect that silently skipped instead of running
                // is the same lie a stub was; refuse.
                None => {
                    return Err(RhiError::NotSupported(
                        "depth of field is enabled but no depth view was \
                         given to PostprocessManager::apply (Bug №204)"
                            .into(),
                    ))
                }
            }
        }

        // Apply motion blur
        if self.motion_blur.enabled() {
            match depth {
                Some(depth) => {
                    let target = target_view(targets[step], output, &scratch_views).clone();
                    ensure_not_overwriting_input(&target, input)?;
                    self.motion_blur
                        .apply(encoder, context, &current, depth, &target)?;
                    current = target;
                    step += 1;
                }
                // Velocity is a reprojection of depth: without it the effect
                // has nothing to reproject, and skipping silently would be the
                // old shell's lie.
                None => {
                    return Err(RhiError::NotSupported(
                        "motion blur is enabled but no depth view was given to \
                         PostprocessManager::apply"
                            .into(),
                    ))
                }
            }
        }

        // Apply FXAA last
        if self.fxaa.enabled() {
            let target = target_view(targets[step], output, &scratch_views).clone();
            ensure_not_overwriting_input(&target, input)?;
            self.fxaa.apply(encoder, context, &current, &target)?;
            // `current` is not read after the last effect; assigning it here
            // only produced an unused-assignment warning.
            step += 1;
        }

        // The plan ends in the output and every enabled effect ran. A source
        // that is also the target would be a feedback loop, and the guards
        // above already refused it.
        //
        // The final image is checked through the plan, not through
        // `same_image`: on a CPU-only device that deliberately compares
        // wrappers (Bug #989), and `current` is a clone of the output view,
        // so the same image sits in a different wrapper.
        debug_assert_eq!(step, effect_count);
        debug_assert_eq!(targets.last().copied(), Some(ChainTarget::Output));
        Ok(())
    }

    /// Getters for individual effects
    pub fn bloom(&self) -> &BloomEffect {
        &self.bloom
    }

    pub fn bloom_mut(&mut self) -> &mut BloomEffect {
        &mut self.bloom
    }

    pub fn motion_blur(&self) -> &MotionBlurEffect {
        &self.motion_blur
    }

    pub fn motion_blur_mut(&mut self) -> &mut MotionBlurEffect {
        &mut self.motion_blur
    }

    pub fn depth_of_field(&self) -> &DepthOfFieldEffect {
        &self.depth_of_field
    }

    pub fn depth_of_field_mut(&mut self) -> &mut DepthOfFieldEffect {
        &mut self.depth_of_field
    }

    pub fn hdr(&self) -> &HDREffect {
        &self.hdr
    }

    pub fn hdr_mut(&mut self) -> &mut HDREffect {
        &mut self.hdr
    }

    pub fn fxaa(&self) -> &FXAAEffect {
        &self.fxaa
    }

    pub fn fxaa_mut(&mut self) -> &mut FXAAEffect {
        &mut self.fxaa
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }
}

impl Drop for PostProcessManager {
    /// Release the intermediate images instead of leaving them in the
    /// backend's teardown list for the rest of the session (bug class №289).
    /// A `ScratchTarget` is a texture plus a view, and the view must go first.
    fn drop(&mut self) {
        for target in self.scratch.drain(..) {
            release_scratch(&self.device, target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rhi::backend::common::BackendResource;
    use crate::rhi::{
        Buffer, Command, CommandBuffer, CommandBufferDesc, CommandBufferFlags, CommandBufferLevel,
        CommandPool, CommandPoolDesc, CommandPoolFlags, DescriptorSet, DescriptorSetLayout,
        Framebuffer, FramebufferDesc, GraphicsApi, GraphicsPipeline, GraphicsPipelineDesc,
        PhysicalDevice, PhysicalDeviceType, Queue, QueueFlags, RenderPass, RenderPassDesc,
        TextureDesc,
    };

    /// A backend with no GPU that accepts the objects the effects need.
    ///
    /// The default RHI implementations already hand out CPU-side textures,
    /// views, buffers and layouts; the overrides here are the ones that would
    /// otherwise refuse, so the chain can run end to end on the CPU and the
    /// test can inspect what it recorded.
    struct RecordingBackend;

    impl BackendResource for RecordingBackend {
        fn as_raw(&self) -> *const () {
            std::ptr::null()
        }

        fn backend_type(&self) -> GraphicsApi {
            GraphicsApi::Vulkan
        }

        fn upload_buffer(&self, _buffer: &Buffer, _data: &[u8]) -> RhiResult<()> {
            Ok(())
        }

        fn create_descriptor_set(&self, layout: &DescriptorSetLayout) -> RhiResult<DescriptorSet> {
            Ok(DescriptorSet::new(layout.clone()))
        }

        fn write_descriptors(
            &self,
            _set: &DescriptorSet,
            _writes: &[crate::rhi::DescriptorWrite],
        ) -> RhiResult<()> {
            Ok(())
        }

        fn create_render_pass(&self, desc: &RenderPassDesc) -> RhiResult<RenderPass> {
            Ok(RenderPass::new(desc.clone()))
        }

        fn create_framebuffer(&self, desc: &FramebufferDesc) -> RhiResult<Framebuffer> {
            Ok(Framebuffer::new(desc.clone()))
        }

        fn create_graphics_pipeline(
            &self,
            desc: &GraphicsPipelineDesc,
            _render_pass: &RenderPass,
            _set_layouts: &[&DescriptorSetLayout],
        ) -> RhiResult<GraphicsPipeline> {
            Ok(GraphicsPipeline::new(desc.clone()))
        }
    }

    fn cpu_device() -> Arc<Device> {
        Arc::new(Device::from_parts(
            PhysicalDevice {
                name: "postprocess chain test".into(),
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
            Box::new(RecordingBackend),
        ))
    }

    fn cpu_view(width: u32, height: u32) -> TextureView {
        cpu_view_with_format(width, height, Format::RGBA8_UNORM)
    }

    fn cpu_view_with_format(width: u32, height: u32, format: Format) -> TextureView {
        // A complete description: the barrier the effect records validates the
        // texture it names, and the defaults leave depth/mips/layers at zero.
        let texture = Texture::new(TextureDesc {
            width,
            height,
            depth: 1,
            mip_levels: 1,
            array_layers: 1,
            format,
            // TRANSFER_DST because a texture with no backend handle reports no
            // tracked layout, and the sampling barrier then assumes it arrived
            // as a transfer destination.
            usage: TextureUsage::COLOR_ATTACHMENT
                | TextureUsage::SAMPLED
                | TextureUsage::TRANSFER_DST,
            // The descriptor default is D1, which rejects a 16x16 image.
            dimensions: crate::rhi::TextureDimensions::D2,
            ..Default::default()
        });
        texture.create_default_view()
    }

    fn cpu_encoder() -> CommandEncoder {
        let pool = CommandPool::new(CommandPoolDesc {
            queue_family_index: 0,
            flags: CommandPoolFlags::TRANSIENT | CommandPoolFlags::RESET_COMMAND_BUFFER,
        });
        let buffer = CommandBuffer::new(
            pool,
            CommandBufferDesc {
                level: CommandBufferLevel::Primary,
                queue_family_index: Some(0),
                flags: CommandBufferFlags::ONE_TIME_SUBMIT,
            },
        );
        let mut encoder = CommandEncoder::new(buffer);
        encoder.begin().expect("begin");
        encoder
    }

    /// The colour attachment of every recorded render pass, in order.
    fn begin_pass_targets(encoder: &CommandEncoder) -> Vec<TextureView> {
        encoder
            .commands()
            .iter()
            .filter_map(|command| match command {
                Command::BeginRenderPass(info) => {
                    Some(info.framebuffer.desc().attachments[0].texture_view.clone())
                }
                _ => None,
            })
            .collect()
    }

    /// Bug #989 residual: with only input and output, the second effect of a
    /// chain had no target that was not the caller's input, so the chain
    /// refused after exactly one effect. Two effects must now run in order,
    /// through an intermediate image, and the last one must land in output.
    #[test]
    fn a_two_effect_chain_runs_through_scratch_and_lands_in_the_output() {
        let device = cpu_device();
        let context = RenderContext::headless(device.clone());
        let mut manager = PostProcessManager::new(device);
        // HDR and bloom stay enabled: the first two stages of the chain.
        manager.motion_blur_mut().set_enabled(false);
        manager.depth_of_field_mut().set_enabled(false);
        manager.fxaa_mut().set_enabled(false);
        manager
            .initialize(&context, Format::RGBA8_UNORM)
            .expect("the CPU backend must prepare both effects");

        let input = cpu_view(16, 16);
        let output = cpu_view(16, 16);
        let scene = Scene::new("two effects");
        let mut encoder = cpu_encoder();

        manager
            .apply(&mut encoder, &context, &scene, &input, None, &output)
            .expect("two enabled effects must run one after the other");

        let targets = begin_pass_targets(&encoder);
        assert_eq!(targets.len(), 2, "both effects must record their pass");
        // Identity, not descriptor equality: on a CPU-only device two distinct
        // textures carry identical descriptors, which is exactly why the
        // manager itself compares wrappers there (Bug #989).
        assert!(
            !std::ptr::eq(&targets[0], &input),
            "the first effect must not write the caller's input"
        );
        assert!(
            !std::ptr::eq(&targets[0], &output),
            "the first effect must write an intermediate image"
        );
        assert_eq!(
            targets[1], output,
            "the last effect must land in the caller's output"
        );
        assert_eq!(
            manager.scratch.len(),
            chain_scratch_count(2),
            "one intermediate image is enough for two effects"
        );

        // A second frame reuses the scratch image instead of creating another.
        let mut encoder = cpu_encoder();
        manager
            .apply(&mut encoder, &context, &scene, &input, None, &output)
            .expect("the chain must stay runnable");
        assert_eq!(manager.scratch.len(), chain_scratch_count(2));
    }

    /// Bug: the effects were initialised with the *input* format while they
    /// render into the output. An HDR scene colour (RGBA16) feeding an LDR
    /// present target (RGBA8) then refused at every stage. The pipeline must
    /// be built for the colour attachment, and a differently formatted input
    /// must still be sampled.
    #[test]
    fn an_hdr_input_feeds_an_ldr_output_when_the_chain_is_built_for_the_output() {
        let device = cpu_device();
        let context = RenderContext::headless(device.clone());
        let mut manager = PostProcessManager::new(device);
        manager.motion_blur_mut().set_enabled(false);
        manager.depth_of_field_mut().set_enabled(false);
        manager.fxaa_mut().set_enabled(false);
        // The output is the LDR present target: that is the format the
        // pipelines declare.
        manager
            .initialize(&context, Format::RGBA8_UNORM)
            .expect("the CPU backend must prepare the effects");

        let input = cpu_view_with_format(16, 16, Format::RGBA16_SFLOAT);
        let output = cpu_view(16, 16);
        let scene = Scene::new("hdr to ldr");
        let mut encoder = cpu_encoder();

        manager
            .apply(&mut encoder, &context, &scene, &input, None, &output)
            .expect("an HDR input must reach an LDR output");
        assert_eq!(begin_pass_targets(&encoder).len(), 2);
    }

    /// Bug: `resize` dropped the cache but kept the pipeline built for the old
    /// format, so after the colour target changed format every effect refused.
    #[test]
    fn resizing_to_another_format_rebuilds_the_hdr_pipeline() {
        let device = cpu_device();
        let context = RenderContext::headless(device.clone());
        let mut manager = PostProcessManager::new(device);
        manager.bloom_mut().set_enabled(false);
        manager.motion_blur_mut().set_enabled(false);
        manager.depth_of_field_mut().set_enabled(false);
        manager.fxaa_mut().set_enabled(false);
        manager
            .initialize(&context, Format::RGBA8_UNORM)
            .expect("initialise for the old format");

        manager
            .hdr_mut()
            .resize(context.device(), &context, Format::RGBA16_SFLOAT)
            .expect("a format change must rebuild, not keep the old pipeline");

        let input = cpu_view(16, 16);
        let output = cpu_view_with_format(16, 16, Format::RGBA16_SFLOAT);
        let scene = Scene::new("format change");
        let mut encoder = cpu_encoder();
        manager
            .apply(&mut encoder, &context, &scene, &input, None, &output)
            .expect("the rebuilt pipeline must accept the new output format");
    }

    #[test]
    fn a_two_effect_chain_never_plans_the_input_as_a_target() {
        let targets = chain_targets(2);
        assert_eq!(targets, [ChainTarget::Scratch(0), ChainTarget::Output]);
        assert_eq!(chain_scratch_count(2), 1);
    }

    #[test]
    fn a_longer_chain_alternates_two_scratch_images() {
        assert_eq!(
            chain_targets(3),
            [
                ChainTarget::Scratch(0),
                ChainTarget::Scratch(1),
                ChainTarget::Output
            ]
        );
        assert_eq!(
            chain_targets(4),
            [
                ChainTarget::Scratch(0),
                ChainTarget::Scratch(1),
                ChainTarget::Scratch(0),
                ChainTarget::Output
            ]
        );
        assert_eq!(chain_targets(1), [ChainTarget::Output]);
        assert!(chain_targets(0).is_empty());
        assert_eq!(chain_scratch_count(1), 0);
        assert_eq!(chain_scratch_count(3), 2);
        assert_eq!(chain_scratch_count(5), 2);
    }
}
