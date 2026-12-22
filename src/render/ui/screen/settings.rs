//! Settings: the categories, the persisted snapshot, the rail and the
//! controls on the panel.

use crate::audio::{AudioGroup, Mixer};

use super::super::focus::NestedRing;
use super::super::locale::Locale;
use super::super::style::{MenuStyle, MenuTheme};
use super::{volume_group_in, MenuCommand, MenuScreen, Screen};

/// The settings screen's categories. One panel is shown at a time and the
/// rail switches between them; every category is a real tab, not a muted
/// label.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsCategory {
    #[default]
    Gameplay,
    Audio,
    Video,
    Controls,
}

impl SettingsCategory {
    pub const ALL: [Self; 4] = [Self::Gameplay, Self::Audio, Self::Video, Self::Controls];

    pub fn name(self) -> &'static str {
        match self {
            Self::Gameplay => "gameplay",
            Self::Audio => "audio",
            Self::Video => "video",
            Self::Controls => "controls",
        }
    }

    /// The item the rail builds this category with.
    pub(crate) fn item_name(self) -> String {
        format!("category_{}", self.name())
    }

    /// The first control inside the panel, when the category has one. The
    /// controls tab is read-only, so it has none.
    pub(crate) fn first_control(self) -> Option<&'static str> {
        match self {
            Self::Gameplay => Some("wave_height"),
            Self::Audio => Some("volume_master"),
            Self::Video => Some("fxaa_toggle"),
            Self::Controls => None,
        }
    }
}

/// The settings the screen owns, in the form a file keeps them.
///
/// Everything here is a choice the player made, not derived state: the
/// language, the sea's height, the two video switches and one volume per
/// audio bus. `serde(default)` means an old file missing a field still loads
/// (the new field keeps its default), which is the direction a settings file
/// should evolve in.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SettingsSnapshot {
    pub locale: Locale,
    pub theme: MenuTheme,
    pub wave_height: f32,
    pub fxaa_enabled: bool,
    pub bloom_enabled: bool,
    /// The compass docks to the top edge instead of the bottom.
    pub compass_at_top: bool,
    /// One volume per bus, named by the bus's own name.
    pub volumes: Vec<(String, f32)>,
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        Self {
            locale: Locale::English,
            theme: MenuTheme::Amber,
            wave_height: 0.5,
            fxaa_enabled: true,
            bloom_enabled: true,
            compass_at_top: false,
            volumes: AudioGroup::ALL
                .iter()
                .map(|group| (group.name().to_string(), 1.0))
                .collect(),
        }
    }
}

impl MenuScreen {
    /// The audio bus table the settings screen edits.
    pub fn mixer(&self) -> &Mixer {
        &self.mixer
    }

    /// The interface language currently shown.
    pub fn locale(&self) -> Locale {
        self.locale
    }

    /// The interface palette currently shown.
    pub fn theme(&self) -> MenuTheme {
        self.theme
    }

    /// The palette as a full style: what every screen builds with.
    pub fn style(&self) -> MenuStyle {
        MenuStyle::themed(self.theme)
    }

    /// Switch the palette. Every screen reads it back from here, so one call
    /// repaints the whole interface.
    pub fn set_theme(&mut self, theme: MenuTheme) {
        self.theme = theme;
    }

    pub fn fxaa_enabled(&self) -> bool {
        self.fxaa_enabled
    }

    pub fn bloom_enabled(&self) -> bool {
        self.bloom_enabled
    }

    /// Whether the HUD compass docks to the top edge.
    pub fn compass_at_top(&self) -> bool {
        self.compass_top
    }

    /// The player's choices, as a file would keep them.
    pub fn settings_snapshot(&self) -> SettingsSnapshot {
        SettingsSnapshot {
            locale: self.locale,
            theme: self.theme,
            wave_height: self.wave_height,
            fxaa_enabled: self.fxaa_enabled,
            bloom_enabled: self.bloom_enabled,
            compass_at_top: self.compass_top,
            volumes: AudioGroup::ALL
                .iter()
                .map(|group| {
                    (
                        group.name().to_string(),
                        self.mixer.settings(*group).volume(),
                    )
                })
                .collect(),
        }
    }

    /// Restore a snapshot, sanitising it: a settings file is user data, and a
    /// hand-edited NaN must become a silent bus, never a full-volume surprise
    /// or a NaN camera (the same rule the mixer itself keeps).
    pub fn apply_settings(&mut self, snapshot: &SettingsSnapshot) {
        self.locale = snapshot.locale;
        self.theme = snapshot.theme;
        if snapshot.wave_height.is_finite() {
            self.wave_height = snapshot.wave_height.clamp(0.0, 1.0);
        }
        self.fxaa_enabled = snapshot.fxaa_enabled;
        self.bloom_enabled = snapshot.bloom_enabled;
        self.compass_top = snapshot.compass_at_top;
        for (name, volume) in &snapshot.volumes {
            if let Some(group) = AudioGroup::ALL.iter().find(|group| group.name() == name) {
                self.mixer.set_volume(*group, *volume);
            }
        }
    }

    pub fn mixer_mut(&mut self) -> &mut Mixer {
        &mut self.mixer
    }

    /// The settings rail as a nested ring: its entries, the open category and
    /// the panel control Down enters.
    pub(super) fn settings_ring(&self) -> NestedRing {
        NestedRing {
            entries: SettingsCategory::ALL
                .iter()
                .map(|category| category.item_name())
                .collect(),
            owner: self.settings_category.item_name(),
            enter: self.settings_category.first_control().map(str::to_string),
        }
    }

    /// Focus the first control of the shown settings category. The category
    /// keeps its last tab, so returning to settings lands where the player
    /// left off.
    pub(super) fn focus_settings_control(&mut self) {
        if let Some(control) = self.settings_category.first_control() {
            self.focus_name(control);
        }
    }

    fn adjust_wave(&mut self, delta: f32) -> Option<MenuCommand> {
        if self.screen != Screen::Settings {
            return None;
        }
        self.ensure_focus();
        if !self.is_wave_slider(self.focus) {
            return None;
        }
        self.wave_height = (self.wave_height + delta).clamp(0.0, 1.0);
        Some(MenuCommand::WaveHeightChanged(self.wave_height))
    }

    /// Left/right on the focused control: the wave slider, a bus volume, or a
    /// row that is a switch (language, compass edge, the video toggles) —
    /// arrows on a switch change it exactly like Enter, which is what a
    /// player expects from a row that has no track to slide.
    pub(super) fn adjust_focused(&mut self, delta: f32) -> Option<MenuCommand> {
        // The pause rows have no track to slide, but left/right on a row is
        // the same "choose it" gesture as Enter in every other list UI.
        if self.screen == Screen::Paused {
            return self.activate(self.focus);
        }
        if self.screen != Screen::Settings {
            return None;
        }
        self.ensure_focus();
        if self.is_wave_slider(self.focus) {
            return self.adjust_wave(delta);
        }
        if let Some(group) = self.volume_group_at(self.focus) {
            let mut settings = self.mixer.settings(group);
            settings.set_volume((settings.volume() + delta).clamp(0.0, 1.0));
            self.mixer.set_volume(group, settings.volume());
            return Some(MenuCommand::GroupVolumeChanged(group));
        }
        let name = self.build_items().get(self.focus)?.name.clone();
        // On the rail, left/right is the same ring step as up/down: moving
        // across categories switches the panel directly, and the highlight
        // stays on the rail entry.
        if name.starts_with("category_") {
            let step = if delta > 0.0 { 1isize } else { -1 };
            let all = SettingsCategory::ALL;
            let at = all
                .iter()
                .position(|category| *category == self.settings_category)
                .unwrap_or(0);
            let next = (at as isize + step).rem_euclid(all.len() as isize) as usize;
            self.settings_category = all[next];
            self.focus_name(&format!("category_{}", self.settings_category.name()));
            return None;
        }
        match name.as_str() {
            "language" | "compass_anchor" | "fxaa_toggle" | "bloom_toggle" | "theme" => {
                self.activate(self.focus)
            }
            _ => None,
        }
    }

    /// The bus a row edits, if the row is a volume slider.
    fn volume_group_at(&self, index: usize) -> Option<AudioGroup> {
        volume_group_in(&self.build_items(), index)
    }
}
