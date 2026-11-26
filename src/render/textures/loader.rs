//! Texture Loader
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Loads textures from various image file formats.

use super::texture::{Texture, TextureFormat, TextureUsage};
use std::path::Path;
use std::sync::Arc;

/// Texture loader
pub struct TextureLoader {
    /// Device reference
    pub(crate) device: Option<Arc<crate::rhi::Device>>,
}

impl TextureLoader {
    /// Create a new texture loader
    pub fn new() -> Self {
        Self { device: None }
    }

    /// Set the device
    pub fn set_device(&mut self, device: Arc<crate::rhi::Device>) {
        self.device = Some(device);
    }

    /// Load a texture from a file
    pub fn load(&self, path: &Path) -> Option<Texture> {
        let device = self.device.as_ref()?;
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();

        match ext.as_str() {
            "png" | "jpg" | "jpeg" | "bmp" | "tga" | "dds" | "ktx2" => {
                self.load_image(path, device)
            }
            _ => None,
        }
    }

    /// Load an image file
    fn load_image(&self, path: &Path, device: &Arc<crate::rhi::Device>) -> Option<Texture> {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unnamed")
            .to_string();

        let img = match image::open(path) {
            Ok(img) => img.to_rgba8(),
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "{name}: failed to load/decode image '{}': {e}",
                    path.display()
                );
                return None;
            }
        };
        let (width, height) = img.dimensions();
        if width == 0 || height == 0 {
            crate::error!(
                "texture_loader",
                "{name}: decoded image has zero dimensions"
            );
            return None;
        }

        let texture = match Texture::new_2d(
            &name,
            TextureFormat::RGBA8,
            width,
            height,
            TextureUsage::Diffuse,
            device,
        ) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "{name}: the device refused to create the texture: {e}"
                );
                return None;
            }
        };

        if !texture.upload_data(img.as_raw(), device) {
            crate::error!("texture_loader", "{name}: failed to upload texture data");
            return None;
        }

        Some(texture)
    }

    /// Load a cube map
    pub fn load_cube(
        &self,
        paths: [&Path; 6],
        device: &Arc<crate::rhi::Device>,
    ) -> Option<Texture> {
        if paths.iter().any(|p| !p.exists()) {
            return None;
        }

        // In actual implementation, this would load 6 images
        // and create a cube map texture

        // For now, create a placeholder cube map
        let texture = match Texture::new_cube(
            "cube_map",
            TextureFormat::RGBA8,
            256,
            1,
            TextureUsage::Diffuse,
            device,
        ) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "cube_map: the device refused to create the placeholder cube map: {e}"
                );
                return None;
            }
        };

        // Upload placeholder data
        let data = vec![255u8; 256 * 256 * 4 * 6];
        if !texture.upload_data(&data, device) {
            return None;
        }

        Some(texture)
    }

    /// Load a depth texture
    pub fn load_depth(
        &self,
        width: u32,
        height: u32,
        device: &Arc<crate::rhi::Device>,
    ) -> Option<Texture> {
        let texture = match Texture::new_depth("depth", width, height, device) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "depth: the device refused to create the depth texture: {e}"
                );
                return None;
            }
        };
        Some(texture)
    }

    /// Load a render target texture
    pub fn load_render_target(
        &self,
        width: u32,
        height: u32,
        format: TextureFormat,
        device: &Arc<crate::rhi::Device>,
    ) -> Option<Texture> {
        let texture =
            match Texture::new_render_target("render_target", width, height, format, device) {
                Ok(texture) => texture,
                Err(e) => {
                    crate::error!(
                        "texture_loader",
                        "render_target: the device refused to create the render target: {e}"
                    );
                    return None;
                }
            };
        Some(texture)
    }

    /// Create a solid color texture
    pub fn create_solid_color(
        &self,
        name: &str,
        color: [u8; 4],
        width: u32,
        height: u32,
        device: &Arc<crate::rhi::Device>,
    ) -> Option<Texture> {
        let texture = match Texture::new_2d(
            name,
            TextureFormat::RGBA8,
            width,
            height,
            TextureUsage::Diffuse,
            device,
        ) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "{name}: the device refused to create the solid color texture: {e}"
                );
                return None;
            }
        };

        let data: Vec<u8> = (0..width * height).flat_map(|_| color.to_vec()).collect();
        if !texture.upload_data(&data, device) {
            return None;
        }

        Some(texture)
    }

    /// Create a checkerboard texture
    pub fn create_checkerboard(
        &self,
        name: &str,
        size: u32,
        device: &Arc<crate::rhi::Device>,
    ) -> Option<Texture> {
        let texture = match Texture::new_2d(
            name,
            TextureFormat::RGBA8,
            size,
            size,
            TextureUsage::Diffuse,
            device,
        ) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "{name}: the device refused to create the checkerboard texture: {e}"
                );
                return None;
            }
        };

        let mut data = vec![0u8; (size * size * 4) as usize];
        for y in 0..size {
            for x in 0..size {
                let index = ((y * size + x) * 4) as usize;
                if (x + y) % 2 == 0 {
                    data[index..index + 4].copy_from_slice(&[255, 255, 255, 255]);
                } else {
                    data[index..index + 4].copy_from_slice(&[0, 0, 0, 255]);
                }
            }
        }

        if !texture.upload_data(&data, device) {
            return None;
        }

        Some(texture)
    }
}

impl Default for TextureLoader {
    fn default() -> Self {
        Self::new()
    }
}
