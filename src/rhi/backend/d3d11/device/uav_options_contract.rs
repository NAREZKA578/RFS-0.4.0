//! Bug №739: `uav_support` answered from the query's `is_ok()`, leaving
//! the actual `D3D10_X_HARDWARE_OPTIONS` flag unread — a device without
//! the compute-shader path would still get 8 (or 64) UAV stages and a
//! raw-view creation it cannot back. The pure decision is testable both
//! ways without owning a device of either shape.

use windows::Win32::Graphics::Direct3D11::D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS;

use super::D3D11Device;

#[test]
fn the_flag_itself_is_the_answer() {
    let off = D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS {
        ComputeShaders_Plus_RawAndStructuredBuffers_Via_Shader_4_x: false.into(),
    };
    assert!(
        !D3D11Device::uav_support_from_options(&off),
        "a device without the flag must read as unsupported, not as \
         'the query did not fail'"
    );

    let on = D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS {
        ComputeShaders_Plus_RawAndStructuredBuffers_Via_Shader_4_x: true.into(),
    };
    assert!(
        D3D11Device::uav_support_from_options(&on),
        "a device carrying the flag must read as supported"
    );
}
