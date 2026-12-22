//! Acceleration Structure Build Operations
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Bug №123: these are CPU-side descriptors only. There is no GPU acceleration
//! structure ownership, build, update/refit, compaction, copy, serialization, or
//! query execution wired through backends. `Command::BuildAccelerationStructure`
//! carries a CPU-side `AccelerationStructureBuildInfo` payload, but backend
//! recorders still return `NotSupported`; no GPU build path is wired.

use super::blas::Blas;
use super::tlas::Tlas;
use crate::error::{RhiError, RhiResult};
use crate::resource::buffer::Buffer;
use crate::types::BufferUsage;

/// Build mode for a CPU-side acceleration structure build description.
///
/// Bug №123 residual: `Update` is descriptive only; no backend refit/update path exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildMode {
    Build,
    Update,
}

/// CPU-side acceleration structure build description.
///
/// Bug №123 residual: this does not create/own a GPU AS handle, does not validate
/// scratch/device-address compatibility, and is not consumed by any backend build path.
#[derive(Debug, Clone)]
pub struct AccelerationStructureBuildInfo {
    pub ty: AccelerationStructureType,
    pub mode: BuildMode,
    pub dst: AccelerationStructure,
    pub scratch: Buffer,
}

impl AccelerationStructureBuildInfo {
    /// Cheap CPU-side structural validation.
    ///
    /// Bug №123 residual: this only checks descriptor shape/local consistency. It does
    /// **not** validate GPU handles, device addresses, scratch size, build ranges, or
    /// backend acceleration-structure compatibility. It also does not prove that a
    /// backend refit/update path exists; `BuildMode::Update` is rejected here only when
    /// the destination descriptor is missing `ALLOW_UPDATE`.
    pub fn validate(&self) -> RhiResult<()> {
        let expected_ty = match &self.dst {
            AccelerationStructure::Blas(_) => AccelerationStructureType::Blas,
            AccelerationStructure::Tlas(_) => AccelerationStructureType::Tlas,
        };
        if self.ty != expected_ty {
            return Err(RhiError::ValidationError(format!(
                "acceleration structure build type {:?} does not match dst {:?}",
                self.ty, expected_ty
            )));
        }
        if !self.scratch.desc().is_valid() {
            return Err(RhiError::ValidationError(
                "acceleration structure build scratch buffer has invalid descriptor".into(),
            ));
        }
        // Vulkan builds scratch through a storage buffer binding; a buffer
        // without STORAGE usage cannot be one.
        if !self.scratch.desc().usage.contains(BufferUsage::STORAGE) {
            return Err(RhiError::ValidationError(
                "acceleration structure build scratch buffer must have STORAGE usage".into(),
            ));
        }
        let dst_flags = match &self.dst {
            AccelerationStructure::Blas(blas) => blas.desc().flags,
            AccelerationStructure::Tlas(tlas) => tlas.desc().flags,
        };
        if self.mode == BuildMode::Update
            && !dst_flags.contains(super::blas::AccelerationStructureFlags::ALLOW_UPDATE)
        {
            return Err(RhiError::ValidationError(
                "acceleration structure update build requires dst ALLOW_UPDATE flag".into(),
            ));
        }
        match &self.dst {
            AccelerationStructure::Blas(blas) => blas.desc().validate()?,
            AccelerationStructure::Tlas(tlas) => tlas.desc().validate(tlas.instances())?,
        }
        Ok(())
    }
}

/// Acceleration structure type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccelerationStructureType {
    Blas,
    Tlas,
}

/// CPU-side acceleration structure descriptor wrapper.
///
/// Bug №123 residual: this is not a GPU AS handle and has no backend lifecycle.
#[derive(Debug, Clone)]
pub enum AccelerationStructure {
    Blas(Blas),
    Tlas(Tlas),
}

/// CPU-side acceleration structure size query result placeholder.
///
/// Bug №123 residual: no backend reports real build/scratch/compaction/serialization sizes.
#[derive(Debug, Clone, Default)]
pub struct AccelerationStructureSizes {
    pub result_data_size: u64,
    pub scratch_data_size: u64,
    pub build_scratch_data_size: u64,
    pub update_scratch_data_size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::acceleration::blas::{
        AabbGeometry, AccelerationStructureFlags, AccelerationStructureGeometry, Blas, BlasDesc,
        GeometryData, GeometryFlags, GeometryType,
    };
    use crate::resource::buffer::{Buffer, BufferDesc};
    use crate::types::{BufferUsage, MemoryPropertyFlags, SharingMode};

    fn test_buffer() -> Buffer {
        Buffer::new(BufferDesc {
            size: 256,
            usage: BufferUsage::STORAGE,
            memory_flags: MemoryPropertyFlags::DEVICE_LOCAL,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
    }

    fn test_blas(flags: AccelerationStructureFlags) -> Blas {
        Blas::new(BlasDesc {
            geometries: vec![AccelerationStructureGeometry {
                geometry_type: GeometryType::AABBs,
                geometry: GeometryData::AABBs(AabbGeometry {
                    data: test_buffer(),
                    offset: 0,
                    stride: 24,
                    count: 1,
                }),
                flags: GeometryFlags::OPAQUE,
            }],
            flags,
        })
    }

    #[test]
    fn build_info_update_requires_allow_update_flag() {
        let scratch = test_buffer();
        let blas = test_blas(AccelerationStructureFlags::PREFER_FAST_TRACE);
        let info = AccelerationStructureBuildInfo {
            ty: AccelerationStructureType::Blas,
            mode: BuildMode::Update,
            dst: AccelerationStructure::Blas(blas),
            scratch,
        };
        let err = info
            .validate()
            .expect_err("update without ALLOW_UPDATE must fail");
        assert!(
            format!("{err}").contains("ALLOW_UPDATE"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn build_info_update_accepts_allow_update_flag() {
        let scratch = test_buffer();
        let blas = test_blas(
            AccelerationStructureFlags::ALLOW_UPDATE
                | AccelerationStructureFlags::PREFER_FAST_TRACE,
        );
        let info = AccelerationStructureBuildInfo {
            ty: AccelerationStructureType::Blas,
            mode: BuildMode::Update,
            dst: AccelerationStructure::Blas(blas),
            scratch,
        };
        info.validate()
            .expect("update with ALLOW_UPDATE should pass CPU-side structural validation");
    }

    /// Bug №123: scratch is bound as a storage buffer during the build.
    #[test]
    fn build_info_requires_storage_scratch() {
        let scratch = Buffer::new(BufferDesc {
            size: 256,
            usage: BufferUsage::TRANSFER_SRC,
            memory_flags: MemoryPropertyFlags::DEVICE_LOCAL,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        });
        let info = AccelerationStructureBuildInfo {
            ty: AccelerationStructureType::Blas,
            mode: BuildMode::Build,
            dst: AccelerationStructure::Blas(test_blas(
                AccelerationStructureFlags::PREFER_FAST_TRACE,
            )),
            scratch,
        };
        let err = info
            .validate()
            .expect_err("a scratch buffer without STORAGE usage must be rejected");
        assert!(format!("{err}").contains("STORAGE"), "{err}");
    }

    #[test]
    fn build_info_build_does_not_require_allow_update_flag() {
        let scratch = test_buffer();
        let blas = test_blas(AccelerationStructureFlags::PREFER_FAST_TRACE);
        let info = AccelerationStructureBuildInfo {
            ty: AccelerationStructureType::Blas,
            mode: BuildMode::Build,
            dst: AccelerationStructure::Blas(blas),
            scratch,
        };
        info.validate()
            .expect("build mode should not require ALLOW_UPDATE");
    }
}
