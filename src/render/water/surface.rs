//! Water Surface
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::render::meshes::Mesh;
use crate::render::textures::Texture;
use glam::{Mat4, Vec2, Vec3};
use std::sync::Arc;

/// Water surface
pub struct WaterSurface {
    /// Mesh for rendering
    pub mesh: Option<Arc<Mesh>>,
    /// Normal map
    pub normal_map: Option<Arc<Texture>>,
    /// Foam texture
    pub foam_texture: Option<Arc<Texture>>,
    /// Reflection texture
    pub reflection_texture: Option<Arc<Texture>>,
    /// Refraction texture
    pub refraction_texture: Option<Arc<Texture>>,
    /// Tessellation factor
    pub tessellation_factor: f32,
    /// Mesh size (in world units)
    pub size: Vec3,
    /// Mesh resolution (number of vertices)
    pub resolution: Vec2,
}

impl WaterSurface {
    pub fn new() -> Self {
        Self {
            mesh: None,
            normal_map: None,
            foam_texture: None,
            reflection_texture: None,
            refraction_texture: None,
            tessellation_factor: 8.0,
            size: Vec3::new(1000.0, 1.0, 1000.0),
            resolution: Vec2::new(128.0, 128.0),
        }
    }

    /// Rebuild the surface mesh from current size/resolution/tessellation settings.
    ///
    /// #115: rebuild is explicit and deterministic; quality scales with tessellation and
    /// resolution on both axes, and degenerate inputs fall back to a finite plane.
    pub fn create_mesh(&mut self) {
        self.rebuild_mesh();
    }

    /// Rebuild the surface mesh from current settings.
    pub fn rebuild_mesh(&mut self) {
        let factor = if self.tessellation_factor.is_finite() {
            self.tessellation_factor.clamp(0.25, 16.0)
        } else {
            1.0
        };
        let base_x = if self.resolution.x.is_finite() {
            self.resolution.x.max(1.0)
        } else {
            1.0
        };
        let base_y = if self.resolution.y.is_finite() {
            self.resolution.y.max(1.0)
        } else {
            1.0
        };
        let segments_x = ((base_x * factor).round() as usize).clamp(1, 512);
        let segments_z = ((base_y * factor).round() as usize).clamp(1, 512);

        let width = if self.size.x.is_finite() {
            self.size.x
        } else {
            1.0
        };
        let depth = if self.size.z.is_finite() {
            self.size.z
        } else {
            1.0
        };

        if segments_x == 1 && segments_z == 1 {
            self.mesh = Some(Arc::new(Mesh::plane(
                "water_surface",
                width.max(1e-3),
                depth.max(1e-3),
            )));
            return;
        }

        let half_w = width / 2.0;
        let half_d = depth / 2.0;
        let verts_x = segments_x + 1;
        let verts_z = segments_z + 1;
        let mut vertices = Vec::with_capacity(verts_x * verts_z);
        let mut indices = Vec::with_capacity(segments_x * segments_z * 6);

        for z in 0..=segments_z {
            let tz = z as f32 / segments_z as f32;
            let pz = -half_d + tz * depth;
            for x in 0..=segments_x {
                let tx = x as f32 / segments_x as f32;
                let px = -half_w + tx * width;
                vertices.push(
                    crate::render::meshes::Vertex::new(Vec3::new(px, 0.0, pz))
                        .with_normal(Vec3::Y)
                        .with_tex_coord(Vec2::new(tx, tz)),
                );
            }
        }

        for z in 0..segments_z {
            for x in 0..segments_x {
                let i0 = (z * verts_x + x) as u32;
                let i1 = i0 + 1;
                let i2 = i0 + verts_x as u32;
                let i3 = i2 + 1;
                // +Y winding, matching Mesh::plane fix (#186): 0,2,1,0,3,2
                indices.push(i0);
                indices.push(i2);
                indices.push(i1);
                indices.push(i1);
                indices.push(i2);
                indices.push(i3);
            }
        }

        let mesh = crate::render::meshes::mesh::MeshBuilder::new("water_surface")
            .with_vertices(vertices)
            .with_indices(indices)
            .build();
        self.mesh = Some(Arc::new(mesh));
    }

    /// Rebuild mesh and upload GPU buffers when a device is available (#262).
    pub fn rebuild_mesh_uploaded(
        &mut self,
        device: &crate::rhi::Device,
    ) -> crate::rhi::RhiResult<()> {
        self.rebuild_mesh();
        if let Some(mesh) = self.mesh.as_mut() {
            let mesh_mut = Arc::make_mut(mesh);
            mesh_mut.create_buffers(device)?;
        }
        Ok(())
    }

    pub fn set_normal_map(&mut self, texture: Arc<Texture>) {
        self.normal_map = Some(texture);
    }

    pub fn set_foam_texture(&mut self, texture: Arc<Texture>) {
        self.foam_texture = Some(texture);
    }

    pub fn set_reflection_texture(&mut self, texture: Arc<Texture>) {
        self.reflection_texture = Some(texture);
    }

    pub fn set_refraction_texture(&mut self, texture: Arc<Texture>) {
        self.refraction_texture = Some(texture);
    }

    pub fn set_size(&mut self, size: Vec3) {
        self.size = size;
        self.create_mesh();
    }

    pub fn set_resolution(&mut self, resolution: Vec2) {
        self.resolution = resolution;
        self.create_mesh();
    }

    pub fn set_tessellation_factor(&mut self, factor: f32) {
        self.tessellation_factor = factor;
        self.create_mesh();
    }

    /// Get the model matrix for the water surface.
    /// The mesh is already built at world size (create_mesh uses size.x/z),
    /// so the matrix must be translation-only — scaling again would square
    /// the size (128 -> 16384).
    pub fn model_matrix(&self) -> Mat4 {
        Mat4::from_scale_rotation_translation(
            Vec3::ONE,
            glam::Quat::IDENTITY,
            Vec3::new(0.0, self.size.y / 2.0, 0.0),
        )
    }

    /// Render the water surface
    pub fn render(&self) {
        // This would render the water mesh with the appropriate shaders
        // and textures
    }
}

impl Default for WaterSurface {
    fn default() -> Self {
        Self::new()
    }
}
