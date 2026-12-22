//! Construction: the id scheme, compartment/station wiring and the topology
//! registered with the damage graph.

use super::*;
use crate::compartment::{Compartment, CompartmentState};
use crate::station::{Station, StationState};
use rfs_core::entity::EntityId;
use rfs_damage::damage::DamageSystem;
use std::collections::HashMap;
use std::sync::Arc;

impl Ship {
    pub fn new(config: ShipConfig, entity_id: EntityId, damage_system: Arc<DamageSystem>) -> Self {
        let mut ship = Self {
            config: config.clone(),
            state: RwLock::new(ShipState {
                health: config.max_health,
                fuel: config.max_fuel,
                ..Default::default()
            }),
            compartments: HashMap::new(),
            stations: HashMap::new(),
            damage_system,
            entity_id,
        };

        ship.initialize_compartments();
        ship.initialize_stations();

        // Bug №65: the production DamageSystem graph must know the real
        // topology, otherwise water has no edges to flow through — lazily
        // created nodes would have arrived with no bulkheads at all.
        {
            let nodes: Vec<(EntityId, String, f32, f32)> = ship
                .compartments
                .iter()
                .map(|(id, comp)| {
                    let cfg = comp.config();
                    (
                        *id,
                        cfg.name.clone(),
                        cfg.max_water_level,
                        cfg.pump_capacity,
                    )
                })
                .collect();
            let edges: Vec<(EntityId, EntityId, EntityId, f32)> = ship
                .compartments
                .values()
                .flat_map(|comp| {
                    let cfg = comp.config();
                    cfg.bulkheads
                        .iter()
                        .filter(|b| !b.connects_to.is_nil())
                        .map(|b| {
                            (
                                b.entity_id,
                                comp.entity_id(),
                                b.connects_to,
                                b.seal_strength,
                            )
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            ship.damage_system.register_topology(&nodes, &edges);
        }

        ship
    }

    fn initialize_compartments(&mut self) {
        // Bug №152: compartment/station/bulkhead regions are carved from the
        // ship's id stride (+1000, +2000, +3000). The caps live next to the
        // stride rationale above; the bulkhead region is what sets
        // MAX_COMPARTMENTS at 875.
        // Ship-local names resolve to ids once here so the state copy is
        // born complete (bug №52 id scheme + bug №54 empty bulkheads).
        let name_to_id: HashMap<String, EntityId> = self
            .config
            .compartments
            .iter()
            .enumerate()
            .take(MAX_COMPARTMENTS)
            .map(|(i, t)| {
                (
                    t.name.clone(),
                    EntityId::new(self.entity_id.0 + 1000 + i as u64),
                )
            })
            .collect();

        let mut states = self.state.write();
        for (i, template) in self
            .config
            .compartments
            .iter()
            .enumerate()
            .take(MAX_COMPARTMENTS)
        {
            let comp_id = EntityId::new(self.entity_id.0 + 1000 + i as u64);

            let connected: Vec<EntityId> = template
                .connected_compartments
                .iter()
                .filter_map(|name| name_to_id.get(name).copied())
                .collect();

            // bug №52: bulkheads live in their own region (3000 + comp_rank*8 + bh_rank)
            // so they can never collide with another ship's compartments/stations.
            // Guard: more than 8 bulkheads per compartment would spill into the
            // next compartment region (0*8+8 == 1*8+0) — cap at 8.
            let bulkheads: Vec<crate::compartment::BulkheadState> = template
                .bulkheads
                .iter()
                .enumerate()
                .take(MAX_BULKHEADS_PER_COMPARTMENT)
                .map(|(bi, bt)| crate::compartment::BulkheadState {
                    entity_id: EntityId::new(self.entity_id.0 + 3000 + i as u64 * 8 + bi as u64),
                    connects_to: name_to_id
                        .get(&bt.connects_to)
                        .copied()
                        .unwrap_or_else(EntityId::nil),
                    local_position: bt.local_position,
                    is_sealed: true,
                    is_destroyed: false,
                    seal_strength: bt.seal_strength,
                    health: bt.seal_strength * 10.0,
                    max_health: bt.seal_strength * 10.0,
                })
                .collect();

            states.compartment_states.insert(
                comp_id,
                crate::compartment::CompartmentState {
                    water_level: 0.0,
                    max_water_level: template.max_water_level,
                    is_sealed: true,
                    is_breached: false,
                    fire_intensity: 0.0,
                    pump_active: false,
                    pump_capacity: template.pump_capacity,
                    bulkhead_states: bulkheads.clone(),
                    connected_compartments: connected.clone(),
                },
            );

            self.compartments.insert(
                comp_id,
                Compartment::new(
                    comp_id,
                    self.entity_id,
                    template.clone(),
                    connected,
                    bulkheads,
                ),
            );
        }

        // A bulkhead is one hole between two spaces, but a class may declare
        // it on one side only (the default frigate's wardroom bulkhead lives
        // in the wardroom, so without this crew_quarters could never drain
        // back into it). Make the adjacency mutual in the state copy both
        // directions iterate, so flow never depends on which side authored it.
        let mut links: Vec<(EntityId, EntityId)> = Vec::new();
        for (id, compartment) in states.compartment_states.iter() {
            for peer in &compartment.connected_compartments {
                links.push((*id, *peer));
            }
            for bulkhead in &compartment.bulkhead_states {
                if !bulkhead.connects_to.is_nil() {
                    links.push((*id, bulkhead.connects_to));
                }
            }
        }
        for (from, to) in links {
            if let Some(other) = states.compartment_states.get_mut(&to) {
                if !other.connected_compartments.contains(&from) {
                    other.connected_compartments.push(from);
                }
            }
        }

        // `links` is collected while iterating the state HashMap, so the
        // appends above follow this process's hash order. The adjacency list
        // is replicated (`CompartmentEntity::connected_compartments`) and
        // hashed into the snapshot, so two processes describing the same ship
        // would otherwise put different bytes on the wire. Canonical id
        // order, one entry per neighbour.
        canonicalize_connections(&mut states.compartment_states);
    }

    fn initialize_stations(&mut self) {
        // The same compartment cap as the compartment pass: a name mapped past
        // it would bind a station to an id no compartment owns.
        let name_to_comp: HashMap<String, EntityId> = self
            .config
            .compartments
            .iter()
            .enumerate()
            .take(MAX_COMPARTMENTS)
            .map(|(i, t)| {
                (
                    t.name.clone(),
                    EntityId::new(self.entity_id.0 + 1000 + i as u64),
                )
            })
            .collect();

        // Guard station region spill: compartments use +1000+i, stations
        // +2000+i — cap stations so they never reach bulkhead region (+3000).
        let templates = self.config.stations.clone();
        for (i, template) in templates.iter().enumerate().take(MAX_STATIONS) {
            let station_id = EntityId::new(self.entity_id.0 + 2000 + i as u64);
            let compartment_id = name_to_comp
                .get(&template.compartment_name)
                .copied()
                .unwrap_or_else(EntityId::nil);

            let station = Station::new(station_id, self.entity_id, template.clone());

            self.state.write().station_states.insert(
                station_id,
                StationState {
                    station_type: template.station_type,
                    max_ammo: template.max_ammo,
                    ammo_count: template.max_ammo,
                    // The station validated the template's default at
                    // construction; reading it back keeps one authority for
                    // the value instead of trusting the raw JSON field again.
                    ammo_type: station.config().default_ammo_type,
                    health: template.max_health,
                    max_health: template.max_health,
                    is_operational: true,
                    ..Default::default()
                },
            );
            self.stations.insert(station_id, station);
            // Bug №670: the accessor is the single mutable door for an
            // inserted station; the template binding is applied after the
            // insert, not on a local before it.
            if let Some(station) = self.get_station_mut(station_id) {
                station.set_compartment_id(compartment_id);
            }
        }

        // Backfill compartment.config.stations: Compartment::new only knew
        // template station NAMES (mapped to EntityId(0) placeholder). Resolve
        // them now that station ids exist (station template -> compartment).
        {
            let station_by_comp: HashMap<EntityId, Vec<EntityId>> = {
                let mut map: HashMap<EntityId, Vec<EntityId>> = HashMap::new();
                for (sid, st) in &self.stations {
                    map.entry(st.compartment_id()).or_default().push(*sid);
                }
                map
            };
            for (cid, comp) in &mut self.compartments {
                if let Some(list) = station_by_comp.get(cid) {
                    comp.config_mut().stations = list.clone();
                }
            }
        }
    }
}

/// Puts every compartment's adjacency list into canonical order.
///
/// The list is built from template order plus mutual links appended while
/// iterating a HashMap, and it is replicated and hashed. Sorting by entity id
/// and dropping repeats makes the bytes independent of the process hash seed
/// (and of a template that declares the same neighbour twice).
fn canonicalize_connections(states: &mut HashMap<EntityId, CompartmentState>) {
    for compartment in states.values_mut() {
        compartment
            .connected_compartments
            .sort_unstable_by_key(|id| id.0);
        compartment.connected_compartments.dedup();
    }
}
