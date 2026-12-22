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

impl ShaderFormat {
    /// The format the bytes themselves are in, where the container says so.
    ///
    /// SPIR-V starts with its magic word and a D3D shader container with
    /// `DXBC`; both are written by their producers, so the bytes are the
    /// truth and the caller's label is only a hint. HLSL source is text and
    /// is not guessed: `None` leaves the decision to the declared format.
    pub fn from_bytes(code: &[u8]) -> Option<Self> {
        if code.len() < 4 {
            return None;
        }
        if u32::from_le_bytes([code[0], code[1], code[2], code[3]]) == 0x0723_0203 {
            return Some(Self::SpirV);
        }
        if &code[..4] == b"DXBC" {
            return Some(Self::Dxil);
        }
        None
    }

    /// What a backend should act on: the container's own answer when it has
    /// one, the caller's label otherwise.
    pub fn effective(code: &[u8], declared: Self) -> Self {
        Self::from_bytes(code).unwrap_or(declared)
    }

    /// Whether an RHI backend can consume these bytes as they are.
    ///
    /// Bug №959: the enum names shader *sources*, but only the two compiled
    /// containers are consumable: Vulkan takes SPIR-V and the D3D backends
    /// take DXIL. `Wgsl`/`Msl`/`Glsl`/`GlslEs` are front-end labels - keeping
    /// them lets a compiler layer name its input, but no backend renders them.
    pub fn is_backend_consumable(self) -> bool {
        matches!(self, Self::SpirV | Self::Dxil)
    }

    /// Whether `ShaderModuleDesc::entry_point` is a real selector for this
    /// format.
    ///
    /// SPIR-V carries every entry point in one module, so Vulkan needs the
    /// name to pick one. A DXIL container names its entry points itself, so
    /// the field is not consulted by the D3D backends - it is metadata there,
    /// not a switch.
    pub fn uses_entry_point(self) -> bool {
        matches!(self, Self::SpirV)
    }
}

/// The shader bytes of one pipeline's stages.
///
/// SPIR-V carries every entry point in one module, so one byte slice serves
/// all stages. DXIL (and HLSL source) is per-stage, so a caller that has those
/// names each stage. `From<&[u8]>` keeps every SPIR-V caller unchanged.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ShaderStages {
    pub vertex: Vec<u8>,
    pub fragment: Vec<u8>,
    pub compute: Vec<u8>,
}

impl From<&[u8]> for ShaderStages {
    fn from(code: &[u8]) -> Self {
        Self {
            vertex: code.to_vec(),
            fragment: code.to_vec(),
            compute: code.to_vec(),
        }
    }
}

impl From<Vec<u8>> for ShaderStages {
    fn from(code: Vec<u8>) -> Self {
        Self::from(code.as_slice())
    }
}

impl From<&Vec<u8>> for ShaderStages {
    fn from(code: &Vec<u8>) -> Self {
        Self::from(code.as_slice())
    }
}

impl<const N: usize> From<&[u8; N]> for ShaderStages {
    fn from(code: &[u8; N]) -> Self {
        Self::from(code.as_slice())
    }
}

/// Shader module description
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ShaderModuleDesc {
    pub code: Vec<u8>,
    pub format: ShaderFormat,
    pub entry_point: Option<String>,
    pub name: Option<String>,
}

impl ShaderModuleDesc {
    /// The format the backend will actually see: the container's own answer
    /// when the bytes are a known container, the declared label otherwise.
    pub fn effective_format(&self) -> ShaderFormat {
        ShaderFormat::effective(&self.code, self.format)
    }

    /// Cheap contract validation, shared by every backend.
    ///
    /// Bug №959: the format enum used to be a dead label - `Wgsl` was declared
    /// and rejected by every backend, with nothing at the RHI boundary saying
    /// so. The contract is now explicit and checked once, before the backend:
    /// - the code must be non-empty;
    /// - the *effective* format must be one a backend can consume
    ///   ([`ShaderFormat::is_backend_consumable`]); source formats are
    ///   front-end labels and must be compiled to SPIR-V or DXIL first;
    /// - an entry point, when given, must be a usable C string (non-empty,
    ///   no interior NUL) - Vulkan passes it to `vkCreateShaderModule`
    ///   verbatim.
    ///
    /// It does not parse the shader bytes; a malformed container is the
    /// backend's error to report.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if self.code.is_empty() {
            return Err(RhiError::ValidationError(
                "shader module code must not be empty".into(),
            ));
        }
        let effective = self.effective_format();
        if !effective.is_backend_consumable() {
            return Err(RhiError::ValidationError(format!(
                "shader format {effective:?} is a source format no RHI backend can consume; \
                 compile it to SPIR-V (Vulkan) or DXIL (D3D11/D3D12) first"
            )));
        }
        if let Some(entry) = &self.entry_point {
            if entry.is_empty() {
                return Err(RhiError::ValidationError(
                    "shader entry_point must not be empty when provided".into(),
                ));
            }
            if entry.as_bytes().contains(&0) {
                return Err(RhiError::ValidationError(
                    "shader entry_point must not contain an interior NUL byte".into(),
                ));
            }
        }
        Ok(())
    }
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

#[cfg(test)]
mod contract {
    use super::*;

    fn desc(format: ShaderFormat, code: &[u8]) -> ShaderModuleDesc {
        ShaderModuleDesc {
            code: code.to_vec(),
            format,
            entry_point: Some("main".into()),
            name: None,
        }
    }

    fn spirv_bytes() -> Vec<u8> {
        let mut code = 0x0723_0203u32.to_le_bytes().to_vec();
        code.extend_from_slice(&[0; 8]);
        code
    }

    fn dxil_bytes() -> Vec<u8> {
        let mut code = b"DXBC".to_vec();
        code.extend_from_slice(&[0; 8]);
        code
    }

    /// Bug №959: only compiled containers are consumable; the source formats
    /// are labels, not something a backend can render.
    #[test]
    fn only_compiled_containers_are_backend_consumable() {
        assert!(ShaderFormat::SpirV.is_backend_consumable());
        assert!(ShaderFormat::Dxil.is_backend_consumable());
        for source in [
            ShaderFormat::Wgsl,
            ShaderFormat::Msl,
            ShaderFormat::Glsl,
            ShaderFormat::GlslEs,
        ] {
            assert!(
                !source.is_backend_consumable(),
                "{source:?} must be a source-only label"
            );
        }
    }

    /// Bug №959: entry_point is a real selector only where one module holds
    /// several entry points - SPIR-V. DXIL names its own.
    #[test]
    fn entry_point_selects_only_in_spirv() {
        assert!(ShaderFormat::SpirV.uses_entry_point());
        assert!(!ShaderFormat::Dxil.uses_entry_point());
    }

    #[test]
    fn validate_rejects_empty_code() {
        let err = ShaderModuleDesc::default()
            .validate()
            .expect_err("empty code must be rejected");
        assert!(format!("{err}").contains("must not be empty"), "{err}");
    }

    /// Bug №959: the dead `Wgsl` label used to reach the backends and die
    /// there. Now the RHI boundary refuses it with a reason, and the formats a
    /// backend really takes pass.
    #[test]
    fn validate_rejects_source_formats_and_accepts_containers() {
        for source in [
            ShaderFormat::Wgsl,
            ShaderFormat::Msl,
            ShaderFormat::Glsl,
            ShaderFormat::GlslEs,
        ] {
            let err = desc(source, b"some source text")
                .validate()
                .expect_err("a source format must not pass the backend contract");
            assert!(format!("{err}").contains("source format"), "{err}");
        }
        desc(ShaderFormat::SpirV, &spirv_bytes())
            .validate()
            .expect("SPIR-V is consumable");
        desc(ShaderFormat::Dxil, &dxil_bytes())
            .validate()
            .expect("DXIL is consumable");
    }

    /// The declared label is only a hint: bytes that are a real container are
    /// judged by what they are, so a mislabelled WGSL string that is really
    /// DXIL is not rejected by mistake.
    #[test]
    fn validate_trusts_the_container_over_the_label() {
        let mislabelled = desc(ShaderFormat::Wgsl, &dxil_bytes());
        assert_eq!(mislabelled.effective_format(), ShaderFormat::Dxil);
        mislabelled
            .validate()
            .expect("DXBC bytes are DXIL whatever the label says");
    }

    #[test]
    fn validate_rejects_unusable_entry_points() {
        let mut empty = desc(ShaderFormat::SpirV, &spirv_bytes());
        empty.entry_point = Some(String::new());
        let err = empty
            .validate()
            .expect_err("an empty entry point is not a selector");
        assert!(format!("{err}").contains("must not be empty"), "{err}");

        let mut with_nul = desc(ShaderFormat::SpirV, &spirv_bytes());
        with_nul.entry_point = Some("main\0evil".into());
        let err = with_nul
            .validate()
            .expect_err("a NUL byte cannot cross into a C string");
        assert!(format!("{err}").contains("NUL"), "{err}");

        // No entry point at all is fine: Vulkan defaults to "main".
        let mut none = desc(ShaderFormat::SpirV, &spirv_bytes());
        none.entry_point = None;
        none.validate().expect("the entry point is optional");
    }
}

#[cfg(test)]
mod format_detection {
    use super::*;

    #[test]
    fn a_spirv_magic_names_spirv() {
        let mut code = 0x0723_0203u32.to_le_bytes().to_vec();
        code.extend_from_slice(&[0; 8]);
        assert_eq!(ShaderFormat::from_bytes(&code), Some(ShaderFormat::SpirV));
    }

    #[test]
    fn a_dxbc_magic_names_dxil() {
        let mut code = b"DXBC".to_vec();
        code.extend_from_slice(&[0; 8]);
        assert_eq!(ShaderFormat::from_bytes(&code), Some(ShaderFormat::Dxil));
    }

    #[test]
    fn unknown_bytes_leave_the_declared_format_in_charge() {
        // Text (HLSL source) has no magic: the caller's label stands.
        assert_eq!(ShaderFormat::from_bytes(b"float4 main() : SV_Target"), None);
        assert_eq!(
            ShaderFormat::effective(b"float4 main() : SV_Target", ShaderFormat::Dxil),
            ShaderFormat::Dxil
        );
        // A container overrides a wrong label.
        assert_eq!(
            ShaderFormat::effective(b"DXBC....", ShaderFormat::SpirV),
            ShaderFormat::Dxil
        );
    }
}
