//! Stage II: the f64 authority for world positions.
//!
//! The type moved to `rfs_core::world_position` (stage 1 of the A12
//! migration, so the whole workspace has one definition); this module keeps
//! the old `rfs_sim::world_position::WorldPosition` path working.

pub use rfs_core::world_position::WorldPosition;
