//! Top-Level Acceleration Structure (TLAS)
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use std::sync::Arc;

use super::blas::{AccelerationStructureFlags, Blas};

/// TLAS description
#[derive(Debug, Clone)]
pub struct TlasDesc {
    pub instance_count: u32,
    pub flags: AccelerationStructureFlags,
    pub dynamic: bool,
}

impl TlasDesc {
    /// Bug №229: cheap structural validation for CPU-side TLAS creation paths.
    pub fn validate(&self, instances: &[TlasInstance]) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;
        if self.instance_count as usize != instances.len() {
            return Err(RhiError::ValidationError(format!(
                "TLAS desc instance_count {} does not match instances.len() {}",
                self.instance_count,
                instances.len()
            )));
        }
        for (i, instance) in instances.iter().enumerate() {
            instance
                .validate()
                .map_err(|e| RhiError::ValidationError(format!("TLAS instance[{i}]: {e}")))?;
        }
        Ok(())
    }
}

/// TLAS instance
///
/// Bug №123: `acceleration_structure` is stored as `Arc<Blas>` rather than an
/// owned `Blas` to avoid deep-cloning GPU geometry descriptions per instance
/// and to reflect that instances reference a BLAS rather than embedding it.
#[derive(Debug, Clone)]
pub struct TlasInstance {
    pub transform: [f32; 12],
    pub instance_custom_index: u32,
    pub mask: u32,
    pub instance_shader_binding_table_record_offset: u32,
    pub flags: InstanceFlags,
    pub acceleration_structure: Arc<Blas>,
}

impl TlasInstance {
    /// Bug №229: cheap structural validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        if self.transform.iter().any(|v| !v.is_finite()) {
            return Err(crate::error::RhiError::ValidationError(
                "TLAS instance transform must contain finite values".into(),
            ));
        }
        Ok(())
    }
}

use bitflags::bitflags;

// Instance flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct InstanceFlags: u32 {
        const OPAQUE = 1 << 0;
        const NO_OPAQUE = 1 << 1;
        const TRIANGLE_FACING_CULL_DISABLE = 1 << 2;
        const TRIANGLE_FLIP_FACING = 1 << 3;
    }
}

/// TLAS resource (architectural CPU-side description).
///
/// Bug №123: this type is **not** a GPU-backed acceleration structure handle.
/// Architectural residual (precise):
/// - No native backend acceleration-structure object is created, owned, or destroyed.
/// - No device address, build/update/compaction/copy/serialization/query API, or GPU size tracking.
/// - Instance `Arc<Blas>` references are CPU-side descriptions only; they do not prove
///   GPU BLAS handles exist or are compatible with a backend build.
/// - `validate()`/`try_new()` only check cheap CPU-side descriptor shape (including
///   `instance_count == instances.len()` and finite transforms).
/// - Backends implementing ray tracing must build/own GPU TLAS/BLAS handles and validate
///   buffer/device-address/range compatibility at build time.
#[derive(Debug, Clone)]
pub struct Tlas {
    // Bug №788: kept for the device-side build; the acceleration-structure
    // track has not connected creation to a backend yet. Kept per the
    // dead-is-not-removed policy.
    #[allow(dead_code)]
    desc: TlasDesc,
    #[allow(dead_code)]
    instances: Vec<TlasInstance>,
}

impl Tlas {
    pub fn new(desc: TlasDesc, instances: Vec<TlasInstance>) -> Self {
        Self { desc, instances }
    }

    /// Bug №229: validated constructor for CPU-side TLAS description creation.
    pub fn try_new(desc: TlasDesc, instances: Vec<TlasInstance>) -> crate::error::RhiResult<Self> {
        desc.validate(&instances)?;
        Ok(Self::new(desc, instances))
    }

    /// Returns the CPU-side TLAS description.
    pub fn desc(&self) -> &TlasDesc {
        &self.desc
    }

    /// Returns the CPU-side TLAS instances.
    pub fn instances(&self) -> &[TlasInstance] {
        &self.instances
    }
}
