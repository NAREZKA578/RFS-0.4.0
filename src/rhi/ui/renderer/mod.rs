//! UI Renderer
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Turns [`UiCommand`]s and [`UiElement`]s into real GPU work: geometry
//! batching, buffer uploads, and recorded draw calls.
//!
//! # Scope of this stage
//!
//! Working: filled rectangles, outlines, lines, progress bars, circular
//! progress, panel elements, scissor regions and transform groups — everything
//! that is a solid vertex-coloured quad.
//!
//! Not yet drawn: text (needs a font atlas) and images (need a texture
//! binding). Those commands are counted in [`UiRenderStats::skipped`]
//! rather than silently ignored, so it is visible that they are missing
//! instead of the UI looking merely empty.
//!
//! # Backends
//!
//! Nothing here is Vulkan-specific: the renderer only uses `Device`, and the
//! target is described by plain handles, so the same path serves every backend
//! that can supply them.

mod batching;
mod builder;
mod commands;
mod gpu;
mod pipelines;
mod recording;
mod resources;
#[cfg(test)]
mod tests;
mod types;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::command::pass::render::{Framebuffer, RenderPass};
use crate::descriptor::DescriptorSet;
use crate::resource::{Sampler, Texture, TextureView};
use crate::Device;

use super::elements::{UiElement, UiElementId};
use super::pass::UiRenderPass;
use super::shaders::UiShaderManager;
use super::{UiCommand, UiConfig, UiError, UiResult};

use batching::{OrderedSpan, UiBuildStats, UiSpan};
use gpu::UiGpu;

pub use types::{UiRenderStats, UiRenderTarget, UiRendererConfig, UiVertex};

/// The UI renderer.
pub struct UiRenderer {
    device: Arc<Device>,
    config: UiRendererConfig,
    ui_config: UiConfig,
    shaders: UiShaderManager,
    pass: Option<UiRenderPass>,
    gpu: Option<UiGpu>,
    /// One framebuffer per swapchain image view+extent, keyed by (view handle, width, height).
    ///
    /// Not one framebuffer reused for all of them: a swapchain cycles through
    /// several images, so a single cached framebuffer would send every frame
    /// into whichever image happened to be acquired first, and the rest would
    /// be presented never having been written. Extent is part of the key because
    /// resize/swapchain recreation can invalidate framebuffer dimensions (#985).
    presentation_framebuffers: HashMap<(u64, u64, u32, u32), Framebuffer>,
    command_queue: Vec<UiCommand>,
    elements: HashMap<UiElementId, UiElement>,
    texture_cache: HashMap<u64, Arc<Texture>>,
    /// One descriptor set per sampled texture, created on first use.
    image_descriptor_sets: HashMap<u64, DescriptorSet>,
    /// Bug №835: cache GPU texture views by texture id to avoid per-frame/per-call creation.
    image_views: HashMap<u64, TextureView>,
    /// Tracks image descriptor sets that have been written with current resources.
    /// Bug #801: avoid per-frame descriptor rewrites when texture/sampler/uniform are unchanged.
    image_descriptor_sets_written: HashSet<u64>,
    /// Bug #801/#835: text descriptor set uses the same uniform/sampler/atlas view
    /// for most frames; skip rewrites when those inputs are unchanged.
    text_descriptors_written: bool,
    /// Textures already moved from the transfer layout to the sampled layout.
    ///
    /// `Texture` does not track its own current layout, so the renderer remembers
    /// which registered images it has already transitioned. The sampler
    /// descriptor always declares `ShaderReadOnlyOptimal`, while an uploaded or
    /// cleared image arrives in `TransferDstOptimal`; the first sample moves it
    /// across. Doing that more than once would name `TransferDstOptimal` as the
    /// old layout of an image already sitting in `ShaderReadOnlyOptimal`, which is
    /// a validation error rather than a harmless repeat.
    transitioned_images: HashSet<u64>,
    /// Fonts available to `UiCommand::Text`, by name.
    fonts: HashMap<String, Box<dyn super::text::UiFont>>,
    /// Name of the font used when a command does not name one.
    default_font: Option<String>,
    /// The glyph atlas, with its size in texels.
    atlas: Option<(Arc<Texture>, u32, u32)>,
    /// Bug №835: cached view for the current atlas texture.
    atlas_view: Option<TextureView>,
    /// Text laid out ahead of recording, waiting to become geometry.
    pending_text: Vec<(super::text::UiTextLayout, [f32; 4])>,
    /// Cursor and press state, resolved once per frame from the queued events.
    ///
    /// This field is the whole missing edge in the input chain. `input::update`
    /// had been written, unit-tested and correct since the UI was first laid
    /// out; `UiRenderer` drew `element.hovered` and `element.pressed` when
    /// painting a button, but nothing ever set them, because the renderer held
    /// no input state and no caller built a `UiInputState`. So a button could
    /// never show a hover, an input field could never show a caret, and task #9
    /// "input" was reported done while being a subsystem with no entrance.
    input: super::input::UiInputState,
    /// Fallback colours for elements that do not specify their own.
    ///
    /// Was not wired at all: `theme.rs` had a complete palette and the renderer
    /// painted hard-coded literals instead - the same mistake as filling an open
    /// sea with asteroids, at a smaller scale. A theme is also the only thing
    /// that can answer "what does a disabled button look like" in one place
    /// instead of per call site.
    theme: super::theme::UiTheme,
    /// Named themes the renderer can switch between.
    ///
    /// Held next to the active theme so `select_theme` has somewhere to look:
    /// a caller that wants "light mode" should not have to construct a whole
    /// `UiTheme` to get one, and the palette is the part most likely to be
    /// changed by whoever asks for it.
    themes: super::theme::ThemeManager,
    /// Events waiting to be applied on the next record.
    pending_input: Vec<super::input::UiInputEvent>,
    /// What this frame's input resolved to, for a caller that wants clicks and
    /// focus changes rather than just the painted result.
    interaction: super::input::UiInteraction,
    stats: UiRenderStats,
    frame_number: u64,
    initialized: bool,
    /// Bug №835: cache UI sampler (ClampToEdge/Linear, no anisotropy) to avoid per-frame creation.
    ui_sampler: Option<Sampler>,
    /// Bug #801/#835: skip vertex/index reupload when frame geometry is unchanged.
    last_geometry_hash: Option<u64>,
    /// Bug #801/#835: skip uniform upload when projection is unchanged.
    last_projection: Option<[f32; 16]>,
    /// Bug #801: skip build/flatten/hash when nothing affecting UI output changed.
    needs_rebuild: bool,
    cached_vertices: Vec<UiVertex>,
    cached_indices: Vec<u32>,
    cached_geometry_spans: Vec<OrderedSpan>,
    cached_text_spans: Vec<OrderedSpan>,
    /// `(order, texture id, span)` per image run.
    cached_image_spans: Vec<(u64, u64, UiSpan)>,
    cached_build: UiBuildStats,
}

impl UiRenderer {
    pub fn new(device: Arc<Device>, config: UiRendererConfig) -> Self {
        Self {
            shaders: UiShaderManager::new(device.clone()),
            device,
            config,
            ui_config: UiConfig::default(),
            pass: None,
            gpu: None,
            presentation_framebuffers: HashMap::new(),
            command_queue: Vec::new(),
            elements: HashMap::new(),
            texture_cache: HashMap::new(),
            image_descriptor_sets: HashMap::new(),
            image_views: HashMap::new(),
            image_descriptor_sets_written: HashSet::new(),
            text_descriptors_written: false,
            transitioned_images: HashSet::new(),
            fonts: HashMap::new(),
            default_font: None,
            atlas: None,
            atlas_view: None,
            pending_text: Vec::new(),
            input: Default::default(),
            theme: Default::default(),
            themes: Default::default(),
            pending_input: Vec::new(),
            interaction: Default::default(),
            stats: UiRenderStats::default(),
            frame_number: 0,
            initialized: false,
            ui_sampler: None,
            last_geometry_hash: None,
            last_projection: None,
            needs_rebuild: true,
            cached_vertices: Vec::new(),
            cached_indices: Vec::new(),
            cached_geometry_spans: Vec::new(),
            cached_text_spans: Vec::new(),
            cached_image_spans: Vec::new(),
            cached_build: UiBuildStats::default(),
        }
    }

    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    pub fn ui_config(&self) -> &UiConfig {
        &self.ui_config
    }

    pub fn stats(&self) -> UiRenderStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = UiRenderStats::default();
    }

    pub fn frame_number(&self) -> u64 {
        self.frame_number
    }

    pub fn ui_config_mut(&mut self) -> &mut UiConfig {
        &mut self.ui_config
    }

    /// Update the target size after a resize.
    ///
    /// The pipeline is unaffected because it declares the surface format, not
    /// an extent. Buffers are kept: a resize does not imply different geometry.
    pub fn resize(&mut self, width: u32, height: u32) {
        if let Some(pass) = self.pass.as_mut() {
            pass.resize(width, height);
        }
        if self.ui_config.screen_width != width || self.ui_config.screen_height != height {
            self.needs_rebuild = true;
            // Bug #985: cached presentation framebuffers are sized to old extent;
            // release them so resized frames rebuild correct framebuffers.
            for (_, fb) in self.presentation_framebuffers.drain() {
                self.device.release_framebuffer(&fb);
            }
        }
        self.ui_config.screen_width = width;
        self.ui_config.screen_height = height;
    }

    /// Queue commands for the next [`Self::record`].
    pub fn submit_commands(&mut self, commands: Vec<UiCommand>) -> UiResult<()> {
        if !self.initialized {
            return Err(UiError::RendererNotInitialized);
        }
        // An empty list is still a complete frame: the menu closing leaves no
        // UI to draw, so cached geometry must be rebuilt from an empty queue.
        // Skipping that invalidation keeps the previous overlay on screen.
        self.needs_rebuild = true;
        self.command_queue.extend(commands);
        Ok(())
    }

    pub fn submit_element(&mut self, element: UiElement) -> UiResult<()> {
        if !self.initialized {
            return Err(UiError::RendererNotInitialized);
        }
        self.elements.insert(element.id, element);
        self.needs_rebuild = true;
        Ok(())
    }

    pub fn remove_element(&mut self, id: UiElementId) -> Option<UiElement> {
        let removed = self.elements.remove(&id);
        if removed.is_some() {
            self.needs_rebuild = true;
        }
        removed
    }

    pub fn clear_elements(&mut self) {
        if !self.elements.is_empty() {
            self.needs_rebuild = true;
        }
        self.elements.clear();
    }

    /// The fallback theme.
    pub fn theme(&self) -> &super::theme::UiTheme {
        &self.theme
    }

    /// Replaces the fallback theme.
    pub fn set_theme(&mut self, theme: super::theme::UiTheme) {
        self.theme = theme;
        self.needs_rebuild = true;
    }

    /// The names of the themes that can be selected.
    pub fn theme_names(&self) -> Vec<&String> {
        self.themes.theme_names()
    }

    /// Adds or replaces a named theme.
    pub fn add_theme(&mut self, name: String, theme: super::theme::UiTheme) {
        self.themes.add_theme(name, theme);
    }

    /// Selects a named theme and makes it the one elements are painted with.
    ///
    /// Reports whether the name was known, so a caller can fall back rather
    /// than silently keep the current theme and call it a settings change.
    pub fn select_theme(&mut self, name: &str) -> bool {
        if self.themes.set_theme(name).is_none() {
            return false;
        }
        self.theme = self.themes.current().clone();
        self.needs_rebuild = true;
        true
    }

    /// Queues an input event for the next frame.
    ///
    /// Applied at the start of [`Self::record`] rather than immediately, so a
    /// press and a release inside one frame resolve against one set of element
    /// flags - doing it on arrival is how an element ends up stuck pressed.
    pub fn push_input_event(&mut self, event: super::input::UiInputEvent) {
        self.pending_input.push(event);
        self.needs_rebuild = true;
    }

    /// The retained element tree.
    ///
    /// Read-only on purpose. `submit_element` and `remove_element` are the way
    /// in: letting a caller hold `&mut` to an element would let it change
    /// `hovered` or `pressed`, which are resolved once per frame from the input
    /// state and would then disagree with what was painted.
    pub fn elements(&self) -> &std::collections::HashMap<UiElementId, UiElement> {
        &self.elements
    }

    /// The interaction this frame's input produced: what was clicked, whether
    /// focus moved, what was typed.
    ///
    /// Empty until the first frame is recorded.
    pub fn interaction(&self) -> super::input::UiInteraction {
        self.interaction.clone()
    }

    /// The render pass this renderer records against.
    ///
    /// A caller that builds its own framebuffer — the offscreen verification
    /// path does — must build it against **this** pass. A framebuffer made from a
    /// different, even identically-described, render pass is not compatible, and
    /// pairing the two is a mistake that does not necessarily announce itself.
    pub fn render_pass(&self) -> Option<RenderPass> {
        self.pass.as_ref().map(|p| p.render_pass().clone())
    }

    /// TEMPORARY DIAGNOSTIC: the bytes the GPU would actually read for the
    /// projection and the vertex buffer.
    ///
    /// Added because the offscreen harness reports a correct recording
    /// (4 vertices, 2 triangles, 1 draw call, `skipped = 0`) and still an image
    /// with zero lit pixels. That is only possible if either the data never
    /// reached the GPU or it reached and did not rasterise, and reading those are
    /// the two possibilities — so read them instead of choosing between them by
    /// argument.
    pub fn debug_visible_bytes(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        let gpu = self.gpu.as_ref()?;
        let uniform = self.device.buffer_data(&gpu.uniform_buffer)?;
        let vertices = self.device.buffer_data(&gpu.vertex_buffer)?;
        Some((uniform, vertices))
    }
}

impl Drop for UiRenderer {
    fn drop(&mut self) {
        self.release_gpu_resources();
    }
}
