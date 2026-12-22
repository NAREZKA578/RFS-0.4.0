//! Damage intake: the blast entry point and the `DamageTarget` view of a ship.

use super::*;
use rfs_core::entity::EntityId;
use rfs_core::math::Vec3f;
use rfs_damage::damage::{CompartmentHit, DamageTarget, StationHit};

impl Ship {
    pub fn apply_damage(&self, damage: f32, position: Vec3f) -> Vec<(EntityId, f32)> {
        let local_pos = {
            let state = self.state.read();
            state.transform.inverse().transform_point(position)
        };
        // Bug №151: the damage graph accumulates per-compartment damage in its
        // parallel world and marks breaches there — but nothing ever copied that
        // back into the ship's own compartment states, so battle damage never
        // made a ship flood. The graph now returns every compartment that just
        // breached; mirror it into the real state so Compartment::update starts
        // the water intake.
        let report = self
            .damage_system
            .apply_damage_to_ship(self, local_pos, damage);
        if !report.breached.is_empty() {
            let mut state = self.state.write();
            for comp_id in &report.breached {
                if let (Some(compartment), Some(cs)) = (
                    self.compartments.get(comp_id),
                    state.compartment_states.get_mut(comp_id),
                ) {
                    compartment.breach(cs);
                }
            }
        }
        // Bug №607: hand back every compartment the blast reached, so an
        // explosive hit can light the one it struck. The impact point alone
        // names no compartment — the hull collision box a shell stops on is far
        // larger than any compartment inside it.
        report.inflicted
    }

    /// Bug №272: record a hit for replication in the ship layer.
    ///
    /// The `ShipHit` event is unreliable by design now (events carry no
    /// state), so the durable copy of "this hull was struck here, along this
    /// normal, in this compartment" has to live in the layer instead. The
    /// simulation calls this where it already knows the world-frame normal and
    /// the compartment, so nothing is recomputed here.
    ///
    /// One entry per ship, overwritten by each new hit: a layer delta is built
    /// by diffing two snapshots, so a per-tick list would need to accumulate
    /// history to stay correct, and the client only needs the latest to draw
    /// the effect.
    pub fn note_hit(
        &self,
        tick: u64,
        position: Vec3f,
        normal: Vec3f,
        compartment: Option<EntityId>,
        damage: f32,
    ) {
        self.state.write().last_hit = Some(HitMark {
            tick,
            position,
            normal,
            compartment,
            damage,
        });
    }

    /// Bug №272: read the pending hit without consuming it.
    pub fn last_hit(&self) -> Option<HitMark> {
        self.state.read().last_hit
    }
}

impl DamageTarget for Ship {
    fn entity_id(&self) -> EntityId {
        self.entity_id
    }

    fn compartment_hits(&self) -> Vec<CompartmentHit> {
        // Scan finding: this walked the HashMap, and `DamageReport.inflicted`
        // inherits that order; `max_by` on equal damage then picked whichever
        // compartment the hasher put last, so an explosive hit could ignite a
        // random one. Canonical id order, like station_states/flooding_load/
        // iter_nodes.
        let mut ids: Vec<EntityId> = self.compartments.keys().copied().collect();
        ids.sort_unstable_by_key(|id| id.0);
        ids.into_iter()
            .filter_map(|id| self.compartments.get(&id))
            .map(|comp| CompartmentHit {
                entity_id: comp.entity_id(),
                name: comp.name().to_string(),
                bounds: comp.bounds(),
                max_water_level: comp.config().max_water_level,
                pump_capacity: comp.pump_capacity(),
            })
            .collect()
    }

    /// Bug №194: stations are reachable by a blast now. They are reported
    /// separately from compartments because they carry no water and no
    /// bulkhead edges, so adding them to the flooding graph would fabricate
    /// capacity for a gun mount.
    fn station_hits(&self) -> Vec<StationHit> {
        self.stations
            .values()
            .map(|st| StationHit {
                entity_id: st.entity_id(),
                name: st.config().compartment_name.clone(),
                bounds: st.bounds(),
            })
            .collect()
    }

    /// The hull box the blast falloff is measured against. `apply_damage`
    /// hands this trait a ship-LOCAL impact point (it inverts the ship
    /// transform first), and the compartment bounds are local too, so the
    /// hull box is the local one around the origin.
    fn hull_bounds(&self) -> Option<rfs_core::math::Bounds> {
        let half = rfs_core::entity::SHIP_HULL_HALF_EXTENTS;
        Some(rfs_core::math::Bounds::new(-half, half))
    }

    fn apply_station_damage(&self, station_id: EntityId, damage: f32, _position: Vec3f) {
        let Some(station) = self.stations.get(&station_id) else {
            return;
        };
        let mut state = self.state.write();
        if let Some(ss) = state.station_states.get_mut(&station_id) {
            station.apply_damage(ss, damage);
        }
    }

    fn apply_health_damage(&self, amount: f32) {
        // NaN/negative guards: NaN damage must not poison health, negative
        // max_health must not panic clamp (min>max).
        if !amount.is_finite() {
            return;
        }
        let max = if self.config.max_health.is_finite() && self.config.max_health > 0.0 {
            self.config.max_health
        } else {
            1.0
        };
        let mut state = self.state.write();
        if !state.health.is_finite() {
            state.health = max;
        }
        state.health = (state.health - amount).clamp(0.0, max);
        // Bug №191: this guard used to be absent, so every further hit on an
        // already-sinking ship reset `sink_timer` to 30. While damage kept
        // landing the timer could never reach zero, `has_sunk` was never set,
        // and the wreck stayed in the simulation forever — colliding,
        // replicating, and keeping its crew aboard. `check_sinking` already had
        // the `!is_sinking` guard; this path did not.
        if state.health <= 0.0 && !state.is_sinking {
            state.is_sinking = true;
            state.sink_timer = 30.0;
        }
    }

    fn apply_compartment_damage(&self, compartment_id: EntityId, damage: f32, position: Vec3f) {
        let Some(compartment) = self.compartments.get(&compartment_id) else {
            return;
        };
        let mut state = self.state.write();
        if let Some(cs) = state.compartment_states.get_mut(&compartment_id) {
            compartment.apply_damage(cs, damage, position);
        }
    }
}
