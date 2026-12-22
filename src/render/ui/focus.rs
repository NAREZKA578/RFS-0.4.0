//! Keyboard focus as data: the ordered ring of focusable ids, the nested
//! ring the settings rail forms, and name-preserving focus lookups.
//!
//! Before this, `MenuScreen::move_focus` walked indices and encoded the
//! settings rail's two rings and the server table's clamped walk as branches.
//! The rings here are the same behaviour with the shape made explicit: a
//! flat [`FocusRing`], an optional [`NestedRing`] over it, and a [`RingMode`]
//! for runs that clamp instead of wrap.
//!
//! The ring keeps each entry's index in the item list, so a step ends with the
//! same `focus` value the old index walk produced (several items may share a
//! name, and only their position disambiguates).

use super::menu::MenuItem;

/// How a ring step behaves at the ends of its run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingMode {
    /// Past the last entry comes the first (the settings rail, a menu).
    Wrap,
    /// Past the last entry stays put (the server table's rows).
    Clamp,
}

/// One ring entry: the item's name and where it sits in the item list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingEntry {
    pub id: String,
    pub index: usize,
}

/// An ordered ring of focusable items, in item order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusRing {
    entries: Vec<RingEntry>,
}

impl FocusRing {
    pub fn from_items<'a>(items: impl IntoIterator<Item = &'a MenuItem>) -> Self {
        Self {
            entries: items
                .into_iter()
                .enumerate()
                .filter(|(_, item)| item.focusable && item.enabled)
                .map(|(index, item)| RingEntry {
                    id: item.name.clone(),
                    index,
                })
                .collect(),
        }
    }

    /// A ring of `prefix0..prefixN`, for a list that is logically longer than
    /// the slice drawn this frame (the server table scrolls its rows).
    pub fn numbered(prefix: &str, count: usize) -> Self {
        Self {
            entries: (0..count)
                .map(|index| RingEntry {
                    id: format!("{prefix}{index}"),
                    index,
                })
                .collect(),
        }
    }

    pub fn entries(&self) -> &[RingEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn id_at(&self, position: usize) -> &str {
        &self.entries[position].id
    }

    /// The item-list index behind a ring position.
    pub fn index_at(&self, position: usize) -> usize {
        self.entries[position].index
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.entries.iter().position(|entry| entry.id == id)
    }

    pub fn first(&self) -> Option<usize> {
        (!self.entries.is_empty()).then_some(0)
    }

    pub fn last(&self) -> Option<usize> {
        self.entries.len().checked_sub(1)
    }

    /// Step `delta` entries from `from`, wrapping. `None` starts at the first
    /// entry going forward, the last going backward.
    pub fn step(&self, from: Option<usize>, delta: isize) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let len = self.entries.len() as isize;
        match from {
            Some(position) => Some((position as isize + delta).rem_euclid(len) as usize),
            None => Some(if delta >= 0 {
                0
            } else {
                self.entries.len() - 1
            }),
        }
    }

    /// Step inside the contiguous run of ids starting with `prefix`, in
    /// [`RingMode`]. Returns the new id when it changed.
    pub fn step_within(
        &self,
        id: &str,
        prefix: &str,
        delta: isize,
        mode: RingMode,
    ) -> Option<String> {
        if !id.starts_with(prefix) {
            return None;
        }
        let run: Vec<&RingEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.id.starts_with(prefix))
            .collect();
        let position = run.iter().position(|entry| entry.id == id)?;
        let next = match mode {
            RingMode::Wrap => (position as isize + delta).rem_euclid(run.len() as isize),
            RingMode::Clamp => (position as isize + delta).clamp(0, run.len() as isize - 1),
        } as usize;
        let next = run[next].id.clone();
        (next != id).then_some(next)
    }
}

/// What a nested ring decides for one movement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// The movement stays inside the nested ring (or enters its panel).
    Focus(String),
    /// The movement leaves the nested ring downward: take the next entry of
    /// the main ring after the owner.
    NextMain,
}

/// A ring inside the main one: the settings rail of categories.
///
/// While focus is on one of `entries` the rail is its own ring in both
/// directions. `owner` is the entry whose panel is open: Down from it enters
/// `enter` (the panel's first control), or leaves to the next main entry when
/// the panel has none. Up from the panel's first control returns to the
/// owner.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NestedRing {
    pub entries: Vec<String>,
    pub owner: String,
    pub enter: Option<String>,
}

impl NestedRing {
    pub fn contains(&self, id: &str) -> bool {
        self.entries.iter().any(|known| known == id)
    }

    /// Decide one movement, or `None` when the main ring owns it.
    pub fn step(&self, ring: &FocusRing, focus: Option<usize>, delta: isize) -> Option<Step> {
        let id = ring.id_at(focus?);
        if let Some(position) = self.entries.iter().position(|known| known == id) {
            if delta > 0 && id == self.owner {
                if let Some(enter) = &self.enter {
                    return Some(Step::Focus(enter.clone()));
                }
                return Some(Step::NextMain);
            }
            let len = self.entries.len() as isize;
            let next = (position as isize + delta).rem_euclid(len) as usize;
            return Some(Step::Focus(self.entries[next].clone()));
        }
        if delta < 0 {
            // Up from the panel returns to the category that owns it.
            if let Some(previous) = ring.step(focus, -1) {
                if self.contains(ring.id_at(previous)) {
                    return Some(Step::Focus(self.owner.clone()));
                }
            }
        }
        None
    }
}
