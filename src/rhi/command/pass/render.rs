//! Render Pass
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::resource::{GpuResource, TextureLayout, TextureView};
use crate::types::*;
use bitflags::bitflags;

/// Load operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum LoadOp {
    #[default]
    Load,
    Clear,
    DontCare,
}

/// Store operation
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StoreOp {
    #[default]
    Store,
    DontCare,
}

/// Attachment description
#[derive(Debug, Clone, Default)]
pub struct AttachmentDescription {
    pub format: Format,
    pub samples: SampleCount,
    pub load_op: LoadOp,
    pub store_op: StoreOp,
    pub stencil_load_op: LoadOp,
    pub stencil_store_op: StoreOp,
    pub initial_layout: TextureLayout,
    pub final_layout: TextureLayout,
}

/// Attachment reference
#[derive(Debug, Clone, Default)]
pub struct AttachmentReference {
    pub attachment: u32,
    pub layout: TextureLayout,
}

/// Pipeline bind point
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PipelineBindPoint {
    #[default]
    Graphics,
    Compute,
}

// Subpass flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct SubpassFlags: u32 {
        const NONE = 0;
    }
}

/// Subpass description
#[derive(Debug, Clone, Default)]
pub struct SubpassDescription {
    pub flags: SubpassFlags,
    pub pipeline_bind_point: PipelineBindPoint,
    pub input_attachments: Vec<AttachmentReference>,
    pub color_attachments: Vec<AttachmentReference>,
    pub resolve_attachments: Vec<AttachmentReference>,
    pub depth_stencil_attachment: Option<AttachmentReference>,
    pub preserve_attachments: Vec<u32>,
}

// Dependency flags
bitflags! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct DependencyFlags: u32 {
        const BY_REGION = 1 << 0;
        const DEVICE_GROUP = 1 << 1;
        const VIEW_LOCAL = 1 << 2;
    }
}

/// Subpass dependency
#[derive(Debug, Clone, Default)]
pub struct SubpassDependency {
    pub src_subpass: u32,
    pub dst_subpass: u32,
    pub src_stage_mask: PipelineStage,
    pub dst_stage_mask: PipelineStage,
    pub src_access_mask: AccessFlags,
    pub dst_access_mask: AccessFlags,
    pub dependency_flags: DependencyFlags,
}

impl SubpassDependency {
    /// Vulkan `VK_SUBPASS_EXTERNAL`: marks a dependency on commands outside the
    /// render pass (before `src_subpass` or after `dst_subpass`).
    ///
    /// Bug №125: the type previously had no named constant for this sentinel;
    /// callers had to know the raw `!0u32` value.
    pub const EXTERNAL: u32 = u32::MAX;

    /// Returns true when `src_subpass` is `VK_SUBPASS_EXTERNAL`.
    pub fn is_src_external(&self) -> bool {
        self.src_subpass == Self::EXTERNAL
    }

    /// Returns true when `dst_subpass` is `VK_SUBPASS_EXTERNAL`.
    pub fn is_dst_external(&self) -> bool {
        self.dst_subpass == Self::EXTERNAL
    }

    /// Returns true when the dependency is a self-dependency (same subpass,
    /// neither external).
    pub fn is_self_dependency(&self) -> bool {
        !self.is_src_external() && !self.is_dst_external() && self.src_subpass == self.dst_subpass
    }

    /// Cheap structural validation for subpass dependency fields (Bug №125).
    ///
    /// Checks Vulkan structural rules that do not require render-pass context:
    /// - `src_subpass` and `dst_subpass` must not both be `EXTERNAL`.
    /// - If neither is `EXTERNAL`, `src_subpass` must be <= `dst_subpass`.
    ///
    /// Does not validate subpass indices against render-pass subpass count or
    /// stage/access compatibility; that requires render-pass context.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if self.is_src_external() && self.is_dst_external() {
            return Err(RhiError::ValidationError(
                "subpass dependency src_subpass and dst_subpass must not both be EXTERNAL".into(),
            ));
        }
        if !self.is_src_external() && !self.is_dst_external() && self.src_subpass > self.dst_subpass
        {
            return Err(RhiError::ValidationError(format!(
                "subpass dependency src_subpass ({}) must be <= dst_subpass ({}) unless one is EXTERNAL",
                self.src_subpass, self.dst_subpass
            )));
        }
        Ok(())
    }
}

/// Render pass description
#[derive(Debug, Clone, Default)]
pub struct RenderPassDesc {
    pub attachments: Vec<AttachmentDescription>,
    pub subpasses: Vec<SubpassDescription>,
    pub dependencies: Vec<SubpassDependency>,
}

/// Render pass
#[derive(Debug, Clone, Default)]
pub struct RenderPass {
    desc: RenderPassDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl RenderPass {
    pub fn new(desc: RenderPassDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Attaches a native handle produced by the active backend.
    pub(crate) fn set_backend(&mut self, backend: GpuResource) {
        self.backend = Some(backend);
    }

    /// Returns `true` when the render pass has a native backend handle.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    pub fn desc(&self) -> &RenderPassDesc {
        &self.desc
    }
}

/// Framebuffer description
#[derive(Debug, Clone, Default)]
pub struct FramebufferDesc {
    pub render_pass: RenderPass,
    pub attachments: Vec<FramebufferAttachment>,
    pub width: u32,
    pub height: u32,
    pub layers: u32,
}

/// Framebuffer attachment
#[derive(Debug, Clone)]
pub struct FramebufferAttachment {
    pub texture_view: TextureView,
    pub layer: u32,
    pub mip_level: u32,
}

/// Framebuffer
#[derive(Debug, Clone, Default)]
pub struct Framebuffer {
    desc: FramebufferDesc,
    pub(crate) backend: Option<GpuResource>,
}

impl Framebuffer {
    pub fn new(desc: FramebufferDesc) -> Self {
        Self {
            desc,
            backend: None,
        }
    }

    /// Attaches a native handle produced by the active backend.
    pub(crate) fn set_backend(&mut self, backend: GpuResource) {
        self.backend = Some(backend);
    }

    /// Returns `true` when the framebuffer has a native backend handle.
    pub fn has_gpu_backing(&self) -> bool {
        self.backend.is_some()
    }

    pub(crate) fn backend(&self) -> Option<GpuResource> {
        self.backend
    }

    pub(crate) fn backend_mut(&mut self) -> Option<&mut GpuResource> {
        self.backend.as_mut()
    }

    pub fn desc(&self) -> &FramebufferDesc {
        &self.desc
    }
}

/// Render pass begin info
#[derive(Debug, Clone, Default)]
pub struct RenderPassBeginInfo {
    pub render_pass: RenderPass,
    pub framebuffer: Framebuffer,
    pub render_area: Rect2D,
    pub clear_values: Vec<ClearValue>,
}

#[cfg(test)]
mod bug_125_subpass_dependency {
    use super::*;

    #[test]
    fn external_constant_matches_vulkan_sentinel() {
        assert_eq!(SubpassDependency::EXTERNAL, u32::MAX);
    }

    #[test]
    fn external_helpers_detect_external_subpasses() {
        let dep = SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: 0,
            ..Default::default()
        };
        assert!(dep.is_src_external());
        assert!(!dep.is_dst_external());
        assert!(!dep.is_self_dependency());

        let dep = SubpassDependency {
            src_subpass: 0,
            dst_subpass: SubpassDependency::EXTERNAL,
            ..Default::default()
        };
        assert!(!dep.is_src_external());
        assert!(dep.is_dst_external());
        assert!(!dep.is_self_dependency());
    }

    #[test]
    fn self_dependency_is_detected() {
        let dep = SubpassDependency {
            src_subpass: 1,
            dst_subpass: 1,
            ..Default::default()
        };
        assert!(dep.is_self_dependency());
        dep.validate().expect("self-dependency should be valid");
    }

    #[test]
    fn validate_rejects_both_external() {
        let dep = SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: SubpassDependency::EXTERNAL,
            ..Default::default()
        };
        let err = dep
            .validate()
            .expect_err("both-external dependency is invalid");
        let msg = format!("{err}");
        assert!(msg.contains("both be EXTERNAL"), "unexpected error: {msg}");
    }

    #[test]
    fn validate_rejects_src_greater_than_dst_when_not_external() {
        let dep = SubpassDependency {
            src_subpass: 2,
            dst_subpass: 1,
            ..Default::default()
        };
        let err = dep
            .validate()
            .expect_err("src_subpass > dst_subpass must be rejected");
        let msg = format!("{err}");
        assert!(msg.contains("src_subpass"), "unexpected error: {msg}");
    }

    #[test]
    fn validate_accepts_valid_dependencies() {
        SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: 0,
            ..Default::default()
        }
        .validate()
        .expect("external->subpass should be valid");

        SubpassDependency {
            src_subpass: 0,
            dst_subpass: SubpassDependency::EXTERNAL,
            ..Default::default()
        }
        .validate()
        .expect("subpass->external should be valid");

        SubpassDependency {
            src_subpass: 0,
            dst_subpass: 1,
            ..Default::default()
        }
        .validate()
        .expect("ordered subpass dependency should be valid");
    }
}
