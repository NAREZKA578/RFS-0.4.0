//! The committed DXIL assets are what the D3D12 backend accepts.
//!
//! The shader library is WGSL, compiled to SPIR-V at build time. The D3D12
//! half (A1) is the same SPIR-V through spirv-cross to HLSL and dxc to DXIL,
//! committed as `<shader>.<stage>.dxil` by `compile_shaders::compile_dxil`.
//! This test is the consumer's proof: the bytes reach a real D3D12 device as a
//! shader module, in the format the backend demands. Without it the assets
//! would be files nothing had ever loaded.
//!
//! Skips when the machine has no D3D12 adapter, like the other D3D tests.

use std::path::PathBuf;

use rhi::core::device::DeviceDesc;
use rhi::shader::{ShaderFormat, ShaderModuleDesc};
use rhi::{GraphicsApi, RhiConfig};

fn open_d3d12_device() -> Option<std::sync::Arc<rhi::Device>> {
    let backend = rhi::backend::create_backend(&RhiConfig {
        api: GraphicsApi::Direct3D12,
        validation: false,
        ..RhiConfig::default()
    })
    .expect("the D3D12 backend");
    let adapters = backend.enumerate_physical_devices().expect("adapters");
    let adapter = adapters.first()?;
    Some(std::sync::Arc::new(
        backend
            .create_device(adapter, &DeviceDesc::default())
            .expect("a D3D12 device"),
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
fn the_committed_dxil_assets_load_on_d3d12() {
    let Some(device) = open_d3d12_device() else {
        eprintln!("skipped: no D3D12 adapter on this machine");
        return;
    };
    // One of each stage: the vertex and fragment the frame uses, and the
    // compute the clustering does.
    for name in [
        "geometry.vert.dxil",
        "geometry.frag.dxil",
        "cluster.comp.dxil",
    ] {
        let code = std::fs::read(shader_path(name))
            .unwrap_or_else(|e| panic!("{name} is not committed: {e}"));
        let module = device
            .create_shader_module(&ShaderModuleDesc {
                code,
                format: ShaderFormat::Dxil,
                entry_point: None,
                name: Some(name.into()),
            })
            .unwrap_or_else(|e| panic!("{name} was refused by D3D12: {e}"));
        assert!(
            module.has_gpu_backing(),
            "{name} did not reach the device as a shader module"
        );
    }

    // The passes still label their shader bytes `SpirV`; the container magic
    // is what the backend acts on, so DXIL must load under that label too.
    let code = std::fs::read(shader_path("geometry.vert.dxil")).expect("read DXIL");
    let module = device
        .create_shader_module(&ShaderModuleDesc {
            code,
            format: ShaderFormat::SpirV,
            entry_point: None,
            name: Some("geometry.vert.dxil (labelled SPIR-V)".into()),
        })
        .expect("DXIL labelled as SPIR-V must still load on D3D12");
    assert!(module.has_gpu_backing());
}
