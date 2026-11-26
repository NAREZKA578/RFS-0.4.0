//! Acceleration Structure Query Operations
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Bug №123 residual: query types are CPU-side descriptors only; no backend query pool,
//! compaction, serialization, or current-size execution is wired.

/// Acceleration structure query type.
///
/// Bug №123 residual: descriptive only; backends do not execute these queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AccelerationStructureQueryType {
    CompactionSize,
    SerializationSize,
    CurrentSize,
}
