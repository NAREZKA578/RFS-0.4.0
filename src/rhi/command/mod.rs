//! Command Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! # Current model (BUG #248 residual)
//!
//! The public RHI command types in this module are a logical CPU-side recording
//! model: [`CommandPool`] allocates logical [`CommandBuffer`]s, [`CommandEncoder`]
//! records [`Command`]s into them, and callers submit the recorded command slice
//! through `Device::submit_commands(&[Command])` / backend `submit_commands`.
//!
//! Native Vulkan command pools/buffers are backend-owned today (device-lifetime
//! pool + fixed per-frame command buffers in the Vulkan backend; see
//! `src/rhi/backend/vulkan/record.rs` and `device.rs`). There is no public 1:1
//! association between an RHI [`CommandPool`]/[`CommandBuffer`] and a native
//! backend command object, and RHI pool/buffer flags/reset/submit semantics are
//! not a full native lifetime model. A full redesign is intentionally out of
//! scope here; this module documents the current contract to avoid implying a
//! native handle association that does not exist.

pub mod buffer;
pub mod commands;
pub mod encoder;
pub mod pass;
pub mod pool;

pub use buffer::*;
pub use commands::*;
pub use encoder::*;
pub use pass::*;
pub use pool::*;
