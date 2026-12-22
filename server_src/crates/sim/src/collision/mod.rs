//! Standalone collision and raycast library API.
//!
//! # What this module is
//!
//! [`CollisionSystem`] is a self-contained broadphase + narrow phase +
//! contact solver over [`CollisionObject`]s: box, sphere and capsule shapes,
//! layer/mask filtering, [`CollisionSystem::step`] for overlapping pairs and
//! [`CollisionSystem::raycast`] for hitscan queries. It is part of `rfs_sim`'s
//! public API (re-exported at the crate root) and is consumed from outside the
//! crate by the tool harness.
//!
//! # What it is not
//!
//! Bug №1035, part 1: it is deliberately **not** the authoritative tick's
//! collision path, and it must not be mistaken for one. `TickSystem` keeps its
//! own swept tests in `tick.rs`, and the two models answer different questions:
//!
//! * shells are swept segments, not bodies overlapping at one instant: the tick
//!   tests `prev -> current` against obstacles and hull boxes and keeps the
//!   nearest hit with a deterministic tie-break. This module resolves the
//!   overlaps of a pose and casts rays; it has no notion of a shell's previous
//!   position;
//! * the tick's contacts carry game semantics - ricochet, penetration,
//!   compartment damage and the pending-damage boundary between ticks - while
//!   this module produces geometric contacts and an impulse response;
//! * hull-to-hull contacts in the tick are a loss of way priced by mass plus a
//!   ram damage event, and hull-to-obstacle contacts are a pushout against the
//!   map's own broadphase; neither is a bounce with restitution.
//!
//! Wiring this system into the tick would therefore either replace those
//! semantics (a gameplay change) or run a second resolver over the same hulls
//! (double contacts). Both are product decisions, so the module is declared a
//! library API until one collision model is chosen; if it is ever wired in, it
//! should replace the hand-rolled narrow phase, not sit beside it.

mod broadphase;
mod contact_solver;
mod geometry;
mod narrow_phase;
mod raycast;
mod system;
mod types;

pub use system::CollisionSystem;
pub use types::{
    CollisionConfig, CollisionObject, CollisionResult, CollisionShape, CollisionShapeType,
    ContactPoint, RaycastHit,
};

#[cfg(test)]
mod box_contact_tests;
#[cfg(test)]
mod broadphase_tests;
#[cfg(test)]
mod capsule_and_broadphase_coverage_tests;
#[cfg(test)]
mod raycast_contract_tests;
#[cfg(test)]
mod shape_type_tests;
