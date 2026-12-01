//! SwapChain Module
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

#![allow(clippy::module_inception)] // `swapchain::swapchain` is the public path

pub mod surface;
pub mod swapchain;

pub use surface::*;
pub use swapchain::*;
