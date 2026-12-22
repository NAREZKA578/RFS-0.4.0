//! Engineering commands: compartment access, pumps, bulkhead and hull seals.

use super::*;
use crate::compartment::Compartment;
use rfs_core::entity::EntityId;

impl Ship {
    pub fn get_compartment(&self, comp_id: EntityId) -> Option<&Compartment> {
        self.compartments.get(&comp_id)
    }

    pub fn get_compartment_mut(&mut self, comp_id: EntityId) -> Option<&mut Compartment> {
        self.compartments.get_mut(&comp_id)
    }

    // Bug №157: engineering controls previously had no Ship API — the
    // Pump/Repair/Extinguish/Open/Seal commands and station interactions fell
    // into `_ => {}` and did nothing. These are the real implementations.

    /// Bug №668: the pump is written through the Compartment API, not by
    /// reaching into the state map from the side. Both direct and toggle
    /// paths share the same helpers.
    pub fn set_compartment_pump(&self, compartment_id: EntityId, active: bool) -> bool {
        let Some(comp) = self.compartments.get(&compartment_id) else {
            return false;
        };
        let mut state = self.state.write();
        match state.compartment_states.get_mut(&compartment_id) {
            Some(cs) => {
                if active {
                    comp.activate_pump(cs);
                } else {
                    comp.deactivate_pump(cs);
                }
                true
            }
            // Scan finding: this used to return silently, so the command path
            // acked a pump that does not exist.
            None => false,
        }
    }

    pub fn toggle_compartment_pump(&self, compartment_id: EntityId) -> bool {
        let Some(comp) = self.compartments.get(&compartment_id) else {
            return false;
        };
        let mut state = self.state.write();
        match state.compartment_states.get_mut(&compartment_id) {
            Some(cs) => {
                let was_active = cs.pump_active;
                if was_active {
                    comp.deactivate_pump(cs);
                } else {
                    comp.activate_pump(cs);
                }
                !was_active
            }
            None => false,
        }
    }

    /// Resolve a pump station id to the compartment it sits in and toggle the
    /// pump of that compartment.
    pub fn toggle_station_pump(&self, station_id: EntityId) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        self.toggle_compartment_pump(station.compartment_id())
    }

    /// Resolve a pump station id to its compartment and set the pump on/off.
    /// Returns whether the pump was really written: an unknown station or a
    /// station whose compartment has no live state must refuse, not ack.
    pub fn set_station_pump(&self, station_id: EntityId, active: bool) -> bool {
        let Some(station) = self.stations.get(&station_id) else {
            return false;
        };
        self.set_compartment_pump(station.compartment_id(), active)
    }

    pub fn set_bulkhead_seal(&self, bulkhead_id: EntityId, sealed: bool) -> bool {
        let mut state = self.state.write();
        // Bug №1034: the stock classes author the same hole on both sides, so
        // one bulkhead has two records with different ids. They are one hole:
        // sealing one record while the other stays open would write a seal the
        // water model does not read. Resolve the hole(s) first, then set every
        // record of them.
        let ordered = |a: u64, b: u64| if a < b { (a, b) } else { (b, a) };
        let mut holes: Vec<(u64, u64)> = Vec::new();
        for (cid, cs) in state.compartment_states.iter() {
            for b in &cs.bulkhead_states {
                if b.entity_id == bulkhead_id && !b.connects_to.is_nil() {
                    holes.push(ordered(cid.0, b.connects_to.0));
                }
            }
        }
        if holes.is_empty() {
            return false;
        }
        if sealed {
            // A destroyed bulkhead is a hole, not a door: setting the seal bit
            // changes nothing the water model reads, so reporting success
            // would ack a command with no effect (scan finding). One destroyed
            // record is enough - the flooding merge treats the hole as
            // destroyed if ANY side says so.
            let destroyed = state.compartment_states.iter().any(|(cid, cs)| {
                cs.bulkhead_states.iter().any(|b| {
                    b.is_destroyed
                        && (b.entity_id == bulkhead_id
                            || (!b.connects_to.is_nil()
                                && holes.contains(&ordered(cid.0, b.connects_to.0))))
                })
            });
            if destroyed {
                return false;
            }
        }
        for (cid, cs) in state.compartment_states.iter_mut() {
            for b in cs.bulkhead_states.iter_mut() {
                if b.entity_id == bulkhead_id
                    || (!b.connects_to.is_nil() && holes.contains(&ordered(cid.0, b.connects_to.0)))
                {
                    b.is_sealed = sealed;
                }
            }
        }
        drop(state);
        // The damage graph is a second copy of the same hole; leaving its twin
        // edge open would let the two models disagree (scan finding).
        for (a, b) in &holes {
            self.damage_system.set_bulkhead_seal_between(
                EntityId::new(*a),
                EntityId::new(*b),
                sealed,
            );
        }
        true
    }

    /// Bug №668: the compartment-level seal existed as methods with no
    /// caller; the bulkhead seal was live but a breached compartment's own
    /// `is_sealed` flag (which decides whether it keeps taking water at all)
    /// was unreachable from the command path. The new command drives the
    /// same helpers: `Compartment::seal` / `unseal`.
    ///
    /// Returns whether anything was set: an unknown compartment is the only
    /// refusal.
    pub fn set_compartment_seal(&self, compartment_id: EntityId, sealed: bool) -> bool {
        let Some(comp) = self.compartments.get(&compartment_id) else {
            return false;
        };
        let mut state = self.state.write();
        match state.compartment_states.get_mut(&compartment_id) {
            Some(cs) => {
                if sealed {
                    comp.seal(cs);
                } else {
                    comp.unseal(cs);
                }
                true
            }
            None => false,
        }
    }
}
