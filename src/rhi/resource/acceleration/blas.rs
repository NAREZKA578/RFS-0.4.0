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
    ///
    /// Bug №123: the ranges are checked against the buffers' declared sizes -
    /// the last vertex the build reads is `max_vertex`, so the vertex buffer
    /// must hold `vertex_offset + vertex_stride * (max_vertex + 1)` bytes, the
    /// index buffer at least one index at `index_offset`, and a transform
    /// buffer the 3x4 `VkTransformMatrixKHR` (48 bytes).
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
        let vertex_end = self
            .vertex_stride
            .checked_mul(self.max_vertex as u64 + 1)
            .and_then(|bytes| self.vertex_offset.checked_add(bytes))
            .ok_or_else(|| {
                RhiError::ValidationError("triangle geometry vertex range overflows u64".into())
            })?;
        if vertex_end > self.vertex_data.desc().size {
            return Err(RhiError::ValidationError(format!(
                "triangle geometry vertex range {}..{} exceeds vertex_data size {}",
                self.vertex_offset,
                vertex_end,
                self.vertex_data.desc().size
            )));
        }
        let index_size = match self.index_type {
            IndexType::U16 => 2,
            IndexType::U32 => 4,
        };
        let index_end = self.index_offset.checked_add(index_size).ok_or_else(|| {
            RhiError::ValidationError("triangle geometry index range overflows u64".into())
        })?;
        if index_end > self.index_data.desc().size {
            return Err(RhiError::ValidationError(format!(
                "triangle geometry index range {}..{} exceeds index_data size {}",
                self.index_offset,
                index_end,
                self.index_data.desc().size
            )));
        }
        if let Some(transform) = &self.transform_data {
            if !transform.desc().is_valid() {
                return Err(RhiError::ValidationError(
                    "triangle geometry transform_data has invalid buffer desc".into(),
                ));
            }
            // VkTransformMatrixKHR is 3 rows of 4 floats.
            const TRANSFORM_BYTES: u64 = 3 * 4 * 4;
            if transform.desc().size < TRANSFORM_BYTES {
                return Err(RhiError::ValidationError(format!(
                    "triangle geometry transform_data is {} bytes, a transform matrix needs {}",
                    transform.desc().size,
                    TRANSFORM_BYTES
                )));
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
    ///
    /// Bug №123: the whole range the build reads, `offset + stride * count`,
    /// must fit the buffer it reads from.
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
        let end = self
            .stride
            .checked_mul(self.count as u64)
            .and_then(|bytes| self.offset.checked_add(bytes))
            .ok_or_else(|| RhiError::ValidationError("AABB geometry range overflows u64".into()))?;
        if end > self.data.desc().size {
            return Err(RhiError::ValidationError(format!(
                "AABB geometry range {}..{} exceeds data size {}",
                self.offset,
                end,
                self.data.desc().size
            )));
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
    /// `VkAccelerationStructureInstanceKHR` is a fixed 64-byte record.
    pub const INSTANCE_BYTES: u64 = 64;

    /// Bug №229: cheap structural validation.
    ///
    /// Bug №123: the range `offset + 64 * count` must fit the instance buffer.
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
        let end = Self::INSTANCE_BYTES
            .checked_mul(self.count as u64)
            .and_then(|bytes| self.offset.checked_add(bytes))
            .ok_or_else(|| {
                RhiError::ValidationError("instance geometry range overflows u64".into())
            })?;
        if end > self.data.desc().size {
            return Err(RhiError::ValidationError(format!(
                "instance geometry range {}..{} exceeds data size {}",
                self.offset,
                end,
                self.data.desc().size
            )));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::resource::buffer::BufferDesc;
    use crate::types::{BufferUsage, MemoryPropertyFlags, SharingMode};

    fn buffer(size: u64) -> Buffer {
        Buffer::new(BufferDesc {
            size,
            usage: BufferUsage::STORAGE,
            memory_flags: MemoryPropertyFlags::DEVICE_LOCAL,
            sharing_mode: SharingMode::Exclusive,
            queue_family_indices: Vec::new(),
        })
    }

    /// Bug №123: the AABB range the build reads is offset + stride*count.
    #[test]
    fn aabb_range_must_fit_its_buffer() {
        AabbGeometry {
            data: buffer(96),
            offset: 0,
            stride: 24,
            count: 4,
        }
        .validate()
        .expect("4 AABBs of 24 bytes fit exactly");

        let err = AabbGeometry {
            data: buffer(96),
            offset: 8,
            stride: 24,
            count: 4,
        }
        .validate()
        .expect_err("offset + 4*24 exceeds 96");
        assert!(format!("{err}").contains("exceeds data size"), "{err}");
    }

    /// Bug №123: instances are fixed 64-byte records.
    #[test]
    fn instance_range_must_fit_its_buffer() {
        InstanceGeometry {
            data: buffer(192),
            offset: 64,
            count: 2,
        }
        .validate()
        .expect("2 instances after a 64-byte prefix fit 192 bytes");

        let err = InstanceGeometry {
            data: buffer(128),
            offset: 64,
            count: 2,
        }
        .validate()
        .expect_err("64 + 2*64 exceeds 128");
        assert!(format!("{err}").contains("exceeds data size"), "{err}");
    }

    /// Bug №123: the vertex buffer must hold up to `max_vertex`, the index
    /// buffer at least one index at the offset, and a transform a full matrix.
    #[test]
    fn triangle_ranges_must_fit_their_buffers() {
        let mut geometry = TriangleGeometry {
            vertex_format: Format::R32G32B32_SFLOAT,
            vertex_data: buffer(64),
            vertex_offset: 0,
            vertex_stride: 12,
            vertex_count: 3,
            max_vertex: 2,
            index_type: IndexType::U16,
            index_data: buffer(6),
            index_offset: 4,
            transform_data: None,
        };
        geometry
            .validate()
            .expect("3 vertices of 12 bytes and one u16 index at 4 fit");

        geometry.max_vertex = 5; // needs 6 vertices * 12 = 72 bytes
        let err = geometry
            .validate()
            .expect_err("vertex range must be bounded by max_vertex");
        assert!(format!("{err}").contains("vertex range"), "{err}");

        geometry.max_vertex = 2;
        geometry.index_offset = 5; // 5 + 2 > 6
        let err = geometry
            .validate()
            .expect_err("index range must fit the index buffer");
        assert!(format!("{err}").contains("index range"), "{err}");

        geometry.index_offset = 4;
        geometry.transform_data = Some(buffer(47));
        let err = geometry
            .validate()
            .expect_err("a transform matrix is 48 bytes");
        assert!(format!("{err}").contains("transform"), "{err}");
        geometry.transform_data = Some(buffer(48));
        geometry
            .validate()
            .expect("a 48-byte transform buffer is a whole VkTransformMatrixKHR");
    }
}
