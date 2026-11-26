//! Acceleration Structure Types
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Bug №123 residual: TLAS/BLAS here are CPU-side descriptors only. Missing GPU
//! acceleration-structure ownership, build/update-refit, compaction, copy/
//! serialization, size/query execution, and backend lifecycle wiring. Do not treat
//! these types as proof of RT completion.

pub mod blas;
pub mod build;
pub mod query;
pub mod tlas;

pub use blas::*;
pub use build::*;
pub use query::*;
pub use tlas::*;
