//! Full buffer stress test.
//!
//! Creates representative RHI buffers, fully fills them with a deterministic
//! pattern, verifies readback where possible, holds them alive for 10 seconds,
//! and writes a detailed action log.
//!
//! The test is intentionally conservative in allocation size to avoid OOM,
//! while still fully filling every allocated buffer byte.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rhi::backend::vulkan::VulkanBackend;
use rhi::config::RhiConfig;
use rhi::core::device::{Device, DeviceDesc};
use rhi::types::{BufferUsage, Features};
use rhi::Backend;

const HOLD_SECONDS: u64 = 10;
const BUFFER_SIZE: u64 = 256 * 1024; // 256 KiB, fully filled
const HEARTBEAT_MS: u64 = 1000;

#[derive(Clone)]
struct BufferCase {
    name: &'static str,
    usage: BufferUsage,
    host_visible: bool,
    /// Extra usage added only to make readback possible; logged separately.
    readback_usage: BufferUsage,
}

struct Log {
    file: std::fs::File,
    start: Instant,
}

impl Log {
    fn new(path: PathBuf) -> std::io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)?;
        let mut log = Self {
            file,
            start: Instant::now(),
        };
        log.line("INIT", "buffer stress test log started");
        Ok(log)
    }

    fn line(&mut self, action: &str, detail: impl AsRef<str>) {
        let elapsed_ms = self.start.elapsed().as_millis();
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let _ = writeln!(
            self.file,
            "ts_unix_ms={} elapsed_ms={} action={} detail={}",
            ts,
            elapsed_ms,
            action,
            detail.as_ref()
        );
        let _ = self.file.flush();
    }
}

fn open_vulkan_device(features: Features) -> Option<Device> {
    let config = RhiConfig {
        validation: false,
        ..Default::default()
    };
    let backend = VulkanBackend::new(&config).ok()?;
    let devices = backend.enumerate_physical_devices().ok()?;
    let desc = DeviceDesc {
        features,
        ..Default::default()
    };
    backend.create_device(devices.first()?, &desc).ok()
}

fn fill_pattern(size: usize, seed: u8) -> Vec<u8> {
    let mut data = Vec::with_capacity(size);
    for i in 0..size {
        // Deterministic full-buffer pattern: seed + index bytes.
        data.push(seed.wrapping_add((i % 251) as u8));
    }
    data
}

fn verify_pattern(data: &[u8], seed: u8) -> Result<(), String> {
    if data.is_empty() {
        return Err("readback returned empty data".to_string());
    }
    for (i, byte) in data.iter().enumerate() {
        let expected = seed.wrapping_add((i % 251) as u8);
        if *byte != expected {
            return Err(format!(
                "mismatch at byte {}: expected {}, got {}",
                i, expected, byte
            ));
        }
    }
    Ok(())
}

/// The log path: `RFS_BUFFER_STRESS_LOG` when set, otherwise the platform's
/// temp directory. A hardcoded developer path made the test write into one
/// machine's directory (and fail or pollute elsewhere).
fn log_path() -> PathBuf {
    match std::env::var_os("RFS_BUFFER_STRESS_LOG") {
        Some(path) => PathBuf::from(path),
        None => std::env::temp_dir().join("buffer_stress_full.log"),
    }
}

/// Holds GPU buffers alive for ten seconds and writes a multi-megabyte log:
/// part of the normal suite, not a hidden one.
#[test]
fn all_buffers_full_fill_hold_10s_with_full_log() {
    let path = log_path();
    let mut log = Log::new(path.clone()).expect("log file must be creatable");
    log.line("LOG_PATH", path.display().to_string());

    let Some(device) = open_vulkan_device(Features::default()) else {
        log.line("SKIP", "no Vulkan backend/device available");
        eprintln!(
            "skipped: no Vulkan backend/device on this machine; log: {}",
            path.display()
        );
        return;
    };
    log.line("DEVICE", "Vulkan device opened");

    let cases = vec![
        BufferCase {
            name: "vertex_host_visible",
            usage: BufferUsage::VERTEX,
            host_visible: true,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
        BufferCase {
            name: "index_host_visible",
            usage: BufferUsage::INDEX,
            host_visible: true,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
        BufferCase {
            name: "uniform_host_visible",
            usage: BufferUsage::UNIFORM,
            host_visible: true,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
        BufferCase {
            name: "storage_host_visible",
            usage: BufferUsage::STORAGE,
            host_visible: true,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
        BufferCase {
            name: "indirect_host_visible",
            usage: BufferUsage::INDIRECT,
            host_visible: true,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
        BufferCase {
            name: "transfer_src_host_visible",
            usage: BufferUsage::TRANSFER_SRC,
            host_visible: true,
            readback_usage: BufferUsage::empty(),
        },
        BufferCase {
            name: "transfer_dst_host_visible",
            usage: BufferUsage::TRANSFER_DST,
            host_visible: true,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
        BufferCase {
            name: "vertex_device_local",
            usage: BufferUsage::VERTEX,
            host_visible: false,
            readback_usage: BufferUsage::TRANSFER_SRC | BufferUsage::TRANSFER_DST,
        },
        BufferCase {
            name: "index_device_local",
            usage: BufferUsage::INDEX,
            host_visible: false,
            readback_usage: BufferUsage::TRANSFER_SRC | BufferUsage::TRANSFER_DST,
        },
        BufferCase {
            name: "storage_device_local",
            usage: BufferUsage::STORAGE,
            host_visible: false,
            readback_usage: BufferUsage::TRANSFER_SRC | BufferUsage::TRANSFER_DST,
        },
        BufferCase {
            name: "indirect_device_local",
            usage: BufferUsage::INDIRECT,
            host_visible: false,
            readback_usage: BufferUsage::TRANSFER_SRC | BufferUsage::TRANSFER_DST,
        },
        BufferCase {
            name: "transfer_dst_device_local",
            usage: BufferUsage::TRANSFER_DST,
            host_visible: false,
            readback_usage: BufferUsage::TRANSFER_SRC,
        },
    ];

    log.line(
        "PLAN",
        format!(
            "cases={} buffer_size_bytes={} hold_seconds={} full_fill=true",
            cases.len(),
            BUFFER_SIZE,
            HOLD_SECONDS
        ),
    );

    let mut created: Vec<(String, rhi::resource::buffer::Buffer, u8, bool)> = Vec::new();
    let mut failures: Vec<String> = Vec::new();

    for (idx, case) in cases.iter().enumerate() {
        let seed = (idx as u8).wrapping_mul(17).wrapping_add(3);
        let usage = case.usage | case.readback_usage;
        log.line(
            "CREATE_BEGIN",
            format!(
                "name={} requested_usage={:?} effective_usage={:?} host_visible={} size_bytes={}",
                case.name, case.usage, usage, case.host_visible, BUFFER_SIZE
            ),
        );

        let mut buffer = match device.create_buffer(BUFFER_SIZE, usage, case.host_visible) {
            Ok(b) => b,
            Err(e) => {
                let msg = format!("{}: create failed: {:?}", case.name, e);
                log.line("CREATE_FAIL", &msg);
                failures.push(msg);
                continue;
            }
        };
        log.line(
            "CREATE_OK",
            format!(
                "name={} has_gpu_backing={} is_host_visible={} size={}",
                case.name,
                buffer.has_gpu_backing(),
                buffer.is_host_visible(),
                buffer.size()
            ),
        );

        let pattern = fill_pattern(BUFFER_SIZE as usize, seed);
        log.line(
            "FILL_BEGIN",
            format!("name={} bytes={} seed={}", case.name, pattern.len(), seed),
        );

        // Both host-visible and device-local buffers go through the same
        // upload path today; the branch is kept as documentation of intent.
        let fill_result = device.upload_buffer(&buffer, &pattern);
        match fill_result {
            Ok(_) => log.line(
                "FILL_OK",
                format!("name={} bytes={}", case.name, pattern.len()),
            ),
            Err(e) => {
                let msg = format!("{}: fill failed: {:?}", case.name, e);
                log.line("FILL_FAIL", &msg);
                failures.push(msg);
                continue;
            }
        }

        // Verify full contents where readback is possible.
        let verify_result: Result<(), String> = if buffer.is_host_visible() {
            match device.buffer_data(&buffer) {
                Some(data) => verify_pattern(&data, seed),
                None => Err("buffer_data returned None for host-visible buffer".to_string()),
            }
        } else if usage.contains(BufferUsage::TRANSFER_SRC) {
            match device.download_buffer(&buffer, 0, BUFFER_SIZE) {
                Ok(data) => verify_pattern(&data, seed),
                Err(e) => Err(format!("download_buffer failed: {:?}", e)),
            }
        } else {
            Err("no readback path available".to_string())
        };

        match verify_result {
            Ok(_) => log.line(
                "VERIFY_OK",
                format!(
                    "name={} full_size_bytes={} seed={}",
                    case.name, BUFFER_SIZE, seed
                ),
            ),
            Err(e) => {
                let msg = format!("{}: verify failed: {}", case.name, e);
                log.line("VERIFY_FAIL", &msg);
                failures.push(msg);
                // Keep buffer for holding period anyway to satisfy "hold state" intent.
            }
        }

        // Keep a bit of metadata alive; buffer handle itself is held in `created`.
        buffer.set_device_address(buffer.device_address().unwrap_or(0));
        created.push((case.name.to_string(), buffer, seed, true));
        log.line(
            "HOLD_REGISTER",
            format!(
                "name={} index={} total_held={}",
                case.name,
                idx,
                created.len()
            ),
        );
    }

    log.line(
        "HOLD_BEGIN",
        format!("held_buffers={} seconds={}", created.len(), HOLD_SECONDS),
    );
    let hold_start = Instant::now();
    let hold_duration = Duration::from_secs(HOLD_SECONDS);
    let mut heartbeat = 0u64;
    while hold_start.elapsed() < hold_duration {
        std::thread::sleep(Duration::from_millis(HEARTBEAT_MS));
        heartbeat += 1;
        let elapsed = hold_start.elapsed().as_secs_f64();
        let mut alive = 0usize;
        for (name, buf, _seed, _ok) in &created {
            // Touch metadata only; do not mutate buffer contents.
            let _ = buf.size();
            let _ = buf.has_gpu_backing();
            alive += 1;
            if heartbeat <= 10 || heartbeat.is_multiple_of(5) {
                log.line(
                    "HOLD_HEARTBEAT_BUFFER",
                    format!(
                        "heartbeat={} elapsed_s={:.3} name={} alive=true",
                        heartbeat, elapsed, name
                    ),
                );
            }
        }
        log.line(
            "HOLD_HEARTBEAT",
            format!(
                "heartbeat={} elapsed_s={:.3} alive_buffers={} total_buffers={}",
                heartbeat,
                elapsed,
                alive,
                created.len()
            ),
        );
    }
    log.line(
        "HOLD_END",
        format!(
            "requested_s={} actual_s={:.3} held_buffers={}",
            HOLD_SECONDS,
            hold_start.elapsed().as_secs_f64(),
            created.len()
        ),
    );

    // Optional post-hold verification: ensure contents still match.
    for (name, buf, seed, _) in &created {
        let post = if buf.is_host_visible() {
            device
                .buffer_data(buf)
                .ok_or_else(|| "buffer_data returned None".to_string())
                .and_then(|d| verify_pattern(&d, *seed))
        } else {
            device
                .download_buffer(buf, 0, BUFFER_SIZE)
                .map_err(|e| format!("download failed: {:?}", e))
                .and_then(|d| verify_pattern(&d, *seed))
        };
        match post {
            Ok(_) => log.line("POST_HOLD_VERIFY_OK", format!("name={}", name)),
            Err(e) => {
                let msg = format!("{}: post-hold verify failed: {}", name, e);
                log.line("POST_HOLD_VERIFY_FAIL", &msg);
                failures.push(msg);
            }
        }
    }

    log.line("RELEASE_BEGIN", format!("buffers={}", created.len()));
    drop(created);
    log.line("RELEASE_END", "all test buffers dropped");

    if failures.is_empty() {
        log.line("RESULT", "PASS");
        eprintln!("buffer stress test PASS; log: {}", path.display());
    } else {
        log.line("RESULT", format!("FAIL failures={}", failures.len()));
        for f in &failures {
            log.line("FAILURE", f);
        }
        eprintln!("buffer stress test FAIL; log: {}", path.display());
        panic!("buffer stress test failures: {:#?}", failures);
    }
}
