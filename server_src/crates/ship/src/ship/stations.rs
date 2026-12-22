//! Station access, manning, aiming, firing and repair.

use super::*;
use crate::station::{DefaultBehavior, FireResult, Station};
use rfs_core::entity::EntityId;

impl Ship {
    pub fn get_station(&self, station_id: EntityId) -> Option<&Station> {
        self.stations.get(&station_id)
    }

    pub fn get_station_mut(&mut self, station_id: EntityId) -> Option<&mut Station> {
        self.stations.get_mut(&station_id)
    }

    pub fn occupy_station(&self, station_id: EntityId, player_id: EntityId) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        let mut state = self.state.write();
        // Invariant: one player — one station. Reject if the player already
        // occupies any station (prevents N-station hold + ghost states).
        if state
            .station_states
            .values()
            .any(|s| s.occupant == Some(player_id))
        {
            return false;
        }
        let Some(station_state) = state.station_states.get_mut(&station_id) else {
            return false;
        };
        if !station.can_occupy(station_state) {
            return false;
        }
        // Bug №58: occupancy must NOT resurrect a station's operational flag
        // (can_occupy already guarantees it is operational). The old
        // unconditional `is_operational = true` undid damage-based deactivation.
        station_state.occupant = Some(player_id);
        true
    }

    pub fn station_angles(&self, station_id: EntityId) -> Option<(f32, f32)> {
        let station = self.stations.get(&station_id)?;
        let state = self.state.read();
        let station_state = state.station_states.get(&station_id)?;
        Some(station.get_angles(station_state))
    }

    pub fn set_station_target_angles(&self, station_id: EntityId, yaw: f32, pitch: f32) {
        let Some(station) = self.stations.get(&station_id) else {
            return;
        };
        let mut state = self.state.write();
        if let Some(station_state) = state.station_states.get_mut(&station_id) {
            station.set_target_angles(station_state, yaw, pitch);
        }
    }

    /// Bug №630: whether the station has finished slewing to the angles
    /// `set_station_target_angles` last requested. An unknown station is
    /// "never aimed" — a deferred shot on it can only end in a deadline, not
    /// in a shot.
    pub fn station_aim_reached(&self, station_id: EntityId) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        let state = self.state.read();
        state
            .station_states
            .get(&station_id)
            .is_some_and(|s| station.aim_reached(s))
    }

    pub fn try_fire_station(
        &self,
        station_id: EntityId,
        ammo_type: Option<u8>,
    ) -> Option<FireResult> {
        let station = self.stations.get(&station_id)?;
        let mut state = self.state.write();
        let station_state = state.station_states.get_mut(&station_id)?;
        station.fire(station_state, ammo_type)
    }

    /// Loads a round of `ammo_type` into `station_id`.
    ///
    /// Returns whether the shell was loaded. `false` covers both an unknown
    /// station and a rejected request (Bug №192: an ammo type that is not a
    /// real shell).
    pub fn reload_station(&self, station_id: EntityId, ammo_type: u8) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        let mut state = self.state.write();
        match state.station_states.get_mut(&station_id) {
            Some(station_state) => station.reload(station_state, ammo_type),
            None => false,
        }
    }

    /// Sets a station's default behavior — `Active` puts the station up,
    /// `Passive` and `Disabled` take it down (distinct only as wire codes
    /// for now; bug №669). The command rule is that the occupant of the
    /// station decides.
    ///
    /// Returns whether anything was set. `false` covers both an unknown
    /// station and a station whose state is missing — a pairing the server
    /// is not supposed to break. Setting an already-set behavior succeeds:
    /// repeat requests are idempotent, not errors.
    pub fn set_station_behavior(&self, station_id: EntityId, behavior: DefaultBehavior) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        let mut state = self.state.write();
        match state.station_states.get_mut(&station_id) {
            Some(station_state) => {
                station.set_default_behavior(station_state, behavior);
                true
            }
            None => false,
        }
    }

    pub fn vacate_station(&self, station_id: EntityId) -> Option<EntityId> {
        let mut state = self.state.write();
        if let Some(station_state) = state.station_states.get_mut(&station_id) {
            // Operational state is decided by health/flooding in update(),
            // so vacating must NOT flip is_operational off — that would
            // permanently block re-occupation.
            station_state.occupant.take()
        } else {
            None
        }
    }

    /// Apply a repair action to a station. Returns whether anything was
    /// applied: `false` is either an unknown station/state or a station still
    /// on its repair cooldown (Bug №633) — callers that need the difference
    /// read `station_repair_cooldown`.
    pub fn repair_station(&self, station_id: EntityId, amount: f32) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        let mut state = self.state.write();
        if let Some(s) = state.station_states.get_mut(&station_id) {
            station.repair(s, amount)
        } else {
            false
        }
    }

    /// Remaining repair cooldown on a post, `None` when the station or its
    /// state does not exist (Bug №633: lets the command path tell "not found"
    /// apart from "on cooldown" honestly).
    pub fn station_repair_cooldown(&self, station_id: EntityId) -> Option<f32> {
        self.state
            .read()
            .station_states
            .get(&station_id)
            .map(|s| s.repair_cooldown)
    }
}
