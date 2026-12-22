//! Releasing a compute pipeline must remove its tracked PSO entry.
//!
//! The trait's default release is a no-op, so `release_compute_pipeline`
//! silently leaked the PSO and its root signature until the device died.

use crate::backend::d3d11::compile::compile_hlsl;
use crate::backend::d3d12::D3D12Backend;
use crate::backend::Backend;
use crate::config::RhiConfig;
use crate::core::device::{Device, DeviceDesc};
use crate::descriptor::layout::{DescriptorBinding, DescriptorSetLayoutDesc, DescriptorType};
use crate::pipeline::compute::ComputePipelineDesc;
use crate::pipeline::PipelineShaderStage;
use crate::shader::module::{ShaderFormat, ShaderModuleDesc};
use crate::types::ShaderStage;

fn d3d12_test_device() -> Option<Device> {
    let backend = D3D12Backend::new(&RhiConfig::default()).ok()?;
    let devices = backend.enumerate_physical_devices().ok()?;
    backend
        .create_device(devices.first()?, &DeviceDesc::default())
        .ok()
}

#[test]
fn releasing_a_compute_pipeline_removes_its_entry() {
    let Some(device) = d3d12_test_device() else {
        eprintln!("skip: D3D12 device unavailable");
        return;
    };
    let code = compile_hlsl(b"[numthreads(1, 1, 1)] void main() { }", "main", "cs_5_0")
        .expect("a trivial compute shader compiles");
    let module = device
        .create_shader_module(&ShaderModuleDesc {
            code,
            format: ShaderFormat::Dxil,
            entry_point: Some("main".into()),
            name: Some("compute release contract".into()),
        })
        .expect("a DXBC compute module");
    let layout = device
        .create_descriptor_set_layout(&DescriptorSetLayoutDesc {
            bindings: vec![DescriptorBinding {
                binding: 0,
                ty: DescriptorType::UniformBuffer,
                count: 1,
                stages: ShaderStage::COMPUTE,
                immutable_samplers: None,
            }],
        })
        .expect("a one-binding layout");
    let desc = ComputePipelineDesc {
        shader: PipelineShaderStage {
            stage: ShaderStage::COMPUTE,
            module,
            entry_point: "main".into(),
        },
    };
    let pipeline = device
        .create_compute_pipeline(&desc, &layout)
        .expect("a trivial compute PSO");
    let before = device.tracked_object_count();
    device.release_compute_pipeline(&pipeline);
    assert_eq!(
        device.tracked_object_count(),
        before - 1,
        "the release must drop the compute pipeline entry, not leak it to teardown"
    );
    // A repeated release is harmless, not a double free.
    device.release_compute_pipeline(&pipeline);
    assert_eq!(device.tracked_object_count(), before - 1);
    device.wait_idle().unwrap();
}
