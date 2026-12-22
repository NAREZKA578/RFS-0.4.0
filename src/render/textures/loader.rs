//! Texture Loader
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! Loads textures from various image file formats.

use super::texture::{Texture, TextureFormat, TextureUsage};
use std::path::Path;
use std::sync::Arc;

/// Byte length of an RGBA8 image, or `None` when the product does not fit in
/// `usize`.
///
/// `width * height * 4` in `u32` panics with overflow checks on (the dev
/// profile enables them) and wraps in release, handing a short buffer to an
/// upload that believes it is full. Checked arithmetic in `usize` is the only
/// answer that neither panics nor lies.
fn rgba8_len(width: u32, height: u32) -> Option<usize> {
    (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)
}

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
            "png" | "jpg" | "jpeg" | "bmp" | "tga" => self.load_image(path, device),
            // The `image` crate is built with exactly the decoders above (see
            // the root manifest). Naming dds/ktx2 here used to promise formats
            // the build cannot decode: `image::open` failed at runtime and the
            // caller only saw "failed to load".
            "dds" | "ktx2" => {
                crate::error!(
                    "texture_loader",
                    "{}: {ext} is not compiled into this build; enable its `image` feature first",
                    path.display()
                );
                None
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

    /// Load a cube map from six images, one per face.
    ///
    /// `paths` is in face order (+X, -X, +Y, -Y, +Z, -Z) and every image must
    /// have the same size: a cube map is one square per face. The layers are
    /// uploaded face after face, which the backend's multi-layer upload now
    /// carries; the old body uploaded white placeholder data and called it a
    /// cube map.
    pub fn load_cube(
        &self,
        paths: [&Path; 6],
        device: &Arc<crate::rhi::Device>,
    ) -> Option<Texture> {
        let mut images = Vec::with_capacity(6);
        for path in paths {
            match image::open(path) {
                Ok(image) => images.push(image.to_rgba8()),
                Err(e) => {
                    crate::error!(
                        "texture_loader",
                        "cube_map: failed to load/decode '{}': {e}",
                        path.display()
                    );
                    return None;
                }
            }
        }
        let (width, height) = images[0].dimensions();
        if width == 0 || height == 0 || width != height {
            crate::error!(
                "texture_loader",
                "cube_map: face 0 is {width}x{height}; a cube map needs square faces"
            );
            return None;
        }
        if let Some((index, bad)) = images
            .iter()
            .enumerate()
            .find(|(_, image)| image.dimensions() != (width, height))
        {
            let (w, h) = bad.dimensions();
            crate::error!(
                "texture_loader",
                "cube_map: face {index} is {w}x{h}, face 0 is {width}x{height}; \
                 every face must match"
            );
            return None;
        }

        let texture = match Texture::new_cube(
            "cube_map",
            TextureFormat::RGBA8,
            width,
            1,
            TextureUsage::Diffuse,
            device,
        ) {
            Ok(texture) => texture,
            Err(e) => {
                crate::error!(
                    "texture_loader",
                    "cube_map: the device refused to create the cube map: {e}"
                );
                return None;
            }
        };

        // Face after face: the upload contract is layer-major within a mip.
        let mut data = Vec::with_capacity(images.iter().map(|i| i.as_raw().len()).sum());
        for image in &images {
            data.extend_from_slice(image.as_raw());
        }
        if !texture.upload_data(&data, device) {
            crate::error!("texture_loader", "cube_map: failed to upload the faces");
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

        let Some(byte_len) = rgba8_len(width, height) else {
            crate::error!(
                "texture_loader",
                "{name}: {width}x{height} RGBA8 overflows the address space"
            );
            return None;
        };
        let mut data = Vec::with_capacity(byte_len);
        for _ in 0..byte_len / 4 {
            data.extend_from_slice(&color);
        }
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

        let Some(byte_len) = rgba8_len(size, size) else {
            crate::error!(
                "texture_loader",
                "{name}: {size}x{size} checkerboard overflows the address space"
            );
            return None;
        };
        let mut data = vec![0u8; byte_len];
        let side = size as usize;
        // Walk the pixels through chunks: the index arithmetic is bounded by
        // the allocation itself, so it cannot overflow independently.
        for (index, texel) in data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (index % side, index / side);
            let value = if (x + y) % 2 == 0 { 255 } else { 0 };
            texel.copy_from_slice(&[value, value, value, 255]);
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

#[cfg(test)]
mod size_tests {
    use super::*;

    /// The multiplication used to run in `u32` and panic under the dev
    /// profile's overflow checks; it must report the overflow instead.
    #[test]
    fn an_oversized_rgba8_image_is_refused_not_wrapped() {
        assert_eq!(rgba8_len(2, 3), Some(24));
        assert_eq!(rgba8_len(0, 5), Some(0));
        assert_eq!(rgba8_len(u32::MAX, u32::MAX), None);
    }
}
