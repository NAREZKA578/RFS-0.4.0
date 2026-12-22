//! Applying a wire delta onto a base snapshot: the one merge implementation
//! shared by the by-value and the shared-base forms.

use std::collections::{HashMap, HashSet};

use rfs_core::packet::{EntityId, StateDeltaPacket};
use rfs_core::time::Tick;

use super::layers::{entity_layer, LAYER_PROJECTILE};
use super::types::{EntitySnapshot, ProjectileSnapshot, Snapshot};

impl Snapshot {
    /// Bug №745: the one merge implementation, two ownership forms.
    ///
    /// `merge_delta` takes the base content by value (moved, or cloned by the
    /// caller for the shared-base case), applies the wire delta's
    /// created/updated/destroyed records exactly as before (the index-based
    /// merge of Bug №637, the upsert semantics of the layered deltas, the
    /// retained-fields rule for partial updates), and stamps the result with
    /// the delta's tick/time.
    ///
    /// `resync_layer` carries the merge-block's resync rule: a layer resync
    /// replaces the whole layer's content, so entities of that layer are
    /// dropped from the base before the records apply (destroyed entities
    /// must not linger as ghosts), and a projectile-layer resync clears the
    /// projectile list. The reference twin (`apply_delta_on`) needs this as
    /// a parameter because it must not mutate the shared base the ring, the
    /// interpolator and the consumer slot still hold; the by-value twin
    /// (`apply_delta`) passes `None` to keep its own historical contract —
    /// the client used to prune the layer on an owned base before calling.
    fn merge_delta(
        entities: Vec<EntitySnapshot>,
        projectiles: Vec<ProjectileSnapshot>,
        delta: &StateDeltaPacket,
        resync_layer: Option<usize>,
    ) -> Snapshot {
        // Layered deltas carry only their own layer, so `created` is an upsert:
        // the entity may already be present from an earlier full state or resync.
        let mut entities = match resync_layer {
            Some(layer) => {
                if entities
                    .iter()
                    .any(|e| entity_layer(e.entity_type) as usize == layer)
                {
                    entities
                        .into_iter()
                        .filter(|e| entity_layer(e.entity_type) as usize != layer)
                        .collect::<Vec<_>>()
                } else {
                    entities
                }
            }
            None => entities,
        };
        let mut projectiles = if resync_layer == Some(LAYER_PROJECTILE as usize) {
            if projectiles.is_empty() {
                projectiles
            } else {
                Vec::new()
            }
        } else {
            projectiles
        };
        // Bug №637: the four `find` scans looked the whole vector up per
        // created/updated record — O(records × entities) each frame. One index
        // pass up front makes it O(entities + records); updated/created lookups
        // go through the index and pushes extend it, so the merge order of
        // records is preserved exactly as before.
        //
        // Bug #939: skip the index when the delta only carries destroys (or is
        // empty on this half) — building a full HashMap over the world for a
        // destroy-only merge is wasted work on the hot apply path. For tiny
        // created/updated sets, a linear scan avoids the HashMap allocation
        // while keeping the same upsert/update semantics.
        // Bug #971: reserve for the pushes up front instead of regrowing the
        // world vector on the hot apply path.
        if !delta.created.is_empty() {
            entities.reserve(delta.created.len());
        }
        let change_count = delta.created.len() + delta.updated.len();
        if change_count > 0 {
            if change_count <= 8 {
                for created in &delta.created {
                    let snapshot = EntitySnapshot::from(created);
                    if let Some(slot) = entities
                        .iter()
                        .position(|e| e.entity_id == snapshot.entity_id)
                    {
                        entities[slot] = snapshot;
                    } else {
                        entities.push(snapshot);
                    }
                }
                for update in &delta.updated {
                    if let Some(slot) = entities
                        .iter()
                        .position(|e| e.entity_id == update.entity_id)
                    {
                        entities[slot].apply_state_update(update);
                    }
                }
            } else {
                let mut index: HashMap<EntityId, usize> = entities
                    .iter()
                    .enumerate()
                    .map(|(i, e)| (e.entity_id, i))
                    .collect();
                for created in &delta.created {
                    let snapshot = EntitySnapshot::from(created);
                    if let Some(slot) = index.get(&snapshot.entity_id).copied() {
                        entities[slot] = snapshot;
                    } else {
                        index.insert(snapshot.entity_id, entities.len());
                        entities.push(snapshot);
                    }
                }
                for update in &delta.updated {
                    if let Some(&slot) = index.get(&update.entity_id) {
                        entities[slot].apply_state_update(update);
                    }
                }
            }
        }
        // Bug №820: avoid O(n*m) membership scans on destroyed lists.
        // Bug #939: for tiny destroy lists, a linear scan avoids HashSet alloc.
        if !delta.destroyed.is_empty() {
            if delta.destroyed.len() <= 8 {
                entities.retain(|e| !delta.destroyed.contains(&e.entity_id));
            } else {
                let destroyed: HashSet<EntityId> = delta.destroyed.iter().copied().collect();
                entities.retain(|e| !destroyed.contains(&e.entity_id));
            }
        }

        // Bug №637: same index rewrite for the projectile half.
        // Bug #939: skip the index when only projectile destroys are present.
        // For tiny created/updated sets, linear scan avoids HashMap allocation.
        // Bug #971: reserve for the pushes up front.
        if !delta.projectile_created.is_empty() {
            projectiles.reserve(delta.projectile_created.len());
        }
        let pchange_count = delta.projectile_created.len() + delta.projectile_updated.len();
        if pchange_count > 0 {
            if pchange_count <= 8 {
                for created in &delta.projectile_created {
                    let snapshot = ProjectileSnapshot::from(created);
                    if let Some(slot) = projectiles
                        .iter()
                        .position(|p| p.entity_id == snapshot.entity_id)
                    {
                        projectiles[slot] = snapshot;
                    } else {
                        projectiles.push(snapshot);
                    }
                }
                for update in &delta.projectile_updated {
                    if let Some(slot) = projectiles
                        .iter()
                        .position(|p| p.entity_id == update.entity_id)
                    {
                        projectiles[slot].apply_state_update(update);
                    }
                }
            } else {
                let mut pindex: HashMap<EntityId, usize> = projectiles
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.entity_id, i))
                    .collect();
                for created in &delta.projectile_created {
                    let snapshot = ProjectileSnapshot::from(created);
                    if let Some(slot) = pindex.get(&snapshot.entity_id).copied() {
                        projectiles[slot] = snapshot;
                    } else {
                        pindex.insert(snapshot.entity_id, projectiles.len());
                        projectiles.push(snapshot);
                    }
                }
                for update in &delta.projectile_updated {
                    if let Some(&slot) = pindex.get(&update.entity_id) {
                        projectiles[slot].apply_state_update(update);
                    }
                }
            }
        }
        // Bug №820: avoid O(n*m) membership scans on destroyed projectile lists.
        // Bug #939: for tiny destroy lists, a linear scan avoids HashSet alloc.
        if !delta.projectile_destroyed.is_empty() {
            if delta.projectile_destroyed.len() <= 8 {
                projectiles.retain(|p| !delta.projectile_destroyed.contains(&p.entity_id));
            } else {
                let destroyed: HashSet<EntityId> =
                    delta.projectile_destroyed.iter().copied().collect();
                projectiles.retain(|p| !destroyed.contains(&p.entity_id));
            }
        }

        Snapshot {
            tick: Tick(delta.server_tick as u64),
            time: delta.server_time,
            entities,
            projectiles,
            // The merged snapshot carries no events — same contract as before
            // №637 (`Vec::new()`), events travel via the event stream.
            events: Vec::new(),
        }
    }

    /// Bug №637: this used to take `&self` and deep-copy both vectors
    /// (`iter().cloned().collect()`) into the result, on top of the caller
    /// already owning a base copy — four full entity/projectile copies per
    /// applied delta, each frame, layered. Taking `self` by value moves the
    /// vectors for free; the caller's base is a private clone or a boot
    /// snapshot, so nothing outside the call referenced it.
    ///
    /// Bug №745: kept as the ownership-move form for callers that own their
    /// base outright (the hot client path moved to the shared-base
    /// `apply_delta_on` twin — one whole-world clone per applied delta beats
    /// three at the old hand-off sites, and the merge logic is shared).
    pub fn apply_delta(self, delta: &StateDeltaPacket) -> Snapshot {
        Self::merge_delta(self.entities, self.projectiles, delta, None)
    }

    /// Bug №745: merge against a base the caller does NOT own — the buffer's
    /// newest snapshot is shared (`Arc`) with the ring, the interpolator and
    /// the coalescing slot, so it cannot be moved out of. The base vectors
    /// are cloned once into the result (one full-world allocation per
    /// applied delta instead of the three hand-off copies the owned form
    /// forced at call sites), and the exact same `merge_delta` keeps the
    /// created/updated/destroyed semantics identical to the by-value twin.
    ///
    /// `resync_layer`: a resync replaces the whole layer's content (see
    /// `merge_delta`), and the shared base stays untouched — the old code
    /// pruned an owned base in the caller; that mutation must not reach the
    /// snapshot other consumers still read.
    pub fn apply_delta_on(
        &self,
        delta: &StateDeltaPacket,
        resync_layer: Option<usize>,
    ) -> Snapshot {
        Self::merge_delta(
            self.entities.clone(),
            self.projectiles.clone(),
            delta,
            resync_layer,
        )
    }
}

#[cfg(test)]
mod apply_delta_tests {
    //! Behavioral coverage for the merge rewrite (Bug №637). The old code
    //! answered every created/updated record with a linear scan of the whole
    //! vector; the rewrite answers through an index. Same semantics must be
    //! pinned, because the index rewrite is exactly the kind of change that
    //! silently breaks record ordering or upsert handling.

    use crate::snapshot::*;
    use rfs_core::entity::HitMark;
    use rfs_core::math::*;
    use rfs_core::packet::*;
    use rfs_core::time::Tick;
    use rfs_core::world_position::*;
    use smallvec::SmallVec;

    fn entity(id: u64, health: f32) -> EntitySnapshot {
        EntitySnapshot {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(1.0, 2.0, 3.0), Quatf::IDENTITY, Vec3f::ONE),
            position_exact: WorldPosition::from_vec3(Vec3f::new(1.0, 2.0, 3.0)),
            velocity: Vec3f::ZERO,
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn wire_entity(id: u64, health: f32) -> EntityState {
        EntityState {
            entity_id: EntityId::new(id),
            entity_type: EntityType::Ship,
            transform: Transform::new(Vec3f::new(9.0, 0.0, 0.0), Quatf::IDENTITY, Vec3f::ONE)
                .into(),
            velocity: Vec3f::new(5.0, 0.0, 0.0),
            angular_velocity: Vec3f::ZERO,
            health,
            max_health: 100.0,
            flags: EntityFlags::NONE,
            ship_data: None,
            station_data: None,
            player_data: None,
        }
    }

    fn projectile(id: u64, lifetime: f32) -> ProjectileSnapshot {
        ProjectileSnapshot {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: WorldPosition::from_vec3(Vec3f::new(1.0, 1.0, 1.0)),
            velocity: Vec3f::new(10.0, 0.0, 0.0),
            spawn_tick: 1,
            lifetime,
            owner: EntityId::new(1),
            damage: 5.0,
            penetration: 0.0,
        }
    }

    fn wire_projectile(id: u64) -> ProjectileState {
        ProjectileState {
            entity_id: EntityId::new(id),
            projectile_type: ProjectileType::Cannonball,
            position: WirePosition::from_world(WorldPosition::from_vec3(Vec3f::new(2.0, 2.0, 2.0))),
            velocity: Vec3f::new(3.0, 0.0, 0.0),
            spawn_tick: 2,
            lifetime: 7.0,
            owner: EntityId::new(1),
            damage: 9.0,
            penetration: 0.0,
        }
    }

    fn base_snapshot() -> Snapshot {
        Snapshot {
            tick: Tick(10),
            time: 10.0 / 30.0,
            entities: vec![entity(1, 100.0), entity(2, 90.0)],
            projectiles: vec![projectile(500, 4.0)],
            events: Vec::new(),
        }
    }

    fn delta() -> StateDeltaPacket {
        StateDeltaPacket {
            layer: LAYER_SHIP,
            base_tick: 10,
            server_tick: 12,
            server_time: 12.0 / 30.0,
            is_resync: false,
            created: Vec::new(),
            updated: Vec::new(),
            destroyed: Vec::new(),
            projectile_created: Vec::new(),
            projectile_updated: Vec::new(),
            projectile_destroyed: Vec::new(),
        }
    }

    /// Layered deltas carry `created` as an upsert: an id already present from
    /// a full state or another layer's resync must be replaced in place, not
    /// duplicated — and the records not named by the delta must all survive.
    ///
    /// The `updated` record for 3 (arriving *created* in this very delta) is
    /// the index-regression guard: the lookup must see entities created by the
    /// same delta, not only those that came with the base.
    #[test]
    fn a_created_record_upserts_in_place_instead_of_duplicating() {
        let mut d = delta();
        d.created = vec![wire_entity(2, 80.0), wire_entity(3, 70.0)];
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(3),
            transform: None,
            velocity: None,
            angular_velocity: None,
            health: Some(42.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });
        d.destroyed = vec![EntityId::new(1)];

        let merged = base_snapshot().apply_delta(&d);

        let ids: Vec<u64> = merged.entities.iter().map(|e| e.entity_id.0).collect();
        assert_eq!(
            ids,
            vec![2, 3],
            "existing id replaced in place, new id appended, destroyed dropped"
        );
        assert_eq!(
            merged.entities[0].health, 80.0,
            "the upsert replaces the stored record"
        );
        let created = merged
            .entities
            .iter()
            .find(|e| e.entity_id == EntityId::new(3))
            .expect("the created entity stays in the merged snapshot");
        assert_eq!(
            created.health, 42.0,
            "an update for an entity created by the same delta must reach it, not fall through the index"
        );
        assert_eq!(
            merged.tick,
            Tick(12),
            "the merged snapshot carries the delta's tick"
        );
    }

    /// Bug №1065: the ring answers two different questions. `get_latest` is
    /// the newest TICK (what interpolation needs); the merge base must be the
    /// last WRITE (what the next delta accumulates onto). Layers publish at
    /// different rates, so a layer's delta can legitimately target a lower
    /// tick than one another layer already applied.
    #[test]
    fn the_merge_base_follows_apply_order_not_the_highest_tick() {
        let buffer = SnapshotBuffer::new(16);
        let snap = |tick: u64, ids: &[u64]| Snapshot {
            tick: Tick(tick),
            time: tick as f64 / 30.0,
            entities: ids.iter().map(|id| entity(*id, 100.0)).collect(),
            projectiles: Vec::new(),
            events: Vec::new(),
        };
        buffer.write_snapshot(snap(100, &[1]));
        buffer.write_snapshot(snap(105, &[1, 2]));
        // A delta for another layer targets 101 and is written after 105.
        buffer.write_snapshot(snap(101, &[1, 2, 3]));

        assert_eq!(
            buffer.get_latest().unwrap().tick,
            Tick(105),
            "interpolation still reads the newest tick"
        );
        let merge = buffer.get_merge_base().expect("a write set the merge base");
        assert_eq!(
            merge.tick,
            Tick(101),
            "the next merge must see the last apply, not the highest tick"
        );
        assert!(
            merge
                .entities
                .iter()
                .any(|e| e.entity_id == EntityId::new(3)),
            "the merge base must carry the content of the last apply"
        );
    }

    /// Bug №1057: the merge chain must also follow a write the ring itself
    /// refuses because its window already moved past it (another layer applied
    /// a much higher tick). Leaving `merge_base` behind while the caller's
    /// applied clock moved is silent layer corruption.
    #[test]
    fn a_write_below_the_ring_base_still_moves_the_merge_chain() {
        let buffer = SnapshotBuffer::new(2);
        let snap = |tick: u64| Snapshot {
            tick: Tick(tick),
            time: tick as f64 / 30.0,
            entities: Vec::new(),
            projectiles: Vec::new(),
            events: Vec::new(),
        };
        buffer.write_snapshot(snap(100));
        buffer.write_snapshot(snap(200)); // the 2-wide ring's base moves past 150
        assert_eq!(buffer.get_merge_base().unwrap().tick, Tick(200));
        buffer.write_snapshot(snap(150)); // refused by the ring, still applied
        assert_eq!(
            buffer.get_merge_base().unwrap().tick,
            Tick(150),
            "the next merge must start from the applied snapshot, not an older one"
        );
    }

    /// A partial update name-touches only its fields: everything left None
    /// keeps the stored value.
    #[test]
    fn a_partial_update_touches_only_its_fields() {
        let mut d = delta();
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(1),
            transform: None,
            velocity: Some(Vec3f::new(2.0, 0.0, 0.0)),
            angular_velocity: None,
            health: Some(50.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });

        let merged = base_snapshot().apply_delta(&d);

        let updated = &merged.entities[0];
        assert_eq!(updated.health, 50.0);
        assert_eq!(updated.velocity, Vec3f::new(2.0, 0.0, 0.0));
        assert_eq!(
            updated.transform.position,
            Vec3f::new(1.0, 2.0, 3.0),
            "fields the delta left None keep the stored value"
        );
        assert_eq!(
            merged.entities[1].health, 90.0,
            "records outside the delta stay untouched"
        );
    }

    /// Projectile side has its own three branches (upsert, partial update,
    /// destroy). None-fields of a partial update keep the stored values, so
    /// the update names only velocity/lifetime and the position must survive.
    #[test]
    fn a_projectile_delta_upserts_and_partially_updates() {
        let mut d = delta();
        d.projectile_created = vec![wire_projectile(600)];
        d.projectile_updated.push(ProjectileStateUpdate {
            entity_id: EntityId::new(500),
            position: None,
            velocity: Some(Vec3f::new(1.0, 1.0, 1.0)),
            lifetime: Some(2.0),
        });

        let merged = base_snapshot().apply_delta(&d);

        assert_eq!(
            merged.projectiles.len(),
            2,
            "created arrives alongside the base shell"
        );
        let updated = &merged.projectiles[0];
        assert_eq!(updated.entity_id, EntityId::new(500));
        // Bug №24 semantics: None keeps the stored value in place.
        assert_eq!(
            updated.position,
            WorldPosition::from_vec3(Vec3f::new(1.0, 1.0, 1.0)),
            "position the delta left None keeps the stored value"
        );
        assert_eq!(updated.velocity, Vec3f::new(1.0, 1.0, 1.0));
        assert_eq!(updated.lifetime, 2.0);
        assert_eq!(merged.projectiles[1].entity_id, EntityId::new(600));
        assert_eq!(
            merged.projectiles[1].position,
            WorldPosition::from_vec3(Vec3f::new(2.0, 2.0, 2.0))
        );
    }

    /// `projectile_destroyed` removes exactly the named ids and nothing else.
    #[test]
    fn a_projectile_destroy_removes_exactly_the_named_id() {
        let mut d = delta();
        d.projectile_created = vec![wire_projectile(600)];
        d.projectile_destroyed = vec![EntityId::new(500)];

        let merged = base_snapshot().apply_delta(&d);

        let ids: Vec<u64> = merged.projectiles.iter().map(|p| p.entity_id.0).collect();
        assert_eq!(ids, vec![600], "the named shell is gone, the rest stays");
    }

    /// Bug №672: the full-state branch — `Snapshot::to_state_packet`, fed by
    /// `EntitySnapshot::to_state` and the whole `to_state` family for
    /// ship/station/player/compartment/projectile — must carry every snapshot
    /// field through the wire round-trip. The recipient rebuilds its view with
    /// the symmetric `From<&EntityState>`s, so a field dropped on the way out
    /// shows up here as a changed snapshot, not as a silent gap.
    #[test]
    fn a_full_state_packet_carries_every_field_back() {
        let source = EntitySnapshot {
            entity_id: EntityId::new(2),
            entity_type: EntityType::Ship,
            transform: Transform::new(
                Vec3f::new(4.0, 5.0, 6.0),
                Quatf::from_euler(0.1, 0.2, 0.0),
                Vec3f::ONE,
            ),
            position_exact: WorldPosition::new(4.0, 5.0, 6.0),
            velocity: Vec3f::new(3.0, 0.0, 0.0),
            angular_velocity: Vec3f::new(0.0, 0.1, 0.0),
            health: 70.0,
            max_health: 100.0,
            // Anything but the NONE constant: a dropped field must change the
            // round-trip, so neither side may match a default here.
            flags: EntityFlags::ON_FIRE | EntityFlags::FLOODING,
            ship_data: Some(ShipSnapshotData {
                ship_class_id: 7,
                compartments: vec![CompartmentSnapshot {
                    compartment_id: EntityId::new(1001),
                    water_level: 30.0,
                    max_water_level: 100.0,
                    is_sealed: false,
                    is_breached: true,
                    fire_intensity: 0.0,
                    pump_active: true,
                    connected_compartments: SmallVec::from_slice(&[EntityId::new(1002)]),
                }],
                stations: vec![EntityId::new(2001)],
                fuel: 400.0,
                max_fuel: 500.0,
                speed: 12.0,
                max_speed: 30.0,
                heading: 1.5,
                rudder_angle: -0.2,
                throttle: 0.8,
                last_hit: Some(HitMark {
                    hit_tick: 55,
                    position: Vec3f::new(9.0, 0.0, 0.0),
                    normal: Vec3f::new(-1.0, 0.0, 0.0),
                    compartment: Some(EntityId::new(1001)),
                    damage: 42.0,
                }),
            }),
            station_data: Some(StationSnapshotData {
                station_type: StationType::Gun,
                occupant: Some(EntityId::new(42)),
                yaw: 0.5,
                pitch: -0.1,
                reload_progress: 0.25,
                ammo_type: 3,
                ammo_count: 20,
                max_ammo: 50,
                health: 400.0,
                max_health: 500.0,
                cooldown: 2.0,
                max_cooldown: 10.0,
                is_operational: true,
            }),
            player_data: Some(PlayerSnapshotData {
                player_id: 42,
                name: "fixture".into(),
                team: 1,
                current_station: Some(EntityId::new(2001)),
                current_ship: Some(EntityId::new(2)),
                posture: PlayerPosture::Seated,
                health: 90.0,
                stamina: 80.0,
            }),
        };

        let packet = Snapshot {
            tick: Tick(12),
            time: 0.4,
            entities: vec![source.clone()],
            projectiles: vec![],
            events: Vec::new(),
        }
        .to_state_packet();

        let restored = EntitySnapshot::from(&packet.entities[0]);

        // Bug №746: the transform rides the quantized wire form — position
        // and scale are exact, the rotation reconstructs within the codec
        // residual (≤ 1.5e-4 per component; the step is 1/32767 ≈ 3e-5 plus
        // reconstruction margin). Every other field must survive bitwise —
        // that is what a dropped wire field is for: it shows up as here, not
        // as a silent gap.
        assert_eq!(restored.entity_id, source.entity_id, "entity_id dropped");
        assert_eq!(
            restored.entity_type, source.entity_type,
            "entity_type dropped"
        );
        assert_eq!(restored.velocity, source.velocity, "velocity dropped");
        assert_eq!(
            restored.angular_velocity, source.angular_velocity,
            "angular_velocity dropped"
        );
        assert_eq!(restored.health, source.health, "health dropped");
        assert_eq!(restored.max_health, source.max_health, "max_health dropped");
        assert_eq!(restored.flags, source.flags, "flags dropped");
        assert_eq!(restored.ship_data, source.ship_data, "ship_data dropped");
        assert_eq!(
            restored.station_data, source.station_data,
            "station_data dropped"
        );
        assert_eq!(
            restored.player_data, source.player_data,
            "player_data dropped"
        );
        assert_eq!(
            restored.transform.position, source.transform.position,
            "position dropped"
        );
        assert_eq!(
            restored.transform.scale, source.transform.scale,
            "scale dropped"
        );
        let r = restored.transform.rotation;
        let s = source.transform.rotation;
        // The wire canonizes the binary sign (q ≡ −q): align hemispheres
        // before the component compare.
        let dot = r.x * s.x + r.y * s.y + r.z * s.z + r.w * s.w;
        let sign = if dot < 0.0 { -1.0 } else { 1.0 };
        for (a, b, what) in [
            (r.x * sign, s.x, "x"),
            (r.y * sign, s.y, "y"),
            (r.z * sign, s.z, "z"),
            (r.w * sign, s.w, "w"),
        ] {
            assert!(
                (a - b).abs() <= 1.5e-4,
                "rotation.{what} drifted by {:.2e} through the quantized wire",
                (a - b).abs()
            );
        }
    }

    /// Bug №746: the wire transform merges like any other Option field — the
    /// record replaces the entity transform wholesale, so the quantized wire
    /// form is all the consumer ever sees. Position and scale arrive exact,
    /// the rotation within the codec residual (step 1/32767 ≈ 3e-5, bound
    /// pinned here with margin).
    #[test]
    fn a_delta_merge_replaces_the_entity_transform_with_the_wire_value() {
        let target = Transform::new(
            Vec3f::new(412.5, -90.25, 1024.0),
            Quatf::from_euler(2.1, -0.7, 0.5),
            Vec3f::ONE,
        );
        let mut d = delta();
        d.updated.push(EntityStateUpdate {
            entity_id: EntityId::new(1),
            transform: Some(WireTransform::from_transform(&target)),
            velocity: None,
            angular_velocity: None,
            health: None,
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        });

        let merged = base_snapshot().apply_delta_on(&d, None);

        let got = merged.entities[0].transform;
        assert_eq!(
            got.position, target.position,
            "position is exact through the wire"
        );
        assert_eq!(
            got.scale,
            Vec3f::ONE,
            "the ONE-scale fast path decodes to exactly ONE"
        );
        // The wire canonizes the binary sign (q ≡ −q): align hemispheres
        // before the component compare.
        let dot = got.rotation.x * target.rotation.x
            + got.rotation.y * target.rotation.y
            + got.rotation.z * target.rotation.z
            + got.rotation.w * target.rotation.w;
        let s = if dot < 0.0 { -1.0 } else { 1.0 };
        let worst = [
            (s * got.rotation.x - target.rotation.x).abs(),
            (s * got.rotation.y - target.rotation.y).abs(),
            (s * got.rotation.z - target.rotation.z).abs(),
            (s * got.rotation.w - target.rotation.w).abs(),
        ]
        .into_iter()
        .fold(0.0f32, f32::max);
        assert!(
            worst <= 1.5e-4,
            "rotation drifted {worst:.2e} through the quantized merge (bound 1.5e-4)"
        );
    }

    /// Bug №672 (delta branch): `DeltaSnapshot::to_state_delta` feeds both
    /// `to_state_update` converters. The packet must apply onto a base
    /// snapshot exactly like the records say — created upserts, the partial
    /// update names its fields, and a None stays None through the converter.
    #[test]
    fn a_state_delta_packet_applies_like_the_records_say() {
        let source = entity(4, 60.0);
        let update = EntityUpdate {
            entity_id: EntityId::new(1),
            transform: None,
            position_exact: None,
            velocity: Some(Vec3f::new(6.0, 0.0, 0.0)),
            angular_velocity: None,
            health: Some(50.0),
            flags: None,
            ship_data: None,
            station_data: None,
            player_data: None,
        };
        let proj_update = ProjectileUpdate {
            entity_id: EntityId::new(500),
            position: Some(WorldPosition::from_vec3(Vec3f::new(5.0, 5.0, 5.0))),
            velocity: None,
            lifetime: Some(9.0),
        };

        let packet = DeltaSnapshot {
            layer: LAYER_SHIP,
            base_tick: Tick(10),
            target_tick: Tick(12),
            target_time: 12.0 / 30.0,
            created: vec![source.clone()],
            updated: vec![update],
            destroyed: vec![EntityId::new(2)],
            projectile_created: vec![],
            projectile_updated: vec![proj_update],
            projectile_destroyed: vec![],
        }
        .to_state_delta();

        // The created record survived the converter: the recipient can
        // rebuild the source snapshot from exactly what arrived.
        assert_eq!(
            EntitySnapshot::from(&packet.created[0]),
            source,
            "the created record changed shape through to_state"
        );
        assert_eq!(
            packet.updated[0].entity_id,
            EntityId::new(1),
            "the update record keeps its subject"
        );
        assert_eq!(packet.updated[0].health, Some(50.0));
        assert_eq!(packet.updated[0].velocity, Some(Vec3f::new(6.0, 0.0, 0.0)));
        assert_eq!(
            packet.updated[0].angular_velocity, None,
            "None must stay None through the update converter (bug №24 semantics)"
        );
        assert_eq!(packet.destroyed, vec![EntityId::new(2)]);
        assert_eq!(
            packet.projectile_updated[0].position,
            Some(WirePosition::from_world(WorldPosition::from_vec3(
                Vec3f::new(5.0, 5.0, 5.0)
            )))
        );
        assert_eq!(packet.projectile_updated[0].lifetime, Some(9.0));
        assert_eq!(
            packet.projectile_updated[0].velocity, None,
            "None must stay None through the update converter (bug №24 semantics)"
        );

        // And it applies: the merge is the consumer the packet is built for.
        let merged = base_snapshot().apply_delta(&packet);
        assert_eq!(
            merged
                .entities
                .iter()
                .map(|e| e.entity_id.0)
                .collect::<Vec<_>>(),
            vec![1, 4],
            "created became an entity, destroyed is gone"
        );
        assert_eq!(merged.entities[0].health, 50.0);
        assert_eq!(merged.entities[0].velocity, Vec3f::new(6.0, 0.0, 0.0));
        let restored = &merged.entities[1];
        assert_eq!(
            restored.health, 60.0,
            "the created record carries its own health through the full path"
        );
        assert_eq!(
            merged.projectiles[0].position,
            WorldPosition::from_vec3(Vec3f::new(5.0, 5.0, 5.0))
        );
        assert_eq!(merged.projectiles[0].lifetime, 9.0);
        assert_eq!(
            merged.projectiles[0].velocity,
            Vec3f::new(10.0, 0.0, 0.0),
            "fields the update left None keep the stored value"
        );
    }
}
