//! Query Results
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

/// Query result
#[derive(Debug, Clone, PartialEq)]
pub enum QueryResult {
    Occlusion(bool),
    Timestamp(u64),
    PipelineStatistics(PipelineStatistics),
    CompactionSize(u64),
}

impl QueryResult {
    /// Whether this result is of the kind `ty` queries produce.
    ///
    /// A pool stores untyped results, so without this a timestamp could be
    /// written into an occlusion query and read back as a boolean.
    pub fn matches_type(&self, ty: super::pool::QueryType) -> bool {
        use super::pool::QueryType;
        matches!(
            (ty, self),
            (
                QueryType::Occlusion | QueryType::BinaryOcclusion,
                QueryResult::Occlusion(_)
            ) | (QueryType::Timestamp, QueryResult::Timestamp(_))
                | (
                    QueryType::PipelineStatistics,
                    QueryResult::PipelineStatistics(_)
                )
                | (
                    QueryType::AccelerationStructureCompactionSize,
                    QueryResult::CompactionSize(_)
                )
        )
    }
}

/// Pipeline statistics
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PipelineStatistics {
    pub input_assembly_vertices: u64,
    pub input_assembly_primitives: u64,
    pub vertex_shader_invocations: u64,
    pub fragment_shader_invocations: u64,
    pub compute_shader_invocations: u64,
}
