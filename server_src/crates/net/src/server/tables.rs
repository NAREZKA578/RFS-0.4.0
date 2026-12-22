//! Address-keyed tables and the replay windows the receive path keeps per
//! peer: one shared bounded-table sweep, and the split connection/PSK window.

use crate::limits::{RateWindow, CONNECT_TABLE_CAP, PEER_TABLE_TTL, TABLE_SWEEP_INTERVAL};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

/// Stage I: one TTL sweep for every address-keyed table. It runs on a timer
/// even below the hard cap, and if the table is still at the cap after TTL
/// eviction it evicts the least-recently-seen entry rather than growing past
/// the bound. Previously each table had a size-only `retain`, which let a slow
/// distributed spray keep stale entries alive indefinitely.
pub(super) fn sweep_address_table<V>(
    table: &mut HashMap<SocketAddr, (Instant, V)>,
    last_sweep: &mut Instant,
    now: Instant,
) {
    if now.saturating_duration_since(*last_sweep) >= TABLE_SWEEP_INTERVAL
        || table.len() >= CONNECT_TABLE_CAP
    {
        RateWindow::sweep(table, now, PEER_TABLE_TTL);
        *last_sweep = now;
    }
    while table.len() >= CONNECT_TABLE_CAP {
        let oldest = table
            .iter()
            .min_by_key(|(_, (last, _))| *last)
            .map(|(addr, _)| *addr);
        match oldest {
            Some(addr) => {
                table.remove(&addr);
            }
            None => break,
        }
    }
}

/// The replay windows of one address, split by sender class (bug №1057).
///
/// A datagram opened with a per-connection key and one opened with the shared
/// PSK are not the same sender. One window for both let any PSK holder walk it
/// forward from another address (a PSK-sealed datagram with a far-future
/// sequence), after which the real peer's honest traffic looked stale and its
/// `last_received` stopped moving until the timeout. Each class now advances
/// only its own window; the PSK class can no longer starve the connection.
#[derive(Debug, Clone, Default)]
pub(super) struct PeerReplay {
    pub(super) connection: crate::auth::ReplayWindow,
    pub(super) psk: crate::auth::ReplayWindow,
}

impl PeerReplay {
    pub(super) fn starting_at(seq: u64) -> Self {
        Self {
            connection: crate::auth::ReplayWindow::starting_at(seq),
            psk: crate::auth::ReplayWindow::default(),
        }
    }

    /// The window a datagram of this class belongs to.
    pub(super) fn for_key(&mut self, connection_key: bool) -> &mut crate::auth::ReplayWindow {
        if connection_key {
            &mut self.connection
        } else {
            &mut self.psk
        }
    }
}

/// Stage I: the replay window changes hands ONLY after
/// the address has proved it owns the challenge it answered. A bare Connect
/// carries an untrusted UDP source address; resetting here would let anyone
/// reopen a victim's window and replay its already-seen datagrams. A matched
/// ConnectConfirm is the proof, and its authenticated sequence seeds the new
/// window so a client that kept counting across reconnects stays ahead of it.
pub(super) fn arm_peer_replay(
    peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
    addr: SocketAddr,
    confirmed_seq: u64,
) {
    let mut windows = peer_replay.lock();
    windows.insert(
        addr,
        (Instant::now(), PeerReplay::starting_at(confirmed_seq)),
    );
}

/// Stage I: bound the replay window table independently of whether the
/// current datagram needs a replay check. The receive loop calls this on
/// every inbound datagram, including the handshake packets that bypass the
/// window itself.
pub(super) fn sweep_peer_replay(
    peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
    last_sweep: &mut Instant,
) {
    let mut windows = peer_replay.lock();
    sweep_address_table(&mut windows, last_sweep, Instant::now());
}
