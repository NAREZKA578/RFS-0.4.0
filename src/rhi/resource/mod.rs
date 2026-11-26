//! Resource Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

pub mod acceleration;
pub mod buffer;
pub mod sampler;
pub mod texture;

pub use acceleration::*;
pub use buffer::*;
pub use sampler::*;
pub use texture::*;

/// Raw image resource. Texture is the concrete GPU image container in this
/// RHI, so `Image` is provided as an alias for the render layer.
pub type Image = Texture;

/// Opaque native handle attached to a resource by the active backend. The
/// fields are interpreted as `vk` handles when the Vulkan backend is active.
///
/// `slot`/`generation` are backend-private lifecycle metadata. Generation 0 means
/// legacy/raw handle with no slot-registry validation (compatibility path for
/// adopted or not-yet-migrated resources). Non-zero generations are validated by
/// the Vulkan backend slot registry on release to catch stale/double release.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct GpuResource {
    /// Native object handle (buffer / image / image view / sampler).
    pub handle: u64,
    /// Backing device memory handle (0 when the resource owns no memory).
    pub memory: u64,
    /// Offset within `memory` for suballocated resources (0 for dedicated).
    pub memory_offset: u64,
    /// Size of the memory allocation/suballocation backing this resource.
    pub alloc_size: u64,
    /// Memory type index (for suballocator release). 0 when not applicable.
    pub memory_type_index: u32,
    /// Mapped host pointer (0 when the memory is not mapped).
    pub mapped: usize,
    /// Backend-private slot id. 0 = no slot registry entry.
    pub slot: u32,
    /// Backend-private generation. 0 = legacy/untracked raw handle.
    pub generation: u32,
}
