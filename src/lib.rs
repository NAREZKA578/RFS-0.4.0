//! # RFS Client Library
//!
//! **CLIENT-SIDE, WITH ONE SERVER LINK**
//!
//! This library contains the client-side systems for the RFS naval combat
//! game. It includes:
//! - RHI (Rendering Hardware Interface) - Low-level graphics API abstraction
//! - Render Module - High-level rendering system built on RHI
//! - Net Module - The bridge that connects the game loop to the dedicated
//!   server (`crate::net`); the only place in this crate that speaks the
//!   server protocol. Everything else stays client-side.
//!
//! ## Supported Graphics APIs (the honest list, bug №796)
//! - Vulkan 1.3 — the only backend that renders; Windows-only.
//! - Direct3D 12 / Direct3D 11 — skeletons returning NotSupported.
//!
//! ## Architecture
//! The render graph declares many passes; the live frame draws the sky and
//! the water surface first, then the lit opaque scene through the forward+
//! pass (clustered lights, cascaded shadows), then the transparent pass and
//! the post chain. `RFS_GEOMETRY_PATH=1` restores the older frame where the
//! geometry pass owned the whole picture. The other passes listed in
//! `src/render/mod.rs` are declared scaffolding the live configuration does
//! not execute yet.

// The render scaffolding predates the CI lint gate. These style lints are
// recorded here (not silenced case-by-case) so `clippy -D warnings` catches
// correctness lints without failing on the renderer's existing shape:
// `render::camera::camera`-style paths, builder structs initialised field by
// field, long pass-constructor argument lists, and `let ... else` guards that
// predate the `?` rewrite. QA-06 owns the cleanup of each entry.
#![allow(clippy::module_inception)]
#![allow(clippy::field_reassign_with_default)]
#![allow(clippy::type_complexity)]
#![allow(clippy::new_without_default)]
#![allow(clippy::too_many_arguments)]
#![allow(clippy::question_mark)]
#![allow(clippy::vec_init_then_push)]
#![allow(clippy::redundant_locals)]

// Re-export RHI module
pub mod rhi;

// Re-export Render module
pub mod render;

// The server link: a bridge between the game loop and `rfs_net`'s client.
// The render thread never awaits; the net thread owns the reactor.
pub mod net;

// The sound engine: buses with per-group volume, spatialisation and a
// bounded voice pool. It renders through an `AudioOutput`; on Windows the
// real WASAPI endpoint is opened (with its own device thread and a bounded
// ring), and the null device is the honest fallback when no device opens.
pub mod audio;

// The server's world as the render loop sees it: the snapshot -> scene
// mapping that makes connecting actually change what is on the screen.
pub mod net_world;

// Re-export common types from render for convenience
pub use render::{
    Camera, CameraController, Entity, Light, LightProbe, Material, MaterialLibrary, Mesh,
    MeshLibrary, OrthographicCamera, ParticleEmitter, ParticleSystem, PerspectiveCamera,
    PostProcessConfig, RenderContext, RenderGraph, RenderStats, Renderer, RendererConfig, Scene,
    ShadowConfig, Transform, WaterConfig, WaterRenderer, HUD, MAX_LOD_LEVELS,
};

// Re-export RHI types for convenience
pub use rhi::{
    Backend, Buffer, BufferDesc, CommandBuffer, CommandEncoder, Device, DeviceCaps, DeviceDesc,
    Features, Format, GraphicsApi, GraphicsPipeline, GraphicsPipelineDesc, PhysicalDeviceType,
    PipelineLayout, RhiError, RhiResult, Sampler, SamplerDesc, ShaderModule, ShaderModuleDesc,
    ShaderStage, ShaderTargetEnv, Surface, SurfaceDesc, SwapChain, SwapChainDesc, Texture,
    TextureDesc, TextureUsage,
};

/// Client version
pub const CLIENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Game name
pub const GAME_NAME: &str = "RFS Naval Combat";
