//! Pure adaptation from the mixer's stream to a device's stream.
//!
//! The mixer renders interleaved stereo `f32` at [`crate::audio::SAMPLE_RATE`].
//! A real device may want another rate, another channel count or another
//! sample type (WASAPI's shared mix format is whatever the OS chose, commonly
//! 48 kHz float stereo, but 44.1 kHz and 16-bit are ordinary too). These are
//! the pure pieces the device thread runs: kept out of the platform module so
//! they are testable without a sound card, and deterministic so a test can
//! assert exact sample values.

/// How one sample is stored on the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleKind {
    /// 32-bit IEEE float.
    F32,
    /// 16-bit signed integer.
    I16,
}

impl SampleKind {
    pub fn bytes(self) -> usize {
        match self {
            Self::F32 => 4,
            Self::I16 => 2,
        }
    }
}

/// What the opened device asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceFormat {
    pub channels: u16,
    pub sample_rate: u32,
    pub sample_kind: SampleKind,
}

impl DeviceFormat {
    pub fn frame_size(&self) -> usize {
        self.channels as usize * self.sample_kind.bytes()
    }
}

/// Linear-interpolation resampler from the mixer's rate to the device's.
///
/// Linear, not sinc: the sounds are short effects, the cost runs on the
/// device thread every period, and the honest simpler filter is easy to
/// reason about. The state is explicit, so a pull that runs dry holds the
/// last frame instead of clicking to zero.
pub struct LinearResampler {
    /// The nominal rate ratio, before the clock servo: `mixer_rate /
    /// device_rate`.
    base_step: f64,
    /// Input frames consumed per output frame: `base_step * correction`.
    step: f64,
    /// The servo's multiplier, `1.0` when the clocks are trusted.
    correction: f64,
    /// Fractional position between `prev` and `next`, in `0..1` after the
    /// whole-frame advance.
    phase: f64,
    prev: [f32; 2],
    next: [f32; 2],
    primed: bool,
}

/// The most the servo may stretch the rate. One percent is far more than a
/// sound card's clock error (tens of ppm) and small enough to be inaudible.
pub const MAX_RATE_CORRECTION: f64 = 0.01;

/// The servo's answer to the ring level: `1.0` at the target, a little more
/// than one when the ring is fuller (consume input faster), a little less
/// when it is emptier (consume slower). This is what keeps a device whose
/// clock differs from the mixer's from drifting into a permanent underrun or
/// a growing backlog.
pub fn servo_correction(level: usize, target: usize, max: f64) -> f64 {
    if target == 0 || !max.is_finite() || max <= 0.0 {
        return 1.0;
    }
    let error = (level as f64 - target as f64) / target as f64;
    // A gentle gain: a quarter of the level error, clamped to the allowed
    // stretch. Reacting to the full error would overshoot on every period.
    (1.0 + error * 0.25).clamp(1.0 - max, 1.0 + max)
}

impl LinearResampler {
    pub fn new(mixer_rate: u32, device_rate: u32) -> Self {
        let step = if mixer_rate == 0 || device_rate == 0 {
            1.0
        } else {
            mixer_rate as f64 / device_rate as f64
        };
        Self {
            base_step: step,
            step,
            correction: 1.0,
            phase: 0.0,
            prev: [0.0; 2],
            next: [0.0; 2],
            primed: false,
        }
    }

    /// Stretch or squeeze the consumption rate to track the ring level.
    ///
    /// The correction is clamped to [`MAX_RATE_CORRECTION`] and a non-finite
    /// value is ignored: a poisoned ring level must not turn into a NaN step
    /// that freezes the stream.
    pub fn set_rate_correction(&mut self, correction: f64) {
        let correction = if correction.is_finite() {
            correction.clamp(1.0 - MAX_RATE_CORRECTION, 1.0 + MAX_RATE_CORRECTION)
        } else {
            1.0
        };
        self.correction = correction;
        self.step = self.base_step * correction;
    }

    /// The correction currently applied.
    pub fn rate_correction(&self) -> f64 {
        self.correction
    }

    /// Input frames consumed per output frame at the current correction.
    pub fn step(&self) -> f64 {
        self.step
    }

    /// One output frame, pulling input frames from `pull` as needed.
    ///
    /// `pull` answering `None` (the ring ran dry) holds the previous input
    /// frame: the caller counts the underrun, and the held sample is what
    /// keeps it from being a click.
    pub fn next_frame(&mut self, pull: &mut impl FnMut() -> Option<[f32; 2]>) -> [f32; 2] {
        if !self.primed {
            self.prev = pull().unwrap_or([0.0; 2]);
            self.next = pull().unwrap_or(self.prev);
            self.primed = true;
            self.phase = 0.0;
        }
        while self.phase >= 1.0 {
            self.prev = self.next;
            self.next = pull().unwrap_or(self.prev);
            self.phase -= 1.0;
        }
        let t = self.phase as f32;
        let out = [
            self.prev[0] + (self.next[0] - self.prev[0]) * t,
            self.prev[1] + (self.next[1] - self.prev[1]) * t,
        ];
        self.phase += self.step;
        out
    }
}

/// Write one stereo frame into one device frame of `format`.
///
/// The first two device channels carry left and right; a mono device gets
/// their average (dropping the right channel entirely would silence a source
/// panned hard right); any further channels are written as silence. Returns
/// how many bytes were written (always [`DeviceFormat::frame_size`]).
pub fn encode_frame(bytes: &mut [u8], frame: [f32; 2], format: DeviceFormat) -> usize {
    if format.channels == 0 {
        // No channel to write. The stride uses `max(1)`, so without this guard
        // a zero-channel format would write a frame the format declares to be
        // zero bytes long (and panic on an empty buffer).
        return 0;
    }
    let channels = format.channels as usize;
    let sample_size = format.sample_kind.bytes();
    let frame_size = format.frame_size();
    if bytes.len() < frame_size {
        // Slicing a short buffer would panic on the device thread; the
        // honest answer is "nothing was written".
        return 0;
    }
    for channel in 0..channels {
        let value = match (channels, channel) {
            (1, _) => (frame[0] + frame[1]) * 0.5,
            (_, 0) => frame[0],
            (_, 1) => frame[1],
            _ => 0.0,
        };
        // A non-finite value is silence in every format. The float device
        // would accept a NaN bit pattern and turn it into a click or a
        // dropped period; there is no number to clamp.
        let value = if value.is_finite() { value } else { 0.0 };
        let offset = channel * sample_size;
        match format.sample_kind {
            SampleKind::F32 => {
                bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            }
            SampleKind::I16 => {
                let value = (value.clamp(-1.0, 1.0) * i16::MAX as f32).round() as i16;
                bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
            }
        }
    }
    frame_size
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds a fixed input sequence and remembers how far it got.
    struct Source {
        frames: Vec<[f32; 2]>,
        index: usize,
    }

    impl Source {
        fn new(frames: Vec<[f32; 2]>) -> Self {
            Self { frames, index: 0 }
        }

        fn pull(&mut self) -> Option<[f32; 2]> {
            let frame = self.frames.get(self.index).copied();
            if frame.is_some() {
                self.index += 1;
            }
            frame
        }
    }

    #[test]
    fn a_matching_rate_passes_every_frame_through() {
        let input: Vec<[f32; 2]> = (0..8).map(|i| [i as f32, -(i as f32)]).collect();
        let mut source = Source::new(input.clone());
        let mut resampler = LinearResampler::new(48_000, 48_000);
        let out: Vec<[f32; 2]> = (0..8)
            .map(|_| resampler.next_frame(&mut || source.pull()))
            .collect();
        assert_eq!(out, input);
    }

    #[test]
    fn halving_the_rate_keeps_every_second_frame() {
        // 48 kHz mixer into a 24 kHz device: two input frames per output.
        let input: Vec<[f32; 2]> = (0..8).map(|i| [i as f32, 0.0]).collect();
        let mut source = Source::new(input);
        let mut resampler = LinearResampler::new(48_000, 24_000);
        let out: Vec<f32> = (0..4)
            .map(|_| resampler.next_frame(&mut || source.pull())[0])
            .collect();
        assert_eq!(out, vec![0.0, 2.0, 4.0, 6.0]);
    }

    #[test]
    fn doubling_the_rate_interpolates_between_frames() {
        // 48 kHz mixer into a 96 kHz device: one input frame per two outputs.
        let mut source = Source::new(vec![[0.0, 0.0], [1.0, 0.0], [2.0, 0.0]]);
        let mut resampler = LinearResampler::new(48_000, 96_000);
        let out: Vec<f32> = (0..3)
            .map(|_| resampler.next_frame(&mut || source.pull())[0])
            .collect();
        assert_eq!(out, vec![0.0, 0.5, 1.0]);
    }

    /// The clock servo: no correction at the target, faster when the ring is
    /// full, slower when it is empty, always clamped.
    #[test]
    fn the_servo_pulls_the_rate_towards_the_ring_target() {
        assert_eq!(servo_correction(512, 512, MAX_RATE_CORRECTION), 1.0);
        let fuller = servo_correction(2048, 512, MAX_RATE_CORRECTION);
        assert!(fuller > 1.0, "a full ring must be consumed faster");
        assert!(fuller <= 1.0 + MAX_RATE_CORRECTION);
        let emptier = servo_correction(0, 512, MAX_RATE_CORRECTION);
        assert!(emptier < 1.0, "an empty ring must be consumed slower");
        assert!(emptier >= 1.0 - MAX_RATE_CORRECTION);
        // Degenerate inputs are no correction, not a division by zero.
        assert_eq!(servo_correction(10, 0, MAX_RATE_CORRECTION), 1.0);
        assert_eq!(servo_correction(10, 10, 0.0), 1.0);
        assert_eq!(servo_correction(10, 10, f64::NAN), 1.0);
    }

    /// A correction really changes how much input is consumed over a run, and
    /// it is clamped: the stream never speeds up or slows down absurdly.
    #[test]
    fn a_rate_correction_changes_the_consumption_and_is_clamped() {
        let run = |correction: f64| {
            let mut source = Source::new((0..5000).map(|i| [i as f32, 0.0]).collect());
            let mut resampler = LinearResampler::new(48_000, 48_000);
            resampler.set_rate_correction(correction);
            // Long enough that the fractional phase accumulates into whole
            // extra pulls; in a short run the leftover fraction hides it.
            for _ in 0..1000 {
                resampler.next_frame(&mut || source.pull());
            }
            source.index
        };
        let nominal = run(1.0);
        assert!(
            run(1.01) > nominal,
            "a faster servo must consume more input"
        );
        assert!(
            run(0.99) < nominal,
            "a slower servo must consume less input"
        );

        let mut resampler = LinearResampler::new(48_000, 48_000);
        resampler.set_rate_correction(10.0);
        assert_eq!(resampler.rate_correction(), 1.0 + MAX_RATE_CORRECTION);
        resampler.set_rate_correction(f64::NAN);
        assert_eq!(resampler.rate_correction(), 1.0, "a NaN is no correction");
    }

    #[test]
    fn a_dry_input_holds_the_last_frame_instead_of_clicking() {
        let mut source = Source::new(vec![[0.25, 0.25]]);
        let mut resampler = LinearResampler::new(48_000, 48_000);
        assert_eq!(resampler.next_frame(&mut || source.pull()), [0.25, 0.25]);
        // The source is empty now; the held frame repeats.
        assert_eq!(resampler.next_frame(&mut || source.pull()), [0.25, 0.25]);
    }

    #[test]
    fn stereo_lands_in_the_first_two_channels_and_the_rest_is_silence() {
        let format = DeviceFormat {
            channels: 4,
            sample_rate: 48_000,
            sample_kind: SampleKind::F32,
        };
        let mut bytes = [1u8; 16];
        let written = encode_frame(&mut bytes, [0.5, -0.5], format);
        assert_eq!(written, 16);
        let read =
            |offset: usize| f32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
        assert_eq!(read(0), 0.5);
        assert_eq!(read(4), -0.5);
        assert_eq!(read(8), 0.0);
        assert_eq!(read(12), 0.0);
    }

    #[test]
    fn a_mono_device_hears_both_sides_averaged() {
        let format = DeviceFormat {
            channels: 1,
            sample_rate: 48_000,
            sample_kind: SampleKind::F32,
        };
        let mut bytes = [0u8; 4];
        encode_frame(&mut bytes, [0.5, -0.5], format);
        assert_eq!(f32::from_le_bytes(bytes), 0.0);
        encode_frame(&mut bytes, [1.0, 0.0], format);
        assert_eq!(f32::from_le_bytes(bytes), 0.5);
    }

    /// A short destination buffer must not panic the device thread, and a
    /// non-finite float must reach the device as silence, not as a NaN bit
    /// pattern it would turn into a click.
    #[test]
    fn a_short_buffer_writes_nothing_and_non_finite_floats_are_silence() {
        let format = DeviceFormat {
            channels: 2,
            sample_rate: 48_000,
            sample_kind: SampleKind::F32,
        };
        let mut short = [7u8; 3];
        assert_eq!(encode_frame(&mut short, [1.0, 1.0], format), 0);
        assert_eq!(short, [7u8; 3], "a short buffer must stay untouched");

        let mut bytes = [0u8; 8];
        assert_eq!(
            encode_frame(&mut bytes, [f32::NAN, f32::INFINITY], format),
            8
        );
        assert_eq!(f32::from_le_bytes(bytes[0..4].try_into().unwrap()), 0.0);
        assert_eq!(f32::from_le_bytes(bytes[4..8].try_into().unwrap()), 0.0);
    }

    #[test]
    fn the_integer_conversion_clamps_and_refuses_nan() {
        let format = DeviceFormat {
            channels: 2,
            sample_rate: 48_000,
            sample_kind: SampleKind::I16,
        };
        let read = |bytes: &[u8], channel: usize| {
            i16::from_le_bytes(bytes[channel * 2..channel * 2 + 2].try_into().unwrap())
        };
        let mut bytes = [0u8; 4];
        encode_frame(&mut bytes, [2.0, -2.0], format);
        assert_eq!(read(&bytes, 0), i16::MAX);
        assert_eq!(read(&bytes, 1), -i16::MAX);
        encode_frame(&mut bytes, [f32::NAN, 0.5], format);
        assert_eq!(read(&bytes, 0), 0);
        assert_eq!(read(&bytes, 1), (0.5 * i16::MAX as f32).round() as i16);
    }

    /// A zero-channel format is unusable: the frame size is zero, so the old
    /// `max(1)` stride wrote a frame the format said was empty -- and panicked
    /// on an empty buffer. Nothing is written and the answer is zero.
    #[test]
    fn a_zero_channel_format_writes_nothing() {
        let format = DeviceFormat {
            channels: 0,
            sample_rate: 48_000,
            sample_kind: SampleKind::F32,
        };
        let mut bytes = [0u8; 4];
        assert_eq!(encode_frame(&mut bytes, [1.0, -1.0], format), 0);
        assert_eq!(bytes, [0u8; 4], "no byte may be written");
        assert_eq!(encode_frame(&mut [], [1.0, -1.0], format), 0);
    }
}
