//! Shader Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::hash::{Hash, Hasher};

use serde::{Deserialize, Serialize};

use crate::resource::GpuResource;

/// Shader format
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ShaderFormat {
    #[default]
    SpirV,
    Dxil,
    Msl,
    Wgsl,
    Glsl,
    GlslEs,
}

/// Shader module description
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ShaderModuleDesc {
    pub code: Vec<u8>,
    pub format: ShaderFormat,
    pub entry_point: Option<String>,
    pub name: Option<String>,
}

/// Shader module
#[derive(Debug, Clone, Default)]
pub struct ShaderModule {
    desc: ShaderModuleDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl PartialEq for ShaderModule {
    fn eq(&self, other: &Self) -> bool {
        self.desc == other.desc
    }
}

impl Eq for ShaderModule {}

impl Hash for ShaderModule {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.desc.hash(state);
    }
}

impl ShaderModule {
    pub fn new(desc: ShaderModuleDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Attaches a native handle produced by the active backend.
    pub(crate) fn set_backend(&mut self, backend: GpuResource) {
        self.backend = Some(backend);
    }

    /// Returns `true` when the module has a compiled native shader handle.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    pub fn desc(&self) -> &ShaderModuleDesc {
        &self.desc
    }

    pub fn format(&self) -> ShaderFormat {
        self.desc.format
    }

    pub fn name(&self) -> Option<&str> {
        self.desc.name.as_deref()
    }

    pub fn entry_point(&self) -> Option<&str> {
        self.desc.entry_point.as_deref()
    }

    pub fn code_size(&self) -> usize {
        self.desc.code.len()
    }

    pub fn has_code(&self) -> bool {
        !self.desc.code.is_empty()
    }
}
