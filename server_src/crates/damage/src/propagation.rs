//! Flooding/fire model over a [`DamageGraph`].
//!
//! # Authority boundary (Bug №1034)
//!
//! This module is a self-contained simulation over a [`DamageGraph`]:
//! equalisation between compartments, pumps, fire spread, and edge-triggered
//! Flooded/Critical events. Since the 2026-12-19 unification it is what the
//! live ship tick runs: `rfs_ship::flooding::advance` rebuilds the graph from
//! `ShipState::compartment_states`, steps a [`FloodingSimulator`], and writes
//! the result back. The old per-compartment helpers (`Compartment::update`)
//! survive only as a compatibility API for `Tool/harness`.
//!
//! What is shared: the flooded/critical/total-loss thresholds come from
//! [`crate::graph`] constants, and unusable input guards come from
//! [`crate::finite`]. The flow coefficients and the pump model are this
//! module's numbers; the ship crate configures and consumes them instead of
//! keeping a second copy.

use crate::graph::{CompartmentNode, DamageGraph};
use rfs_core::entity::EntityId;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubstanceType {
    Water,
    Fire,
    Smoke,
    Gas,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PropagationConfig {
    pub water_flow_rate: f32,
    pub water_equalization_rate: f32,
    pub fire_spread_rate: f32,
    pub fire_spread_threshold: f32,
    pub smoke_spread_rate: f32,
    pub gas_spread_rate: f32,
    pub max_iterations_per_tick: usize,
}

impl Default for PropagationConfig {
    fn default() -> Self {
        Self {
            water_flow_rate: 50.0,
            water_equalization_rate: 0.1,
            fire_spread_rate: 0.2,
            fire_spread_threshold: 0.3,
            smoke_spread_rate: 10.0,
            gas_spread_rate: 5.0,
            max_iterations_per_tick: 10,
        }
    }
}

pub struct PropagationSystem {
    config: PropagationConfig,
    event_queue: VecDeque<PropagationEvent>,
    // Bug №64: Flooded/Critical were pushed every tick regardless of any
    // change. These track the last emitted state so events only fire on
    // transitions (edge-triggered).
    flooded_known: HashMap<EntityId, bool>,
    critical_known: HashMap<EntityId, bool>,
}

#[derive(Debug, Clone)]
pub struct PropagationEvent {
    pub event_type: PropagationEventType,
    pub source: EntityId,
    pub target: Option<EntityId>,
    pub amount: f32,
    pub substance: SubstanceType,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropagationEventType {
    WaterIntake,
    WaterFlow,
    WaterPumped,
    FireIgnited,
    FireSpread,
    FireExtinguished,
    BulkheadBreached,
    BulkheadSealed,
    BulkheadDestroyed,
    CompartmentFlooded,
    CompartmentCritical,
}

impl PropagationSystem {
    pub fn new(config: PropagationConfig) -> Self {
        // Bug №1034 (in-zone audit): a non-finite rate did not stay NaN for
        // long. It reached `flow.min(source).min(room)`, and `f32::min`
        // returns the OTHER operand for NaN, so the downstream
        // `actual_flow.is_finite()` guard saw a large finite number and moved
        // a compartment's worth of water in one call. Sanitize at the same
        // boundary the rest of the crate uses.
        let config = PropagationConfig {
            water_flow_rate: crate::finite::positive_or_zero(config.water_flow_rate),
            water_equalization_rate: crate::finite::positive_or_zero(
                config.water_equalization_rate,
            ),
            fire_spread_rate: crate::finite::positive_or_zero(config.fire_spread_rate),
            fire_spread_threshold: crate::finite::unit_or_zero(config.fire_spread_threshold),
            smoke_spread_rate: crate::finite::positive_or_zero(config.smoke_spread_rate),
            gas_spread_rate: crate::finite::positive_or_zero(config.gas_spread_rate),
            max_iterations_per_tick: config.max_iterations_per_tick,
        };
        Self {
            config,
            event_queue: VecDeque::new(),
            flooded_known: HashMap::new(),
            critical_known: HashMap::new(),
        }
    }

    pub fn update(&mut self, graph: &mut DamageGraph, dt: f32) -> Vec<PropagationEvent> {
        // Bug №1034 (in-zone audit): `dt` reached the flow arithmetic raw. A
        // NaN step did not merely zero the flow: `NaN.min(x)` returns `x`, so
        // the `actual_flow.is_finite()` guard downstream saw a large FINITE
        // number and moved water. Non-finite and negative steps count as no
        // time passing; the state detectors below still run, since a
        // Flooded/Critical edge does not need time to pass.
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        let mut events = Vec::new();

        self.propagate_water(graph, dt, &mut events);
        self.propagate_fire(graph, dt, &mut events);
        self.process_pumps(graph, dt, &mut events);
        self.check_critical_states(graph, &mut events);

        // Bug №161: compartments that were removed or scrapped left stale
        // entries in the edge-trigger maps — a re-add then suppressed the
        // first Flooded/Critical event forever.
        self.prune_known_states(graph);

        events.append(&mut self.event_queue.drain(..).collect());
        events
    }

    fn prune_known_states(&mut self, graph: &DamageGraph) {
        let alive: HashSet<EntityId> = graph.iter_nodes().map(|(id, _)| id).collect();
        self.flooded_known.retain(|id, _| alive.contains(id));
        self.critical_known.retain(|id, _| alive.contains(id));
    }

    fn propagate_water(
        &self,
        graph: &mut DamageGraph,
        dt: f32,
        events: &mut Vec<PropagationEvent>,
    ) {
        // Bug №63: intake used to run inside the up-to-10 iteration loop
        // against flags captured ONCE into a stale snapshot — every breached
        // compartment flooded up to x10 per tick. It runs exactly once now.
        let breached: Vec<EntityId> = graph
            .iter_nodes()
            .filter(|(_, c)| c.is_breached && !c.is_sealed)
            .map(|(id, _)| id)
            .collect();

        for comp_id in breached {
            let intake = self.config.water_flow_rate * dt;
            let added = graph.add_water(comp_id, intake);
            if added > 0.0 {
                events.push(PropagationEvent {
                    event_type: PropagationEventType::WaterIntake,
                    source: comp_id,
                    target: None,
                    amount: added,
                    substance: SubstanceType::Water,
                });
            }
        }

        for _ in 0..self.config.max_iterations_per_tick {
            // Bug №63: one clone was reused for all iterations, so water
            // already moved this tick was "moved" again. A fresh snapshot per
            // iteration keeps the iteration count meaningful.
            let compartments: Vec<(EntityId, CompartmentNode)> = graph
                .iter_nodes()
                .map(|(id, node)| (id, node.clone()))
                .collect();

            let mut any_flow = false;

            for (comp_id, comp) in &compartments {
                // Bug №197: `current_level <= 0.0` is false for NaN, so a NaN
                // level was treated as a source and drove flow arithmetic with a
                // NaN `fill_ratio` below.
                if !crate::finite::is_positive_finite(comp.current_level) {
                    continue;
                }

                let connected = graph.get_connected_compartments(*comp_id);

                for target_id in connected {
                    let Some(bulkhead_id) = graph.get_bulkhead_between(*comp_id, target_id) else {
                        continue;
                    };
                    let Some(bulkhead) = graph.get_bulkhead(bulkhead_id) else {
                        continue;
                    };
                    if !bulkhead.is_passable() {
                        continue;
                    }
                    let Some(source) = graph.get_compartment(*comp_id) else {
                        continue;
                    };
                    let Some(target) = graph.get_compartment(target_id) else {
                        continue;
                    };

                    let pressure_diff = source.fill_ratio() - target.fill_ratio();
                    if pressure_diff <= 0.01 {
                        continue;
                    }

                    // Bug №63: overflow past the sink's capacity used to be
                    // silently dropped — water vanished. Cap by the room.
                    let room = (target.max_capacity - target.current_level).max(0.0);
                    if room <= 0.0 {
                        continue;
                    }

                    // Bug №63: the hidden *100 was never documented and the
                    // bulkhead resistance was never consulted. Now the
                    // resistance slows the flow towards the sink.
                    let resistance = bulkhead.effective_resistance().max(0.05);
                    let flow = pressure_diff * self.config.water_equalization_rate * dt * 100.0
                        / resistance;
                    let actual_flow = flow.min(source.current_level).min(room);

                    if actual_flow > 0.0 && actual_flow.is_finite() {
                        // Respect add_water capacity: only pump what fits,
                        // otherwise volume is destroyed on fan-in.
                        let room = graph
                            .get_compartment(target_id)
                            .map(|n| (n.max_capacity - n.current_level).max(0.0))
                            .unwrap_or(0.0);
                        let move_amt = actual_flow.min(room);
                        if move_amt > 0.0 {
                            graph.pump_water(*comp_id, move_amt);
                            graph.add_water(target_id, move_amt);

                            events.push(PropagationEvent {
                                event_type: PropagationEventType::WaterFlow,
                                source: *comp_id,
                                target: Some(target_id),
                                amount: move_amt,
                                substance: SubstanceType::Water,
                            });

                            any_flow = true;
                        }
                    }
                }
            }

            if !any_flow {
                break;
            }
        }
    }

    fn propagate_fire(&self, graph: &mut DamageGraph, dt: f32, events: &mut Vec<PropagationEvent>) {
        let compartments: Vec<(EntityId, CompartmentNode)> = graph
            .iter_nodes()
            .map(|(id, node)| (id, node.clone()))
            .collect();

        for (comp_id, comp) in &compartments {
            // Bug №198: this guard is `fire_intensity <= 0.0`, which is false
            // for NaN, so a NaN intensity read as "burning". Read it through
            // `unit_or_zero` once and use the sanitized value from here down, so
            // growth and clamping below cannot reintroduce the NaN.
            let intensity = crate::finite::unit_or_zero(comp.fire_intensity);
            if intensity <= 0.0 {
                continue;
            }

            if comp.is_flooded() {
                let reduction = intensity * 0.5 * dt;
                if let Some(node) = graph.get_compartment_mut(*comp_id) {
                    node.fire_intensity =
                        crate::finite::unit_or_zero(node.fire_intensity - reduction);
                    if node.fire_intensity <= 0.0 {
                        events.push(PropagationEvent {
                            event_type: PropagationEventType::FireExtinguished,
                            source: *comp_id,
                            target: None,
                            amount: 0.0,
                            substance: SubstanceType::Fire,
                        });
                    }
                }
                continue;
            }

            let connected = graph.get_connected_compartments(*comp_id);

            for target_id in connected {
                if let Some(bulkhead_id) = graph.get_bulkhead_between(*comp_id, target_id) {
                    let bulkhead_passable = graph
                        .get_bulkhead(bulkhead_id)
                        .map(|b| b.is_passable())
                        .unwrap_or(false);

                    if bulkhead_passable {
                        // Bug №64: a MISSING compartment used to default to
                        // fire_intensity 1.0 and silently block the spread.
                        let Some(target) = graph.get_compartment(target_id) else {
                            continue;
                        };
                        if target.fire_intensity >= self.config.fire_spread_threshold {
                            continue;
                        }
                        if target.is_flooded() {
                            // Water wins: the ship's ignite path refuses a
                            // flooded compartment, so the propagation model
                            // must not light one behind its back.
                            continue;
                        }

                        // Bug №64: growth was gated by fastrand — replays and
                        // the authoritative tick became nondeterministic. A
                        // deterministic amount is added per tick instead.
                        let growth = intensity * self.config.fire_spread_rate * dt;
                        if growth <= 0.0 {
                            continue;
                        }
                        let new_intensity =
                            crate::finite::unit_or_zero(target.fire_intensity + growth);
                        if let Some(node) = graph.get_compartment_mut(target_id) {
                            node.fire_intensity = new_intensity;

                            events.push(PropagationEvent {
                                event_type: PropagationEventType::FireSpread,
                                source: *comp_id,
                                target: Some(target_id),
                                amount: new_intensity,
                                substance: SubstanceType::Fire,
                            });
                        }
                    }
                }
            }
        }
    }

    fn process_pumps(&self, graph: &mut DamageGraph, dt: f32, events: &mut Vec<PropagationEvent>) {
        let pumpers: Vec<(EntityId, bool, f32)> = graph
            .iter_nodes()
            .map(|(id, comp)| (id, comp.can_pump(), comp.pump_capacity))
            .collect();

        for (comp_id, can_pump, pump_capacity) in pumpers {
            if can_pump {
                let pump_amount = pump_capacity * dt;
                let pumped = graph.pump_water(comp_id, pump_amount);

                if pumped > 0.0 {
                    events.push(PropagationEvent {
                        event_type: PropagationEventType::WaterPumped,
                        source: comp_id,
                        target: None,
                        amount: pumped,
                        substance: SubstanceType::Water,
                    });
                }
            }
        }
    }

    fn check_critical_states(&mut self, graph: &DamageGraph, events: &mut Vec<PropagationEvent>) {
        // Bug №64: Flooded/Critical were emitted every tick — event flood.
        // Compare with the last reported state; only fire on transitions.
        for (comp_id, comp) in graph.iter_nodes() {
            let flooded = comp.is_flooded();
            if flooded && !self.flooded_known.get(&comp_id).copied().unwrap_or(false) {
                events.push(PropagationEvent {
                    event_type: PropagationEventType::CompartmentFlooded,
                    source: comp_id,
                    target: None,
                    amount: comp.fill_ratio(),
                    substance: SubstanceType::Water,
                });
            }
            self.flooded_known.insert(comp_id, flooded);

            // Edge-triggered Critical excluding Flooded: store (critical && !flooded)
            // so Flooded->Critical->Flooded->Critical re-fires after pump-out.
            let critical_active = comp.is_critical() && !flooded;
            if critical_active && !self.critical_known.get(&comp_id).copied().unwrap_or(false) {
                events.push(PropagationEvent {
                    event_type: PropagationEventType::CompartmentCritical,
                    source: comp_id,
                    target: None,
                    amount: comp.fill_ratio(),
                    substance: SubstanceType::Water,
                });
            }
            self.critical_known.insert(comp_id, critical_active);
        }
    }

    pub fn ignite_fire(
        &mut self,
        graph: &mut DamageGraph,
        compartment_id: EntityId,
        intensity: f32,
    ) -> bool {
        // Bug №198: `f32::clamp` returns NaN unchanged, so an unusable
        // intensity became a NaN `fire_intensity` that then spread at full
        // strength. Refused outright instead of written as zero, so garbage
        // cannot extinguish live fire either.
        if !intensity.is_finite() {
            return false;
        }
        if let Some(node) = graph.get_compartment_mut(compartment_id) {
            if !node.is_flooded() {
                // Report what was stored, not the raw request: a finite
                // out-of-range intensity is clamped, and the event amount
                // must not claim more fire than the node carries.
                let stored = intensity.clamp(0.0, 1.0);
                node.fire_intensity = stored;
                self.event_queue.push_back(PropagationEvent {
                    event_type: PropagationEventType::FireIgnited,
                    source: compartment_id,
                    target: None,
                    amount: stored,
                    substance: SubstanceType::Fire,
                });
                return true;
            }
        }
        false
    }

    pub fn extinguish_fire(&mut self, graph: &mut DamageGraph, compartment_id: EntityId) -> bool {
        if graph.extinguish_fire(compartment_id) {
            self.event_queue.push_back(PropagationEvent {
                event_type: PropagationEventType::FireExtinguished,
                source: compartment_id,
                target: None,
                amount: 0.0,
                substance: SubstanceType::Fire,
            });
            true
        } else {
            false
        }
    }

    pub fn breach_compartment(
        &mut self,
        graph: &mut DamageGraph,
        compartment_id: EntityId,
    ) -> bool {
        if graph.breach_compartment(compartment_id) {
            // Do NOT emit CompartmentFlooded here: breach starts at water 0,
            // the edge detector below emits Flooded when fill_ratio actually
            // crosses the threshold.
            true
        } else {
            false
        }
    }

    pub fn seal_bulkhead(&mut self, graph: &mut DamageGraph, bulkhead_id: EntityId) -> bool {
        if graph.seal_bulkhead(bulkhead_id) {
            self.event_queue.push_back(PropagationEvent {
                event_type: PropagationEventType::BulkheadSealed,
                source: bulkhead_id,
                target: None,
                amount: 0.0,
                substance: SubstanceType::Water,
            });
            true
        } else {
            false
        }
    }

    pub fn unseal_bulkhead(&mut self, graph: &mut DamageGraph, bulkhead_id: EntityId) -> bool {
        if graph.unseal_bulkhead(bulkhead_id) {
            self.event_queue.push_back(PropagationEvent {
                event_type: PropagationEventType::BulkheadBreached,
                source: bulkhead_id,
                target: None,
                amount: 0.0,
                substance: SubstanceType::Water,
            });
            true
        } else {
            false
        }
    }

    pub fn damage_bulkhead(
        &mut self,
        graph: &mut DamageGraph,
        bulkhead_id: EntityId,
        damage: f32,
    ) -> bool {
        if graph.damage_bulkhead(bulkhead_id, damage) {
            if let Some(bulkhead) = graph.get_bulkhead(bulkhead_id) {
                if bulkhead.is_destroyed {
                    self.event_queue.push_back(PropagationEvent {
                        event_type: PropagationEventType::BulkheadDestroyed,
                        source: bulkhead_id,
                        target: None,
                        amount: damage,
                        substance: SubstanceType::Water,
                    });
                }
            }
            true
        } else {
            false
        }
    }
}

pub struct FloodingSimulator {
    graph: DamageGraph,
    propagation: PropagationSystem,
    water_sources: Vec<WaterSource>,
}

#[derive(Debug, Clone)]
pub struct WaterSource {
    pub compartment_id: EntityId,
    pub flow_rate: f32,
    pub is_active: bool,
}

impl FloodingSimulator {
    pub fn new(graph: DamageGraph, config: PropagationConfig) -> Self {
        Self {
            graph,
            propagation: PropagationSystem::new(config),
            water_sources: Vec::new(),
        }
    }

    pub fn add_water_source(&mut self, compartment_id: EntityId, flow_rate: f32) {
        // Bug №197: an unusable rate was stored as-is. It reached `add_water`,
        // where `f32::min` handed back the full free space and filled the
        // compartment in one tick. Reject it at the boundary instead.
        let flow_rate = crate::finite::positive_or_zero(flow_rate);
        if flow_rate <= 0.0 {
            return;
        }
        self.water_sources.push(WaterSource {
            compartment_id,
            flow_rate,
            is_active: true,
        });
    }

    pub fn remove_water_source(&mut self, compartment_id: EntityId) {
        self.water_sources
            .retain(|s| s.compartment_id != compartment_id);
    }

    pub fn step(&mut self, dt: f32) -> Vec<PropagationEvent> {
        for source in &self.water_sources {
            if source.is_active {
                self.graph
                    .add_water(source.compartment_id, source.flow_rate * dt);
            }
        }

        self.propagation.update(&mut self.graph, dt)
    }

    pub fn graph(&self) -> &DamageGraph {
        &self.graph
    }

    pub fn total_water_volume(&self) -> f32 {
        self.graph
            .all_compartments()
            .iter()
            .map(|c| c.current_level)
            .sum()
    }

    pub fn is_ship_lost(&self) -> bool {
        let total_capacity: f32 = self
            .graph
            .all_compartments()
            .iter()
            .map(|c| c.max_capacity)
            .sum();
        let total_water: f32 = self
            .graph
            .all_compartments()
            .iter()
            .map(|c| c.current_level)
            .sum();

        // Bug №83: 0/0 = NaN never compares > 0.7 — an empty graph meant the
        // ship could never be counted as lost.
        if total_capacity <= 0.0 {
            return false;
        }
        total_water / total_capacity > crate::graph::TOTAL_LOSS_FILL_RATIO
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::{BulkheadEdge, CompartmentNode};

    fn graph_with_two_compartments() -> DamageGraph {
        let mut graph = DamageGraph::new();
        graph.add_compartment(CompartmentNode::new(
            EntityId::new(1),
            "a".into(),
            100.0,
            0.0,
        ));
        graph.add_compartment(CompartmentNode::new(
            EntityId::new(2),
            "b".into(),
            100.0,
            0.0,
        ));
        graph.add_bulkhead(BulkheadEdge::open(
            EntityId::new(10),
            EntityId::new(1),
            EntityId::new(2),
            100.0,
        ));
        graph
    }

    /// Water moves from the fuller compartment to the emptier one and nothing
    /// is created or destroyed in the move.
    #[test]
    fn water_equalizes_between_connected_compartments_and_is_conserved() {
        let mut graph = graph_with_two_compartments();
        graph.add_water(EntityId::new(1), 60.0);
        let before: f32 = graph
            .all_compartments()
            .iter()
            .map(|c| c.current_level)
            .sum();

        let mut propagation = PropagationSystem::new(PropagationConfig::default());
        propagation.update(&mut graph, 0.5);

        let a = graph
            .get_compartment(EntityId::new(1))
            .unwrap()
            .current_level;
        let b = graph
            .get_compartment(EntityId::new(2))
            .unwrap()
            .current_level;
        assert!(b > 0.0, "no water crossed the open bulkhead");
        assert!(a < 60.0);
        assert!(
            (a + b - before).abs() < 1e-3,
            "water was created or destroyed: {before} -> {}",
            a + b
        );
    }

    /// A sealed bulkhead is a wall: no water crosses it.
    #[test]
    fn a_sealed_bulkhead_stops_the_flow() {
        let mut graph = graph_with_two_compartments();
        graph.seal_bulkhead(EntityId::new(10));
        graph.add_water(EntityId::new(1), 60.0);

        let mut propagation = PropagationSystem::new(PropagationConfig::default());
        propagation.update(&mut graph, 0.5);

        assert_eq!(
            graph
                .get_compartment(EntityId::new(2))
                .unwrap()
                .current_level,
            0.0,
            "water crossed a sealed bulkhead"
        );
    }

    /// Flooded/Critical are edge-triggered: a compartment that stays flooded
    /// must not re-announce itself every tick.
    #[test]
    fn a_flooded_event_fires_on_the_edge_not_every_tick() {
        let mut graph = DamageGraph::new();
        graph.add_compartment(CompartmentNode::new(
            EntityId::new(1),
            "hold".into(),
            10.0,
            0.0,
        ));
        graph.add_water(EntityId::new(1), 9.5);

        let mut propagation = PropagationSystem::new(PropagationConfig::default());
        let first = propagation.update(&mut graph, 0.1);
        let second = propagation.update(&mut graph, 0.1);

        assert_eq!(
            first
                .iter()
                .filter(|e| e.event_type == PropagationEventType::CompartmentFlooded)
                .count(),
            1,
            "the flooding edge did not fire exactly once"
        );
        assert_eq!(
            second
                .iter()
                .filter(|e| e.event_type == PropagationEventType::CompartmentFlooded)
                .count(),
            0,
            "the flooding edge re-fired on a steady state"
        );
    }

    /// Scan finding: fire spread lit a compartment that was already flooded,
    /// while the ship's ignite path refuses one. Water wins in both models.
    #[test]
    fn fire_does_not_spread_into_a_flooded_compartment() {
        let mut graph = graph_with_two_compartments();
        if let Some(source) = graph.get_compartment_mut(EntityId::new(1)) {
            source.fire_intensity = 1.0;
        }
        graph.add_water(EntityId::new(2), 95.0); // over the flooded ratio

        // The fire phase alone: the water phase would drain the target below
        // the flooded ratio before the rule under test runs.
        let mut events = Vec::new();
        let propagation = PropagationSystem::new(PropagationConfig::default());
        propagation.propagate_fire(&mut graph, 0.5, &mut events);

        assert_eq!(
            graph
                .get_compartment(EntityId::new(2))
                .unwrap()
                .fire_intensity,
            0.0,
            "fire spread into a flooded compartment"
        );
        assert!(
            graph
                .get_compartment(EntityId::new(1))
                .unwrap()
                .fire_intensity
                > 0.0,
            "the source fire must keep burning"
        );
    }

    /// Bug №1034 (in-zone audit): `NaN.min(x)` is `x`, so a NaN step slipped
    /// past the downstream `is_finite` check as a large finite flow and moved
    /// a whole compartment's worth of water. No time passes for a non-finite
    /// or negative step.
    #[test]
    fn a_non_finite_time_step_moves_no_water() {
        let mut graph = graph_with_two_compartments();
        graph.add_water(EntityId::new(1), 80.0);
        let before_a = graph
            .get_compartment(EntityId::new(1))
            .unwrap()
            .current_level;
        let before_b = graph
            .get_compartment(EntityId::new(2))
            .unwrap()
            .current_level;

        let mut propagation = PropagationSystem::new(PropagationConfig::default());
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1.0] {
            let events = propagation.update(&mut graph, bad);
            assert!(
                events
                    .iter()
                    .all(|e| e.event_type != PropagationEventType::WaterFlow),
                "{bad} produced a water flow event"
            );
            assert_eq!(
                graph
                    .get_compartment(EntityId::new(1))
                    .unwrap()
                    .current_level,
                before_a,
                "{bad} changed the source level"
            );
            assert_eq!(
                graph
                    .get_compartment(EntityId::new(2))
                    .unwrap()
                    .current_level,
                before_b,
                "{bad} changed the target level"
            );
        }
    }

    /// Bug №1034 (in-zone audit): a NaN rate became a NaN flow, and
    /// `NaN.min(room)` handed back `room` — finite, so the downstream guard
    /// passed it. The config is sanitized once at construction.
    #[test]
    fn a_non_finite_configuration_cannot_move_water() {
        let mut graph = graph_with_two_compartments();
        graph.add_water(EntityId::new(1), 80.0);

        let config = PropagationConfig {
            water_equalization_rate: f32::NAN,
            ..PropagationConfig::default()
        };
        let mut propagation = PropagationSystem::new(config);
        let events = propagation.update(&mut graph, 1.0);

        assert!(
            events
                .iter()
                .all(|e| e.event_type != PropagationEventType::WaterFlow),
            "a NaN rate produced a water flow event"
        );
        assert_eq!(
            graph
                .get_compartment(EntityId::new(2))
                .unwrap()
                .current_level,
            0.0,
            "a NaN rate moved water"
        );
    }

    /// The queued FireIgnited event reports the stored (clamped) intensity,
    /// not the raw request.
    #[test]
    fn an_ignite_event_reports_the_intensity_that_was_stored() {
        let mut graph = graph_with_two_compartments();
        let mut propagation = PropagationSystem::new(PropagationConfig::default());

        assert!(propagation.ignite_fire(&mut graph, EntityId::new(1), 7.0));
        let events = propagation.update(&mut graph, 0.1);
        let ignited: Vec<_> = events
            .iter()
            .filter(|e| e.event_type == PropagationEventType::FireIgnited)
            .collect();
        assert_eq!(ignited.len(), 1, "the queued ignite event was lost");
        assert_eq!(
            ignited[0].amount, 1.0,
            "the event claimed more fire than the node stores"
        );
        assert_eq!(
            graph
                .get_compartment(EntityId::new(1))
                .unwrap()
                .fire_intensity,
            1.0
        );
    }
}
