//! Vulkan Pipeline Cache
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**

use crate::backend::vulkan::instance::vk_fail;
use ash::vk;
use std::ffi::c_void;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

const CACHE_SCHEMA: &str = "rfs-vk-pipeline-cache-v1";

/// Pipeline cache for Vulkan backend.
///
/// Improves pipeline creation performance by caching compiled pipelines.
/// When a `persist_path` is provided, the cache is loaded from disk on creation
/// (fail-open) and saved atomically on drop so subsequent runs can reuse it.
pub(crate) struct PipelineCache {
    device: ash::Device,
    cache: vk::PipelineCache,
    persist_path: Option<PathBuf>,
}

impl PipelineCache {
    /// Create a new pipeline cache, optionally seeded with initial data.
    #[allow(dead_code)] // the persistent constructor is the one callers use today
    pub(crate) fn new(
        device: ash::Device,
        initial_data: Option<&[u8]>,
    ) -> crate::error::RhiResult<Self> {
        Self::new_with_persistence(device, initial_data, None)
    }

    /// Create a new pipeline cache with optional initial data and an optional
    /// on-disk persistence path. If loading/saving fails later, the cache remains
    /// usable (fail-open).
    pub(crate) fn new_with_persistence(
        device: ash::Device,
        initial_data: Option<&[u8]>,
        persist_path: Option<PathBuf>,
    ) -> crate::error::RhiResult<Self> {
        let mut create_info = vk::PipelineCacheCreateInfo::default();
        let has_initial = initial_data.map(|d| !d.is_empty()).unwrap_or(false);
        if let Some(data) = initial_data {
            if !data.is_empty() {
                create_info.initial_data_size = data.len();
                create_info.p_initial_data = data.as_ptr() as *const c_void;
            }
        }
        // SAFETY: device is a valid logical device; if initial data is provided it
        // points to a live slice for the duration of this call with matching size.
        let cache = match unsafe { device.create_pipeline_cache(&create_info, None) } {
            Ok(cache) => cache,
            Err(e) if has_initial => {
                eprintln!(
                    "PipelineCache: failed to create from initial data ({e:?}), retrying without seed"
                );
                // SAFETY: device is a valid logical device.
                unsafe {
                    device.create_pipeline_cache(&vk::PipelineCacheCreateInfo::default(), None)
                }
                .map_err(|e| vk_fail(e, "create pipeline cache"))?
            }
            Err(e) => return Err(vk_fail(e, "create pipeline cache")),
        };

        Ok(Self {
            device,
            cache,
            persist_path,
        })
    }

    /// Build a per-user cache file path for the given device identity.
    ///
    /// Key includes vendor/device/driver and `pipelineCacheUUID` plus the RFS
    /// cache schema so incompatible blobs are never reused across devices,
    /// drivers, or cache format revisions.
    pub(crate) fn default_persist_path(
        properties: &vk::PhysicalDeviceProperties,
    ) -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("APPDATA").map(PathBuf::from))?;
        let uuid = properties
            .pipeline_cache_uuid
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let key = format!(
            "{CACHE_SCHEMA}_vendor{:04x}_device{:04x}_driver{:08x}_{uuid}.bin",
            properties.vendor_id, properties.device_id, properties.driver_version
        );
        Some(
            base.join("RFS")
                .join("cache")
                .join("vulkan")
                .join("pipeline")
                .join(key),
        )
    }

    /// Try to read a persisted pipeline cache blob. Returns `None` on any error
    /// (missing file, unreadable, empty, invalid header, incompatible device) so
    /// callers can fail open.
    ///
    /// Bug №803 residual: validate the Vulkan pipeline cache header before
    /// handing the blob to the driver. A structurally invalid or incompatible
    /// blob should be ignored here, not only recovered by driver fail-open.
    pub(crate) fn load_initial_data(
        path: &Path,
        properties: &vk::PhysicalDeviceProperties,
    ) -> Option<Vec<u8>> {
        let data = fs::read(path).ok()?;
        if !Self::header_is_compatible(&data, properties) {
            eprintln!(
                "PipelineCache: ignoring incompatible/invalid cache blob {}",
                path.display()
            );
            return None;
        }
        Some(data)
    }

    fn header_is_compatible(data: &[u8], properties: &vk::PhysicalDeviceProperties) -> bool {
        // VkPipelineCacheHeaderVersionOne: headerSize, headerVersion, vendorID,
        // deviceID, pipelineCacheUUID[VK_UUID_SIZE].
        const VK_UUID_SIZE: usize = 16;
        const HEADER_MIN: usize = 16 + VK_UUID_SIZE;
        if data.len() < HEADER_MIN {
            return false;
        }
        let read_u32 = |off: usize| -> u32 {
            u32::from_le_bytes(data[off..off + 4].try_into().unwrap_or([0; 4]))
        };
        let header_size = read_u32(0) as usize;
        let header_version = read_u32(4);
        let vendor_id = read_u32(8);
        let device_id = read_u32(12);
        if header_version != vk::PipelineCacheHeaderVersion::ONE.as_raw() as u32 {
            return false;
        }
        if header_size < HEADER_MIN || header_size > data.len() {
            return false;
        }
        if vendor_id != properties.vendor_id || device_id != properties.device_id {
            return false;
        }
        data[16..16 + VK_UUID_SIZE] == properties.pipeline_cache_uuid
    }

    /// Get the raw pipeline cache handle
    pub(crate) fn handle(&self) -> vk::PipelineCache {
        self.cache
    }

    /// Merge external cache data into this cache.
    ///
    /// Kept for compatibility with existing call sites/tools; persistence now
    /// seeds the cache at creation time via `pInitialData` and saves on drop.
    #[allow(dead_code)]
    pub(crate) fn merge(&self, data: &[u8]) -> crate::error::RhiResult<()> {
        if data.is_empty() {
            return Ok(());
        }
        let merge_info = vk::PipelineCacheCreateInfo {
            initial_data_size: data.len(),
            p_initial_data: data.as_ptr() as *const c_void,
            ..Default::default()
        };
        // SAFETY: device valid; merge_info.p_initial_data points to `data` slice, which is live for
        // the duration of the call and has the promised initial_data_size.
        let external_cache = unsafe { self.device.create_pipeline_cache(&merge_info, None) }
            .map_err(|e| vk_fail(e, "create external pipeline cache for merge"))?;

        // SAFETY: device valid; self.cache and external_cache are live pipeline caches owned by this device.
        unsafe {
            self.device
                .merge_pipeline_caches(self.cache, &[external_cache])
        }
        .map_err(|e| vk_fail(e, "merge pipeline caches"))?;

        // SAFETY: external_cache was created above on this device and is no longer used after merge.
        unsafe { self.device.destroy_pipeline_cache(external_cache, None) };

        Ok(())
    }

    /// Get cache data for persistence.
    ///
    /// Returns an owned blob from a single `vkGetPipelineCacheData` call.
    pub(crate) fn data(&self) -> crate::error::RhiResult<Vec<u8>> {
        // SAFETY: device and self.cache are valid; the returned vector is owned by us.
        unsafe { self.device.get_pipeline_cache_data(self.cache) }
            .map_err(|e| vk_fail(e, "get pipeline cache data"))
    }

    /// Persist cache data to disk atomically (temp + rename). Fail-open: errors
    /// are ignored because a missing/stale cache only costs compile time.
    fn save_to_disk(&self) {
        let Some(path) = &self.persist_path else {
            return;
        };
        let Ok(data) = self.data() else {
            return;
        };
        if data.is_empty() {
            return;
        }
        if let Some(parent) = path.parent() {
            if fs::create_dir_all(parent).is_err() {
                return;
            }
        }
        let tmp = path.with_extension("bin.tmp");
        let write_ok = (|| {
            let mut file = fs::File::create(&tmp)?;
            file.write_all(&data)?;
            file.sync_all()?;
            fs::rename(&tmp, path)?;
            Ok::<(), std::io::Error>(())
        })();
        if write_ok.is_err() {
            let _ = fs::remove_file(&tmp);
        }
    }
}

impl Drop for PipelineCache {
    fn drop(&mut self) {
        self.save_to_disk();
        // SAFETY: self.cache was created by self.device and is not used after drop.
        unsafe { self.device.destroy_pipeline_cache(self.cache, None) };
    }
}
