//! Memory Heap
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Bug №124: this module previously defined an indexed allocator-oriented
//! `MemoryHeap { index, size, flags }` duplicate of
//! [`crate::core::device::MemoryHeap`] ({size, flags}). The `index` field had no
//! in-workspace users and the two shapes created E0659/semantic ambiguity risk.
//! `MemoryHeap` is now unified as a re-export of the canonical core type.
//! Compatibility helpers `from_core`/`to_core` are provided as module functions;
//! `to_indexed` remains on [`crate::core::device::MemoryHeap`].

/// Canonical physical-device memory heap metadata.
///
/// Unified with [`crate::core::device::MemoryHeap`] (Bug №124).
pub use crate::core::device::MemoryHeap;

/// Create an indexed heap view from the canonical core heap type.
///
/// The `index` parameter is accepted for source compatibility; the canonical heap
/// type does not carry an index because [`crate::core::device::MemoryProperties`]
/// stores heaps in an ordered `Vec`.
pub fn from_core(_index: u32, heap: crate::core::device::MemoryHeap) -> MemoryHeap {
    heap
}

/// Convert to the canonical core physical-device heap type.
///
/// Identity conversion kept for source compatibility.
pub fn to_core(heap: MemoryHeap) -> crate::core::device::MemoryHeap {
    heap
}
