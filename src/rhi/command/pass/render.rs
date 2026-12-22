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

/// A subpass reference in a dependency: a concrete subpass or the render
/// pass's outside (`VK_SUBPASS_EXTERNAL`).
///
/// Bug №125: `src_subpass`/`dst_subpass` are raw `u32` on the wire (the
/// backend reads them directly), but the *meaning* is this two-case sum, and
/// callers should not have to know that `u32::MAX` is the external sentinel.
/// [`SubpassDependency::src`] / [`SubpassDependency::dst`] expose it typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SubpassRef {
    External,
    Subpass(u32),
}

impl SubpassRef {
    /// Reads the raw Vulkan representation (`VK_SUBPASS_EXTERNAL` is `!0u32`).
    pub const fn from_raw(raw: u32) -> Self {
        if raw == SubpassDependency::EXTERNAL {
            Self::External
        } else {
            Self::Subpass(raw)
        }
    }

    /// The raw Vulkan representation.
    pub const fn raw(self) -> u32 {
        match self {
            Self::External => SubpassDependency::EXTERNAL,
            Self::Subpass(subpass) => subpass,
        }
    }

    pub const fn is_external(self) -> bool {
        matches!(self, Self::External)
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

    /// The source subpass as a typed reference.
    pub fn src(&self) -> SubpassRef {
        SubpassRef::from_raw(self.src_subpass)
    }

    /// The destination subpass as a typed reference.
    pub fn dst(&self) -> SubpassRef {
        SubpassRef::from_raw(self.dst_subpass)
    }

    /// Sets the source subpass from a typed reference.
    pub fn with_src(mut self, src: SubpassRef) -> Self {
        self.src_subpass = src.raw();
        self
    }

    /// Sets the destination subpass from a typed reference.
    pub fn with_dst(mut self, dst: SubpassRef) -> Self {
        self.dst_subpass = dst.raw();
        self
    }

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
    /// - The stage/access pairs must be compatible, and `TOP_OF_PIPE` /
    ///   `BOTTOM_OF_PIPE` cannot carry an access mask
    ///   (`VUID-VkSubpassDependency-srcStageMask-00860`, `-dstStageMask-00861`,
    ///   `-srcAccessMask-02815`, `-dstAccessMask-02816`).
    ///
    /// Use [`Self::validate_against`] to also check the subpass indices against
    /// the render pass's subpass count.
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
        if self.src_stage_mask.contains(PipelineStage::TOP_OF_PIPE)
            && !self.src_access_mask.is_empty()
        {
            return Err(RhiError::ValidationError(
                "subpass dependency src_access_mask must be empty when src_stage_mask is TOP_OF_PIPE"
                    .into(),
            ));
        }
        if self.dst_stage_mask.contains(PipelineStage::BOTTOM_OF_PIPE)
            && !self.dst_access_mask.is_empty()
        {
            return Err(RhiError::ValidationError(
                "subpass dependency dst_access_mask must be empty when dst_stage_mask is BOTTOM_OF_PIPE"
                    .into(),
            ));
        }
        if !self.src_access_mask.is_supported_by(self.src_stage_mask) {
            return Err(RhiError::ValidationError(format!(
                "subpass dependency src_access_mask {:?} is not supported by src_stage_mask {:?}",
                self.src_access_mask, self.src_stage_mask
            )));
        }
        if !self.dst_access_mask.is_supported_by(self.dst_stage_mask) {
            return Err(RhiError::ValidationError(format!(
                "subpass dependency dst_access_mask {:?} is not supported by dst_stage_mask {:?}",
                self.dst_access_mask, self.dst_stage_mask
            )));
        }
        Ok(())
    }

    /// [`Self::validate`] plus the render-pass context it cannot see: both
    /// subpass references must exist in a pass with `subpass_count` subpasses.
    pub fn validate_against(&self, subpass_count: u32) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        self.validate()?;
        for (role, reference) in [("src", self.src()), ("dst", self.dst())] {
            if let SubpassRef::Subpass(index) = reference {
                if index >= subpass_count {
                    return Err(RhiError::ValidationError(format!(
                        "subpass dependency {role}_subpass {index} is out of range for {subpass_count} subpasses"
                    )));
                }
            }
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

impl RenderPassDesc {
    /// Cheap structural validation shared by every backend (Bug №125).
    ///
    /// Checks what a render pass can be wrong about without a device:
    /// - at least one subpass (Vulkan requires `subpassCount > 0`);
    /// - every attachment reference (input/color/resolve/depth-stencil) and
    ///   preserved attachment names an existing attachment;
    /// - every dependency is valid against the subpass count
    ///   ([`SubpassDependency::validate_against`]).
    ///
    /// It does not check formats against the device, sample-count agreement or
    /// layout compatibility; those need device facts or a backend.
    pub fn validate(&self) -> crate::error::RhiResult<()> {
        use crate::error::RhiError;

        if self.subpasses.is_empty() {
            return Err(RhiError::ValidationError(
                "render pass must have at least one subpass".into(),
            ));
        }
        for (index, subpass) in self.subpasses.iter().enumerate() {
            let check = |reference: &AttachmentReference, role: &str| {
                if reference.attachment as usize >= self.attachments.len() {
                    return Err(RhiError::ValidationError(format!(
                        "render pass subpass[{index}] {role} attachment {} is out of range for {} attachments",
                        reference.attachment,
                        self.attachments.len()
                    )));
                }
                Ok(())
            };
            for reference in &subpass.input_attachments {
                check(reference, "input")?;
            }
            for reference in &subpass.color_attachments {
                check(reference, "color")?;
            }
            for reference in &subpass.resolve_attachments {
                check(reference, "resolve")?;
            }
            if let Some(reference) = &subpass.depth_stencil_attachment {
                check(reference, "depth-stencil")?;
            }
            for preserved in &subpass.preserve_attachments {
                if *preserved as usize >= self.attachments.len() {
                    return Err(RhiError::ValidationError(format!(
                        "render pass subpass[{index}] preserves attachment {preserved}, but there are {} attachments",
                        self.attachments.len()
                    )));
                }
            }
        }
        for dependency in &self.dependencies {
            dependency.validate_against(self.subpasses.len() as u32)?;
        }
        Ok(())
    }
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

    /// Bug №125: the u32 wire fields now have a typed reading, so callers do
    /// not have to know that `!0` means "outside the render pass".
    #[test]
    fn subpass_ref_round_trips_the_raw_sentinel() {
        assert_eq!(
            SubpassRef::from_raw(SubpassDependency::EXTERNAL),
            SubpassRef::External
        );
        assert_eq!(SubpassRef::from_raw(0), SubpassRef::Subpass(0));
        assert_eq!(SubpassRef::External.raw(), u32::MAX);
        assert_eq!(SubpassRef::Subpass(3).raw(), 3);
        assert!(SubpassRef::External.is_external());
        assert!(!SubpassRef::Subpass(0).is_external());

        let dep = SubpassDependency::default()
            .with_src(SubpassRef::External)
            .with_dst(SubpassRef::Subpass(1));
        assert_eq!(dep.src_subpass, SubpassDependency::EXTERNAL);
        assert_eq!(dep.dst_subpass, 1);
        assert_eq!(dep.src(), SubpassRef::External);
        assert_eq!(dep.dst(), SubpassRef::Subpass(1));
    }

    /// Bug №125: validate() had no render-pass context, so a dependency on
    /// subpass 7 of a one-subpass pass passed. validate_against has the count.
    #[test]
    fn validate_against_checks_subpass_indices() {
        let dep = SubpassDependency {
            src_subpass: 0,
            dst_subpass: 2,
            ..Default::default()
        };
        // Without context the ordering rule is all that can be checked.
        dep.validate().expect("0 <= 2 is structurally fine");
        let err = dep
            .validate_against(2)
            .expect_err("subpass 2 does not exist in a 2-subpass pass");
        assert!(format!("{err}").contains("out of range"), "{err}");
        dep.validate_against(3)
            .expect("subpass 2 exists in a 3-subpass pass");

        SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: 1,
            ..Default::default()
        }
        .validate_against(2)
        .expect("EXTERNAL is always in range");
    }

    /// Bug №125: stage/access compatibility was unchecked - e.g. a colour
    /// write named at the vertex stage is a Vulkan validation error.
    #[test]
    fn validate_rejects_incompatible_stage_access_pairs() {
        let dep = SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: 0,
            src_stage_mask: PipelineStage::VERTEX_SHADER,
            src_access_mask: AccessFlags::COLOR_ATTACHMENT_WRITE,
            ..Default::default()
        };
        let err = dep
            .validate()
            .expect_err("colour write at the vertex stage must be rejected");
        assert!(format!("{err}").contains("not supported by"), "{err}");

        let dep = SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: 0,
            dst_stage_mask: PipelineStage::BOTTOM_OF_PIPE,
            dst_access_mask: AccessFlags::SHADER_READ,
            ..Default::default()
        };
        let err = dep
            .validate()
            .expect_err("BOTTOM_OF_PIPE cannot carry an access mask");
        assert!(format!("{err}").contains("BOTTOM_OF_PIPE"), "{err}");

        let dep = SubpassDependency {
            src_subpass: SubpassDependency::EXTERNAL,
            dst_subpass: 0,
            src_stage_mask: PipelineStage::TOP_OF_PIPE,
            src_access_mask: AccessFlags::SHADER_READ,
            ..Default::default()
        };
        let err = dep
            .validate()
            .expect_err("TOP_OF_PIPE cannot carry an access mask");
        assert!(format!("{err}").contains("TOP_OF_PIPE"), "{err}");
    }

    fn attachment() -> AttachmentDescription {
        AttachmentDescription {
            format: Format::RGBA8_UNORM,
            ..Default::default()
        }
    }

    fn valid_render_pass_desc() -> RenderPassDesc {
        RenderPassDesc {
            attachments: vec![attachment()],
            subpasses: vec![SubpassDescription {
                color_attachments: vec![AttachmentReference {
                    attachment: 0,
                    layout: TextureLayout::ColorAttachmentOptimal,
                }],
                ..Default::default()
            }],
            dependencies: vec![SubpassDependency {
                src_subpass: SubpassDependency::EXTERNAL,
                dst_subpass: 0,
                src_stage_mask: PipelineStage::COLOR_ATTACHMENT_OUTPUT,
                dst_stage_mask: PipelineStage::FRAGMENT_SHADER,
                src_access_mask: AccessFlags::COLOR_ATTACHMENT_WRITE,
                dst_access_mask: AccessFlags::SHADER_READ,
                ..Default::default()
            }],
        }
    }

    /// Bug №125: the render pass as a whole had no validation - a pass with no
    /// subpasses, or a subpass pointing at a missing attachment, reached the
    /// backend and failed there (or crashed it).
    #[test]
    fn render_pass_desc_validate_accepts_a_well_formed_pass() {
        valid_render_pass_desc()
            .validate()
            .expect("a one-attachment, one-subpass pass is valid");
    }

    #[test]
    fn render_pass_desc_validate_rejects_missing_pieces() {
        let mut no_subpasses = valid_render_pass_desc();
        no_subpasses.subpasses.clear();
        let err = no_subpasses
            .validate()
            .expect_err("a render pass needs a subpass");
        assert!(format!("{err}").contains("at least one subpass"), "{err}");

        let mut missing_attachment = valid_render_pass_desc();
        missing_attachment.subpasses[0].color_attachments[0].attachment = 3;
        let err = missing_attachment
            .validate()
            .expect_err("attachment 3 does not exist");
        assert!(format!("{err}").contains("out of range"), "{err}");

        let mut bad_dependency = valid_render_pass_desc();
        bad_dependency.dependencies[0].dst_subpass = 4;
        let err = bad_dependency
            .validate()
            .expect_err("dependency on subpass 4 of a 1-subpass pass");
        assert!(format!("{err}").contains("out of range"), "{err}");
    }
}
