//! Per-layer replication bookkeeping: the confirmed/pending send rings, the
//! resync rules and the applied-report install path.

use super::wire::deserialize_limited;
use crate::connection::Connection;
use crate::snapshot::{LayerBase, LAYER_COUNT, LAYER_RESYNC_TICKS};
use parking_lot::{Mutex, RwLock};
use rfs_core::packet::*;
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

/// Bug №267 (A): does this layer's pass have to be a full resync?
///
/// Two independent reasons produce one: the scheduled cadence (bug №173's
/// healing path — the client holds a base, so a full layer has to be sent
/// when the content is gone) and an explicit client request, which bypasses
/// the cadence because the client's base mismatch is a live stall.
///
/// Extracted from the snapshot pass so the decision is testable on its own:
/// the pass is one of the largest functions in the server, and a rule buried
/// in it is a rule nobody can check.
pub(super) fn layer_needs_resync(
    layer: usize,
    since: u64,
    content_empty: bool,
    base_empty: bool,
    requested: bool,
) -> bool {
    if requested {
        return true;
    }
    since >= LAYER_RESYNC_TICKS[layer] && (!content_empty || !base_empty)
}

/// Bug №267 (A): apply an incoming resync request to the connection.
///
/// The layer index arrives from the wire, so it is bounds-checked here rather
/// than trusted. A malformed request must not be able to reach the layer
/// arrays.
pub(super) fn apply_resync_request(conn: &Connection, payload: &[u8]) -> bool {
    match deserialize_limited::<ResyncRequestPacket>(payload) {
        Ok(request) => {
            if request.session != conn.session() {
                return false;
            }
            if (request.layer as usize) < LAYER_COUNT {
                conn.request_resync(request.layer);
                true
            } else {
                false
            }
        }
        Err(_) => false,
    }
}

/// Bug №30 (B): the queued sends awaiting the client's applied report, per
/// client. Each layer's ring holds one entry per send that went on the wire:
/// entry `i` says "if the client applies this send, it holds exactly this
/// content, and its applied clock reads `base_tick`". A LayerSync report
/// names exactly such a tick; the matching entry is then PROOF of what the
/// client holds and is installed into `client_layers` as that layer's
/// confirmed base — which displaces the old blind "advance the base on every
/// queue" bookkeeping, because a queued send is not a delivered send.
#[derive(Debug)]
pub(super) struct ClientLayerTrack {
    /// Per layer, the queued-but-unconfirmed sends, oldest first.
    pub(super) pending: [VecDeque<LayerBase>; LAYER_COUNT],
    /// Bug №757: the confirmed copy, advanced in the SAME `pending_confirms`
    /// lock window that consumes ring entries. The `client_layers` mirror is
    /// written a moment later under its own lock (№79 keeps the two maps in
    /// separate hands), and that inter-lock split is a window the publish
    /// pass could fall into: a report had just drained the ring, the row had
    /// not moved yet, and the pass anchored its next delta on the OLD row —
    /// a base two sends behind what the client had already applied. The
    /// dropped delta stalled its layer until the resync. With the copy here,
    /// the pass's fallback order is ring-back → this copy → the first-contact
    /// row, all decided under one lock, so a drained ring hands the pass the
    /// freshly confirmed base and the window is gone.
    pub(super) confirmed: [Option<LayerBase>; LAYER_COUNT],
    /// Per layer, the tick of the last self-shield firing (its cooldown stamp).
    pub(super) last_self_resync: [u64; LAYER_COUNT],
    /// Bug №1057: per layer, the tick of the last lag-driven forced resync.
    /// Same purpose as the self-shield stamp: one request per span instead of
    /// one per publish round.
    pub(super) last_lag_resync: [u64; LAYER_COUNT],
}

impl Default for ClientLayerTrack {
    /// №755: each layer's ring preallocates its cap — resident slots once.
    fn default() -> Self {
        Self {
            pending: std::array::from_fn(|_| VecDeque::with_capacity(MAX_PENDING_CONFIRMS)),
            confirmed: std::array::from_fn(|_| None),
            last_self_resync: [0; LAYER_COUNT],
            last_lag_resync: [0; LAYER_COUNT],
        }
    }
}

/// Bug №30 (B): how many pending-confirmation entries one layer's ring keeps.
/// Reports travel every ~100 ms and layers queue at their own intervals, so a
/// healthy ring is a few entries deep; the cap exists for the worst case (a
/// client that never reports), where the ring would otherwise keep whatever
/// the pass queued for as long as the connection lived.
///
/// №755 (owner order 2026-11-06): 4 evicted under the measured 100-client
/// ramp bursts and cost confirmations/rounded resyncs; 16 keeps the proof
/// window across a full burst and costs a few KB per connection.
pub(crate) const MAX_PENDING_CONFIRMS: usize = 16;

/// Bug №30 (B): the self-shield spacing. When the oldest queued send has gone
/// this many ticks without the client confirming anything, arm a resync:
/// either the report path is dead and the client's base has drifted away from
/// what the send chain assumes, or the client stalled outright — a full layer
/// heals both. The same span is the cooldown, so an unreporting client
/// settles into one full resync per interval instead of a resync storm.
pub(super) const LAYER_CONFIRM_RESYNC_TICKS: [u64; LAYER_COUNT] = [30; LAYER_COUNT];

/// Bug №30 (B): pure rule for the self-shield. `oldest_pending_age` is the
/// age of the oldest still-unconfirmed send (0 = nothing pending — never
/// due); `since_self_resync` is the ticks since the shield last fired for
/// this layer. Extracted from the snapshot pass so the cadence is testable
/// the way `layer_needs_resync` is.
pub(super) fn layer_confirm_self_resync_due(
    layer: usize,
    oldest_pending_age: u64,
    since_self_resync: u64,
) -> bool {
    oldest_pending_age >= LAYER_CONFIRM_RESYNC_TICKS[layer]
        && since_self_resync >= LAYER_CONFIRM_RESYNC_TICKS[layer]
}

/// Bug №1057: lag-driven forced resync spacing. `lag` is how far the client's
/// reported applied tick trails the server; `since_lag_resync` is ticks since
/// this layer last fired from lag. The same span is the threshold's cooldown,
/// so a lagging client gets one full resync per span instead of one per
/// publish round (up to 120 requests/s across four layers).
pub(super) fn layer_lag_resync_due(layer: usize, lag: u64, since_lag_resync: u64) -> bool {
    lag >= LAYER_RESYNC_TICKS[layer].saturating_mul(2)
        && since_lag_resync >= LAYER_RESYNC_TICKS[layer]
}

/// Bug №30 (B): match an applied report against a layer's pending ring.
///
/// The report names the tick the client applied. An exact match with a ring
/// entry is proof of the client's state: that entry is returned for install.
/// Entries BELOW the applied tick are consumed either way — a send that was
/// superseded (the client has applied something newer) or dropped outright
/// has left the client's state past them, and no future report can name them
/// again, because applied clocks only move forward. No exact match means no
/// install: the confirmed base never moves on a guess.
pub(super) fn take_confirmed_base(
    pending: &mut VecDeque<LayerBase>,
    applied: u64,
) -> Option<LayerBase> {
    let confirmed = pending
        .iter()
        .position(|entry| entry.base_tick == applied)
        .and_then(|pos| pending.remove(pos));
    while pending
        .front()
        .is_some_and(|entry| entry.base_tick < applied)
    {
        pending.pop_front();
    }
    confirmed
}

/// Bug №757: one `pending_confirms` window does both halves of an applied
/// report — take the exact-matched ring entry out AND advance the per-track
/// confirmed copy. The publish pass reads the copy under the same lock, so
/// the two-map split (№79 keeps `client_layers` in a separate hand) can no
/// longer show a pass a drained ring with an unmoved confirmed view — the
/// window that anchored a pass on the old row and stamped its delta with a
/// base two sends behind the client's applied clock, the "+2" stall.
pub(super) fn install_confirmed_base(
    track: &mut ClientLayerTrack,
    layer: usize,
    applied: u64,
) -> Option<LayerBase> {
    let confirmed = take_confirmed_base(&mut track.pending[layer], applied);
    if let Some(entry) = confirmed.as_ref() {
        track.confirmed[layer] = Some(entry.clone());
    }
    confirmed
}

/// Bug №742: the applied-lag rows behind the stats surface. One current-tick
/// stamp and one read lock: every row's lag is measured against the SAME
/// server tick, so the rows stay comparable to each other — per-connection
/// stamps would sample different NOWs and turn the table into noise.
#[cfg(test)]
pub(super) fn applied_lag_rows(
    server_tick: u64,
    connections: &RwLock<HashMap<u32, Arc<Connection>>>,
) -> Vec<(u32, Option<[u64; LAYER_COUNT]>)> {
    let connections = connections.read();
    let mut rows: Vec<(u32, Option<[u64; LAYER_COUNT]>)> = connections
        .iter()
        .map(|(&id, conn)| (id, conn.applied_lag(server_tick)))
        .collect();
    rows.sort_by_key(|(id, _)| *id);
    rows
}

/// Bug №30 (B): merge an incoming report into the connection and install
/// what it confirms.
///
/// The session echo is checked before dispatch (the №216 gate); what remains
/// is the merge — `max` per layer, so duplicates and reordering cannot rewind
/// a confirmed base — and the install: for every layer whose merged value
/// matches a pending ring entry, that entry becomes the layer's confirmed
/// base in `client_layers`. No row yet (a report racing the first full)
/// simply skips the install: the admit path writes the base the full state
/// carries, and the next report re-confirms it.
pub(super) fn install_layer_sync_report(
    conn: &Connection,
    pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
    client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    client_id: u32,
    report: &LayerSyncPacket,
) {
    conn.report_applied(report.applied);
    for layer in 0..LAYER_COUNT {
        // Read back the MERGED value, not the packet's field: a stale
        // report arriving out of order must not take an entry for a
        // tick the connection has already confirmed.
        let applied = conn.reported_applied(layer);
        // Bug №757: the take and the confirmed-copy install share ONE
        // `pending_confirms` window. №79 still keeps `client_layers`
        // in the other hand, so its mirror update happens after the
        // guard is dropped — a reader cannot use the pair of locks to
        // observe a drained ring with an unmoved row, because the
        // authoritative copy now lives inside the same lock the ring
        // itself is drained under.
        let confirmed = {
            let mut confirms = pending_confirms.lock();
            let confirmed = confirms
                .get_mut(&client_id)
                .and_then(|track| install_confirmed_base(track, layer, applied));
            // Released before `client_layers` is touched — the two
            // maps are never held in one hand (bug №79 discipline).
            confirmed
        };
        if let Some(entry) = confirmed {
            if let Some(row) = client_layers.write().get_mut(&client_id) {
                row[layer] = entry;
            }
        }
    }
}

/// Test-facing byte wrapper around [`install_layer_sync_report`]: the
/// handshake and malformed-payload cases stay testable at the wire boundary.
#[cfg(test)]
pub(super) fn apply_layer_sync_report(
    conn: &Connection,
    pending_confirms: &Arc<Mutex<HashMap<u32, ClientLayerTrack>>>,
    client_layers: &Arc<RwLock<HashMap<u32, [LayerBase; LAYER_COUNT]>>>,
    client_id: u32,
    payload: &[u8],
) -> bool {
    match deserialize_limited::<LayerSyncPacket>(payload) {
        Ok(report) => {
            install_layer_sync_report(conn, pending_confirms, client_layers, client_id, &report);
            true
        }
        Err(_) => false,
    }
}
