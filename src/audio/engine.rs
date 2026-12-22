//! The voice pool and the mix loop.

use glam::Vec3;

use super::spatial::{attenuation, equal_power_pan, Listener};
use super::{AudioGroup, Mixer};

/// An id into the sound bank. Numbers are the bank's vocabulary, not the
/// engine's.
pub type SoundId = u16;

/// How close a positional sound stays at full volume.
pub const DEFAULT_MIN_DISTANCE: f32 = 8.0;
/// How far a positional sound is heard at all.
pub const DEFAULT_MAX_DISTANCE: f32 = 2_000.0;

/// A request to play one sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoundSpec {
    pub id: SoundId,
    pub group: AudioGroup,
    /// `None` is a non-positional sound (UI, music, chat).
    pub position: Option<Vec3>,
    pub gain: f32,
    /// Higher wins a voice when the pool is full.
    pub priority: u8,
    pub looping: bool,
}

impl SoundSpec {
    pub fn new(id: SoundId, group: AudioGroup) -> Self {
        Self {
            id,
            group,
            position: None,
            gain: 1.0,
            priority: 0,
            looping: false,
        }
    }

    pub fn at(mut self, position: Vec3) -> Self {
        self.position = Some(position);
        self
    }

    pub fn with_gain(mut self, gain: f32) -> Self {
        self.gain = gain;
        self
    }

    pub fn with_priority(mut self, priority: u8) -> Self {
        self.priority = priority;
        self
    }

    pub fn looping(mut self) -> Self {
        self.looping = true;
        self
    }

    /// Clamp the fields the mix loop multiplies by.
    fn sanitized(mut self) -> Self {
        self.gain = if self.gain.is_finite() {
            self.gain.clamp(0.0, 4.0)
        } else {
            0.0
        };
        self
    }
}

/// Where sample data comes from. The engine never owns assets.
pub trait SoundBank {
    /// One mono sample of `id` at `index`; silence past the end is honest.
    fn sample(&self, id: SoundId, index: usize) -> f32;
    /// Length in samples; 0 means the sound is missing and is not played.
    fn length(&self, id: SoundId) -> usize;
}

/// Device-side counters, for the outputs that have a device to count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputStats {
    /// Frames the output dropped because the producer outran the device.
    pub dropped_frames: u64,
    /// Input pulls that found nothing to play (the device starved).
    pub underrun_pulls: u64,
}

/// An output device. `submit` receives interleaved stereo `f32`.
pub trait AudioOutput {
    fn submit(&mut self, samples: &[f32]);

    /// Device counters, `None` for an output with nothing to count (the null
    /// device discards by design; a real one reports its drops and starvations).
    fn stats(&self) -> Option<OutputStats> {
        None
    }
}

/// The honest device while no audio backend is wired: it discards.
///
/// The engine still runs, mixes and is tested through it; nothing pretends a
/// sound was heard.
pub struct NullOutput;

impl AudioOutput for NullOutput {
    fn submit(&mut self, _samples: &[f32]) {}
}

/// One playing sound.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Voice {
    pub spec: SoundSpec,
    cursor: usize,
}

impl Voice {
    /// Sample index this voice will read next.
    pub fn cursor(&self) -> usize {
        self.cursor
    }
}

/// Counters a diagnostics line can read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MixStats {
    pub frames: u64,
    pub started: u64,
    pub dropped: u64,
    pub stolen: u64,
    pub finished: u64,
}

/// The mixer: a bus table, a listener, a voice pool and a sample bank.
pub struct AudioEngine {
    mixer: Mixer,
    listener: Listener,
    bank: Box<dyn SoundBank>,
    output: Box<dyn AudioOutput>,
    voices: Vec<Voice>,
    max_voices: usize,
    stats: MixStats,
}

impl AudioEngine {
    pub fn new(bank: Box<dyn SoundBank>, output: Box<dyn AudioOutput>) -> Self {
        Self::with_max_voices(bank, output, 64)
    }

    /// A pool of `max_voices`; zero is clamped to one, because a pool that
    /// can hold nothing would silently refuse every sound.
    pub fn with_max_voices(
        bank: Box<dyn SoundBank>,
        output: Box<dyn AudioOutput>,
        max_voices: usize,
    ) -> Self {
        Self {
            mixer: Mixer::new(),
            listener: Listener::default(),
            bank,
            output,
            voices: Vec::new(),
            max_voices: max_voices.max(1),
            stats: MixStats::default(),
        }
    }

    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    pub fn mixer_mut(&mut self) -> &mut Mixer {
        &mut self.mixer
    }

    pub fn set_listener(&mut self, listener: Listener) {
        self.listener = listener.sanitized();
    }

    pub fn listener(&self) -> Listener {
        self.listener
    }

    pub fn stats(&self) -> MixStats {
        self.stats
    }

    /// The device's own counters, when the output has a device.
    pub fn output_stats(&self) -> Option<OutputStats> {
        self.output.stats()
    }

    pub fn voice_count(&self) -> usize {
        self.voices.len()
    }

    /// Ask for one sound. Returns whether it is playing.
    ///
    /// A full pool gives up its lowest-priority voice to a strictly higher
    /// one; anything else is refused and counted, never silently dropped.
    pub fn play(&mut self, spec: SoundSpec) -> bool {
        if spec.position.is_some_and(|position| !position.is_finite()) {
            // A sound at an impossible place is refused, not played at the
            // origin: the rest of the tree refuses non-finite transforms the
            // same way.
            self.stats.dropped += 1;
            return false;
        }
        let spec = spec.sanitized();
        if self.bank.length(spec.id) == 0 {
            self.stats.dropped += 1;
            return false;
        }
        if self.voices.len() < self.max_voices {
            self.voices.push(Voice { spec, cursor: 0 });
            self.stats.started += 1;
            return true;
        }
        let victim = self
            .voices
            .iter()
            .enumerate()
            .min_by_key(|(index, voice)| (voice.spec.priority, *index))
            .map(|(index, voice)| (index, voice.spec.priority));
        match victim {
            Some((index, priority)) if spec.priority > priority => {
                self.voices[index] = Voice { spec, cursor: 0 };
                self.stats.stolen += 1;
                self.stats.started += 1;
                true
            }
            _ => {
                self.stats.dropped += 1;
                false
            }
        }
    }

    /// Render `frames` stereo frames and hand them to the output.
    ///
    /// A short buffer mixes only the frames it can hold (the count is in
    /// `stats`): refusing to make a sound is worse than making fewer, and the
    /// audio callback must never panic.
    pub fn mix(&mut self, frames: usize, out: &mut [f32]) {
        let frames = frames.min(out.len() / 2);
        let needed = frames * 2;
        out[..needed].fill(0.0);
        let listener = self.listener;
        for index in 0..self.voices.len() {
            let spec = self.voices[index].spec;
            let gain = spec.gain * self.mixer.gain(spec.group);
            let (left, right) = match spec.position {
                Some(position) => {
                    let offset = position - listener.position;
                    let level =
                        attenuation(offset.length(), DEFAULT_MIN_DISTANCE, DEFAULT_MAX_DISTANCE);
                    let (pan_left, pan_right) = equal_power_pan(offset, listener);
                    (pan_left * level * gain, pan_right * level * gain)
                }
                None => (gain, gain),
            };
            // A silent voice (muted bus, zero gain, out of earshot) still
            // ages: skipping it entirely froze its cursor, so a one-shot
            // sound in a muted group never finished and held its pool slot
            // forever.
            let silent = left == 0.0 && right == 0.0;
            let length = self.bank.length(spec.id);
            let mut cursor = self.voices[index].cursor;
            for frame in 0..frames {
                if !silent {
                    let sample = self.bank.sample(spec.id, cursor);
                    out[frame * 2] += sample * left;
                    out[frame * 2 + 1] += sample * right;
                }
                cursor += 1;
                if cursor >= length {
                    if spec.looping {
                        cursor = 0;
                    } else {
                        break;
                    }
                }
            }
            self.voices[index].cursor = cursor;
        }

        let before = self.voices.len();
        {
            let bank = &*self.bank;
            self.voices
                .retain(|voice| voice.spec.looping || voice.cursor < bank.length(voice.spec.id));
        }
        self.stats.finished += (before - self.voices.len()) as u64;

        // The last-resort limiter. Voice gains are chosen to stay under one;
        // a hundred of them adding up is exactly when a hard clip is the
        // honest answer rather than wrapping or blowing the ears out.
        for sample in &mut out[..needed] {
            *sample = sample.clamp(-1.0, 1.0);
        }
        self.output.submit(&out[..needed]);
        self.stats.frames += frames as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A bank whose every sample is full-scale: amplitudes in the output are
    /// then exactly the gains, which is what the assertions are about.
    struct ConstantBank {
        length: usize,
    }

    impl SoundBank for ConstantBank {
        fn sample(&self, _id: SoundId, index: usize) -> f32 {
            if index < self.length {
                1.0
            } else {
                0.0
            }
        }

        fn length(&self, _id: SoundId) -> usize {
            self.length
        }
    }

    /// Captures what the engine submitted, shared with the test.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<f32>>>);

    impl AudioOutput for Captured {
        fn submit(&mut self, samples: &[f32]) {
            self.0
                .lock()
                .expect("capture lock")
                .extend_from_slice(samples);
        }
    }

    fn engine(max_voices: usize) -> (AudioEngine, Captured) {
        let captured = Captured::default();
        let engine = AudioEngine::with_max_voices(
            Box::new(ConstantBank { length: 4 }),
            Box::new(captured.clone()),
            max_voices,
        );
        (engine, captured)
    }

    fn rendered(captured: &Captured) -> Vec<f32> {
        captured.0.lock().expect("capture lock").clone()
    }

    #[test]
    fn a_plain_ui_sound_reaches_the_output() {
        let (mut engine, captured) = engine(8);
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Ui)));
        let mut out = [0.0f32; 8];
        engine.mix(4, &mut out);
        assert_eq!(rendered(&captured), vec![1.0; 8]);
        assert_eq!(engine.stats().started, 1);
    }

    #[test]
    fn the_group_volume_scales_the_mix() {
        let (mut engine, captured) = engine(8);
        engine.mixer_mut().set_volume(AudioGroup::Ui, 0.5);
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Ui)));
        let mut out = [0.0f32; 8];
        engine.mix(4, &mut out);
        assert!(rendered(&captured)
            .iter()
            .all(|sample| (sample - 0.5).abs() < 1e-6));
    }

    #[test]
    fn a_positional_sound_is_attenuated_and_panned() {
        let (mut engine, captured) = engine(8);
        let listener = Listener::default();
        let right = listener.right();
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Weapons).at(right * 100.0)));
        let mut out = [0.0f32; 8];
        engine.mix(4, &mut out);
        let samples = rendered(&captured);
        let left = samples[0];
        let right_gain = samples[1];
        assert!(
            right_gain > 0.8,
            "the right ear must hear a right source: {right_gain}"
        );
        assert!(left < 0.1, "the left ear must barely hear it: {left}");
        assert!(right_gain <= 1.0);
    }

    #[test]
    fn the_voice_pool_steals_only_for_a_higher_priority() {
        let (mut engine, _captured) = engine(1);
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Sfx)));
        assert!(
            !engine.play(SoundSpec::new(2, AudioGroup::Sfx)),
            "an equal priority must not steal"
        );
        assert!(engine.play(SoundSpec::new(3, AudioGroup::Weapons).with_priority(5)));
        assert_eq!(engine.stats().stolen, 1);
        assert_eq!(engine.stats().dropped, 1);
        assert_eq!(engine.voice_count(), 1);
    }

    #[test]
    fn a_finished_sound_retires_and_a_looping_one_stays() {
        let (mut engine, _captured) = engine(8);
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Sfx)));
        let mut out = [0.0f32; 16];
        engine.mix(8, &mut out);
        assert_eq!(engine.voice_count(), 0, "a four-sample sound is over");
        assert_eq!(engine.stats().finished, 1);

        assert!(engine.play(SoundSpec::new(1, AudioGroup::Sfx).looping()));
        engine.mix(8, &mut out);
        assert_eq!(engine.voice_count(), 1, "a loop never retires by itself");
    }

    #[test]
    fn a_sound_with_no_samples_is_refused() {
        let captured = Captured::default();
        let mut engine = AudioEngine::new(Box::new(ConstantBank { length: 0 }), Box::new(captured));
        assert!(!engine.play(SoundSpec::new(1, AudioGroup::Ui)));
        assert_eq!(engine.stats().dropped, 1);
    }

    #[test]
    fn an_impossible_position_is_refused() {
        let (mut engine, _captured) = engine(8);
        assert!(
            !engine.play(SoundSpec::new(1, AudioGroup::Weapons).at(Vec3::new(f32::NAN, 0.0, 0.0)))
        );
        assert_eq!(engine.voice_count(), 0);
    }

    #[test]
    fn the_last_resort_limiter_keeps_the_output_in_range() {
        let (mut engine, captured) = engine(64);
        for _ in 0..32 {
            assert!(engine.play(SoundSpec::new(1, AudioGroup::Master)));
        }
        let mut out = [0.0f32; 8];
        engine.mix(4, &mut out);
        assert!(rendered(&captured)
            .iter()
            .all(|sample| (-1.0..=1.0).contains(sample)));
    }

    /// A voice that is inaudible now (muted bus) must still run out: the
    /// cursor used to freeze at zero gain and the slot was never freed.
    #[test]
    fn a_muted_voice_still_finishes_its_samples() {
        let (mut engine, _captured) = engine(8);
        engine.mixer_mut().set_muted(AudioGroup::Sfx, true);
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Sfx)));
        let mut out = [0.0f32; 16];
        engine.mix(8, &mut out);
        assert_eq!(engine.voice_count(), 0, "a muted sound must retire");
        assert_eq!(engine.stats().finished, 1);
    }

    #[test]
    fn a_short_buffer_mixes_what_fits_and_says_so() {
        let (mut engine, _captured) = engine(8);
        assert!(engine.play(SoundSpec::new(1, AudioGroup::Sfx)));
        let mut out = [0.0f32; 3]; // one frame plus a stray sample
        engine.mix(8, &mut out);
        assert_eq!(engine.stats().frames, 1);
    }
}
