//! Stage II / 5.2: the authoritative simulation's entity-component core.
//!
//! This module is deliberately introduced without changing the shape of
//! `TickSystem`'s public API. The tick already had three of the four things an
//! ECS needs — a named schedule, ordered views and a command buffer — but the
//! entities themselves were raw `HashMap`/`Vec` entries with no identity
//! lifetime. That is the gap closed here:
//!
//! * [`EntityRegistry`] mints generation-protected ids and owns the lifetime of
//!   an entity. A stale id cannot resurrect the slot a live entity now occupies.
//! * [`ComponentStorage`] is the chosen alternative to archetypes: typed
//!   sparse-set tables. Hulls, integrators and shells have disjoint component
//!   sets and are read in different phases, so moving whole records between
//!   archetypes would cost more than it saves.
//! * [`StageAccess`] declares what a pass reads and writes, and
//!   [`SystemScheduler`] turns that into a checkable contract. `TickSystem`
//!   validates that contract on the tick path before running any stage.
//!
//! The schedule stays sequential. Rayon is used only inside a stage over
//! disjoint component slices, and results are sorted before publication. The
//! scheduler is the contract a future parallel executor must satisfy before it
//! may fuse stages; it is not itself a parallel executor.

use std::collections::{hash_map::Entry, HashMap};
use std::sync::OnceLock;

use rayon::prelude::*;
use rfs_core::entity::EntityId;

/// Component classes and published buffers the authoritative tick accesses.
///
/// A bit per class, not a `HashSet`: access masks are `Copy`, compared on every
/// stage boundary, and must never allocate on the tick path. `COLLISION` and
/// `EVENT` are buffers rather than entity components, but they are published
/// state and must still be declared by the stage that writes them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComponentMask(u32);

impl ComponentMask {
    pub const EMPTY: Self = Self(0);
    pub const HULL: Self = Self(1 << 0);
    pub const HULL_STATE: Self = Self(1 << 1);
    pub const PHYSICS: Self = Self(1 << 2);
    pub const PROJECTILE: Self = Self(1 << 3);
    pub const DAMAGE: Self = Self(1 << 4);
    pub const OBSTACLE: Self = Self(1 << 5);
    pub const COLLISION: Self = Self(1 << 6);
    pub const EVENT: Self = Self(1 << 7);

    pub const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

/// What one named pass touches. Writes are also reads: a component cannot be
/// updated without being observed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StageAccess {
    pub reads: ComponentMask,
    pub writes: ComponentMask,
}

impl StageAccess {
    pub const fn new(reads: ComponentMask, writes: ComponentMask) -> Self {
        Self { reads, writes }
    }

    pub const fn touched(self) -> ComponentMask {
        self.reads.union(self.writes)
    }

    /// Whether two passes may share a parallel stage.
    ///
    /// Two readers are fine. Any pair with at least one writer is not: the
    /// result would depend on which one ran first.
    pub const fn conflicts_with(self, other: Self) -> bool {
        self.writes.intersects(other.touched()) || other.writes.intersects(self.touched())
    }
}

/// Entity lifetimes, with a generation in the high half of [`EntityId`].
///
/// Ids created before this core existed are adopted with generation 0: they
/// keep working and are never mistaken for a recycled slot. Only ids minted by
/// [`Self::spawn`] carry a generation and get stale-id protection.
#[derive(Clone, Debug)]
pub struct EntityRegistry {
    slots: Vec<Slot>,
    free: Vec<u32>,
    /// Ids from outside the registry (map obstacles, legacy callers). Kept in a
    /// map rather than folded into `slots`: a raw id's low bits are not an index
    /// this registry owns, and must not collide with one that is.
    adopted: HashMap<EntityId, ComponentMask>,
    live: usize,
}

#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    generation: u32,
    alive: bool,
    mask: ComponentMask,
}

impl Default for EntityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl EntityRegistry {
    pub fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: Vec::new(),
            adopted: HashMap::new(),
            live: 0,
        }
    }

    /// Mint a fresh identity. Generation 0 is reserved for legacy/adopted ids,
    /// so the first use of a slot is generation 1 even at index 0.
    pub fn spawn(&mut self) -> EntityId {
        let index = match self.free.pop() {
            Some(index) => index,
            None => {
                let index = u32::try_from(self.slots.len()).expect("entity index space exhausted");
                self.slots.push(Slot {
                    generation: 1,
                    alive: false,
                    mask: ComponentMask::default(),
                });
                index
            }
        };
        let slot = &mut self.slots[index as usize];
        debug_assert!(!slot.alive, "a free slot must not be live");
        slot.alive = true;
        slot.mask = ComponentMask::default();
        self.live += 1;
        EntityId::from_parts(index, slot.generation)
    }

    /// Accept an id that was created outside this registry.
    ///
    /// Returns false for a generated id whose slot is not live in this registry,
    /// or whose generation no longer matches — adopting it would make a stale
    /// handle live again. `EntityId` does not carry registry identity, so two
    /// registries can mint the same id; callers keep registries disjoint by
    /// construction rather than asking this method to detect that case.
    pub fn adopt(&mut self, id: EntityId) -> bool {
        if id.is_nil() {
            return false;
        }
        if id.generation() != 0 {
            let Some(slot) = self.slots.get_mut(id.index() as usize) else {
                return false;
            };
            if !slot.alive || slot.generation != id.generation() {
                return false;
            }
            return true;
        }
        match self.adopted.entry(id) {
            Entry::Vacant(entry) => {
                entry.insert(ComponentMask::default());
                self.live += 1;
            }
            // Re-adopting an id that is already live must not drop the
            // components it owns: callers adopt at several ingestion points,
            // and a reset mask would make those components unqueryable.
            Entry::Occupied(_) => {}
        }
        true
    }

    pub fn is_alive(&self, id: EntityId) -> bool {
        if id.is_nil() {
            return false;
        }
        if id.generation() != 0 {
            return self
                .slots
                .get(id.index() as usize)
                .is_some_and(|slot| slot.alive && slot.generation == id.generation());
        }
        self.adopted.contains_key(&id)
    }

    pub fn contains(&self, id: EntityId) -> bool {
        self.is_alive(id)
    }

    /// End an identity. A recycled slot gets the next generation; a slot whose
    /// generation is exhausted is retired permanently instead of wrapping.
    pub fn despawn(&mut self, id: EntityId) -> bool {
        if id.generation() != 0 {
            let Some(index) = usize::try_from(id.index()).ok() else {
                return false;
            };
            let Some(slot) = self.slots.get_mut(index) else {
                return false;
            };
            if !slot.alive || slot.generation != id.generation() {
                return false;
            }
            slot.alive = false;
            slot.mask = ComponentMask::default();
            self.live -= 1;
            if slot.generation < u32::MAX {
                slot.generation += 1;
                self.free.push(id.index());
            }
            return true;
        }
        if self.adopted.remove(&id).is_some() {
            self.live -= 1;
            true
        } else {
            false
        }
    }

    pub fn len(&self) -> usize {
        self.live
    }

    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// MATCH-02: end every identity at once for a new match.
    ///
    /// Generations are advanced, not erased: a slot freed here is recycled at
    /// the next generation, so an id minted for the old match stays stale even
    /// though its index comes back. Clearing `slots` wholesale would reset the
    /// generation counter and let an old handle address the new world's entity.
    pub fn clear(&mut self) {
        for (index, slot) in self.slots.iter_mut().enumerate() {
            if slot.alive {
                slot.alive = false;
                slot.mask = ComponentMask::default();
                if slot.generation < u32::MAX {
                    slot.generation += 1;
                    self.free.push(index as u32);
                }
            }
        }
        self.adopted.clear();
        self.live = 0;
    }

    pub fn mask(&self, id: EntityId) -> ComponentMask {
        if id.generation() != 0 {
            return self
                .slots
                .get(id.index() as usize)
                .filter(|slot| slot.alive && slot.generation == id.generation())
                .map(|slot| slot.mask)
                .unwrap_or_default();
        }
        self.adopted.get(&id).copied().unwrap_or_default()
    }

    pub fn add_component(&mut self, id: EntityId, component: ComponentMask) -> bool {
        let Some(mask) = self.mask_mut(id) else {
            return false;
        };
        *mask = mask.union(component);
        true
    }

    pub fn remove_component(&mut self, id: EntityId, component: ComponentMask) -> bool {
        let Some(mask) = self.mask_mut(id) else {
            return false;
        };
        *mask = mask.without(component);
        true
    }

    pub fn has_component(&self, id: EntityId, component: ComponentMask) -> bool {
        self.mask(id).contains(component)
    }

    fn mask_mut(&mut self, id: EntityId) -> Option<&mut ComponentMask> {
        if id.generation() != 0 {
            let slot = self.slots.get_mut(id.index() as usize)?;
            if !slot.alive || slot.generation != id.generation() {
                return None;
            }
            return Some(&mut slot.mask);
        }
        self.adopted.get_mut(&id)
    }
}

/// A typed sparse-set component table.
///
/// `index` is the lookup from entity id to a dense slot. A removal swaps the
/// last entry into the hole and fixes that one lookup, so iteration stays
/// compact without leaving tombstones behind. Order-sensitive passes call
/// [`Self::iter_ordered`]; they never rely on this physical order.
///
/// The id-sorted slot order that the ordered views walk is computed once per
/// table change and reused: it lives in `order` and every `&mut self` method
/// that can reorder, add or drop rows invalidates it. Bug №1036: recomputing
/// and sorting it on every ordered read made each tick pay O(n log n) plus an
/// allocation per view for an order that had not changed.
#[derive(Debug)]
pub struct ComponentStorage<T> {
    entities: Vec<EntityId>,
    values: Vec<T>,
    index: HashMap<EntityId, usize>,
    order: OnceLock<Vec<usize>>,
}

/// Slots sorted by entity id. The one place the canonical order is built.
fn sorted_slots(entities: &[EntityId]) -> Vec<usize> {
    #[cfg(test)]
    ORDER_SORTS.with(|count| count.set(count.get() + 1));
    let mut order: Vec<usize> = (0..entities.len()).collect();
    order.sort_unstable_by_key(|&slot| entities[slot]);
    order
}

// Test-only counter of how many times the canonical order was rebuilt. It is
// thread-local so parallel tests do not see each other's sorts.
#[cfg(test)]
thread_local! {
    static ORDER_SORTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl<T> Default for ComponentStorage<T> {
    fn default() -> Self {
        Self {
            entities: Vec::new(),
            values: Vec::new(),
            index: HashMap::new(),
            order: OnceLock::new(),
        }
    }
}

impl<T: Clone> Clone for ComponentStorage<T> {
    fn clone(&self) -> Self {
        Self {
            entities: self.entities.clone(),
            values: self.values.clone(),
            index: self.index.clone(),
            // The canonical order is derived state, not owned data: a clone
            // rebuilds it lazily instead of copying a stale index.
            order: OnceLock::new(),
        }
    }
}

impl<T> ComponentStorage<T> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// MATCH-02: drop every row for a new match while keeping the allocated
    /// capacity, so match N+1 reuses the memory match N already paid for.
    pub fn clear(&mut self) {
        self.entities.clear();
        self.values.clear();
        self.index.clear();
        self.order = OnceLock::new();
    }

    pub fn contains(&self, id: EntityId) -> bool {
        self.index.contains_key(&id)
    }

    pub fn get(&self, id: EntityId) -> Option<&T> {
        self.index.get(&id).map(|&slot| &self.values[slot])
    }

    pub fn get_mut(&mut self, id: EntityId) -> Option<&mut T> {
        let slot = *self.index.get(&id)?;
        Some(&mut self.values[slot])
    }

    /// Insert or replace one component. Replacing the same id keeps its dense
    /// position and returns the old value.
    pub fn insert(&mut self, id: EntityId, value: T) -> Option<T> {
        if let Some(&slot) = self.index.get(&id) {
            return Some(std::mem::replace(&mut self.values[slot], value));
        }
        let slot = self.values.len();
        self.entities.push(id);
        self.values.push(value);
        self.index.insert(id, slot);
        self.order = OnceLock::new();
        None
    }

    pub fn remove(&mut self, id: EntityId) -> Option<T> {
        let slot = *self.index.get(&id)?;
        self.order = OnceLock::new();
        let last = self.values.len() - 1;
        let value = if slot == last {
            self.values.pop()?
        } else {
            self.values.swap_remove(slot)
        };
        self.entities.swap_remove(slot);
        self.index.remove(&id);
        if slot != last {
            let moved = self.entities[slot];
            self.index.insert(moved, slot);
        }
        Some(value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.entities.iter().copied().zip(self.values.iter())
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (EntityId, &mut T)> {
        let entities = &self.entities;
        let values = &mut self.values;
        entities.iter().copied().zip(values.iter_mut())
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.values.iter()
    }

    /// The id-sorted slot order, built once per table change.
    fn ordered_slots(&self) -> &[usize] {
        self.order.get_or_init(|| sorted_slots(&self.entities))
    }

    /// Deterministic view: every pass that can affect the result walks this
    /// order, never the physical insertion order of the sparse set.
    pub fn iter_ordered(&self) -> impl Iterator<Item = (EntityId, &T)> {
        let order = self.ordered_slots();
        let entities = &self.entities;
        let values = &self.values;
        order
            .iter()
            .copied()
            .map(move |slot| (entities[slot], &values[slot]))
    }

    pub fn values_ordered(&self) -> impl Iterator<Item = &T> {
        self.iter_ordered().map(|(_, value)| value)
    }

    /// Rebuild the table in place, preserving the relative order of survivors.
    ///
    /// Rebuilding rather than `swap_remove`ing matters: expiring one row must
    /// not reorder the rows that remain. Publication order is a separate
    /// decision — order-sensitive passes use [`Self::retain_mut_ordered`] and
    /// visit rows by entity id, never by this physical order.
    pub fn retain<F>(&mut self, mut predicate: F)
    where
        F: FnMut(EntityId, &T) -> bool,
    {
        self.retain_mut(|id, value| predicate(id, &*value));
    }

    pub fn retain_mut<F>(&mut self, mut predicate: F)
    where
        F: FnMut(EntityId, &mut T) -> bool,
    {
        let entities = std::mem::take(&mut self.entities);
        let values = std::mem::take(&mut self.values);
        self.index.clear();
        self.order = OnceLock::new();
        for (id, mut value) in entities.into_iter().zip(values) {
            if predicate(id, &mut value) {
                let slot = self.values.len();
                self.values.push(value);
                self.entities.push(id);
                self.index.insert(id, slot);
            }
        }
    }

    /// Stage II / 5.3: a mutating pass that publishes its results in the order
    /// it visits rows must visit them by entity id, not by insertion order.
    /// Survivors keep their physical order, so a removal cannot reorder the
    /// remaining shells relative to a replay made with a different spawn order.
    ///
    /// The visit order is the cached canonical one when it is still valid
    /// (Bug №1036: it used to be rebuilt and sorted on every call).
    pub fn retain_mut_ordered<F>(&mut self, mut predicate: F)
    where
        F: FnMut(EntityId, &mut T) -> bool,
    {
        let entities = std::mem::take(&mut self.entities);
        let mut values = std::mem::take(&mut self.values);
        self.index.clear();
        let order = self.order.take().unwrap_or_else(|| sorted_slots(&entities));

        let mut keep = vec![false; entities.len()];
        for &slot in &order {
            if predicate(entities[slot], &mut values[slot]) {
                keep[slot] = true;
            }
        }

        for (slot, (id, value)) in entities.into_iter().zip(values).enumerate() {
            if keep[slot] {
                let survivor_slot = self.values.len();
                self.values.push(value);
                self.entities.push(id);
                self.index.insert(id, survivor_slot);
            }
        }
    }
}

impl<T: Sync> ComponentStorage<T> {
    /// Parallel read over disjoint component values. The `(EntityId, &T)` pair
    /// keeps a pass from losing the identity it must report in its result.
    pub fn par_iter(&self) -> impl ParallelIterator<Item = (EntityId, &T)> + '_ {
        self.entities
            .par_iter()
            .copied()
            .zip(self.values.par_iter())
    }
}

impl<T: Send> ComponentStorage<T> {
    /// Parallel write over disjoint component values. A pass may use the id to
    /// look up immutable side tables (seeds, commands) without locking.
    pub fn par_iter_mut(&mut self) -> impl ParallelIterator<Item = (EntityId, &mut T)> + '_ {
        self.entities
            .par_iter()
            .copied()
            .zip(self.values.par_iter_mut())
    }
}

/// A named pass with its declared component access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SystemDescriptor {
    pub name: &'static str,
    pub access: StageAccess,
}

/// Why an ordered sequence of stages does not satisfy the scheduler contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchedulerError {
    /// The schedule named a pass the scheduler does not know.
    UnknownStage(&'static str),
    /// The stage and the scheduler disagree about what the pass touches.
    AccessMismatch {
        name: &'static str,
        declared: StageAccess,
        actual: StageAccess,
    },
}

/// The schedule's read/write contract.
///
/// The canonical scheduler is built from [`crate::schedule::TickStage`]. It is
/// deliberately a value a test can inspect: "the tick only reads two tables
/// here" has to be an assertion, not a comment. `TickSystem` checks this value
/// before each tick; the scheduler itself does not execute stages in parallel.
#[derive(Clone, Debug)]
pub struct SystemScheduler {
    systems: Vec<SystemDescriptor>,
}

impl SystemScheduler {
    pub fn new(systems: Vec<SystemDescriptor>) -> Self {
        Self { systems }
    }

    pub fn systems(&self) -> &[SystemDescriptor] {
        &self.systems
    }

    pub fn access(&self, name: &'static str) -> Option<StageAccess> {
        self.systems
            .iter()
            .find(|system| system.name == name)
            .map(|system| system.access)
    }

    /// Check one named stage against the registered contract.
    ///
    /// This is called on the tick path, so a stage that silently changes what it
    /// touches can no longer be fused with another pass on the strength of an
    /// outdated declaration.
    pub fn validate_stage(
        &self,
        name: &'static str,
        actual: StageAccess,
    ) -> Result<(), SchedulerError> {
        let declared = self
            .access(name)
            .ok_or(SchedulerError::UnknownStage(name))?;
        if declared != actual {
            return Err(SchedulerError::AccessMismatch {
                name,
                declared,
                actual,
            });
        }
        Ok(())
    }

    /// Check an ordered sequence of named stages against the contract.
    pub fn validate_stages<I>(&self, stages: I) -> Result<(), SchedulerError>
    where
        I: IntoIterator<Item = (&'static str, StageAccess)>,
    {
        for (name, actual) in stages {
            self.validate_stage(name, actual)?;
        }
        Ok(())
    }

    /// Two passes with overlapping writers may not be fused into one parallel
    /// stage. The canonical schedule is sequential, so this check documents why
    /// it cannot be flattened without adding explicit barriers.
    pub fn can_run_in_parallel(&self, first: &'static str, second: &'static str) -> bool {
        match (self.access(first), self.access(second)) {
            (Some(a), Some(b)) => !a.conflicts_with(b),
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recycled_entity_id_cannot_address_the_new_entity() {
        let mut registry = EntityRegistry::new();
        let first = registry.spawn();
        registry.add_component(first, ComponentMask::HULL);
        assert!(registry.despawn(first));
        assert!(!registry.is_alive(first));
        assert_eq!(registry.mask(first), ComponentMask::default());

        let second = registry.spawn();
        assert_ne!(first, second);
        assert!(registry.is_alive(second));
        assert!(
            !registry.is_alive(first),
            "a stale handle addressed the new slot"
        );
        assert!(
            !registry.despawn(first),
            "a stale handle despawned the new entity"
        );
        assert!(registry.is_alive(second));
    }

    #[test]
    fn legacy_ids_are_adopted_without_generation_protection() {
        let mut registry = EntityRegistry::new();
        let legacy = EntityId::new(77);
        assert_eq!(legacy.generation(), 0);
        assert!(registry.adopt(legacy));
        assert!(registry.is_alive(legacy));
        assert!(registry.despawn(legacy));
        assert!(!registry.is_alive(legacy));
        // A legacy id is not a slot index: adopting it must not consume one.
        assert_eq!(registry.spawn().index(), 0);
    }

    #[test]
    fn registry_identity_is_not_encoded_in_a_generated_id() {
        let mut first = EntityRegistry::new();
        let mut second = EntityRegistry::new();
        let first_id = first.spawn();
        let second_id = second.spawn();
        assert_eq!(
            first_id, second_id,
            "two registries minted the same identity"
        );
        assert!(
            second.adopt(first_id),
            "EntityId has no registry field; callers keep registries disjoint"
        );
    }

    #[test]
    fn re_adopting_a_legacy_id_keeps_its_components() {
        let mut registry = EntityRegistry::new();
        let id = EntityId::new(77);
        assert!(registry.adopt(id));
        assert!(registry.add_component(id, ComponentMask::HULL));
        assert!(registry.has_component(id, ComponentMask::HULL));

        assert!(registry.adopt(id), "a live legacy id must stay adoptable");
        assert!(
            registry.has_component(id, ComponentMask::HULL),
            "re-adoption wiped the components of a live entity"
        );
        assert_eq!(registry.len(), 1, "re-adoption counted a second entity");
    }

    #[test]
    fn a_component_table_keeps_its_lookup_after_a_swap_remove() {
        let mut table = ComponentStorage::new();
        let ids: Vec<EntityId> = [1, 2, 3].into_iter().map(EntityId::new).collect();
        for (n, id) in ids.iter().enumerate() {
            assert_eq!(table.insert(*id, n), None);
        }
        assert_eq!(table.remove(ids[0]), Some(0));
        assert_eq!(table.get(ids[0]), None, "the removed id still resolved");
        assert_eq!(table.get(ids[2]), Some(&2), "the moved id lost its lookup");
        assert_eq!(table.len(), 2);
    }

    #[test]
    fn ordered_views_do_not_depend_on_insertion_order() {
        let mut a = ComponentStorage::new();
        let mut b = ComponentStorage::new();
        for id in [9, 2, 5] {
            a.insert(EntityId::new(id), id);
        }
        for id in [5, 9, 2] {
            b.insert(EntityId::new(id), id);
        }
        let a: Vec<u64> = a.iter_ordered().map(|(id, _)| id.0).collect();
        let b: Vec<u64> = b.iter_ordered().map(|(id, _)| id.0).collect();
        assert_eq!(a, vec![2, 5, 9]);
        assert_eq!(a, b);
    }

    #[test]
    fn retain_keeps_survivor_order_and_index() {
        let mut table = ComponentStorage::new();
        for n in 0..5 {
            table.insert(EntityId::new(n), n);
        }
        table.retain(|_, value| *value % 2 == 0);
        assert_eq!(table.values().copied().collect::<Vec<_>>(), vec![0, 2, 4]);
        assert_eq!(table.get(EntityId::new(3)), None);
        assert_eq!(table.get(EntityId::new(4)), Some(&4));
    }

    #[test]
    fn ordered_retain_visits_by_entity_id_and_keeps_survivor_order() {
        let mut table = ComponentStorage::new();
        for id in [9, 2, 5] {
            table.insert(EntityId::new(id), id);
        }
        let mut visited = Vec::new();
        table.retain_mut_ordered(|id, value| {
            visited.push(id.0);
            *value += 1;
            true
        });
        assert_eq!(visited, vec![2, 5, 9], "the visit order was not sorted");
        assert_eq!(table.get(EntityId::new(2)), Some(&3));
        assert_eq!(table.get(EntityId::new(9)), Some(&10));
        let physical: Vec<u64> = table.iter().map(|(id, _)| id.0).collect();
        assert_eq!(
            physical,
            vec![9, 2, 5],
            "a sorted pass reordered the surviving rows"
        );
    }

    /// Sorts performed since the last call, on this test's thread.
    fn order_sorts() -> usize {
        ORDER_SORTS.with(|count| count.replace(0))
    }

    /// Bug №1036: every ordered read used to build and sort `Vec<usize>` of all
    /// slots. The canonical order is now built once per table change and
    /// shared by every ordered view until a mutation invalidates it.
    #[test]
    fn ordered_views_reuse_one_sorted_index_until_the_table_changes() {
        let mut table = ComponentStorage::new();
        for id in [9, 2, 5] {
            table.insert(EntityId::new(id), id);
        }
        let _ = order_sorts();

        let ids: Vec<u64> = table.iter_ordered().map(|(id, _)| id.0).collect();
        assert_eq!(ids, vec![2, 5, 9]);
        let _: Vec<&u64> = table.values_ordered().collect();
        let _: Vec<(EntityId, &u64)> = table.iter_ordered().collect();
        assert_eq!(
            order_sorts(),
            1,
            "each ordered read rebuilt and re-sorted the index"
        );

        table.insert(EntityId::new(7), 7);
        let ids: Vec<u64> = table.iter_ordered().map(|(id, _)| id.0).collect();
        assert_eq!(ids, vec![2, 5, 7, 9], "an insert left a stale order");
        assert_eq!(
            order_sorts(),
            1,
            "an insert must rebuild the index exactly once"
        );

        table.remove(EntityId::new(2));
        let values: Vec<u64> = table.values_ordered().copied().collect();
        assert_eq!(values, vec![5, 7, 9], "a remove left a stale order");
        assert_eq!(
            order_sorts(),
            1,
            "a remove must rebuild the index exactly once"
        );

        let mut visited = Vec::new();
        table.retain_mut_ordered(|id, _| {
            visited.push(id.0);
            true
        });
        assert_eq!(visited, vec![5, 7, 9], "retain lost the cached order");
        assert_eq!(
            order_sorts(),
            0,
            "retain rebuilt an order that was already valid"
        );
        let ids: Vec<u64> = table.iter_ordered().map(|(id, _)| id.0).collect();
        assert_eq!(ids, vec![5, 7, 9]);
        assert_eq!(
            order_sorts(),
            1,
            "retain left a stale order behind for the next read"
        );
    }

    #[test]
    fn two_readers_are_parallel_but_a_writer_is_not() {
        let reads = StageAccess::new(ComponentMask::HULL_STATE, ComponentMask::EMPTY);
        let write = StageAccess::new(ComponentMask::EMPTY, ComponentMask::HULL_STATE);
        assert!(!reads.conflicts_with(reads));
        assert!(reads.conflicts_with(write));
        assert!(write.conflicts_with(reads));
    }

    #[test]
    fn a_scheduler_only_knows_its_named_systems() {
        let scheduler = SystemScheduler::new(vec![SystemDescriptor {
            name: "advance",
            access: StageAccess::new(ComponentMask::PROJECTILE, ComponentMask::PROJECTILE),
        }]);
        assert!(!scheduler.can_run_in_parallel("advance", "advance"));
        assert!(!scheduler.can_run_in_parallel("advance", "unknown"));
    }

    #[test]
    fn a_scheduler_rejects_unknown_and_mismatched_stage_declarations() {
        let declared = StageAccess::new(ComponentMask::PROJECTILE, ComponentMask::PROJECTILE);
        let scheduler = SystemScheduler::new(vec![SystemDescriptor {
            name: "advance",
            access: declared,
        }]);

        assert_eq!(scheduler.validate_stage("advance", declared), Ok(()));
        assert_eq!(
            scheduler.validate_stage("unknown", declared),
            Err(SchedulerError::UnknownStage("unknown"))
        );
        let drifted = StageAccess::new(
            ComponentMask::PROJECTILE,
            ComponentMask::PROJECTILE.union(ComponentMask::EVENT),
        );
        assert_eq!(
            scheduler.validate_stage("advance", drifted),
            Err(SchedulerError::AccessMismatch {
                name: "advance",
                declared,
                actual: drifted,
            })
        );
        assert_eq!(
            scheduler.validate_stages([("advance", declared), ("unknown", declared)]),
            Err(SchedulerError::UnknownStage("unknown"))
        );
    }

    /// Deterministic property check, no dependency: the registry under 20 000
    /// random operations must match a reference model of the live set, and a
    /// dead id must never come back to life -- not even after `clear()`.
    #[test]
    fn the_registry_matches_a_reference_model_under_random_operations() {
        let mut state = 0x5EED_1234_5678_9ABCu64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut registry = EntityRegistry::new();
        let mut live: Vec<EntityId> = Vec::new();
        let mut ever = std::collections::HashSet::new();
        let mut dead = std::collections::HashSet::new();

        for _ in 0..20_000 {
            match next() % 4 {
                0 | 1 => {
                    let id = registry.spawn();
                    assert!(ever.insert(id), "an id was minted twice: {id:?}");
                    assert!(!dead.contains(&id), "a dead id came back: {id:?}");
                    assert!(registry.is_alive(id));
                    live.push(id);
                }
                2 if !live.is_empty() => {
                    let id = live.swap_remove((next() as usize) % live.len());
                    assert!(registry.despawn(id), "a live id refused to despawn");
                    dead.insert(id);
                    assert!(!registry.is_alive(id));
                    assert!(!registry.despawn(id), "a dead id despawned twice");
                }
                3 if !live.is_empty() => {
                    let id = live[(next() as usize) % live.len()];
                    assert!(registry.add_component(id, ComponentMask::HULL));
                    assert!(registry.has_component(id, ComponentMask::HULL));
                }
                _ => {}
            }
            assert_eq!(registry.len(), live.len(), "the live count drifted");
            for id in &live {
                assert!(registry.is_alive(*id), "a live id is not alive");
            }
        }

        // MATCH-02: `clear` invalidates every live handle by advancing
        // generations, so recycled slots never reopen an old identity.
        let before = live.clone();
        registry.clear();
        assert_eq!(registry.len(), 0);
        for id in before.iter() {
            assert!(!registry.is_alive(*id), "clear left {id:?} alive");
        }
        let fresh = registry.spawn();
        assert!(!before.contains(&fresh), "clear reopened an old identity");
        assert!(!dead.contains(&fresh));
    }

    /// Deterministic property check for the sparse set: 20 000 random
    /// insert/remove/get operations against a `HashMap` model. Invariants:
    /// the length agrees, the physical table has no duplicate id, and the
    /// ordered view is exactly the model sorted by id.
    #[test]
    fn component_storage_matches_a_hash_map_model_under_random_operations() {
        let mut state = 0x00DD_BA11u64 | 1;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut storage: ComponentStorage<u64> = ComponentStorage::new();
        let mut model: HashMap<EntityId, u64> = HashMap::new();

        for step in 0..20_000u64 {
            let id = EntityId::from_parts((next() % 128) as u32, (next() % 3) as u32 + 1);
            match next() % 5 {
                0..=2 => {
                    let value = next();
                    assert_eq!(storage.insert(id, value), model.insert(id, value));
                }
                3 => assert_eq!(storage.remove(id), model.remove(&id)),
                _ => assert_eq!(storage.get(id).copied(), model.get(&id).copied()),
            }
            assert_eq!(storage.len(), model.len(), "length drifted at {step}");

            let ids: Vec<EntityId> = storage.iter().map(|(id, _)| id).collect();
            let unique: std::collections::HashSet<EntityId> = ids.iter().copied().collect();
            assert_eq!(ids.len(), unique.len(), "duplicate id at {step}");

            // The ordered view is the expensive one: check it periodically.
            if step % 32 == 0 {
                let ordered: Vec<EntityId> = storage.iter_ordered().map(|(id, _)| id).collect();
                let mut expected: Vec<EntityId> = model.keys().copied().collect();
                expected.sort_unstable();
                assert_eq!(ordered, expected, "the ordered view drifted at {step}");
                for (id, value) in storage.iter_ordered() {
                    assert_eq!(model.get(&id), Some(value));
                }
            }
        }

        // A retention pass keeps exactly the rows the predicate accepted and
        // publishes them in id order afterwards.
        storage.retain_mut_ordered(|_, value| *value % 2 == 0);
        model.retain(|_, value| *value % 2 == 0);
        assert_eq!(storage.len(), model.len());
        let survivors: Vec<EntityId> = storage.iter_ordered().map(|(id, _)| id).collect();
        let mut expected: Vec<EntityId> = model.keys().copied().collect();
        expected.sort_unstable();
        assert_eq!(survivors, expected);
    }
}
