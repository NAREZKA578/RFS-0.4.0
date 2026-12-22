//! Shader bytecode: the D3D11 format contract, module tracking, and the
//! DXBC container inspection the module creator refuses on.

use crate::error::{RhiError, RhiResult};
use crate::resource::GpuResource;
use crate::shader::module::{ShaderFormat, ShaderModule, ShaderModuleDesc};

use super::{D3D11Device, D3DObject, ShaderEntry};

impl D3D11Device {
    /// The bytecode of a shader module, with the D3D11 format contract
    /// applied: only `ShaderFormat::Dxil` is accepted, which the RHI contract
    /// reads as "a finished DXBC/DXIL container" - what runtime `D3DCompile`
    /// (Fxc) or dxc produce.
    // Bug №788: the D3D11 pipeline-creation path that would call it is not
    // wired. Kept per the dead-is-not-removed policy.
    #[allow(dead_code)]
    pub(crate) fn shader_bytes<'a>(module: &'a ShaderModule, what: &str) -> RhiResult<&'a [u8]> {
        let desc = module.desc();
        if ShaderFormat::effective(&desc.code, desc.format) != ShaderFormat::Dxil {
            return Err(RhiError::ShaderCompilationError(format!(
                "{what}: D3D11 compiles DXBC/DXIL only; this module carries {:?}. \
                 Compile it with D3DCompile or dxc and attach it as ShaderFormat::Dxil",
                desc.format
            )));
        }
        if module.code_size() == 0 {
            return Err(RhiError::ShaderCompilationError(format!(
                "{what}: the module has no bytecode"
            )));
        }
        Ok(&desc.code)
    }
}

impl D3D11Device {
    /// `entry_point` is deliberately not consulted here: D3D11 binds
    /// finished DXBC containers whose entry point the producer already baked
    /// in (`compile_hlsl(source, entry_point, target)`), so the field only
    /// has meaning on backends that consume multi-entry-point SPIR-V modules.
    pub(super) fn create_shader_module(&self, desc: &ShaderModuleDesc) -> RhiResult<ShaderModule> {
        // The container magic is the truth, the label a hint: DXIL handed over
        // labelled SPIR-V is still DXIL, and text labelled DXIL is still text.
        let format = ShaderFormat::effective(&desc.code, desc.format);
        if !matches!(format, ShaderFormat::Dxil) {
            let entry_note = match desc.entry_point.as_deref() {
                Some(entry) => format!(
                    "; entry_point {entry:?} is not consulted either - D3D11 binds finished \
                     containers, so the entry point must already be baked in by the producer"
                ),
                None => String::new(),
            };
            return Err(RhiError::NotSupported(format!(
                "D3D11 accepts DXBC/DXIL containers only, got format {:?}{entry_note}",
                desc.format
            )));
        }
        if desc.code.len() < 4 {
            return Err(RhiError::ShaderCompilationError(
                "the shader module is shorter than a container magic".into(),
            ));
        }
        // Format by itself is only a label; the bytes must carry the container
        // magic both D3D11 producers (fxc and dxc) emit, or the refusal belongs
        // here -- a driver-level rejection much later would point at the draw,
        // not at the bytes that caused it.
        if &desc.code[..4] != b"DXBC" {
            return Err(RhiError::ShaderCompilationError(
                "the shader module bytes are not a D3D11 shader container; \
                 a DXIL or DXBC container starts with the DXBC magic"
                    .into(),
            ));
        }
        // A DXBC container can hold SM6 DXIL, and D3D11's Create*Shader
        // refuses it with a bare E_INVALIDARG that points at the draw call,
        // not at the bytes. D3D11 binds SM5 DXBC only.
        if container_has_part(&desc.code, b"DXIL") {
            return Err(RhiError::NotSupported(
                "the shader container carries SM6 DXIL, which D3D11 cannot bind; \
                 compile the HLSL to SM5 DXBC (see d3d11::compile::compile_hlsl) \
                 or run this shader on D3D12"
                    .into(),
            ));
        }
        let handle = self.next_handle();
        self.handles.lock().unwrap().map.insert(
            handle,
            D3DObject::Shader(ShaderEntry {
                format,
                code: desc.code.clone(),
            }),
        );
        let mut out = ShaderModule::new(desc.clone());
        out.set_backend(GpuResource {
            handle,
            memory: 0,
            memory_offset: 0,
            alloc_size: 0,
            memory_type_index: 0,
            mapped: 0,
            slot: 0,
            generation: 0,
        });
        Ok(out)
    }
}

/// Whether a DXBC container carries a named part (four-character code).
///
/// The header is magic, checksum, version, total size, part count, then one
/// offset per part; each part starts with its name. Reading the table beats
/// scanning the whole blob, where a stray `DXIL` inside bytecode would be a
/// false positive.
pub(super) fn container_has_part(code: &[u8], part: &[u8; 4]) -> bool {
    let Some(count) = code.get(28..32).and_then(|b| b.try_into().ok()) else {
        return false;
    };
    let count = u32::from_le_bytes(count) as usize;
    // A real container has a handful of parts; a huge count is garbage.
    if count > 64 {
        return false;
    }
    (0..count).any(|i| {
        let at = 32 + i * 4;
        let Some(offset) = code
            .get(at..at + 4)
            .and_then(|b| <[u8; 4]>::try_from(b).ok())
        else {
            return false;
        };
        let offset = u32::from_le_bytes(offset) as usize;
        code.get(offset..offset + 4) == Some(part.as_slice())
    })
}
