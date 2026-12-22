//! UI Shader Manager
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Loads pre-compiled SPIR-V and turns it into real shader modules.
//!
//! SPIR-V arrives as bytes rather than being read from a path. `rhi` is its own
//! crate and must not know where assets live on disk: the caller embeds the
//! `.spv` with `include_bytes!` and hands the bytes over. That also keeps the
//! dependency pointing one way — `render` already depends on `rhi`, not the
//! reverse.
//!
//! Both entry points are named `vs_main` / `fs_main`, matching the shaders
//! already committed under `assets/shaders`.

use std::collections::HashMap;
use std::sync::Arc;

use crate::shader::module::{ShaderFormat, ShaderModule, ShaderModuleDesc};
use crate::Device;

use super::{UiError, UiResult};

/// Which UI shader a module is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UiShaderType {
    /// Untextured vertex-coloured geometry: panels, buttons, bars, lines.
    Geometry,
    /// Text glyph quads. Reserved; the font atlas is a separate task.
    Text,
    /// Full-colour image quads: samples the texture's RGBA and multiplies it by
    /// the vertex colour.
    ///
    /// Distinct from [`Self::Text`] on purpose: the glyph pipeline samples a
    /// single-channel coverage atlas and uses only the red component as alpha,
    /// so it cannot show an image's colour. Routing images through it made them
    /// invisible whenever the red channel was zero, which is why this exists.
    Image,
}

impl UiShaderType {
    /// Entry point name every UI shader is expected to export.
    pub const VERTEX_ENTRY: &'static str = "vs_main";
    pub const FRAGMENT_ENTRY: &'static str = "fs_main";

    /// Source file this shader type is authored in.
    pub fn source_filename(&self) -> &'static str {
        match self {
            UiShaderType::Geometry => "ui_geom.wgsl",
            UiShaderType::Text => "ui_tex.wgsl",
            UiShaderType::Image => "ui.wgsl",
        }
    }
}

/// Where a loaded module came from, kept for diagnostics.
///
/// A module that failed to build leaves no entry here, so an empty table is the
/// signal that something is missing rather than that shaders are simply absent.
#[derive(Debug, Clone)]
pub struct UiShaderSource {
    pub shader_type: UiShaderType,
    /// Length of the SPIR-V blob that was handed in.
    pub spirv_len: usize,
}

/// Owns the UI shader modules and the device they were built on.
pub struct UiShaderManager {
    device: Arc<Device>,
    /// The vertex-stage modules (`vs_main`).
    modules: HashMap<UiShaderType, ShaderModule>,
    /// The fragment-stage modules (`fs_main`): DXIL is per-stage, so the two
    /// stages are two modules even though SPIR-V carries both entry points in
    /// one blob.
    fragments: HashMap<UiShaderType, ShaderModule>,
    sources: HashMap<UiShaderType, UiShaderSource>,
}

impl UiShaderManager {
    pub fn new(device: Arc<Device>) -> Self {
        Self {
            device,
            modules: HashMap::new(),
            fragments: HashMap::new(),
            sources: HashMap::new(),
        }
    }

    /// Build one shader module from SPIR-V, replacing any previous one.
    ///
    /// Reports rather than swallows a module that came back without a GPU
    /// handle: the pipeline built from it would fail later, at draw time, with
    /// an error pointing at the wrong place.
    pub fn load(&mut self, shader_type: UiShaderType, spirv: &[u8]) -> UiResult<()> {
        self.load_stages(shader_type, crate::shader::ShaderStages::from(spirv))
    }

    /// Per-stage form: SPIR-V carries both entry points in one blob, DXIL not.
    pub fn load_stages(
        &mut self,
        shader_type: UiShaderType,
        stages: crate::shader::ShaderStages,
    ) -> UiResult<()> {
        let len = stages.vertex.len();
        let vertex = self.build(shader_type, stages.vertex, UiShaderType::VERTEX_ENTRY)?;
        let fragment = match self.build(shader_type, stages.fragment, UiShaderType::FRAGMENT_ENTRY)
        {
            Ok(fragment) => fragment,
            Err(e) => {
                // The vertex module was created but never stored: without
                // this release it leaks until device teardown.
                self.device.release_shader_module(&vertex);
                return Err(e);
            }
        };

        self.sources.insert(
            shader_type,
            UiShaderSource {
                shader_type,
                spirv_len: len,
            },
        );
        if let Some(old) = self.modules.insert(shader_type, vertex) {
            self.device.release_shader_module(&old);
        }
        if let Some(old) = self.fragments.insert(shader_type, fragment) {
            self.device.release_shader_module(&old);
        }
        Ok(())
    }

    /// Build one stage's module, with the SPIR-V shape checks only where the
    /// bytes really are SPIR-V.
    fn build(
        &self,
        shader_type: UiShaderType,
        code: Vec<u8>,
        entry: &str,
    ) -> UiResult<ShaderModule> {
        if code.is_empty() {
            return Err(UiError::ShaderCompilationFailed(format!(
                "{}: the {entry} module is empty",
                shader_type.source_filename()
            )));
        }
        if ShaderFormat::from_bytes(&code) == Some(ShaderFormat::SpirV) {
            // SPIR-V is five 32-bit words: magic, version, generator, bound,
            // schema. A blob shorter than that cannot be a module, and handing
            // it to the driver produces an error that does not name the real
            // problem.
            let word_aligned = code.len().is_multiple_of(4);
            if !word_aligned || code.len() < 20 {
                return Err(UiError::ShaderCompilationFailed(format!(
                    "{}: SPIR-V is {} bytes, which is neither a whole number of words nor at least a header",
                    shader_type.source_filename(),
                    code.len()
                )));
            }
        }
        self.device
            .create_shader_module(&ShaderModuleDesc {
                code,
                format: ShaderFormat::SpirV,
                entry_point: Some(entry.to_string()),
                name: Some(shader_type.source_filename().to_string()),
            })
            .map_err(|e| {
                UiError::ShaderCompilationFailed(format!(
                    "{}: the backend refused the {entry} shader module: {e}",
                    shader_type.source_filename()
                ))
            })
    }

    /// Load every shader the renderer needs.
    ///
    /// `geometry` is required. `text` is optional until the font atlas lands:
    /// a missing text module must not stop panels and buttons from drawing, so
    /// its absence is reported through `is_loaded` instead of failing here.
    pub fn load_geometry(&mut self, spirv: &[u8]) -> UiResult<()> {
        self.load(UiShaderType::Geometry, spirv)
    }

    pub fn load_text(&mut self, spirv: &[u8]) -> UiResult<()> {
        self.load(UiShaderType::Text, spirv)
    }

    pub fn load_image(&mut self, spirv: &[u8]) -> UiResult<()> {
        self.load(UiShaderType::Image, spirv)
    }

    /// The module for `shader_type`, or an error naming what is missing.
    ///
    /// The message lists what *did* load, not only what did not. Without that
    /// the same error appears whether the manager has no shaders at all or every
    /// one but this, and the two want different fixes.
    pub fn module(&self, shader_type: UiShaderType) -> UiResult<&ShaderModule> {
        self.modules.get(&shader_type).ok_or_else(|| {
            UiError::ShaderCompilationFailed(format!(
                "{} has not been loaded into the UI shader manager; loaded: {}",
                shader_type.source_filename(),
                describe_loaded(&self.sources),
            ))
        })
    }

    /// The fragment-stage module for `shader_type`, or an error naming what is
    /// missing (the same contract as [`Self::module`]).
    pub fn fragment(&self, shader_type: UiShaderType) -> UiResult<&ShaderModule> {
        self.fragments.get(&shader_type).ok_or_else(|| {
            UiError::ShaderCompilationFailed(format!(
                "{} has no fragment module loaded; loaded: {}",
                shader_type.source_filename(),
                describe_loaded(&self.sources),
            ))
        })
    }

    pub fn is_loaded(&self, shader_type: UiShaderType) -> bool {
        self.modules.contains_key(&shader_type) && self.fragments.contains_key(&shader_type)
    }

    /// Provenance for a loaded shader, if it was recorded.
    pub fn source(&self, shader_type: UiShaderType) -> Option<&UiShaderSource> {
        self.sources.get(&shader_type)
    }

    pub fn loaded_count(&self) -> usize {
        self.modules.len()
    }

    /// Release all loaded shader modules back to the backend.
    ///
    /// Shader modules are tracked GPU objects; dropping the Rust handle without
    /// releasing keeps them in the backend teardown list until device destruction.
    pub fn release_all(&mut self) {
        for (_, module) in self.modules.drain() {
            self.device.release_shader_module(&module);
        }
        for (_, module) in self.fragments.drain() {
            self.device.release_shader_module(&module);
        }
        self.sources.clear();
    }
}

impl Drop for UiShaderManager {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// Names the shaders that did load, so an error can say what was expected
/// alongside what was missing.
///
/// Sorted, because a `HashMap` iterates in an unspecified order and an error
/// message that reorders itself between runs is hard to compare against a log.
fn describe_loaded(sources: &HashMap<UiShaderType, UiShaderSource>) -> String {
    if sources.is_empty() {
        return "none".to_string();
    }
    let mut names: Vec<String> = sources
        .values()
        .map(|s| {
            format!(
                "{} ({} bytes)",
                s.shader_type.source_filename(),
                s.spirv_len
            )
        })
        .collect();
    names.sort();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sourced(shader_type: UiShaderType, spirv_len: usize) -> UiShaderSource {
        UiShaderSource {
            shader_type,
            spirv_len,
        }
    }

    #[test]
    fn an_empty_source_table_says_none() {
        assert_eq!(describe_loaded(&HashMap::new()), "none");
    }

    #[test]
    fn loaded_sources_are_named_with_their_size() {
        let mut sources = HashMap::new();
        sources.insert(
            UiShaderType::Geometry,
            sourced(UiShaderType::Geometry, 2048),
        );
        sources.insert(UiShaderType::Text, sourced(UiShaderType::Text, 512));
        assert_eq!(
            describe_loaded(&sources),
            "ui_geom.wgsl (2048 bytes), ui_tex.wgsl (512 bytes)"
        );
    }
}
