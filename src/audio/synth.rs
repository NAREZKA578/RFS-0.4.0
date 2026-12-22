//! A deterministic placeholder sound bank.
//!
//! The engine needs a bank and the repository ships no audio assets. This is
//! the honest stand-in: one short, decaying tone per sound id, derived from
//! the id alone, so the whole path is audible the moment an output device is
//! wired and tests can reason about it without a device.

use super::engine::{SoundBank, SoundId};

/// The sample rate every generated tone is expressed at.
pub const SYNTH_SAMPLE_RATE: u32 = 48_000;

/// One decaying sine per id: 250 ms, a frequency that rises with the id, and
/// a squared fade to exactly zero.
#[derive(Debug, Clone, Copy)]
pub struct ProceduralBank {
    sample_rate: u32,
}

impl Default for ProceduralBank {
    fn default() -> Self {
        Self {
            sample_rate: SYNTH_SAMPLE_RATE,
        }
    }
}

impl ProceduralBank {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            sample_rate: sample_rate.max(1),
        }
    }

    /// The pitch of one id, in hertz.
    pub fn frequency(id: SoundId) -> f32 {
        180.0 + id as f32 * 37.0
    }
}

impl SoundBank for ProceduralBank {
    fn sample(&self, id: SoundId, index: usize) -> f32 {
        let length = self.length(id);
        if index >= length {
            return 0.0;
        }
        let t = index as f32 / self.sample_rate as f32;
        let envelope = 1.0 - index as f32 / length as f32;
        (std::f32::consts::TAU * Self::frequency(id) * t).sin() * envelope * envelope
    }

    fn length(&self, id: SoundId) -> usize {
        if id == 0 {
            0
        } else {
            (self.sample_rate as usize / 4).max(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bank_is_deterministic_and_fades_to_zero() {
        let bank = ProceduralBank::default();
        let second = ProceduralBank::default();
        let length = bank.length(1);
        assert_eq!(length, SYNTH_SAMPLE_RATE as usize / 4);
        for index in [0, 1, length / 2, length - 1] {
            // Determinism across instances: comparing a value with itself
            // would assert nothing.
            assert_eq!(bank.sample(1, index), second.sample(1, index));
        }
        assert!(
            bank.sample(1, length - 1).abs() < 0.01,
            "the envelope must end near zero, got {}",
            bank.sample(1, length - 1)
        );
        assert_eq!(bank.sample(1, length), 0.0, "past the end is silence");
    }

    #[test]
    fn id_zero_is_silent_and_distinct_ids_differ() {
        let bank = ProceduralBank::default();
        assert_eq!(bank.length(0), 0);
        assert_eq!(bank.sample(0, 0), 0.0);
        assert_ne!(bank.sample(1, 10), bank.sample(2, 10));
    }
}
