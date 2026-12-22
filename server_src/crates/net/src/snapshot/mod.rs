//! Snapshot replication, split into cohesive submodules.
//!
//! The public surface is unchanged: every item is re-exported here, so
//! `snapshot::Foo` keeps working exactly as it did when this was one file.

mod apply;
mod buffer;
mod build;
mod delta;
mod hash;
mod interpolator;
mod layers;
mod types;
mod wire;

pub use buffer::*;
pub use delta::*;
pub use hash::*;
pub use interpolator::*;
pub use layers::*;
pub use types::*;
