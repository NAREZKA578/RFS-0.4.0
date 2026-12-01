//! Bottom-Level Acceleration Structure (BLAS)
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::resource::buffer::Buffer;
use crate::types::*;

/// BLAS description
#[derive(Debug, Clone)]
pub struct BlasDesc {
    pub geometries: Vec<AccelerationStructureGeometry>,
    pub flags: AccelerationStructureFlags,
}

impl BlasDesc {
    /// Bug №229: cheap structural validation for CPU-side BLAS creation paths.
    ///
    /// This validates descriptor shape only. It does **not** prove GPU buffer
    /// handles, ranges, or device addresses are valid for backend AS build.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if self.geometries.is_empty() {
            return Err(RhiError::ValidationError(
                "BLAS desc must contain at least one geometry".into(),
            ));
        }
        for (i, geom) in self.geometries.iter().enumerate() {
            geom.validate()
                .map_err(|e| RhiError::ValidationError(format!("BLAS geometry[{i}]: {e}")))?;
        }
        Ok(())
    }
}

use bitflags::bitflags;

// Acceleration structure flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct AccelerationStructureFlags: u32 {
        const ALLOW_UPDATE = 1 << 0;
        const ALLOW_COMPACTION = 1 << 1;
        const PREFER_FAST_TRACE = 1 << 2;
        const PREFER_FAST_BUILD = 1 << 3;
    }
}

/// Geometry type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GeometryType {
    Triangles,
    AABBs,
    Instances,
}

// Geometry flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct GeometryFlags: u32 {
        const OPAQUE = 1 << 0;
        const NO_DUPLICATE_ANY_HIT_INVOCATION = 1 << 1;
    }
}

/// Acceleration structure geometry
#[derive(Debug, Clone)]
pub struct AccelerationStructureGeometry {
    pub geometry_type: GeometryType,
    pub geometry: GeometryData,
    pub flags: GeometryFlags,
}

impl AccelerationStructureGeometry {
    /// Bug №229: cheap structural validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;
        match (&self.geometry_type, &self.geometry) {
            (GeometryType::Triangles, GeometryData::Triangles(t)) => t.validate(),
            (GeometryType::AABBs, GeometryData::AABBs(a)) => a.validate(),
            (GeometryType::Instances, GeometryData::Instances(i)) => i.validate(),
            _ => Err(RhiError::ValidationError(
                "geometry_type does not match geometry data variant".into(),
            )),
        }
    }
}

/// Geometry data
#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)] // geometry payloads are the API's shapes
pub enum GeometryData {
    Triangles(TriangleGeometry),
    AABBs(AabbGeometry),
    Instances(InstanceGeometry),
}

/// Triangle geometry
#[derive(Debug, Clone)]
pub struct TriangleGeometry {
    pub vertex_format: Format,
    pub vertex_data: Buffer,
    pub vertex_offset: u64,
    pub vertex_stride: u64,
    pub vertex_count: u32,
    pub max_vertex: u32,
    pub index_type: IndexType,
    pub index_data: Buffer,
    pub index_offset: u64,
    pub transform_data: Option<Buffer>,
}

impl TriangleGeometry {
    /// Bug №229: cheap structural validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;
        if self.vertex_count == 0 {
            return Err(RhiError::ValidationError(
                "triangle geometry vertex_count must be > 0".into(),
            ));
        }
        if self.vertex_stride == 0 {
            return Err(RhiError::ValidationError(
                "triangle geometry vertex_stride must be > 0".into(),
            ));
        }
        if self.max_vertex < self.vertex_count.saturating_sub(1) {
            return Err(RhiError::ValidationError(format!(
                "triangle geometry max_vertex {} must be >= vertex_count-1 {}",
                self.max_vertex,
                self.vertex_count.saturating_sub(1)
            )));
        }
        if !self.vertex_data.desc().is_valid() {
            return Err(RhiError::ValidationError(
                "triangle geometry vertex_data has invalid buffer desc".into(),
            ));
        }
        if !self.index_data.desc().is_valid() {
            return Err(RhiError::ValidationError(
                "triangle geometry index_data has invalid buffer desc".into(),
            ));
        }
        if let Some(transform) = &self.transform_data {
            if !transform.desc().is_valid() {
                return Err(RhiError::ValidationError(
                    "triangle geometry transform_data has invalid buffer desc".into(),
                ));
            }
        }
        Ok(())
    }
}

/// AABB geometry
#[derive(Debug, Clone)]
pub struct AabbGeometry {
    pub data: Buffer,
    pub offset: u64,
    pub stride: u64,
    pub count: u32,
}

impl AabbGeometry {
    /// Bug №229: cheap structural validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;
        if self.count == 0 {
            return Err(RhiError::ValidationError(
                "AABB geometry count must be > 0".into(),
            ));
        }
        if self.stride == 0 {
            return Err(RhiError::ValidationError(
                "AABB geometry stride must be > 0".into(),
            ));
        }
        if !self.data.desc().is_valid() {
            return Err(RhiError::ValidationError(
                "AABB geometry data has invalid buffer desc".into(),
            ));
        }
        Ok(())
    }
}

/// Instance geometry
#[derive(Debug, Clone)]
pub struct InstanceGeometry {
    pub data: Buffer,
    pub offset: u64,
    pub count: u32,
}

impl InstanceGeometry {
    /// Bug №229: cheap structural validation.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;
        if self.count == 0 {
            return Err(RhiError::ValidationError(
                "instance geometry count must be > 0".into(),
            ));
        }
        if !self.data.desc().is_valid() {
            return Err(RhiError::ValidationError(
                "instance geometry data has invalid buffer desc".into(),
            ));
        }
        Ok(())
    }
}

/// BLAS resource (architectural CPU-side description).
///
/// Bug №123: this type is **not** a GPU-backed acceleration structure handle.
/// Architectural residual (precise):
/// - No native backend acceleration-structure object is created, owned, or destroyed.
/// - No device address, build/compaction/copy/serialization/query API, or GPU size tracking.
/// - `BlasDesc` buffers/ranges are not validated against GPU memory/bindings here;
///   backends must validate them at build time.
/// - `validate()`/`try_new()` only check cheap CPU-side descriptor shape.
/// - Backends implementing ray tracing must build/own GPU BLAS handles and consume this desc.
#[derive(Debug, Clone)]
pub struct Blas {
    // Bug №788: kept for the device-side build; the acceleration-structure
    // track has not connected creation to a backend yet. Kept per the
    // dead-is-not-removed policy.
    #[allow(dead_code)]
    desc: BlasDesc,
}

impl Blas {
    pub fn new(desc: BlasDesc) -> Self {
        Self { desc }
    }

    /// Bug №229: validated constructor for CPU-side BLAS description creation.
    pub fn try_new(desc: BlasDesc) -> crate::error::RhiResult<Self> {
        desc.validate()?;
        Ok(Self::new(desc))
    }

    /// Returns the CPU-side BLAS description.
    pub fn desc(&self) -> &BlasDesc {
        &self.desc
    }
}
