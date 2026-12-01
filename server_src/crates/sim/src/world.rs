//! Stage II: ECS-lite world views and staged command buffers.
//!
//! This is deliberately additive. The live simulation now owns typed
//! `ComponentStorage` tables for hulls, integrators and shells (see
//! [`crate::ecs`]); existing public paths still compile and are extended, not
//! replaced. What this module keeps is the two things an ECS gives a
//! deterministic tick and which a raw map did not:
//!
//! * an ordered view — every pass that touches more than one entity walks
//!   entities sorted by id, never `HashMap::values()`;
//! * explicit command buffers — mutations found during a pass are queued and
//!   applied at a named stage boundary, never halfway through a computation.

use std::collections::HashMap;

use rfs_core::entity::EntityId;

/// A stable, sorted view over a component table.
///
/// Building the view snapshots only `Arc`/value clones; the entities
/// themselves stay where they are. Sorting once here is what makes later
/// passes replayable under a different `HashMap` seed or insertion order.
#[derive(Debug, Clone)]
pub struct OrderedEntities<T> {
    items: Vec<(EntityId, T)>,
}

impl<T: Clone> OrderedEntities<T> {
    pub fn from_map(map: &HashMap<EntityId, T>) -> Self {
        let mut items: Vec<(EntityId, T)> =
            map.iter().map(|(id, value)| (*id, value.clone())).collect();
        items.sort_unstable_by_key(|(id, _)| id.0);
        Self { items }
    }
}

impl<T> OrderedEntities<T> {
    pub fn iter(&self) -> impl Iterator<Item = (EntityId, &T)> {
        self.items.iter().map(|(id, value)| (*id, value))
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.items.iter().map(|(_, value)| value)
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// One named queue of mutations to apply at a stage boundary.
///
/// The old code used local `Vec`s with names like `sunk_ids` and `bounces` and
/// applied them in the middle of the function that discovered them. Keeping
/// the same queues under one type is not a new behaviour; it makes the deferred
/// mutation pattern explicit so a new pass cannot quietly mutate live state
/// while another pass is still reading it.
#[derive(Debug, Clone)]
pub struct CommandBuffer<T> {
    queued: Vec<T>,
}

// An empty queue needs no `T: Default`; hand-written so any command type can
// use a buffer.
impl<T> Default for CommandBuffer<T> {
    fn default() -> Self {
        Self { queued: Vec::new() }
    }
}

impl<T> CommandBuffer<T> {
    pub fn push(&mut self, command: T) {
        self.queued.push(command);
    }

    pub fn len(&self) -> usize {
        self.queued.len()
    }

    pub fn is_empty(&self) -> bool {
        self.queued.is_empty()
    }

    /// Take everything queued so far, in the order it was submitted.
    pub fn drain(&mut self) -> Vec<T> {
        std::mem::take(&mut self.queued)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_views_are_sorted_regardless_of_insertion_order() {
        let mut first = HashMap::new();
        let mut second = HashMap::new();
        for id in [9, 2, 5] {
            first.insert(EntityId::new(id), id);
        }
        for id in [5, 9, 2] {
            second.insert(EntityId::new(id), id);
        }
        let a: Vec<u64> = OrderedEntities::from_map(&first)
            .iter()
            .map(|(id, _)| id.0)
            .collect();
        let b: Vec<u64> = OrderedEntities::from_map(&second)
            .iter()
            .map(|(id, _)| id.0)
            .collect();
        assert_eq!(a, vec![2, 5, 9]);
        assert_eq!(a, b);
    }

    #[test]
    fn a_command_buffer_preserves_submission_order_and_empties_on_drain() {
        let mut commands = CommandBuffer::default();
        for value in ["retire", "damage", "bounce"] {
            commands.push(value);
        }
        assert_eq!(commands.len(), 3);
        assert_eq!(commands.drain(), vec!["retire", "damage", "bounce"]);
        assert!(commands.is_empty());
    }
}
