//! # Render Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! High-level rendering system built on top of RHI (Rendering Hardware
//! Interface). One backend renders today — Vulkan, Windows-only; the
//! D3D11/D3D12 RHI backends are skeletons (bug №796).
//!
//! ## Architecture
//!
//! The render graph declares the passes below; the live frame is drawn by
//! the geometry pass (sky only), the water pass (the sea, with the mirror's
//! reflection), the forward+ pass (the lit opaque scene), the transparent
//! pass, the particle pass with its composite, the bloom slice and the UI, in
//! that order:
//! - Geometry Pass (live: the sky; `RFS_GEOMETRY_PATH=1` gives it the whole
//!   picture again)
//! - Water + Mirror (live: reflection rendered, water composed)
//! - Forward+ (live: clustered lights and shadow maps over the frame)
//! - Shadow / Cluster (live producers)
//! - Particles + particles composite (live in the application's main loop)
//! - Bloom (live slice) and UI (live)
//! - Transparent (wired; it has no transparent objects to draw yet)
//! - The standalone post-process chain — the manager's effects are real,
//!   but the chain is not in the live frame
//!
//! ## Features
//!
//! Declared surface; what executes today is marked (bug №796):
//! - Dynamic Water with Waves and Reflections (live)
//! - PBR Materials
//! - GPU-Driven Particle System
//! - Shadow Mapping: one manual orthographic cascade is live; the
//!   `CascadedShadowMap` / `cascade_matrices` path is a scaffold, not wired
//! - Screen Space Effects (SSAO, SSR)
//! - LOD System
//! - Frustum culling at item-build time; the visible set is fixed for the
//!   pass's lifetime, so moving the camera does not re-cull it. Occlusion
//!   culling is a placeholder that never culls
//! - Instanced Rendering
//!
//! ## Settings
//!
//! The toggles below are the declared settings surface; not every one
//! drives a live pass today:
//! - Shadow Quality (Low/Medium/High/Ultra)
//! - Anti-Aliasing (None/FXAA/TAA)
//! - Post-Processing Effects
//! - LOD Distance
//! - Particle Count

pub mod camera;
pub mod core;
pub mod diagnostics;
pub mod game_loop;
pub mod graph;
pub mod graph_setup;
pub mod lighting;
pub mod materials;
pub mod meshes;
pub mod particles;
pub mod passes;
pub mod postprocess;
pub mod scene;
pub mod shaders;
pub mod textures;
pub mod ui;
pub mod water;

// Re-export commonly used types
pub use camera::{Camera, CameraController, OrthographicCamera, PerspectiveCamera};
pub use core::{RenderContext, RenderStats, Renderer, RendererConfig};
pub use graph::RenderGraph;
pub use lighting::{DirectionalLight, Light, LightProbe, PointLight, ShadowConfig, SpotLight};
pub use materials::{Material, MaterialLibrary, PbrMaterial};
pub use meshes::{Mesh, MeshLibrary};
pub use particles::{EmitterShape, ParticleEmitter, ParticleEmitterConfig, ParticleSystem};
pub use passes::GeometryPass;
pub use postprocess::{
    BloomConfig, BloomEffect, DepthOfFieldEffect, DofConfig, FXAAEffect, HDREffect, HdrConfig,
    MotionBlurConfig, MotionBlurEffect, PostProcessConfig, PostProcessManager, ToneMapping,
};
pub use scene::{Entity, Renderable, Scene, Transform};
pub use textures::{SamplerDesc, Texture, TextureLibrary};
pub use ui::{HUDAlignment, Menu, MenuItem, MenuItemType, MenuType, HUD};
pub use water::{ReflectionQuality, WaterConfig, WaterRenderer, WaveMethod, WaveSystem};

/// Maximum number of ships visible on screen
pub const MAX_VISIBLE_SHIPS: usize = 30;

/// Maximum number of players in a match
pub const MAX_PLAYERS: usize = 200;

/// Maximum LOD levels
pub const MAX_LOD_LEVELS: usize = 4;
