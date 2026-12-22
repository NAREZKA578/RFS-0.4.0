//! One water world for the ship.
//!
//! # Why this module exists (Bug №1034)
//!
//! The ship used to carry a second, hand-rolled flooding model:
//! `Compartment::update` (intake, pump, fire decay) plus the transfer/spread
//! passes in `Ship::update_compartments`. `rfs_damage` meanwhile implemented
//! its own model on `DamageGraph` (`PropagationSystem` / `FloodingSimulator`)
//! that nothing in `server_src` ever called. The two had already drifted:
//!
//! * intake: `10.0` per second in the ship vs `PropagationConfig::water_flow_rate`
//!   (`50.0`) in the graph;
//! * equalisation: `fill_diff * 50.0` in the ship vs an iterative
//!   `fill_diff * rate * 100.0 / resistance` in the graph;
//! * pumps: the ship pumped a breached compartment, the graph refuses to
//!   (`CompartmentNode::can_pump`);
//! * fire: the ship decayed every fire, the graph only puts one out when the
//!   compartment is flooded.
//!
//! # The decision
//!
//! The propagation model is the single authority. It is the model the
//! roadmap names as the runtime target (`PropagationSystem` over
//! `DamageGraph`), it owns the whole vocabulary of the problem (breach, seal,
//! pump, bulkhead resistance, bounded iterations, flooded/critical edges) and
//! it is the one covered by the damage crate's own tests. The ship's copy was
//! simpler only because it had never grown the rest.
//!
//! `ShipState::compartment_states` does not go away: it stays the replicated
//! and hydrostatics-facing projection (the client, `flooding_load`, sinking).
//! Each tick it is synced into a transient `DamageGraph`, advanced by the
//! propagation model, and written back. The graph is transient on purpose:
//! `Ship::update` runs on a per-ship state copy in a rayon loop, so no shared
//! per-ship mutable model would be safe or deterministic.
//!
//! Bulkhead seals live in `ShipState` and are synced into the graph every
//! tick, which is exactly the blocker the owner's deferral named: turning
//! propagation on used to let players open and close bulkheads into the void.

use crate::ship::ShipState;
use rfs_core::entity::EntityId;
use rfs_damage::finite::{positive_or_zero, unit_or_zero};
use rfs_damage::graph::{BulkheadEdge, CompartmentNode, DamageGraph};
use rfs_damage::propagation::{FloodingSimulator, PropagationConfig};
use std::collections::BTreeMap;

/// Advance one ship's flooding/fire/pump state by `dt` using the shared
/// propagation model, then write the result back into the replicated state.
pub(crate) fn advance(state: &mut ShipState, dt: f32) {
    if !dt.is_finite() || dt <= 0.0 {
        return;
    }

    let graph = graph_from_state(state);
    let mut simulator = FloodingSimulator::new(graph, PropagationConfig::default());
    // The events are the model's edge-triggered notifications. The ship has no
    // consumer for them yet (the sim derives its own transitions from the
    // water levels), but draining them keeps the queue from growing inside
    // the simulator's lifetime.
    let _events = simulator.step(dt);

    for (id, node) in simulator.graph().iter_nodes() {
        if let Some(cs) = state.compartment_states.get_mut(&id) {
            cs.water_level = positive_or_zero(node.current_level);
            cs.fire_intensity = unit_or_zero(node.fire_intensity);
        }
    }
}

/// Build the propagation graph from the state the ship replicates.
///
/// Every field the model reads comes from `ShipState`; nothing is cached, so
/// the model can never lag the authoritative copy.
fn graph_from_state(state: &ShipState) -> DamageGraph {
    let mut graph = DamageGraph::new();

    // Sorted for determinism: the graph's own iterators are sorted, but the
    // insertion order of edges must not depend on the HashMap seed either.
    let mut ids: Vec<EntityId> = state.compartment_states.keys().copied().collect();
    ids.sort_unstable_by_key(|id| id.0);

    for id in &ids {
        let cs = &state.compartment_states[id];
        let mut node = CompartmentNode::new(
            *id,
            String::new(),
            positive_or_zero(cs.max_water_level),
            positive_or_zero(cs.pump_capacity),
        );
        node.current_level = positive_or_zero(cs.water_level);
        node.is_sealed = cs.is_sealed;
        node.is_breached = cs.is_breached;
        node.pump_active = cs.pump_active;
        node.fire_intensity = unit_or_zero(cs.fire_intensity);
        graph.add_compartment(node);
    }

    // A bulkhead is one hole between two spaces even when both sides authored
    // a record for it (the default frigate does). Feeding both records to the
    // graph as parallel edges would make `get_connected_compartments` list the
    // neighbour twice and move water twice per pass, so the pair is merged:
    // the hole counts as sealed if ANY record says sealed (a closed door
    // wins), and it stays passable if any record is destroyed.
    // `Ship::set_bulkhead_seal` keeps the records of one hole in agreement,
    // so this merge is a safety net, not the rule.
    let mut holes: BTreeMap<(u64, u64), BulkheadEdge> = BTreeMap::new();
    for id in &ids {
        let cs = &state.compartment_states[id];
        for bh in &cs.bulkhead_states {
            if bh.connects_to.is_nil() || !state.compartment_states.contains_key(&bh.connects_to) {
                continue;
            }
            let (lo, hi) = if id.0 < bh.connects_to.0 {
                (id.0, bh.connects_to.0)
            } else {
                (bh.connects_to.0, id.0)
            };
            match holes.get_mut(&(lo, hi)) {
                Some(edge) => {
                    edge.is_sealed = edge.is_sealed || bh.is_sealed;
                    edge.is_destroyed = edge.is_destroyed || bh.is_destroyed;
                    edge.seal_strength = edge.seal_strength.max(bh.seal_strength);
                    edge.health = edge.health.min(bh.health);
                    edge.max_health = edge.max_health.max(bh.max_health);
                    if bh.entity_id.0 < edge.entity_id.0 {
                        edge.entity_id = bh.entity_id;
                    }
                }
                None => {
                    let mut edge = BulkheadEdge::new(
                        bh.entity_id,
                        EntityId::new(lo),
                        EntityId::new(hi),
                        bh.seal_strength,
                    );
                    edge.is_sealed = bh.is_sealed;
                    edge.is_destroyed = bh.is_destroyed;
                    edge.health = bh.health;
                    edge.max_health = bh.max_health;
                    edge.flow_resistance = 1.0 / bh.seal_strength.max(0.1);
                    holes.insert((lo, hi), edge);
                }
            }
        }
    }
    for edge in holes.into_values() {
        graph.add_bulkhead(edge);
    }

    graph
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compartment::{BulkheadState, CompartmentState};
    use rfs_core::entity::Vec3f;

    fn compartment(max_water: f32) -> CompartmentState {
        CompartmentState {
            water_level: 0.0,
            max_water_level: max_water,
            is_sealed: true,
            is_breached: false,
            fire_intensity: 0.0,
            pump_active: false,
            pump_capacity: 10.0,
            bulkhead_states: Vec::new(),
            connected_compartments: Vec::new(),
        }
    }

    fn hole(id: u64, to: u64, sealed: bool) -> BulkheadState {
        BulkheadState {
            entity_id: EntityId::new(id),
            connects_to: EntityId::new(to),
            local_position: Vec3f::ZERO,
            is_sealed: sealed,
            seal_strength: 100.0,
            ..Default::default()
        }
    }

    fn state_with(compartments: &[(u64, CompartmentState)]) -> ShipState {
        let mut state = ShipState::default();
        for (id, cs) in compartments {
            state
                .compartment_states
                .insert(EntityId::new(*id), cs.clone());
        }
        state
    }

    /// The live ship step is the propagation model, not a private copy of the
    /// numbers: a breached, unsealed compartment takes
    /// `PropagationConfig::water_flow_rate` (50) per second. The old ship
    /// model took 10, so a step re-implemented with those numbers is red here.
    #[test]
    fn a_breached_compartment_takes_the_propagation_intake() {
        let mut cs = compartment(100.0);
        cs.is_breached = true;
        cs.is_sealed = false;
        let mut state = state_with(&[(1, cs)]);

        advance(&mut state, 1.0);

        assert_eq!(
            state.compartment_states[&EntityId::new(1)].water_level,
            50.0,
            "the ship step did not use the propagation model's intake"
        );
    }

    /// The propagation model refuses to pump a breached compartment
    /// (`CompartmentNode::can_pump`). The old ship model pumped it anyway.
    #[test]
    fn a_pump_stops_while_the_compartment_is_breached() {
        let mut cs = compartment(200.0);
        cs.water_level = 50.0;
        cs.pump_active = true;
        cs.pump_capacity = 20.0;
        cs.is_breached = true;
        cs.is_sealed = false;
        let mut state = state_with(&[(1, cs)]);

        advance(&mut state, 1.0);

        // 50 intake, no pump-out.
        assert_eq!(
            state.compartment_states[&EntityId::new(1)].water_level,
            100.0,
            "a breached compartment was pumped (or not flooded) by the ship step"
        );
    }

    /// An intact compartment's pump still works: the refusal above is about
    /// the breach, not about pumps in general.
    #[test]
    fn an_intact_compartment_is_still_pumped() {
        let mut cs = compartment(200.0);
        cs.water_level = 50.0;
        cs.pump_active = true;
        cs.pump_capacity = 20.0;
        let mut state = state_with(&[(1, cs)]);

        advance(&mut state, 1.0);

        assert_eq!(
            state.compartment_states[&EntityId::new(1)].water_level,
            30.0
        );
    }

    /// A bulkhead sealed in the replicated state is a wall in the graph: the
    /// seal sync is the exact blocker the owner's deferral named.
    #[test]
    fn a_sealed_bulkhead_in_the_state_blocks_the_flow() {
        let mut a = compartment(100.0);
        a.water_level = 80.0;
        a.connected_compartments = vec![EntityId::new(2)];
        a.bulkhead_states = vec![hole(10, 2, true)];
        let mut b = compartment(100.0);
        b.water_level = 10.0;
        b.connected_compartments = vec![EntityId::new(1)];

        let mut state = state_with(&[(1, a), (2, b)]);
        advance(&mut state, 1.0);

        assert_eq!(
            state.compartment_states[&EntityId::new(2)].water_level,
            10.0,
            "water crossed a sealed bulkhead"
        );
    }

    /// The same hole authored on both sides is one edge, and the ship step
    /// advances the pair with the propagation numbers (not the old
    /// `diff * 50` one-pass).
    #[test]
    fn a_hole_authored_on_both_sides_is_one_edge() {
        let mut a = compartment(100.0);
        a.water_level = 80.0;
        a.connected_compartments = vec![EntityId::new(2)];
        a.bulkhead_states = vec![hole(10, 2, false)];
        let mut b = compartment(100.0);
        b.connected_compartments = vec![EntityId::new(1)];
        b.bulkhead_states = vec![hole(11, 1, false)];

        let state = state_with(&[(1, a), (2, b)]);
        assert_eq!(
            graph_from_state(&state)
                .get_connected_compartments(EntityId::new(1))
                .len(),
            1,
            "one hole authored twice became two edges"
        );

        let mut state = state;
        // A production-scale step: at dt = 1.0 the model's default rates
        // overshoot and oscillate, which is a dt question, not a bridge one.
        advance(&mut state, 0.1);

        let a_level = state.compartment_states[&EntityId::new(1)].water_level;
        let b_level = state.compartment_states[&EntityId::new(2)].water_level;
        assert!(
            (a_level + b_level - 80.0).abs() < 1e-3,
            "water was created or destroyed: {}",
            a_level + b_level
        );
        // The old ship model moved diff * 50 * dt = 4 into b; the iterative
        // propagation model moves ~35.7 over ten passes.
        assert!(
            b_level > 20.0,
            "the ship step did not use the propagation equalisation: b = {b_level}"
        );
    }
}
