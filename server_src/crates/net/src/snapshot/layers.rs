//! Replication layers (see plan §3.2/§3.4): each layer is an independent
//! delta stream with its own send schedule and its own base snapshot per
//! client.

use rfs_core::packet::EntityType;

use super::hash::hash_layer_content;
use super::types::{EntitySnapshot, ProjectileSnapshot};

pub const SNAPSHOT_INTERVAL_TICKS: u32 = 1;

// Replication layers (see plan §3.2/§3.4): each layer is an independent delta
// stream with its own send schedule and its own base snapshot per client.
pub const LAYER_SHIP: u8 = 0;
pub const LAYER_COMPARTMENT: u8 = 1;
pub const LAYER_PLAYER: u8 = 2;
pub const LAYER_PROJECTILE: u8 = 3;
pub const LAYER_COUNT: usize = 4;

/// How often each layer is sent, in 30 Hz ticks. Layer 1 has no fixed rate:
/// it goes out on change plus a periodic full resync (see below).
pub const LAYER_INTERVAL_TICKS: [u64; LAYER_COUNT] = [2, u64::MAX, 1, 1];
/// Force a full layer state this often (repairs state lost on the unreliable
/// channel). Layer 1 resyncs more often per the plan ("full check every few seconds").
/// Bug �903: slightly tighter resync cadence reduces worst-case stale-layer
/// recovery on lossy/high-latency links while keeping bandwidth bounded.
pub const LAYER_RESYNC_TICKS: [u64; LAYER_COUNT] = [10, 8, 10, 10];

pub fn entity_layer(entity_type: EntityType) -> u8 {
    match entity_type {
        EntityType::Ship => LAYER_SHIP,
        EntityType::Station | EntityType::Compartment => LAYER_COMPARTMENT,
        EntityType::Player => LAYER_PLAYER,
        EntityType::Projectile => LAYER_PROJECTILE,
    }
}

/// The base a layer diff is built against: the layer content plus the tick it
/// belongs to. Layers never interfere with each other: the next delta for a
/// layer diffs against this content only.
///
/// Bug №30 (B): when a `LayerBase` sits in the server's `client_layers` map,
/// the content is what that client has CONFIRMED applied for the layer and
/// `base_tick` is the tick it belongs to — and the pair moves only on the
/// client's LayerSync report, never on queueing a send. (The pending-confirm
/// ring owns its own `LayerBase`s, each keyed by the tick one queued delta
/// targeted; a confirmed install moves its entry out of the ring.)
#[derive(Debug, Clone)]
pub struct LayerBase {
    pub entities: Vec<EntitySnapshot>,
    pub projectiles: Vec<ProjectileSnapshot>,
    pub base_tick: u64,
    /// Fingerprint of `entities + projectiles`, computed once because a
    /// `LayerBase` is immutable after it is built. The send path keys its
    /// delta cache on (base hash, current hash) instead of re-hashing both
    /// whole vectors for every client, every layer, every round.
    pub content_hash: u64,
}

impl Default for LayerBase {
    fn default() -> Self {
        Self {
            entities: Vec::new(),
            projectiles: Vec::new(),
            base_tick: 0,
            // The honest hash of empty content, not a zero that claims
            // nothing about what it names.
            content_hash: hash_layer_content(&[], &[]),
        }
    }
}

impl LayerBase {
    pub fn is_empty(&self) -> bool {
        self.entities.is_empty() && self.projectiles.is_empty()
    }
}

#[cfg(test)]
mod resync_cadence_tests {
    //! Bug №220: the record analysed a recovery ceiling of up to 5 s before
    //! destroyed entities are pruned from a client's layer. The resync
    //! cadence is the actual ceiling for how long a ghost can linger when a
    //! layer delta was itself lost on the unreliable channel, so it must
    //! never drift back to a seconds-scale value without an explicit
    //! "layer empty" signal in the protocol.

    use super::*;
    use rfs_core::time::TICK_DURATION;
    use std::time::Duration;

    #[test]
    fn the_resync_cadence_is_the_ghost_ceiling_and_stays_short() {
        let ceiling_ticks = *LAYER_RESYNC_TICKS.iter().max().unwrap();
        let ceiling = Duration::from_secs_f64(ceiling_ticks as f64 * TICK_DURATION.as_secs_f64());
        assert!(
            ceiling < Duration::from_millis(750),
            "resync ceiling {} ticks = {:.2} s — ghost recovery must stay sub-second",
            ceiling_ticks,
            ceiling.as_secs_f64()
        );
        assert!(
            LAYER_RESYNC_TICKS.iter().all(|&t| t > 0),
            "a zero tick cadence would resync every tick and swallow the delta stream"
        );
    }
}
