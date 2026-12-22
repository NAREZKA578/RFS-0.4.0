//! The shader assets the render layer draws with.
//!
//! One place for the committed SPIR-V/DXIL bytes and for the choice between
//! them, because both the application's frame setup and the render-graph
//! registration need the same modules. Bug #799: they used to be constants in
//! `main.rs`, which made the god-file look like the owner of the shader set.

/// Geometry pass, SPIR-V (vertex + fragment in one module).
pub const SHADER: &[u8] = include_bytes!("../../assets/shaders/geometry.spv");
/// The integrated water surface shader the geometry pass draws the sea with.
pub const WATER_SHADER: &[u8] = include_bytes!("../../assets/shaders/water_surface.spv");
/// The standalone water pass's shader: it samples reflection, refraction and
/// the wave normal map, which the geometry path's integrated surface shader
/// does not.
pub const WATER_PASS_SHADER: &[u8] = include_bytes!("../../assets/shaders/water.spv");
/// The fullscreen procedural sky.
pub const SKY_SHADER: &[u8] = include_bytes!("../../assets/shaders/sky.spv");
/// The shadow-map depth-only pass.
pub const SHADOW_SHADER: &[u8] = include_bytes!("../../assets/shaders/shadow.spv");
// The D3D12 half (A1): per-stage DXIL, generated from the same WGSL.
pub const SHADOW_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/shadow.vert.dxil");
pub const SHADOW_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/shadow.frag.dxil");
pub const CLUSTER_DXIL: &[u8] = include_bytes!("../../assets/shaders/cluster.comp.dxil");
pub const GEOMETRY_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/geometry.vert.dxil");
pub const GEOMETRY_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/geometry.frag.dxil");
pub const BLOOM_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/bloom.vert.dxil");
pub const BLOOM_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/bloom.frag.dxil");
pub const COMPOSITE_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/composite.vert.dxil");
pub const COMPOSITE_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/composite.frag.dxil");
pub const FXAA_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/fxaa.vert.dxil");
pub const FXAA_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/fxaa.frag.dxil");
pub const WATER_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/water.vert.dxil");
pub const WATER_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/water.frag.dxil");
pub const PARTICLE_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/particle.vert.dxil");
pub const PARTICLE_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/particle.frag.dxil");
pub const TRANSPARENT_VERT_DXIL: &[u8] =
    include_bytes!("../../assets/shaders/transparent.vert.dxil");
pub const TRANSPARENT_FRAG_DXIL: &[u8] =
    include_bytes!("../../assets/shaders/transparent.frag.dxil");
pub const FORWARD_VERT_DXIL: &[u8] = include_bytes!("../../assets/shaders/forward.vert.dxil");
pub const FORWARD_FRAG_DXIL: &[u8] = include_bytes!("../../assets/shaders/forward.frag.dxil");
pub const TRANSPARENT_SHADER: &[u8] = include_bytes!("../../assets/shaders/transparent.spv");
pub const FORWARD_SHADER: &[u8] = include_bytes!("../../assets/shaders/forward.spv");
pub const CLUSTER_SHADER: &[u8] = include_bytes!("../../assets/shaders/cluster.spv");
pub const COMPOSITE_SHADER: &[u8] = include_bytes!("../../assets/shaders/composite.spv");
pub const BLOOM_SHADER: &[u8] = include_bytes!("../../assets/shaders/bloom.spv");
pub const FXAA_SHADER: &[u8] = include_bytes!("../../assets/shaders/fxaa.spv");
pub const PARTICLE_SHADER: &[u8] = include_bytes!("../../assets/shaders/particle.spv");

/// The entry points every graphics shader in `assets/shaders` declares.
///
/// Pipelines used to name `"main"`, which no committed shader has: the
/// pipeline would have been refused the moment the material path was wired.
/// One spelling here, next to the shader set it describes.
pub const VERTEX_ENTRY: &str = "vs_main";
pub const FRAGMENT_ENTRY: &str = "fs_main";

/// The per-stage shader for one pipeline: DXIL on D3D12, the SPIR-V module
/// everywhere else (SPIR-V carries every entry point in one blob).
pub fn stages_for(
    use_dxil: bool,
    spirv: &'static [u8],
    vertex: &'static [u8],
    fragment: &'static [u8],
) -> crate::rhi::ShaderStages {
    if use_dxil {
        crate::rhi::ShaderStages {
            vertex: vertex.to_vec(),
            fragment: fragment.to_vec(),
            compute: Vec::new(),
        }
    } else {
        spirv.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every committed graphics shader declares the entry points the
    /// pipelines name. A renamed entry point is otherwise a pipeline that is
    /// refused at creation, far from the rename that caused it.
    #[test]
    fn every_graphics_shader_declares_the_entry_points_pipelines_name() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/shaders");
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).expect("the shader directory") {
            let path = entry.expect("a shader entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("wgsl") {
                continue;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            let source = std::fs::read_to_string(&path).expect("a shader source");
            if source.contains("@compute") {
                assert!(
                    source.contains("fn cs_main"),
                    "{name}: a compute shader must declare cs_main"
                );
                continue;
            }
            assert!(
                source.contains(&format!("fn {VERTEX_ENTRY}")),
                "{name}: does not declare {VERTEX_ENTRY}"
            );
            assert!(
                source.contains(&format!("fn {FRAGMENT_ENTRY}")),
                "{name}: does not declare {FRAGMENT_ENTRY}"
            );
            checked += 1;
        }
        assert!(checked > 10, "the scan found almost no shaders: {checked}");
    }
}
