//! The committed HLSL assets are what the D3D11 path consumes.
//!
//! D3D11 binds finished shader containers and has no compiler of its own; the
//! backend's `compile_hlsl` runs `D3DCompile` (SM 5.0) over HLSL source. The
//! source is committed next to the SPIR-V/DXIL (`<shader>.<stage>.hlsl`,
//! written by `compile_shaders::compile_dxil`), so this test is the
//! consumer's proof: each stage compiles to a DXBC container and that
//! container reaches a real D3D11 device as a shader module.
//!
//! Skips when the machine has no D3D11 adapter, like the other D3D tests.

use std::path::PathBuf;

use rhi::core::device::DeviceDesc;
use rhi::shader::{ShaderFormat, ShaderModuleDesc};
use rhi::{GraphicsApi, RhiConfig};

fn open_d3d11_device() -> Option<std::sync::Arc<rhi::Device>> {
    let backend = rhi::backend::create_backend(&RhiConfig {
        api: GraphicsApi::Direct3D11,
        validation: false,
        ..RhiConfig::default()
    })
    .expect("the D3D11 backend");
    let adapters = backend.enumerate_physical_devices().expect("adapters");
    let adapter = adapters.first()?;
    Some(std::sync::Arc::new(
        backend
            .create_device(adapter, &DeviceDesc::default())
            .expect("a D3D11 device"),
    ))
}

fn shader_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("shaders")
        .join(name)
}

#[test]
fn every_committed_hlsl_compiles_and_loads_on_d3d11() {
    let Some(device) = open_d3d11_device() else {
        eprintln!("skipped: no D3D11 adapter on this machine");
        return;
    };
    // Every committed HLSL asset, not a hand-picked sample: the D3D11 path
    // binds containers built from exactly these files, so a stage that stopped
    // compiling is a shader the consumer would only notice at draw time.
    let shader_dir = shader_path("");
    let mut names: Vec<String> = std::fs::read_dir(&shader_dir)
        .unwrap_or_else(|e| panic!("reading {}: {e}", shader_dir.display()))
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| name.ends_with(".hlsl"))
        .collect();
    names.sort();
    assert!(
        !names.is_empty(),
        "no .hlsl assets found under {}",
        shader_dir.display()
    );

    for name in &names {
        // <shader>.<stage>.hlsl: the stage picks the D3DCompile profile and
        // the entry-point fallback spirv-cross names after it. The real entry
        // is `main`; the helpers are fallbacks that produce a shader doing
        // nothing, so they are only tried second.
        let stage = name
            .trim_end_matches(".hlsl")
            .rsplit('.')
            .next()
            .unwrap_or("");
        let (profile, fallback) = match stage {
            "vert" => ("vs_5_0", "vert_main"),
            "frag" => ("ps_5_0", "frag_main"),
            "comp" => ("cs_5_0", "comp_main"),
            "geom" => ("gs_5_0", "geom_main"),
            "tesc" => ("hs_5_0", "tesc_main"),
            "tese" => ("ds_5_0", "tese_main"),
            other => panic!("{name}: unknown shader stage {other:?}"),
        };
        let source = std::fs::read(shader_path(name))
            .unwrap_or_else(|e| panic!("{name} is not committed: {e}"));
        let mut container = None;
        let mut last_error = String::new();
        for entry in ["main", fallback] {
            match rhi::backend::d3d11::compile::compile_hlsl(&source, entry, profile) {
                Ok(code) => {
                    container = Some(code);
                    break;
                }
                Err(e) => last_error = e.to_string(),
            }
        }
        let code =
            container.unwrap_or_else(|| panic!("{name} ({profile}) did not compile: {last_error}"));
        assert_eq!(&code[..4], b"DXBC", "{name} produced no DXBC container");
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code,
                format: ShaderFormat::Dxil,
                entry_point: None,
                name: Some(name.clone()),
            })
            .unwrap_or_else(|e| panic!("{name} was refused by D3D11: {e}"));
        assert!(
            module.has_gpu_backing(),
            "{name} did not reach the device as a shader module"
        );
    }
}
