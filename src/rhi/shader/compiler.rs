//! Shader Compiler
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::module::{ShaderModule, ShaderModuleDesc};
use super::reflection::ShaderReflection;
use crate::types::ShaderStage;

/// Shader compiler trait
pub trait ShaderCompiler: Send + Sync {
    fn compile(&self, desc: &ShaderModuleDesc) -> Result<ShaderModule, String>;
    fn compile_to_spirv(&self, glsl: &str, stage: ShaderStage) -> Result<Vec<u8>, String>;
    fn compile_to_dxil(&self, hlsl: &str, stage: ShaderStage) -> Result<Vec<u8>, String>;
    fn compile_to_glsl(&self, spirv: &[u8], stage: ShaderStage) -> Result<String, String>;
    fn reflect(&self, code: &[u8], format: ShaderFormat) -> Result<ShaderReflection, String>;
}

/// Compile options
#[derive(Debug, Clone, Default)]
pub struct CompileOptions {
    pub optimization_level: OptimizationLevel,
    pub generate_debug_info: bool,
    pub strip_debug_info: bool,
    pub target_env: ShaderTargetEnv,
}

/// Optimization level
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OptimizationLevel {
    #[default]
    None,
    Performance,
    Size,
}

/// Shader target environment
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ShaderTargetEnv {
    #[default]
    Vulkan,
    DirectX,
}

/// Shader format (re-export)
pub use super::module::ShaderFormat;

/// A stub compiler for the CPU-only client builds. It can only wrap an
/// already-compiled module description and returns empty reflection; it cannot
/// produce SPIR-V or DXIL from source, and says so instead of handing the
/// source text back as if it were bytecode.
#[derive(Debug, Clone, Default)]
pub struct StubShaderCompiler;

impl ShaderCompiler for StubShaderCompiler {
    fn compile(&self, desc: &ShaderModuleDesc) -> Result<ShaderModule, String> {
        Ok(ShaderModule::new(desc.clone()))
    }

    fn compile_to_spirv(&self, _glsl: &str, _stage: ShaderStage) -> Result<Vec<u8>, String> {
        Err("NotSupported: the stub shader compiler cannot compile GLSL to SPIR-V".into())
    }

    fn compile_to_dxil(&self, _hlsl: &str, _stage: ShaderStage) -> Result<Vec<u8>, String> {
        Err("NotSupported: the stub shader compiler cannot compile HLSL to DXIL".into())
    }

    fn compile_to_glsl(&self, spirv: &[u8], stage: ShaderStage) -> Result<String, String> {
        let _ = stage;
        let text = String::from_utf8_lossy(spirv).into_owned();
        Ok(text)
    }

    fn reflect(&self, _code: &[u8], _format: ShaderFormat) -> Result<ShaderReflection, String> {
        Ok(ShaderReflection::default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Passing the source text through as "SPIR-V"/"DXIL" produced bytes no
    /// driver accepts, and the caller only found out much later.
    #[test]
    fn the_stub_does_not_pretend_to_compile_bytecode() {
        let compiler = StubShaderCompiler;
        let spirv = compiler
            .compile_to_spirv("void main() {}", ShaderStage::VERTEX)
            .expect_err("the stub cannot produce SPIR-V");
        assert!(spirv.contains("NotSupported"), "{spirv}");

        let dxil = compiler
            .compile_to_dxil(
                "float4 main() : SV_Target { return 0; }",
                ShaderStage::FRAGMENT,
            )
            .expect_err("the stub cannot produce DXIL");
        assert!(dxil.contains("NotSupported"), "{dxil}");
    }

    /// Wrapping an already-compiled module and empty reflection still work:
    /// that is what the stub is for.
    #[test]
    fn the_stub_still_wraps_modules_and_reflects_nothing() {
        let compiler = StubShaderCompiler;
        let desc = ShaderModuleDesc {
            code: vec![1, 2, 3],
            format: ShaderFormat::SpirV,
            entry_point: None,
            name: None,
        };
        assert_eq!(compiler.compile(&desc).unwrap().desc().code, vec![1, 2, 3]);
        assert!(compiler
            .reflect(&[], ShaderFormat::SpirV)
            .unwrap()
            .is_empty());
    }
}
