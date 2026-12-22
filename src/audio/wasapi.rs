//! WASAPI output: the real Windows sound device.
//!
//! The mixer stays on the render thread and pushes stereo `f32` blocks at the
//! mixer's rate into a bounded ring; a worker thread owns the WASAPI client
//! and drains the ring at the device's own rate, channel count and sample
//! type (see [`super::resample`]). The split is deliberate:
//!
//! * the frame loop never blocks on the device — a full ring drops its
//!   OLDEST frames, because playing stale audio late is worse than losing it,
//!   and a stalled sound card must not stall the picture;
//! * the device thread is the only place COM lives, initialised and
//!   uninitialised on the same thread, so no apartment is touched from two
//!   threads.
//!
//! Shared mode is the polite default: the client takes the OS mix format and
//! does not seize the device. That format is what the conversion is for.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Media::Audio::{
    eConsole, eRender, IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

use super::engine::AudioOutput;
use super::resample::{
    encode_frame, servo_correction, DeviceFormat, LinearResampler, SampleKind, MAX_RATE_CORRECTION,
};
use super::SAMPLE_RATE;

/// Stereo frames the ring holds: ~170 ms at 48 kHz. Enough to ride a slow
/// frame without starving the device, small enough that a stalled mixer is
/// heard late rather than played from a backlog.
const RING_FRAMES: usize = 8192;

/// How long `open` waits for the device thread's first answer.
///
/// A driver that never answers (a hung WASAPI call) must not hang the game's
/// start: after this the caller falls back to the null device. The thread
/// cannot be killed from outside, so it is told to stop and detached; it
/// exits when the driver returns.
const DEVICE_OPEN_TIMEOUT: Duration = Duration::from_secs(3);

/// How long `Drop` waits for the device thread before detaching it.
///
/// The same policy as the open handshake: a driver stuck inside WASAPI cannot
/// be killed, and hanging the application's exit on it is worse than one
/// leaked thread that ends when the driver returns.
const DEVICE_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// The two WAVEFORMATEX tags this backend reads. Stable Win32 numbers, named
/// here because the `windows` crate exposes them through several modules.
const WAVE_FORMAT_PCM: u16 = 0x0001;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 0x0003;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Bounded stereo queue between the render thread and the device thread.
struct Ring {
    frames: VecDeque<[f32; 2]>,
    capacity: usize,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            frames: VecDeque::with_capacity(capacity),
            capacity,
        }
    }
}

/// The mixer's side of the device: a push into the ring and the counters.
pub struct WasapiOutput {
    ring: Arc<Mutex<Ring>>,
    dropped: Arc<AtomicU64>,
    underruns: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    /// Signalled by the device thread just before it ends. A `JoinHandle`
    /// cannot be joined with a timeout, so the channel is what lets `Drop`
    /// bound its wait and detach instead.
    worker_done: Option<std::sync::mpsc::Receiver<()>>,
}

impl WasapiOutput {
    /// Open the default render device and start draining the ring.
    ///
    /// Fails with a reason (no device, an unsupported mix format, WASAPI
    /// refusing the client) instead of pretending: the caller falls back to
    /// the null device and says so.
    ///
    /// The device is opened on its own thread, but this call waits for that
    /// thread's first answer before returning. Returning at once made the
    /// `Result` meaningless: it was always `Ok`, so `default_output` could
    /// never reach its documented null-device fallback even when the machine
    /// had no sound card. Once the device is up, the ring keeps the frame loop
    /// from ever blocking on it again.
    pub fn open() -> Result<Self, String> {
        let ring = Arc::new(Mutex::new(Ring::new(RING_FRAMES)));
        let dropped = Arc::new(AtomicU64::new(0));
        let underruns = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (done_tx, done_rx) = std::sync::mpsc::channel();

        let worker = {
            let ring = ring.clone();
            let underruns = underruns.clone();
            let stop = stop.clone();
            let dropped = dropped.clone();
            std::thread::Builder::new()
                .name("rfs-audio".to_string())
                .spawn(move || {
                    run_device(ring, underruns, stop, ready_tx, dropped);
                    // Also runs on a panic-free early return; on a panic the
                    // sender drops and the receiver sees a disconnect, which
                    // Drop treats as "finished, join it".
                    let _ = done_tx.send(());
                })
                .map_err(|e| format!("cannot spawn the audio thread: {e}"))?
        };
        // An error here means the device never opened: the worker is joined
        // (or, on a hung driver, told to stop and detached) and the reason
        // reaches the caller, which then installs NullOutput.
        let worker = wait_for_device(ready_rx, worker, &stop, DEVICE_OPEN_TIMEOUT)?;

        Ok(Self {
            ring,
            dropped,
            underruns,
            stop,
            worker: Some(worker),
            worker_done: Some(done_rx),
        })
    }

    /// Frames the ring dropped because the mixer outran the device.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Input pulls that found the ring empty (the device starved).
    pub fn underrun_frames(&self) -> u64 {
        self.underruns.load(Ordering::Relaxed)
    }
}

impl AudioOutput for WasapiOutput {
    fn stats(&self) -> Option<super::engine::OutputStats> {
        Some(super::engine::OutputStats {
            dropped_frames: self.dropped_frames(),
            underrun_pulls: self.underrun_frames(),
        })
    }

    fn submit(&mut self, samples: &[f32]) {
        let Ok(mut ring) = self.ring.lock() else {
            return;
        };
        for frame in samples.as_chunks::<2>().0 {
            if ring.frames.len() == ring.capacity {
                ring.frames.pop_front();
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
            ring.frames.push_back([frame[0], frame[1]]);
        }
    }
}

impl Drop for WasapiOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let (Some(worker), Some(done)) = (self.worker.take(), self.worker_done.take()) {
            // The device thread waits on its event with a bounded timeout, so
            // the stop flag is seen within one timeout even if no audio period
            // arrives. The done channel bounds the exit anyway: a driver that
            // never returns must not hang the application's shutdown.
            join_with_timeout(worker, &done, DEVICE_CLOSE_TIMEOUT);
        }
    }
}

/// Join `worker` if it finishes within `timeout`, detach it otherwise.
fn join_with_timeout(
    worker: JoinHandle<()>,
    done: &std::sync::mpsc::Receiver<()>,
    timeout: Duration,
) {
    match done.recv_timeout(timeout) {
        Ok(()) => {
            let _ = worker.join();
        }
        // The thread ended without signalling (a panic dropped the sender):
        // joining is immediate.
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
        }
        // Still inside a driver call: dropping the handle detaches the
        // thread; it exits when the driver returns.
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
    }
}

/// COM lives and dies on the device thread.
struct ComGuard;

impl ComGuard {
    fn init() -> Result<Self, String> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED)
                .ok()
                .map_err(|e| format!("CoInitializeEx: {e}"))?;
        }
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// The event handle closes when the device thread ends, however it ends.
struct EventGuard(HANDLE);

impl Drop for EventGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// What the mix format says, or a reason it is unsupported.
fn read_format(format: *const WAVEFORMATEX) -> Result<(DeviceFormat, u16), String> {
    if format.is_null() {
        return Err("WASAPI returned no mix format".to_string());
    }
    // The pointer usually addresses a packed WAVEFORMATEXTENSIBLE, so no
    // reference to the WAVEFORMATEX prefix may be taken: every field is read
    // unaligned from the pointer instead.
    let (tag, channels, rate, bits, block_align) = unsafe {
        (
            std::ptr::addr_of!((*format).wFormatTag).read_unaligned(),
            std::ptr::addr_of!((*format).nChannels).read_unaligned(),
            std::ptr::addr_of!((*format).nSamplesPerSec).read_unaligned(),
            std::ptr::addr_of!((*format).wBitsPerSample).read_unaligned(),
            std::ptr::addr_of!((*format).nBlockAlign).read_unaligned(),
        )
    };
    let sample_kind = match tag {
        WAVE_FORMAT_IEEE_FLOAT if bits == 32 => SampleKind::F32,
        WAVE_FORMAT_PCM if bits == 16 => SampleKind::I16,
        WAVE_FORMAT_EXTENSIBLE => {
            // The SubFormat GUID's first field is the same 1 (PCM) / 3 (float)
            // the plain tag carries; reading it avoids a second table of GUIDs.
            // Read through `addr_of!` + `read_unaligned`: the structure is
            // packed, and taking a reference to its field is unaligned.
            let sub_format = unsafe {
                std::ptr::read_unaligned(std::ptr::addr_of!(
                    (*(format as *const WAVEFORMATEXTENSIBLE)).SubFormat
                ))
            };
            let sub = sub_format.data1;
            if sub == WAVE_FORMAT_PCM as u32 && bits == 16 {
                SampleKind::I16
            } else if sub == WAVE_FORMAT_IEEE_FLOAT as u32 && bits == 32 {
                SampleKind::F32
            } else {
                return Err(format!(
                    "unsupported mix format: extensible subtype {sub}, {bits} bits"
                ));
            }
        }
        tag => return Err(format!("unsupported mix format: tag {tag}, {bits} bits")),
    };
    if channels == 0 || rate == 0 {
        return Err(format!(
            "unusable mix format: {channels} channel(s) at {rate} Hz"
        ));
    }
    Ok((
        DeviceFormat {
            channels,
            sample_rate: rate,
            sample_kind,
        },
        block_align,
    ))
}

/// Wait for the device thread's first answer: opened, or why not.
///
/// On success the running worker is handed back. On a reported failure it is
/// joined before the reason is returned, so a caller that falls back to the
/// null device does not leave a half-open audio thread behind. On a timeout
/// the thread is told to stop and detached: a driver stuck inside WASAPI
/// cannot be killed from another thread, and hanging the game's start on it
/// would be worse than one leaked thread that exits when the driver returns.
fn wait_for_device(
    ready: std::sync::mpsc::Receiver<Result<(), String>>,
    worker: JoinHandle<()>,
    stop: &std::sync::atomic::AtomicBool,
    timeout: Duration,
) -> Result<JoinHandle<()>, String> {
    match ready.recv_timeout(timeout) {
        Ok(Ok(())) => Ok(worker),
        Ok(Err(reason)) => {
            let _ = worker.join();
            Err(reason)
        }
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            let _ = worker.join();
            Err("the audio thread ended before opening a device".to_string())
        }
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
            stop.store(true, Ordering::Relaxed);
            Err(format!(
                "the audio device did not answer within {:?}",
                timeout
            ))
        }
    }
}

/// The device thread: open, report, drain until stopped.
fn run_device(
    ring: Arc<Mutex<Ring>>,
    underruns: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    ready: std::sync::mpsc::Sender<Result<(), String>>,
    dropped: Arc<AtomicU64>,
) {
    if let Err(reason) = device_loop(&ring, &underruns, &stop, &ready, &dropped) {
        // Before the handshake this is what `open` returns; after it, the
        // device failed mid-session and the game keeps running silent.
        let _ = ready.send(Err(reason.clone()));
        eprintln!("[audio] WASAPI unavailable ({reason}); nothing is heard");
    }
}

fn device_loop(
    ring: &Arc<Mutex<Ring>>,
    underruns: &Arc<AtomicU64>,
    stop: &Arc<AtomicBool>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
    dropped: &Arc<AtomicU64>,
) -> Result<(), String> {
    let _com = ComGuard::init()?;

    let enumerator: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
            .map_err(|e| format!("CoCreateInstance(MMDeviceEnumerator): {e}"))?;
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
        .map_err(|e| format!("GetDefaultAudioEndpoint: {e} (no sound device?)"))?;
    let client: IAudioClient = unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None) }
        .map_err(|e| format!("IAudioClient activation: {e}"))?;

    let mix_format = unsafe { client.GetMixFormat() }.map_err(|e| format!("GetMixFormat: {e}"))?;
    // The format pointer is owned by us from here; the error path must free
    // it too, so the parse happens before any `?` that could skip the free.
    let parsed = read_format(mix_format);
    let (format, block_align) = match parsed {
        Ok(parsed) => parsed,
        Err(reason) => {
            unsafe { CoTaskMemFree(Some(mix_format as *const _)) };
            return Err(reason);
        }
    };

    let initialized = unsafe {
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
            0,
            0,
            mix_format,
            None,
        )
    };
    unsafe { CoTaskMemFree(Some(mix_format as *const _)) };
    initialized.map_err(|e| format!("IAudioClient::Initialize: {e}"))?;

    let event = unsafe { CreateEventW(None, false, false, None) }
        .map_err(|e| format!("CreateEventW: {e}"))?;
    let _event = EventGuard(event);
    unsafe { client.SetEventHandle(event) }.map_err(|e| format!("SetEventHandle: {e}"))?;

    let buffer_frames =
        unsafe { client.GetBufferSize() }.map_err(|e| format!("GetBufferSize: {e}"))?;
    if buffer_frames == 0 {
        return Err("the device reports a zero-sized buffer".to_string());
    }

    let render: IAudioRenderClient = unsafe { client.GetService::<IAudioRenderClient>() }
        .map_err(|e| format!("GetService(IAudioRenderClient): {e}"))?;

    let frame_size = format.frame_size();
    let mut resampler = LinearResampler::new(SAMPLE_RATE, format.sample_rate);

    // Pre-roll: hand the device a full buffer of silence before starting it.
    // Its first callback then asks for one period instead of the whole
    // buffer, which gives the mixer time to fill the ring; without it the
    // first period drains an empty ring and the stream starts starved.
    match unsafe { render.GetBuffer(buffer_frames) } {
        Ok(data) if !data.is_null() => {
            unsafe { std::ptr::write_bytes(data, 0, buffer_frames as usize * frame_size) };
            if let Err(e) = unsafe { render.ReleaseBuffer(buffer_frames, 0) } {
                eprintln!("[audio] the pre-roll buffer could not be released: {e}");
            }
        }
        Ok(_) => {}
        Err(e) => eprintln!("[audio] the pre-roll buffer could not be taken: {e}"),
    }

    unsafe { client.Start() }.map_err(|e| format!("IAudioClient::Start: {e}"))?;

    // The device is up: `open` may return Ok now. A receiver that is gone is
    // not an error here - its owner dropped and will set `stop`.
    let _ = ready.send(Ok(()));

    let kind = match format.sample_kind {
        SampleKind::F32 => "float32",
        SampleKind::I16 => "int16",
    };
    println!(
        "[audio] WASAPI output: {} Hz, {} channel(s), {kind}, block align {block_align}",
        format.sample_rate, format.channels
    );

    while !stop.load(Ordering::Relaxed) {
        let wait = unsafe { WaitForSingleObject(event, 50) };
        match wait {
            WAIT_OBJECT_0 => {}
            WAIT_TIMEOUT => continue,
            other => {
                // WAIT_FAILED (or any other outcome) is not a normal stop:
                // breaking here kept the device "alive" while the thread was
                // gone, and nothing said why.
                return Err(format!("WaitForSingleObject returned {other:?}"));
            }
        }

        let padding =
            unsafe { client.GetCurrentPadding() }.map_err(|e| format!("GetCurrentPadding: {e}"))?;
        let available = buffer_frames.saturating_sub(padding);
        if available == 0 {
            continue;
        }

        let data = unsafe { render.GetBuffer(available) }
            .map_err(|e| format!("IAudioRenderClient::GetBuffer: {e}"))?;
        if data.is_null() {
            return Err("the device handed back a null buffer".to_string());
        }
        let bytes = available as usize * frame_size;
        let slice = unsafe { std::slice::from_raw_parts_mut(data, bytes) };

        // Move this period's input out of the ring under its lock, then
        // resample and encode without it: the mixer's `submit` must never
        // wait for the device thread's DSP.
        let needed = (available as f64 * resampler.step() + 4.0).ceil() as usize;
        let mut pending: VecDeque<[f32; 2]> = {
            let mut ring = ring.lock().map_err(|_| "the ring lock is poisoned")?;
            let take = needed.min(ring.frames.len());
            ring.frames.drain(..take).collect()
        };
        let mut dry_pulls = 0u64;
        for index in 0..available as usize {
            let frame = resampler.next_frame(&mut || match pending.pop_front() {
                Some(frame) => Some(frame),
                None => {
                    dry_pulls += 1;
                    None
                }
            });
            let target = &mut slice[index * frame_size..(index + 1) * frame_size];
            encode_frame(target, frame, format);
        }
        underruns.fetch_add(dry_pulls, Ordering::Relaxed);
        // Hand back what the resampler did not consume; the frames that
        // arrived meanwhile are newer and stay behind them.
        if !pending.is_empty() {
            if let Ok(mut ring) = ring.lock() {
                for frame in pending.into_iter().rev() {
                    if ring.frames.len() == ring.capacity {
                        // Same policy as `submit`: when full, the oldest goes.
                        // Count it: a silent discard made dropped_frames lie.
                        dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    ring.frames.push_front(frame);
                }
            }
        }
        // Clock servo: the device's crystal and the mixer's clock differ, so
        // the ring level drifts. Nudge the resampling ratio by the level
        // instead of letting it run into permanent underruns or a backlog.
        let level = ring.lock().map(|ring| ring.frames.len()).unwrap_or(0);
        resampler.set_rate_correction(servo_correction(
            level,
            RING_FRAMES / 2,
            MAX_RATE_CORRECTION,
        ));

        unsafe { render.ReleaseBuffer(available, 0) }
            .map_err(|e| format!("IAudioRenderClient::ReleaseBuffer: {e}"))?;
    }

    unsafe { client.Stop() }.map_err(|e| format!("IAudioClient::Stop: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The format parser on a hand-built WAVEFORMATEX, so the tag table is
    /// checked without a device.
    fn wave(tag: u16, channels: u16, rate: u32, bits: u16) -> WAVEFORMATEX {
        WAVEFORMATEX {
            wFormatTag: tag,
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * channels as u32 * (bits as u32 / 8),
            nBlockAlign: channels * (bits / 8),
            wBitsPerSample: bits,
            cbSize: 0,
        }
    }

    #[test]
    fn the_usual_float_stereo_format_is_accepted() {
        let format = wave(WAVE_FORMAT_IEEE_FLOAT, 2, 48_000, 32);
        let (format, align) = read_format(&format).expect("float32 stereo is the common case");
        assert_eq!(format.channels, 2);
        assert_eq!(format.sample_rate, 48_000);
        assert_eq!(format.sample_kind, SampleKind::F32);
        assert_eq!(align, 8);
    }

    #[test]
    fn sixteen_bit_pcm_is_accepted() {
        let format = wave(WAVE_FORMAT_PCM, 2, 44_100, 16);
        let (format, _) = read_format(&format).expect("16-bit PCM is ordinary");
        assert_eq!(format.sample_kind, SampleKind::I16);
        assert_eq!(format.sample_rate, 44_100);
    }

    #[test]
    fn an_unsupported_format_names_itself_instead_of_guessing() {
        let format = wave(WAVE_FORMAT_PCM, 2, 48_000, 32);
        let reason = read_format(&format).expect_err("32-bit PCM is not handled");
        assert!(reason.contains("32 bits"), "{reason}");
    }

    /// The fallback to the null device is only reachable if a failed device
    /// open reaches the caller instead of being logged on a detached thread.
    #[test]
    fn a_device_that_fails_to_open_is_reported_to_the_caller() {
        let (ready, waiting) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = ready.send(Err("no sound card".to_string()));
        });
        let stop = AtomicBool::new(false);
        let reason = wait_for_device(waiting, worker, &stop, Duration::from_secs(1))
            .expect_err("the failure must surface");
        assert_eq!(reason, "no sound card");
    }

    #[test]
    fn an_open_device_hands_back_the_running_worker() {
        let (ready, waiting) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = ready.send(Ok(()));
        });
        let stop = AtomicBool::new(false);
        let worker = wait_for_device(waiting, worker, &stop, Duration::from_secs(1))
            .expect("the device opened");
        worker.join().expect("the worker ends cleanly");
    }

    /// A driver that never answers must not hang the client's start: the wait
    /// is bounded, the thread is told to stop, and the caller falls back.
    #[test]
    fn a_device_that_never_answers_times_out_instead_of_hanging() {
        let (ready, waiting) = std::sync::mpsc::channel::<Result<(), String>>();
        let worker = std::thread::spawn(move || {
            // A hung WASAPI call: no answer for far longer than the timeout.
            std::thread::sleep(Duration::from_millis(300));
            let _ = ready.send(Ok(()));
        });
        let stop = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let reason = wait_for_device(waiting, worker, &stop, Duration::from_millis(20))
            .expect_err("a silent driver must time out");
        assert!(reason.contains("did not answer"), "{reason}");
        assert!(
            stop.load(Ordering::Relaxed),
            "the worker was not told to stop"
        );
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "the wait was not bounded: {:?}",
            started.elapsed()
        );
    }

    /// The extensible mix format is what modern shared-mode devices report;
    /// its subtype GUID carries the same PCM/float distinction as the plain
    /// tag and must be read, not rejected.
    #[test]
    fn an_extensible_format_reads_its_subformat() {
        let mut extensible = WAVEFORMATEXTENSIBLE {
            Format: wave(WAVE_FORMAT_EXTENSIBLE, 2, 48_000, 32),
            // The union member the parser never reads.
            Samples: unsafe { std::mem::zeroed() },
            dwChannelMask: 3,
            SubFormat: windows::core::GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71),
        };
        let (format, align) = read_format(&extensible.Format as *const WAVEFORMATEX)
            .expect("the extensible float format is the common case");
        assert_eq!(format.sample_kind, SampleKind::F32);
        assert_eq!(format.channels, 2);
        assert_eq!(align, 8);

        // The PCM subtype is the 16-bit integer path.
        extensible.Format = wave(WAVE_FORMAT_EXTENSIBLE, 1, 44_100, 16);
        extensible.SubFormat =
            windows::core::GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
        let (format, _) = read_format(&extensible.Format as *const WAVEFORMATEX)
            .expect("the extensible PCM format is ordinary");
        assert_eq!(format.sample_kind, SampleKind::I16);
        assert_eq!(format.sample_rate, 44_100);
    }

    /// Dropping the output used to `join` unconditionally: a driver stuck in
    /// WASAPI could hang the application's exit. The wait is bounded now.
    #[test]
    fn a_stuck_device_thread_is_detached_instead_of_hanging_drop() {
        let (done_tx, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            // A driver that never returns within the timeout.
            std::thread::sleep(Duration::from_millis(300));
            let _ = done_tx.send(());
        });
        let started = std::time::Instant::now();
        join_with_timeout(worker, &done, Duration::from_millis(20));
        assert!(
            started.elapsed() < Duration::from_millis(250),
            "the wait was not bounded: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_finished_device_thread_is_joined() {
        let (done_tx, done) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let _ = done_tx.send(());
        });
        join_with_timeout(worker, &done, Duration::from_secs(1));
    }

    #[test]
    fn the_ring_drops_its_oldest_frames_when_full() {
        let ring = Arc::new(Mutex::new(Ring::new(2)));
        let dropped = Arc::new(AtomicU64::new(0));
        let underruns = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let mut output = WasapiOutput {
            ring: ring.clone(),
            dropped: dropped.clone(),
            underruns,
            stop,
            worker: None,
            worker_done: None,
        };
        output.submit(&[1.0, 1.0, 2.0, 2.0, 3.0, 3.0]);
        assert_eq!(output.dropped_frames(), 1);
        let ring = ring.lock().expect("ring");
        let frames: Vec<[f32; 2]> = ring.frames.iter().copied().collect();
        assert_eq!(frames, vec![[2.0, 2.0], [3.0, 3.0]]);
    }
}
