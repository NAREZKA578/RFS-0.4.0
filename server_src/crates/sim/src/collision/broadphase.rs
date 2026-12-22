//! Spatial hash broadphase over world-space object bounds.

use std::collections::HashMap;

use rfs_core::entity::EntityId;
use rfs_core::math::{Bounds, Vec3f};

use super::types::CollisionObject;

pub(super) struct Broadphase {
    pub(super) grid: HashMap<(i32, i32, i32), Vec<EntityId>>,
    cell_size: f32,
    pub(super) object_bounds: HashMap<EntityId, Bounds>,
}

impl Broadphase {
    /// One object may cover at most this many cells per axis. A finite but
    /// absurd half extent (corrupt data, or a saturated f32 -> i32 cast)
    /// otherwise makes the insert/remove loops iterate billions of empty
    /// cells: a hang, not a slow frame. 64 cells at 100 m is 6.4 km per axis,
    /// far beyond any authored world object.
    pub(super) const MAX_CELLS_PER_AXIS: i64 = 64;

    pub(super) fn new() -> Self {
        Self {
            grid: HashMap::new(),
            cell_size: 100.0,
            object_bounds: HashMap::new(),
        }
    }

    /// A box the grid can actually index. Non-finite corners have no cell, so
    /// they read as the origin (the same "unusable reads as zero" rule the
    /// shapes use); an inverted box is normalized first.
    fn usable_bounds(bounds: Bounds) -> Bounds {
        if bounds.min.is_finite() && bounds.max.is_finite() {
            bounds.normalized()
        } else {
            Bounds::new(Vec3f::ZERO, Vec3f::ZERO)
        }
    }

    pub(super) fn add_object(&mut self, entity_id: EntityId, bounds: Bounds) {
        let bounds = Self::usable_bounds(bounds);
        self.object_bounds.insert(entity_id, bounds);
        self.insert_into_grid(entity_id, &bounds);
    }

    pub(super) fn remove_object(&mut self, entity_id: EntityId) {
        self.object_bounds.remove(&entity_id);
        for cell in self.grid.values_mut() {
            cell.retain(|&id| id != entity_id);
        }
    }

    pub(super) fn update_object(&mut self, entity_id: EntityId, bounds: Bounds) {
        let bounds = Self::usable_bounds(bounds);
        // Bug №243: the old code only removed the id from cells it had *left*
        // and then unconditionally pushed it into the current cells. An object
        // whose cell range did not change (a stationary object, or a move by a
        // whole number of cells) therefore kept every old entry AND gained a
        // fresh one on every call — the id count grew without bound with the
        // tick count, leaking memory and making every query process the same
        // object many times over.
        //
        // The id is now removed from the *entire* old range first, so the
        // membership is exactly "the current range" and a repeated call with
        // the same bounds is a no-op.
        if let Some(old) = self.object_bounds.get(&entity_id).copied() {
            let (old_min, old_max) = self.cell_range(&old);
            for x in old_min.0..=old_max.0 {
                for y in old_min.1..=old_max.1 {
                    for z in old_min.2..=old_max.2 {
                        if let Some(cell) = self.grid.get_mut(&(x, y, z)) {
                            cell.retain(|&id| id != entity_id);
                        }
                    }
                }
            }
        }

        self.object_bounds.insert(entity_id, bounds);
        self.insert_into_grid(entity_id, &bounds);
    }

    fn insert_into_grid(&mut self, entity_id: EntityId, bounds: &Bounds) {
        let (min, max) = self.cell_range(bounds);
        for x in min.0..=max.0 {
            for y in min.1..=max.1 {
                for z in min.2..=max.2 {
                    let cell = self.grid.entry((x, y, z)).or_default();
                    // Belt and braces: never store a duplicate even if the
                    // bookkeeping above were to change again.
                    if !cell.contains(&entity_id) {
                        cell.push(entity_id);
                    }
                }
            }
        }
    }

    /// The cells a box covers, bounded per axis so a corrupt extent cannot
    /// turn the insert loop into a hang.
    pub(super) fn cell_range(&self, bounds: &Bounds) -> ((i32, i32, i32), (i32, i32, i32)) {
        let min = self.world_to_cell(bounds.min);
        let max = self.world_to_cell(bounds.max);
        let axis = |lo: i32, hi: i32| {
            let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
            if (hi as i64 - lo as i64) >= Self::MAX_CELLS_PER_AXIS {
                (lo, lo + (Self::MAX_CELLS_PER_AXIS as i32 - 1))
            } else {
                (lo, hi)
            }
        };
        let x = axis(min.0, max.0);
        let y = axis(min.1, max.1);
        let z = axis(min.2, max.2);
        ((x.0, y.0, z.0), (x.1, y.1, z.1))
    }

    pub(super) fn world_to_cell(&self, pos: Vec3f) -> (i32, i32, i32) {
        // i64 first: f32 -> i32 saturates for huge finite values, and the
        // saturated range is what made the loops unbounded. The result is
        // narrowed to i32 (every cell index must fit the grid key), but NOT
        // clamped to `MAX_CELLS_PER_AXIS`: that limit is about how many cells
        // one object's extent may span, and clamping the coordinate itself
        // put every object beyond 6.4 km into the same cell, degrading the
        // broadphase to O(n²) out there. The span clamp lives in `cell_range`.
        // NaN casts to 0, which the usable-bounds rule already keeps out.
        let cell = |v: f32| {
            ((v / self.cell_size).floor() as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32
        };
        (cell(pos.x), cell(pos.y), cell(pos.z))
    }

    pub(super) fn get_pairs(&self, objects: &[CollisionObject]) -> Vec<(usize, usize)> {
        let mut pairs = Vec::new();
        let mut seen = std::collections::HashSet::new();

        // Bug №1035: every cell entry used to trigger a linear scan of the
        // whole object list to recover its slot. The map is built once, so the
        // cost of a query follows the number of candidate pairs, not n².
        // First-wins matches what the old `position` scan returned.
        let mut index: HashMap<EntityId, usize> = HashMap::with_capacity(objects.len());
        for (slot, object) in objects.iter().enumerate() {
            index.entry(object.entity_id).or_insert(slot);
        }

        for (i, obj_a) in objects.iter().enumerate() {
            let bounds = &self.object_bounds[&obj_a.entity_id];
            // The span clamp, not the raw coordinates: a corrupt extent must
            // not turn this walk into billions of empty cells.
            let (min, max) = self.cell_range(bounds);

            for x in min.0..=max.0 {
                for y in min.1..=max.1 {
                    for z in min.2..=max.2 {
                        if let Some(cell_objects) = self.grid.get(&(x, y, z)) {
                            for &entity_b in cell_objects {
                                if entity_b == obj_a.entity_id {
                                    continue;
                                }

                                if let Some(&j) = index.get(&entity_b) {
                                    let key = if i < j { (i, j) } else { (j, i) };
                                    if seen.insert(key) {
                                        pairs.push(key);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        pairs
    }
}
