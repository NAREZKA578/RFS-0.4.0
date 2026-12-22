//! The match's sea and weather: installing them and deriving what every hull
//! samples from them.

use rfs_core::ocean::OceanSpec;
use rfs_core::weather::WeatherState;

use super::TickSystem;

impl TickSystem {
    /// Stage III / 6.3: install the authoritative ocean for every hull in the
    /// match. The tick stamps the shared clock before each physics step, so a
    /// ship spawned later still samples the same wave at the same tick.
    pub fn set_ocean(&mut self, spec: OceanSpec) {
        self.ocean = Some(spec);
    }

    pub fn ocean(&self) -> Option<&OceanSpec> {
        self.ocean.as_ref()
    }

    /// Stage III / 6.4: install the match weather, drawn once by the caller.
    /// The sim never rolls dice on the tick path: the same state is replicated
    /// to every client, so the storm they draw cannot differ from this one.
    pub fn set_weather(&mut self, weather: WeatherState) {
        self.weather = Some(weather.sanitized());
    }

    /// The authoritative weather, when this is a live match.
    pub fn weather(&self) -> Option<WeatherState> {
        self.weather
    }

    /// The sea with the match weather applied. Kept separate from `ocean()`:
    /// the authored spectrum stays inspectable while every hull is integrated
    /// against this effective one. Callers that install a sea must install the
    /// AUTHORED spec: this method applies the match weather exactly once.
    pub fn effective_ocean(&self) -> Option<OceanSpec> {
        let spec = self.ocean.clone()?;
        Some(match self.weather {
            Some(weather) => weather.ocean(&spec),
            None => spec,
        })
    }

    /// Spotting range under the live weather. With no match weather installed
    /// the replay-frozen answer is the caller's base range unchanged.
    pub fn detection_range(&self, base: f32) -> f32 {
        match self.weather {
            Some(weather) => weather.detection_range(base),
            None => base,
        }
    }
}
