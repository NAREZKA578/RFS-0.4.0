//! Base Material
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::render::textures::Texture;
use crate::rhi::{Buffer, DescriptorSet, DescriptorSetLayout, Device, Pipeline, ShaderModule};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Material type
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MaterialType {
    /// Standard PBR material
    #[default]
    Pbr,
    /// Water material
    Water,
    /// Unlit material (no lighting)
    Unlit,
    /// Custom shader material
    Custom,
}

/// Blend mode for transparent materials
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum BlendMode {
    /// Opaque (no blending)
    #[default]
    Opaque,
    /// Standard alpha blending
    Alpha,
    /// Additive blending
    Additive,
    /// Multiplicative blending
    Multiplicative,
    /// Screen blending
    Screen,
}

/// Cull mode
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum CullMode {
    /// No culling
    None,
    /// Cull front faces
    Front,
    /// Cull back faces
    #[default]
    Back,
}

/// Material parameters that can be updated at runtime
#[derive(Debug, Clone, Default)]
pub struct MaterialParameters {
    /// Custom float parameters
    pub floats: HashMap<String, f32>,
    /// Custom vector parameters
    pub vectors: HashMap<String, [f32; 4]>,
    /// Custom color parameters
    pub colors: HashMap<String, [f32; 4]>,
    /// Custom texture parameters
    pub textures: HashMap<String, Arc<Texture>>,
}

/// Base material struct
#[derive(Debug, Clone)]
pub struct Material {
    /// Material name
    pub name: String,
    /// Material type
    pub material_type: MaterialType,
    /// Vertex shader module
    pub vertex_shader: Option<Arc<ShaderModule>>,
    /// Fragment shader module
    pub fragment_shader: Option<Arc<ShaderModule>>,
    /// Pipeline
    pub pipeline: Option<Pipeline>,
    /// Descriptor set layout
    pub descriptor_set_layout: Option<Arc<DescriptorSetLayout>>,
    /// Descriptor set
    pub descriptor_set: Option<DescriptorSet>,
    /// Uniform buffer
    pub uniform_buffer: Option<Buffer>,
    /// Parameters
    pub parameters: MaterialParameters,
    /// Blend mode
    pub blend_mode: BlendMode,
    /// Cull mode
    pub cull_mode: CullMode,
    /// Depth test enabled
    pub depth_test: bool,
    /// Depth write enabled
    pub depth_write: bool,
    /// Two-sided rendering
    pub two_sided: bool,
    /// Wireframe mode
    pub wireframe: bool,
}

impl Material {
    /// Create a new material
    pub fn new(name: &str, material_type: MaterialType) -> Self {
        Self {
            name: name.to_string(),
            material_type,
            vertex_shader: None,
            fragment_shader: None,
            pipeline: None,
            descriptor_set_layout: None,
            descriptor_set: None,
            uniform_buffer: None,
            parameters: MaterialParameters::default(),
            blend_mode: BlendMode::default(),
            cull_mode: CullMode::default(),
            depth_test: true,
            depth_write: true,
            two_sided: false,
            wireframe: false,
        }
    }

    /// Set the vertex shader
    pub fn set_vertex_shader(&mut self, shader: Arc<ShaderModule>) {
        self.vertex_shader = Some(shader);
    }

    /// Set the fragment shader
    pub fn set_fragment_shader(&mut self, shader: Arc<ShaderModule>) {
        self.fragment_shader = Some(shader);
    }

    /// Create pipeline for this material.
    ///
    /// Takes the render pass and descriptor set layouts. Bug №314: the device
    /// method used to accept only a description and hand back
    /// `Ok(GraphicsPipeline::new(desc))` without ever calling the backend, so
    /// this pipeline had no native handle, could not draw, and reported success.
    /// A material pipeline is only valid against a compatible pass in any case,
    /// so naming the pass here is not a workaround — it is the real dependency.
    pub fn create_pipeline(
        &mut self,
        device: &Device,
        render_pass: &crate::rhi::command::pass::render::RenderPass,
        set_layouts: &[&crate::rhi::descriptor::DescriptorSetLayout],
    ) {
        // A graphics pipeline is vertex + fragment. Building it from the
        // vertex stage alone was not a pipeline the driver would ever accept:
        // the create call failed and the material silently stayed unpaintable.
        let (Some(vertex), Some(fragment)) = (&self.vertex_shader, &self.fragment_shader) else {
            crate::error!(
                "material",
                "{}: a pipeline needs both a vertex and a fragment shader",
                self.name
            );
            return;
        };
        // Bug №231: the opaque blend state must carry exactly as many
        // no-blend attachments as the pass has colour attachments, or the
        // blend info's attachmentCount is 0 while the pass draws into
        // colour targets (invalid on the Vulkan side).
        let colour_attachment_count = render_pass
            .desc()
            .attachments
            .iter()
            .filter(|a| !a.format.is_depth() && !a.format.is_stencil())
            .count();

        let pipeline_desc = crate::rhi::PipelineDesc {
            shader_stages: vec![
                crate::rhi::PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::VERTEX,
                    module: (**vertex).clone(),
                    entry_point: crate::render::shaders::VERTEX_ENTRY.to_string(),
                },
                crate::rhi::PipelineShaderStage {
                    stage: crate::rhi::ShaderStage::FRAGMENT,
                    module: (**fragment).clone(),
                    entry_point: crate::render::shaders::FRAGMENT_ENTRY.to_string(),
                },
            ],
            // The mesh layout, not an empty one: a vertex shader that reads
            // location 0 against a pipeline declaring no attributes is a
            // pipeline the driver refuses to create.
            vertex_input_state: Some(crate::render::meshes::Vertex::input_state()),
            rasterizer_state: Some(crate::rhi::RasterizerDesc {
                polygon_mode: if self.wireframe {
                    crate::rhi::PolygonMode::Line
                } else {
                    crate::rhi::PolygonMode::Fill
                },
                // A two-sided material draws both faces by definition; the
                // declared cull mode only applies to one-sided ones. The
                // flag used to be stored and never read.
                cull_mode: if self.two_sided {
                    crate::rhi::CullMode::None
                } else {
                    match self.cull_mode {
                        CullMode::None => crate::rhi::CullMode::None,
                        CullMode::Front => crate::rhi::CullMode::Front,
                        CullMode::Back => crate::rhi::CullMode::Back,
                    }
                },
                front_face: crate::rhi::FrontFace::CounterClockwise,
                depth_clamp_enable: false,
                ..Default::default()
            }),
            depth_stencil_state: Some(crate::rhi::DepthStencilDesc {
                depth_test_enable: self.depth_test,
                depth_write_enable: self.depth_write,
                depth_compare_op: crate::rhi::CompareOp::Less,
                ..Default::default()
            }),
            color_blend_state: Some(match self.blend_mode {
                BlendMode::Opaque => crate::rhi::BlendDesc::disabled(colour_attachment_count),
                BlendMode::Alpha => crate::rhi::BlendDesc::alpha(),
                BlendMode::Additive => crate::rhi::BlendDesc::additive(),
                BlendMode::Multiplicative => crate::rhi::BlendDesc::multiplicative(),
                BlendMode::Screen => crate::rhi::BlendDesc::screen(),
            }),
            ..Default::default()
        };

        // No `.unwrap()`: a failed pipeline must leave `self.pipeline` as
        // `None`, which is visibly "no pipeline", rather than panic somewhere
        // unrelated.
        match device.create_graphics_pipeline(&pipeline_desc, render_pass, set_layouts) {
            Ok(pipeline) => self.pipeline = Some(pipeline),
            Err(e) => crate::error!("material", "material pipeline could not be created: {}", e),
        }
    }

    /// Set a float parameter
    pub fn set_float(&mut self, name: &str, value: f32) {
        self.parameters.floats.insert(name.to_string(), value);
    }

    /// Set a vector parameter
    pub fn set_vector(&mut self, name: &str, value: [f32; 4]) {
        self.parameters.vectors.insert(name.to_string(), value);
    }

    /// Set a color parameter
    pub fn set_color(&mut self, name: &str, value: [f32; 4]) {
        self.parameters.colors.insert(name.to_string(), value);
    }

    /// Set a texture parameter
    pub fn set_texture(&mut self, name: &str, texture: Arc<Texture>) {
        self.parameters.textures.insert(name.to_string(), texture);
    }

    /// Access material parameters (for inspection/debug/tools).
    pub fn parameters(&self) -> &MaterialParameters {
        &self.parameters
    }

    /// Get a texture parameter
    pub fn get_texture(&self, name: &str) -> Option<Arc<Texture>> {
        self.parameters.textures.get(name).cloned()
    }

    /// Clean up resources
    pub fn cleanup(&mut self) {
        self.pipeline = None;
        self.descriptor_set = None;
        self.uniform_buffer = None;
    }
}

impl Default for Material {
    fn default() -> Self {
        Self::new("default", MaterialType::Pbr)
    }
}

/// Material builder for easier material creation
pub struct MaterialBuilder {
    material: Material,
}

impl MaterialBuilder {
    pub fn new(name: &str, material_type: MaterialType) -> Self {
        Self {
            material: Material::new(name, material_type),
        }
    }

    pub fn vertex_shader(mut self, shader: Arc<ShaderModule>) -> Self {
        self.material.set_vertex_shader(shader);
        self
    }

    pub fn fragment_shader(mut self, shader: Arc<ShaderModule>) -> Self {
        self.material.set_fragment_shader(shader);
        self
    }

    pub fn blend_mode(mut self, blend_mode: BlendMode) -> Self {
        self.material.blend_mode = blend_mode;
        self
    }

    pub fn cull_mode(mut self, cull_mode: CullMode) -> Self {
        self.material.cull_mode = cull_mode;
        self
    }

    pub fn depth_test(mut self, depth_test: bool) -> Self {
        self.material.depth_test = depth_test;
        self
    }

    pub fn depth_write(mut self, depth_write: bool) -> Self {
        self.material.depth_write = depth_write;
        self
    }

    pub fn two_sided(mut self, two_sided: bool) -> Self {
        self.material.two_sided = two_sided;
        self
    }

    pub fn wireframe(mut self, wireframe: bool) -> Self {
        self.material.wireframe = wireframe;
        self
    }

    pub fn float(mut self, name: &str, value: f32) -> Self {
        self.material.set_float(name, value);
        self
    }

    pub fn vector(mut self, name: &str, value: [f32; 4]) -> Self {
        self.material.set_vector(name, value);
        self
    }

    pub fn color(mut self, name: &str, value: [f32; 4]) -> Self {
        self.material.set_color(name, value);
        self
    }

    pub fn texture(mut self, name: &str, texture: Arc<Texture>) -> Self {
        self.material.set_texture(name, texture);
        self
    }

    pub fn build(self) -> Material {
        self.material
    }
}
