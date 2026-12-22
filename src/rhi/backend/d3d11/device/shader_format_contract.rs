//! Bug №959's D3D11 half: `ShaderFormat::Wgsl` is never produced in-tree
//! and this backend binds finished DXBC/DXIL containers only. The refusal
//! must name the format *and* the entry point the caller hoped would
//! select a function - silently ignoring `entry_point` is the defect this
//! pins. Deleting the variant or implementing WGSL is an owner decision.

use crate::backend::d3d11::D3D11Backend;
use crate::backend::Backend;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::shader::module::{ShaderFormat, ShaderModuleDesc};

fn d3d11_test_device() -> Option<Device> {
    let backend = D3D11Backend::new(&RhiConfig::default()).ok()?;
    let devices = backend.enumerate_physical_devices().ok()?;
    backend
        .create_device(devices.first()?, &DeviceDesc::default())
        .ok()
}

#[test]
fn wgsl_is_refused_by_name_and_the_entry_point_is_not_silently_dropped() {
    let Some(device) = d3d11_test_device() else {
        eprintln!("skip: D3D11 device unavailable");
        return;
    };
    let backend = device.backend_resource().unwrap();
    let desc = ShaderModuleDesc {
        code: b"@vertex fn main() -> @builtin(position) vec4f { return vec4f(0.0); }".to_vec(),
        format: ShaderFormat::Wgsl,
        entry_point: Some("main".into()),
        name: Some("959 wgsl".into()),
    };
    let error = backend
        .create_shader_module(&desc)
        .expect_err("D3D11 cannot bind WGSL");
    let text = format!("{error}");
    assert!(
        text.contains("Wgsl"),
        "the refusal must name the format, got: {text}"
    );
    assert!(
        text.contains("main"),
        "the refusal must name the entry point it cannot honour \
         instead of ignoring it silently, got: {text}"
    );
    assert!(
        text.contains("DXBC"),
        "the refusal must point at the accepted container, got: {text}"
    );
}
