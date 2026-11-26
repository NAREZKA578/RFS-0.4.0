//! Command Pool
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use super::buffer::{CommandBuffer, CommandBufferDesc, CommandBufferFlags, CommandBufferLevel};
use bitflags::bitflags;

// Command pool flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct CommandPoolFlags: u32 {
        const NONE = 0;
        /// BUG #248 residual: logical hint only. The current Vulkan backend owns a
        /// device-lifetime `vk::CommandPool`; this flag is preserved in the logical
        /// descriptor but not enforced as `VK_COMMAND_POOL_CREATE_TRANSIENT_BIT`.
        const TRANSIENT = 1 << 0;
        /// BUG #248 residual: native Vulkan pool allocation/reset semantics are
        /// owned by the backend, not by this logical RHI pool. The logical RHI
        /// model enforces this flag for individual `CommandBuffer::reset()` to keep
        /// pool/buffer semantics internally consistent; it does not create or reset
        /// a native `vk::CommandPool`.
        const RESET_COMMAND_BUFFER = 1 << 1;
    }
}

/// Command pool description
#[derive(Debug, Clone, Default)]
pub struct CommandPoolDesc {
    pub queue_family_index: u32,
    pub flags: CommandPoolFlags,
}

/// Logical command pool.
///
/// BUG #248 residual: this is a CPU-side descriptor/allocator for logical
/// [`CommandBuffer`]s. It does not own or expose a native backend command pool.
/// The Vulkan backend currently owns a device-lifetime `vk::CommandPool` and
/// fixed per-frame command buffers; recorded logical commands are replayed into
/// those backend-owned buffers at submit time. Pool flags are preserved in the
/// descriptor; native Vulkan pool semantics are not enforced by this type, but
/// the logical RHI enforces `RESET_COMMAND_BUFFER` for individual buffer resets.
#[derive(Debug, Clone, Default)]
pub struct CommandPool {
    desc: CommandPoolDesc,
    queue_family_index: u32,
}

impl CommandPool {
    pub fn new(desc: CommandPoolDesc) -> Self {
        Self {
            desc: desc.clone(),
            queue_family_index: desc.queue_family_index,
        }
    }

    pub fn desc(&self) -> &CommandPoolDesc {
        &self.desc
    }
    pub fn queue_family_index(&self) -> u32 {
        self.queue_family_index
    }

    /// Allocates a primary command buffer from this pool.
    pub fn allocate(&self) -> CommandBuffer {
        self.allocate_level(CommandBufferLevel::Primary)
    }

    /// Allocates a command buffer of the given level.
    pub fn allocate_level(&self, level: CommandBufferLevel) -> CommandBuffer {
        CommandBuffer::new(
            self.clone(),
            CommandBufferDesc {
                level,
                queue_family_index: Some(self.queue_family_index),
                flags: CommandBufferFlags::default(),
            },
        )
    }
}
