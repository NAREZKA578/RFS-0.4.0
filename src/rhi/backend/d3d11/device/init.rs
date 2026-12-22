//! Device construction and identity: the multithread guard, the stage caps,
//! and the D3D10.x hardware-option decision.

use std::collections::HashMap;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use crate::error::{RhiError, RhiResult};

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL;
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, D3D11_FEATURE_D3D10_X_HARDWARE_OPTIONS,
    D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS,
};

use super::{D3D11Device, DxCom, HandleTable, StageCaps};

impl D3D11Device {
    /// Build the device resource around objects the instance created, and set
    /// device-level state: multithread protection on the underlying device,
    /// and the slot caps for the feature level.
    ///
    /// Returns an error when the multithread interface is missing. E3: the
    /// protection used to be best-effort while `DxCom` declared every object
    /// `Send + Sync`, so a device without it could be shared across threads
    /// with no guard at all. Advertising thread safety we could not enable
    /// would be the lie; refusing creation is the honest answer.
    pub(crate) fn new(
        device: DxCom<ID3D11Device>,
        context: DxCom<ID3D11DeviceContext>,
        physical: &crate::core::PhysicalDevice,
        feature_level: D3D_FEATURE_LEVEL,
    ) -> RhiResult<Self> {
        unsafe {
            let mt: ID3D11Multithread = device.0.cast().map_err(|e| {
                RhiError::DeviceCreationError(format!(
                    "the D3D11 device exposes no ID3D11Multithread ({e}); \
                     the backend cannot promise thread-safe sharing without it"
                ))
            })?;
            // `SetMultithreadProtected` returns the previous state; there is
            // no failure code to check, the cast above is the real gate.
            let _ = mt.SetMultithreadProtected(true);
        }
        let level = feature_level.0 as u32;
        let (cbs, samplers, uavs) = if level >= 45312 {
            (16, 32, 64)
        } else {
            (14, 16, 8)
        };
        let mut hw = D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS {
            ComputeShaders_Plus_RawAndStructuredBuffers_Via_Shader_4_x: false.into(),
        };
        let queried = unsafe {
            device.0.CheckFeatureSupport(
                D3D11_FEATURE_D3D10_X_HARDWARE_OPTIONS,
                &mut hw as *mut _ as *mut core::ffi::c_void,
                std::mem::size_of::<D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS>() as u32,
            )
        };
        // Bug №739: the query succeeding is not the support — it only says
        // the query was understood. The answer is the flag itself: a device
        // without the compute-shader path (the one UAV stages ride on)
        // carried `is_ok()` truth here and the flag stayed unread. A refused
        // query leaves the flag at its pre-filled FALSE, which reads as the
        // honest "no" for an unknown capability.
        let uav_support = queried.is_ok() && Self::uav_support_from_options(&hw);
        Ok(Self {
            device,
            context,
            physical_name: physical.name.clone(),
            feature_level: level,
            handles: Arc::new(Mutex::new(HandleTable::default())),
            next_id: AtomicU64::new(1),
            sets: Mutex::new(HashMap::new()),
            caps: StageCaps {
                constant_buffers: cbs,
                samplers,
                srvs: 128,
                uavs,
            },
            uav_support,
        })
    }

    /// The actual D3D10.x hardware-option decision (bug №739).
    ///
    /// The flag is the device's own word about the compute-shader path raw
    /// and structured-buffer UAV stages ride on. The query succeeding says
    /// nothing about that path; only the flag does. Kept a pure function so
    /// both flag values are unit-testable without a device of either shape.
    pub(super) fn uav_support_from_options(
        hw: &D3D11_FEATURE_DATA_D3D10_X_HARDWARE_OPTIONS,
    ) -> bool {
        hw.ComputeShaders_Plus_RawAndStructuredBuffers_Via_Shader_4_x
            .as_bool()
    }
}
