//! The client's sound engine.
//!
//! **CLIENT-SIDE ONLY - NOT CONNECTED TO SERVER CODE**
//!
//! A mixer with named buses, a spatialiser and a bounded voice pool, fed by
//! the events the game already produces. The engine renders interleaved
//! stereo `f32` into whatever [`AudioOutput`] it was given: on Windows that is
//! the real WASAPI render endpoint ([`wasapi`]), drained by its own thread from
//! a bounded ring; when no device can be opened the [`NullOutput`] is used
//! with the reason printed, so nothing pretends to be heard.
//!
//! The buses are the volume contract: every group has its own volume and mute,
//! and the master gain multiplies all of them exactly once. That is what lets
//! a player turn the engines down without silencing the guns.

pub mod engine;
pub mod events;
pub mod resample;
pub mod spatial;
pub mod synth;
#[cfg(windows)]
pub mod wasapi;

pub use engine::{
    AudioEngine, AudioOutput, MixStats, NullOutput, SoundBank, SoundId, SoundSpec, Voice,
};
pub use events::sounds_for_event;
pub use spatial::{attenuation, equal_power_pan, Listener};
pub use synth::ProceduralBank;

/// The rate the mixer renders at: the procedural bank's rate, stated once.
/// A real device may run at another rate; [`resample`] adapts to it.
pub const SAMPLE_RATE: u32 = synth::SYNTH_SAMPLE_RATE;

/// The best output this platform offers right now.
///
/// Windows opens the default WASAPI render endpoint; every other platform, and
/// a Windows run whose device cannot be opened, gets the null device with the
/// reason printed. Nothing ever pretends a sound was heard.
pub fn default_output() -> Box<dyn AudioOutput> {
    #[cfg(windows)]
    {
        match wasapi::WasapiOutput::open() {
            Ok(output) => return Box::new(output),
            Err(reason) => eprintln!(
                "[audio] WASAPI unavailable ({reason}); using the null device — nothing is heard"
            ),
        }
    }
    Box::new(NullOutput)
}

use std::collections::HashMap;

/// One mixing bus. Groups are the unit the player tunes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioGroup {
    Master,
    Ui,
    Music,
    Ambience,
    Sfx,
    Engine,
    Water,
    Weapons,
    Voice,
    Chat,
}

impl AudioGroup {
    /// Every bus, master first, in the order a settings screen lists them.
    pub const ALL: [Self; 10] = [
        Self::Master,
        Self::Ui,
        Self::Music,
        Self::Ambience,
        Self::Sfx,
        Self::Engine,
        Self::Water,
        Self::Weapons,
        Self::Voice,
        Self::Chat,
    ];

    /// The name a settings row shows.
    pub fn name(self) -> &'static str {
        match self {
            Self::Master => "master",
            Self::Ui => "ui",
            Self::Music => "music",
            Self::Ambience => "ambience",
            Self::Sfx => "sfx",
            Self::Engine => "engine",
            Self::Water => "water",
            Self::Weapons => "weapons",
            Self::Voice => "voice",
            Self::Chat => "chat",
        }
    }
}

/// Volume and mute of one bus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroupSettings {
    volume: f32,
    muted: bool,
}

impl Default for GroupSettings {
    fn default() -> Self {
        Self {
            volume: 1.0,
            muted: false,
        }
    }
}

impl GroupSettings {
    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Set the volume. Unusable values are silence, never a full-volume
    /// surprise: a NaN from a settings file must not blast the master bus.
    pub fn set_volume(&mut self, volume: f32) {
        self.volume = if volume.is_finite() {
            volume.clamp(0.0, 1.0)
        } else {
            0.0
        };
    }

    pub fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
    }

    fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            self.volume
        }
    }
}

/// The bus table.
#[derive(Debug, Clone)]
pub struct Mixer {
    groups: HashMap<AudioGroup, GroupSettings>,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        let mut groups = HashMap::new();
        for group in AudioGroup::ALL {
            groups.insert(group, GroupSettings::default());
        }
        Self { groups }
    }

    pub fn settings(&self, group: AudioGroup) -> GroupSettings {
        self.groups.get(&group).copied().unwrap_or_default()
    }

    pub fn set_volume(&mut self, group: AudioGroup, volume: f32) {
        self.groups.entry(group).or_default().set_volume(volume);
    }

    pub fn set_muted(&mut self, group: AudioGroup, muted: bool) {
        self.groups.entry(group).or_default().set_muted(muted);
    }

    /// The gain a voice on `group` is mixed with: the group's own volume
    /// times the master's, exactly once.
    pub fn gain(&self, group: AudioGroup) -> f32 {
        let master = self.settings(AudioGroup::Master).gain();
        if group == AudioGroup::Master {
            return master;
        }
        master * self.settings(group).gain()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_master_multiplies_every_group_once() {
        let mut mixer = Mixer::new();
        assert_eq!(mixer.gain(AudioGroup::Weapons), 1.0);
        mixer.set_volume(AudioGroup::Weapons, 0.5);
        assert_eq!(mixer.gain(AudioGroup::Weapons), 0.5);
        mixer.set_volume(AudioGroup::Master, 0.5);
        assert_eq!(mixer.gain(AudioGroup::Weapons), 0.25);
        assert_eq!(mixer.gain(AudioGroup::Ui), 0.5);
    }

    #[test]
    fn muting_a_group_or_the_master_silences_it() {
        let mut mixer = Mixer::new();
        mixer.set_muted(AudioGroup::Chat, true);
        assert_eq!(mixer.gain(AudioGroup::Chat), 0.0);
        assert_eq!(mixer.gain(AudioGroup::Ui), 1.0);
        mixer.set_muted(AudioGroup::Master, true);
        assert_eq!(mixer.gain(AudioGroup::Ui), 0.0);
    }

    #[test]
    fn unusable_volumes_are_silence_not_full_volume() {
        let mut settings = GroupSettings::default();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            settings.set_volume(bad);
            assert_eq!(settings.volume(), 0.0, "{bad} became a volume");
        }
        settings.set_volume(3.0);
        assert_eq!(settings.volume(), 1.0);
        settings.set_volume(-1.0);
        assert_eq!(settings.volume(), 0.0);
    }
}
