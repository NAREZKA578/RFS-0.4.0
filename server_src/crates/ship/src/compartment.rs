use rfs_core::entity::{Bounds, CompartmentTemplate, EntityId, Vec3f};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompartmentConfig {
    pub name: String,
    pub local_bounds: Bounds,
    pub max_water_level: f32,
    pub pump_capacity: f32,
    pub connected_compartments: Vec<EntityId>,
    pub bulkheads: Vec<BulkheadState>,
    pub stations: Vec<EntityId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkheadState {
    pub entity_id: EntityId,
    pub connects_to: EntityId,
    pub local_position: Vec3f,
    pub is_sealed: bool,
    pub is_destroyed: bool,
    pub seal_strength: f32,
    pub health: f32,
    pub max_health: f32,
}

impl Default for BulkheadState {
    fn default() -> Self {
        Self {
            entity_id: EntityId::nil(),
            connects_to: EntityId::nil(),
            local_position: Vec3f::ZERO,
            is_sealed: true,
            is_destroyed: false,
            seal_strength: 1000.0,
            health: 1000.0,
            max_health: 1000.0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompartmentState {
    pub water_level: f32,
    pub max_water_level: f32,
    pub is_sealed: bool,
    pub is_breached: bool,
    pub fire_intensity: f32,
    pub pump_active: bool,
    pub pump_capacity: f32,
    pub bulkhead_states: Vec<BulkheadState>,
    pub connected_compartments: Vec<EntityId>,
}

/// A pending water move between two compartments (Bug №90). The ship applies
/// both sides of the transfer so volume is conserved.
///
/// Compatibility API: this belongs to the per-compartment helper model below.
/// The live ship tick runs the shared propagation model
/// (`crate::flooding::advance`) instead.
#[derive(Debug, Clone, Copy)]
pub struct WaterTransfer {
    pub from: EntityId,
    pub to: EntityId,
    pub amount: f32,
}

impl CompartmentState {
    // Bug №727: the thresholds are the one statement in `rfs_damage::graph`,
    // not two literals per file. The comparison form is kept (multiply, not
    // divide) so this file's existing semantics stay byte-for-byte: what was
    // `water_level > max * 0.9` is now `water_level > max * FLOODED_FILL_RATIO`.
    pub fn is_flooded(&self) -> bool {
        // Fill ratio, not `water_level > max * ratio`: with a negative
        // max_water_level, zero water compared greater than the negative
        // threshold and read as flooded while `fill_ratio` answered 0.
        self.fill_ratio() > rfs_damage::graph::FLOODED_FILL_RATIO
    }

    pub fn is_critical(&self) -> bool {
        self.fill_ratio() > rfs_damage::graph::CRITICAL_FILL_RATIO
    }

    pub fn fill_ratio(&self) -> f32 {
        if self.max_water_level > 0.0 {
            self.water_level / self.max_water_level
        } else {
            0.0
        }
    }
}

/// A compartment is a config holder. All mutable state lives in
/// `ShipState::compartment_states` (single source of truth, bug №53):
/// the tick copy is what flooding/fire/pumps mutate, what damage mutates,
/// and what gets replicated.
pub struct Compartment {
    config: CompartmentConfig,
    entity_id: EntityId,
    ship_id: EntityId,
}

impl Compartment {
    pub fn new(
        entity_id: EntityId,
        ship_id: EntityId,
        template: CompartmentTemplate,
        connected: Vec<EntityId>,
        bulkheads: Vec<BulkheadState>,
    ) -> Self {
        Self {
            config: CompartmentConfig {
                name: template.name,
                local_bounds: template.local_bounds,
                max_water_level: template.max_water_level,
                pump_capacity: template.pump_capacity,
                connected_compartments: connected,
                bulkheads,
                stations: template.stations.iter().map(|_| EntityId::new(0)).collect(),
            },
            entity_id,
            ship_id,
        }
    }

    pub fn entity_id(&self) -> EntityId {
        self.entity_id
    }

    pub fn ship_id(&self) -> EntityId {
        self.ship_id
    }

    pub fn name(&self) -> &str {
        &self.config.name
    }

    pub fn config(&self) -> &CompartmentConfig {
        &self.config
    }

    pub(crate) fn config_mut(&mut self) -> &mut CompartmentConfig {
        &mut self.config
    }

    /// Per-compartment intake / pump / fire decay.
    ///
    /// Compatibility API (Tool/harness): the live ship tick no longer calls
    /// this. Bug №1034 unified the runtime on the shared propagation model
    /// (`crate::flooding::advance`), and this helper is kept only because the
    /// external harness pins its standalone behaviour.
    pub fn update(&self, dt: f32, state: &mut CompartmentState) {
        // Scan finding: dt reached this path unvalidated. NaN slips through
        // `(water + 10*NaN).min(max)` because `f32::min` returns the second
        // operand for NaN, so the compartment filled instantly; a negative
        // step drained water below zero at the pump branch.
        if !dt.is_finite() || dt <= 0.0 {
            return;
        }
        if state.is_breached && !state.is_sealed {
            let intake_rate = 10.0;
            state.water_level = (state.water_level + intake_rate * dt).min(state.max_water_level);
        }

        if state.pump_active && state.water_level > 0.0 {
            let pump_out = state.pump_capacity * dt;
            state.water_level = (state.water_level - pump_out).max(0.0);
        }

        if state.fire_intensity > 0.0 {
            state.fire_intensity = (state.fire_intensity - dt * 0.1).max(0.0);
        }
    }

    /// Bug №90: compute how much water this compartment wants to push into
    /// each open neighbour. The caller applies the transfers to the real map,
    /// so the receiver actually gains what the source loses.
    ///
    /// Compatibility API (Tool/harness): see [`Compartment::update`] — the
    /// live tick uses the propagation model, this stays for the harness.
    pub fn compute_water_spread(
        &self,
        state: &CompartmentState,
        all_compartments: &HashMap<EntityId, CompartmentState>,
        dt: f32,
    ) -> Vec<WaterTransfer> {
        let mut transfers = Vec::new();
        if !dt.is_finite() || dt <= 0.0 {
            return transfers;
        }
        // The budget is the source's own water: every neighbour used to be
        // capped by the FULL level, so two neighbours could each take a full
        // share from one source (scan finding).
        let mut remaining = self.get_water_volume(state);
        if remaining <= 0.0 {
            return transfers;
        }
        for &connected_id in &state.connected_compartments {
            if let Some(other) = all_compartments.get(&connected_id) {
                // The hole may be declared on either side of the pair: a
                // bulkhead is two-way, so looking only at this compartment's
                // list made flow one-way whenever the neighbour authored it.
                let bulkhead = state
                    .bulkhead_states
                    .iter()
                    .find(|b| b.connects_to == connected_id)
                    .or_else(|| {
                        other
                            .bulkhead_states
                            .iter()
                            .find(|b| b.connects_to == self.entity_id)
                    });
                if let Some(bh) = bulkhead {
                    if !bh.is_sealed || bh.is_destroyed {
                        let diff = self.get_fill_ratio(state) - other.fill_ratio();
                        if diff > 0.0 {
                            let flow = diff * 50.0 * dt;
                            // Cap by what the receiver has room for and by
                            // what is left of the source after the transfers
                            // already promised to earlier neighbours.
                            let room = (other.max_water_level - other.water_level).max(0.0);
                            let transfer = flow.min(remaining).min(room);
                            if transfer > 0.0 {
                                remaining -= transfer;
                                transfers.push(WaterTransfer {
                                    from: self.entity_id,
                                    to: connected_id,
                                    amount: transfer,
                                });
                            }
                        }
                    }
                }
            }
        }
        transfers
    }

    /// Bug №90: fire spreads to open neighbours instead of the old dead code
    /// that computed `_spread_chance` and threw it away.
    ///
    /// Compatibility API (Tool/harness): see [`Compartment::update`] — the
    /// live tick uses the propagation model, this stays for the harness.
    pub fn fire_spread(
        &self,
        state: &CompartmentState,
        all_compartments: &HashMap<EntityId, CompartmentState>,
        dt: f32,
    ) -> Vec<(EntityId, f32)> {
        let mut spreads = Vec::new();
        // Bug №198: NaN made this guard false — "burning" — and
        // `(NaN * 0.1 * dt).clamp(0.0, 1.0)` stayed NaN, so unusable
        // intensities would have been handed to every open neighbour.
        let intensity = rfs_damage::unit_or_zero(state.fire_intensity);
        if intensity <= 0.0 {
            return spreads;
        }
        for &connected_id in &state.connected_compartments {
            let Some(other) = all_compartments.get(&connected_id) else {
                continue;
            };
            // Two-way like the water path: the bulkhead may be authored on
            // the neighbour's side.
            let bulkhead = state
                .bulkhead_states
                .iter()
                .find(|b| b.connects_to == connected_id)
                .or_else(|| {
                    other
                        .bulkhead_states
                        .iter()
                        .find(|b| b.connects_to == self.entity_id)
                });
            if let Some(bh) = bulkhead {
                if !bh.is_sealed || bh.is_destroyed {
                    let amount = rfs_damage::unit_or_zero(intensity * 0.1 * dt);
                    if amount > 0.0 {
                        spreads.push((connected_id, amount));
                    }
                }
            }
        }
        spreads
    }

    pub fn breach(&self, state: &mut CompartmentState) {
        state.is_breached = true;
        // Bug №668: the seal/unseal pair is the single way a breached state's
        // open flag is written, so the blast path drives the same helper as
        // the seal command does — not a parallel raw write.
        self.unseal(state);
    }

    pub fn seal(&self, state: &mut CompartmentState) {
        state.is_sealed = true;
    }

    pub fn unseal(&self, state: &mut CompartmentState) {
        state.is_sealed = false;
    }

    pub fn activate_pump(&self, state: &mut CompartmentState) {
        state.pump_active = true;
    }

    pub fn deactivate_pump(&self, state: &mut CompartmentState) {
        state.pump_active = false;
    }

    pub fn set_fire(&self, state: &mut CompartmentState, intensity: f32) {
        // Bug №198: `f32::clamp` returns NaN unchanged, so this stored a NaN
        // intensity. Every `fire_intensity <= 0.0` guard downstream is then
        // false and the compartment reads as burning forever. Refused rather
        // than written as zero, so garbage cannot extinguish live fire either.
        if !intensity.is_finite() {
            return;
        }
        state.fire_intensity = intensity.clamp(0.0, 1.0);
    }

    pub fn extinguish_fire(&self, state: &mut CompartmentState) {
        state.fire_intensity = 0.0;
    }

    pub fn apply_damage(&self, state: &mut CompartmentState, damage: f32, position: Vec3f) {
        // Non-positive damage must not inflate bulkhead health.
        //
        // Bug №197: NaN also passes that guard, and `f32::max` handed back the
        // full health instead of leaving the bulkhead alone.
        let damage = rfs_damage::positive_or_zero(damage);
        if damage <= 0.0 {
            return;
        }
        for bulkhead in &mut state.bulkhead_states {
            let dist = (bulkhead.local_position - position).length();
            if dist < 5.0 {
                bulkhead.health -= damage * (1.0 - dist / 5.0);
                if bulkhead.health <= 0.0 {
                    bulkhead.is_destroyed = true;
                    bulkhead.is_sealed = false;
                }
            }
        }
    }

    /// Bug №668: these two were public getters no one called — the volume
    /// answer belongs to the water-spread path, and the spread path now
    /// reads it here, so the helpers stay off the public surface with one
    /// internal consumer instead.
    fn get_water_volume(&self, state: &CompartmentState) -> f32 {
        state.water_level
    }

    fn get_fill_ratio(&self, state: &CompartmentState) -> f32 {
        state.fill_ratio()
    }

    pub fn bounds(&self) -> Bounds {
        self.config.local_bounds
    }

    /// Stage III / 6.2: where this compartment's water sits in the ship's
    /// local frame. The box fills from the bottom, so the centre of the water
    /// column is halfway up the filled part — not at the middle of an empty
    /// compartment. Z/X are the box centre; Y rises with the fill ratio.
    pub fn water_centroid(&self, state: &CompartmentState) -> Vec3f {
        let bounds = self.config.local_bounds;
        let fill = state.fill_ratio().clamp(0.0, 1.0);
        let center = Vec3f::new(
            (bounds.min.x + bounds.max.x) * 0.5,
            bounds.min.y + (bounds.max.y - bounds.min.y) * fill * 0.5,
            (bounds.min.z + bounds.max.z) * 0.5,
        );
        if center.is_finite() {
            center
        } else {
            // Non-finite authored bounds cannot name a centroid. Zero keeps the
            // hydrostatic integrator finite instead of poisoning every hull.
            Vec3f::ZERO
        }
    }

    pub fn is_breached(&self, state: &CompartmentState) -> bool {
        state.is_breached
    }

    pub fn is_sealed(&self, state: &CompartmentState) -> bool {
        state.is_sealed
    }

    pub fn pump_capacity(&self) -> f32 {
        self.config.pump_capacity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rfs_core::entity::CompartmentTemplate;

    fn empty_state() -> (Compartment, CompartmentState) {
        let template = CompartmentTemplate {
            name: "test".to_string(),
            local_bounds: Bounds::new(Vec3f::ZERO, Vec3f::new(1.0, 1.0, 1.0)),
            max_water_level: 100.0,
            pump_capacity: 10.0,
            connected_compartments: Vec::new(),
            bulkheads: Vec::new(),
            stations: Vec::new(),
        };
        let comp = Compartment::new(
            EntityId::new(1001),
            EntityId::new(1),
            template,
            Vec::new(),
            Vec::new(),
        );
        // A freshly built compartment is born sealed, as `Ship::new` leaves it.
        let state = CompartmentState {
            water_level: 0.0,
            max_water_level: 100.0,
            is_sealed: true,
            is_breached: false,
            fire_intensity: 0.0,
            pump_active: false,
            pump_capacity: 10.0,
            bulkhead_states: Vec::new(),
            connected_compartments: Vec::new(),
        };
        (comp, state)
    }

    /// Bug №668: the blast path must write the open flag through the same
    /// helper the seal command does, not a parallel raw write — otherwise
    /// the two paths can drift apart.
    #[test]
    fn a_breach_opens_the_seal_through_the_unseal_helper() {
        let (comp, mut cs) = empty_state();
        comp.breach(&mut cs);
        assert!(cs.is_breached);
        assert!(!cs.is_sealed, "a breach must stay open to take water");

        comp.seal(&mut cs);
        assert!(cs.is_sealed);
    }

    /// The whole point of the compartment seal: a breached compartment takes
    /// water only while it is open; sealing stops the intake, unsealing lets
    /// it back. This is the compatibility helper's contract (the live tick
    /// runs `crate::flooding::advance`), pinned because Tool/harness still
    /// drives it.
    #[test]
    fn a_sealed_breach_stops_taking_water() {
        let (comp, mut cs) = empty_state();
        comp.breach(&mut cs);

        comp.update(1.0, &mut cs);
        assert_eq!(cs.water_level, 10.0);

        comp.seal(&mut cs);
        comp.update(1.0, &mut cs);
        assert_eq!(cs.water_level, 10.0, "a sealed breach must not take water");

        comp.unseal(&mut cs);
        comp.update(1.0, &mut cs);
        assert_eq!(cs.water_level, 20.0, "opening the seal lets water back in");
    }

    /// The pump helpers are the single way the flag is written, so the
    /// direct and toggle paths in `Ship` share them.
    #[test]
    fn the_pump_helpers_move_one_flag() {
        let (comp, mut cs) = empty_state();
        comp.activate_pump(&mut cs);
        assert!(cs.pump_active);
        comp.deactivate_pump(&mut cs);
        assert!(!cs.pump_active);
    }

    /// Scan finding: `water_level > max_water_level * ratio` read a negative
    /// max as flooded at zero water, contradicting `fill_ratio` (which is 0).
    #[test]
    fn a_negative_max_water_level_is_never_flooded() {
        let cs = CompartmentState {
            water_level: 0.0,
            max_water_level: -10.0,
            is_sealed: false,
            is_breached: false,
            fire_intensity: 0.0,
            pump_active: false,
            pump_capacity: 0.0,
            bulkhead_states: Vec::new(),
            connected_compartments: Vec::new(),
        };
        assert_eq!(cs.fill_ratio(), 0.0);
        assert!(!cs.is_flooded(), "an empty compartment read as flooded");
        assert!(!cs.is_critical());
    }

    /// Scan finding: `update` trusted `dt`. NaN turned into an instant fill
    /// (`f32::min` returns the second operand for NaN) and a negative step
    /// drained the compartment below zero.
    #[test]
    fn a_non_finite_or_negative_step_changes_nothing() {
        let (comp, mut cs) = empty_state();
        comp.breach(&mut cs);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5] {
            comp.update(bad, &mut cs);
            assert_eq!(cs.water_level, 0.0, "dt={bad} moved the water");
        }
        cs.water_level = 5.0;
        cs.pump_active = true;
        comp.update(f32::NAN, &mut cs);
        assert_eq!(cs.water_level, 5.0, "a NaN step ran the pump");
    }

    /// Scan finding: each neighbour was capped by the FULL source level, so
    /// with two neighbours the promised transfers could exceed the source.
    #[test]
    fn the_spread_promises_no_more_than_the_source_holds() {
        let (comp, mut cs) = empty_state();
        let first = EntityId::new(2);
        let second = EntityId::new(3);
        cs.water_level = 60.0;
        cs.max_water_level = 100.0;
        cs.connected_compartments = vec![first, second];
        cs.bulkhead_states = vec![
            BulkheadState {
                connects_to: first,
                is_sealed: false,
                ..Default::default()
            },
            BulkheadState {
                connects_to: second,
                is_sealed: false,
                ..Default::default()
            },
        ];
        let mut all = HashMap::new();
        for id in [first, second] {
            all.insert(
                id,
                CompartmentState {
                    water_level: 0.0,
                    max_water_level: 100.0,
                    ..cs.clone()
                },
            );
        }

        let transfers = comp.compute_water_spread(&cs, &all, 1.0);
        let total: f32 = transfers.iter().map(|t| t.amount).sum();
        assert_eq!(transfers.len(), 2);
        assert!(
            total <= cs.water_level + 1e-4,
            "the spread promised {total} from a source holding {}",
            cs.water_level
        );
        assert!(transfers.iter().all(|t| t.amount > 0.0));

        // A broken step promises nothing at all.
        assert!(comp.compute_water_spread(&cs, &all, f32::NAN).is_empty());
        assert!(comp.compute_water_spread(&cs, &all, -1.0).is_empty());
    }
}
