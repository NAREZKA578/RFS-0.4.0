//! Connection creation, session state and the accessors over it.

use super::{
    BandwidthLimiter, BandwidthTracker, Channel, CommandGate, Connection, ConnectionConfig,
    ConnectionState, FragmentAssembler, HeartbeatTracker, LAYER_COUNT, MAX_PACKET_SIZE,
};
use crate::fragment::FragmentBudget;
use parking_lot::Mutex;
use rfs_core::packet::{ChannelType, EntityId, AUTH_WIRE_LEN, HEADER_SIZE};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::warn;
use uuid::Uuid;

impl Connection {
    pub fn new(id: u32, addr: SocketAddr, config: ConnectionConfig) -> Self {
        Self::new_with_fragment_budget(id, addr, config, Arc::new(FragmentBudget::default()))
    }

    /// Stage I: all connections owned by one server share a single fragment
    /// byte budget. Standalone callers (clients, tests) get the default via
    /// [`Self::new`]; the server wires its shared handle in here.
    pub fn new_with_fragment_budget(
        id: u32,
        addr: SocketAddr,
        mut config: ConnectionConfig,
        fragment_budget: Arc<FragmentBudget>,
    ) -> Self {
        let channels = config
            .channels
            .iter()
            .map(|c| Channel::new(c.clone()))
            .collect();
        // Bug №10: a max_packet_size below the header size would underflow
        // every `max_packet_size - HEADER_SIZE`. Clamp once, loudly.
        // Bug №700: the auth block rides on EVERY datagram, so with a key on
        // the wire the payload room shrinks by AUTH_WIRE_LEN; a maximum that
        // doesn't acknowledge that would push signed traffic over MTU while
        // passing an unsigned check.
        if config.max_packet_size <= HEADER_SIZE {
            warn!(
                "max_packet_size {} <= HEADER_SIZE {}, clamping",
                config.max_packet_size, HEADER_SIZE
            );
            config.max_packet_size = HEADER_SIZE + 1;
        }
        if config.max_packet_size <= HEADER_SIZE + AUTH_WIRE_LEN {
            warn!(
                "max_packet_size {} <= HEADER_SIZE {} + AUTH_WIRE_LEN {}, clamping",
                config.max_packet_size, HEADER_SIZE, AUTH_WIRE_LEN
            );
            config.max_packet_size = HEADER_SIZE + AUTH_WIRE_LEN + 1;
        }
        // The other end of the same rule: the wire budget is MAX_PACKET_SIZE
        // and the receive path is sized from it. A larger config would build
        // datagrams the peer refuses as oversized (bug №1057).
        if config.max_packet_size > MAX_PACKET_SIZE {
            warn!(
                "max_packet_size {} > MAX_PACKET_SIZE {}, clamping",
                config.max_packet_size, MAX_PACKET_SIZE
            );
            config.max_packet_size = MAX_PACKET_SIZE;
        }

        let limiter = BandwidthLimiter::new(config.max_bandwidth_bps);
        let bandwidth_window = config.bandwidth_window;

        Self {
            id,
            addr,
            state: Mutex::new(ConnectionState::Connecting),
            config,
            channels,
            reliable_sequence: Mutex::new(0),
            unreliable_sequence: Mutex::new(0),
            remote_sequence: Mutex::new(0),
            remote_ack: Mutex::new(0),
            remote_ack_bitfield: Mutex::new(0),
            pending_acks: Mutex::new(VecDeque::with_capacity(64)), // №755 prealloc
            pending_ack_drops: AtomicU64::new(0),
            drop_report_mark: AtomicU64::new(0),
            first_pending_ack_drop: Mutex::new(None),
            last_received: Mutex::new(Instant::now()),
            last_sent: Mutex::new(Instant::now()),
            last_heartbeat: Mutex::new(Instant::now()),
            rtt: Mutex::new(Duration::from_millis(100)),
            heartbeat_tracker: HeartbeatTracker::default(),
            bandwidth: BandwidthTracker::with_window(bandwidth_window),
            connected_since: Instant::now(),
            client_id: Mutex::new(None),
            player_entity: Mutex::new(None),
            ship_entity: Mutex::new(None),
            fragment_ids: Mutex::new(HashMap::new()),
            fragment_assembler: Mutex::new(FragmentAssembler::with_budget(fragment_budget)),
            reliable_hcr: Mutex::new(0),
            reliable_gaps: Mutex::new(BTreeSet::new()),
            bandwidth_limiter: limiter,
            resync_requests: Mutex::new([false; LAYER_COUNT]),
            reported_applied: Mutex::new([0; LAYER_COUNT]),
            report_seen: AtomicBool::new(false),
            // Bug №216: every connection mints its own session — never zero,
            // so an unset session cannot be forged by a value.
            session: Mutex::new(Uuid::new_v4().as_u128()),
            admitted_client_nonce: Mutex::new(None),
            command_gate: Mutex::new(CommandGate::default()),
            resync_gate: Mutex::new(crate::limits::RateWindow::default()),
            packet_rates: Mutex::new(HashMap::new()),
            map_description_sent_at: Mutex::new(None),
        }
    }

    pub fn state(&self) -> ConnectionState {
        *self.state.lock()
    }

    pub fn set_state(&self, state: ConnectionState) {
        *self.state.lock() = state;
    }

    pub fn is_connected(&self) -> bool {
        *self.state.lock() == ConnectionState::Connected
    }

    /// Bug №216: the session this connection negotiates. Inbound packets of
    /// the gated types must echo it; read before client-side sends too, so
    /// both sides stamp their datagrams with the same number.
    pub fn session(&self) -> u128 {
        *self.session.lock()
    }

    /// Bug №216: the client installs the session it learned from the accept.
    /// The server never needs this — it minted the value itself.
    pub fn set_session(&self, session: u128) {
        *self.session.lock() = session;
    }

    /// Bug №993: the client nonce this address was admitted under. The
    /// server's `WireAuth` peer table knows it only when a PSK is
    /// configured; this copy lives on the session so the retried-Connect
    /// path can recognise its own client in the unsigned dialect too.
    pub fn admitted_client_nonce(&self) -> Option<u128> {
        *self.admitted_client_nonce.lock()
    }

    pub fn set_admitted_client_nonce(&self, nonce: u128) {
        *self.admitted_client_nonce.lock() = Some(nonce);
    }

    pub fn client_id(&self) -> Option<u32> {
        *self.client_id.lock()
    }

    pub fn set_client_id(&self, client_id: Option<u32>) {
        *self.client_id.lock() = client_id;
    }

    pub fn player_entity(&self) -> Option<EntityId> {
        *self.player_entity.lock()
    }

    pub fn ship_entity(&self) -> Option<EntityId> {
        *self.ship_entity.lock()
    }

    /// Bug №267 (A): client asks for an immediate resync of one layer.
    /// Out-of-range layers are ignored rather than trusted from the wire.
    pub fn request_resync(&self, layer: u8) {
        if (layer as usize) < LAYER_COUNT {
            self.resync_requests.lock()[layer as usize] = true;
        }
    }

    /// Consumes a pending resync request: `true` only once, so one request
    /// drives one resync pass and cannot keep re-arming itself.
    pub fn take_resync_request(&self, layer: usize) -> bool {
        if layer >= LAYER_COUNT {
            return false;
        }
        std::mem::replace(&mut self.resync_requests.lock()[layer], false)
    }

    /// Bug №30 (B): record a LayerSync report — the ticks the client says it
    /// has applied per layer. The merge is `max` per layer: the report is an
    /// absolute tick, so a duplicate or reordered datagram can only be
    /// stale, never a rewind. (A layer whose report reads 0 has simply never
    /// applied anything; an OLDER value than the stored one is ignored, not
    /// zeroed.)
    pub fn report_applied(&self, applied: [u32; LAYER_COUNT]) {
        let mut reported = self.reported_applied.lock();
        for (slot, value) in reported.iter_mut().zip(applied) {
            // u32 on the wire, u64 in bookkeeping: every server tick ever
            // serialized is u32, so the cast is lossless by dataflow.
            let value = value as u64;
            if value > *slot {
                *slot = value;
            }
        }
        // Bug №742: the gauge is live from the first report, even an
        // all-zero one — "the client applied tick 0 of every layer" is a
        // measurement, not silence.
        self.report_seen.store(true, Ordering::Relaxed);
    }

    /// Bug №30 (B): the last applied tick the client reported for `layer`.
    /// Zero means the client has never reported this layer (or never
    /// applied it) — the snapshot pass must not treat that as a
    /// confirmation of anything.
    pub fn reported_applied(&self, layer: usize) -> u64 {
        if layer >= LAYER_COUNT {
            return 0;
        }
        self.reported_applied.lock()[layer]
    }

    /// Bug №742: the applied-lag gauge — how far behind the server's current
    /// tick the client's last REPORTED applied ticks sit, per layer. This is
    /// the end-to-end freshness the heartbeat RTT never carried: it totals
    /// the wire both ways plus the client's own apply pipeline, sampled where
    /// the actually-applied state intersects the server's clock — in TICKS,
    /// with no timestamps of ours to drift against. None until the first
    /// report lands (see `report_seen`); per-layer 0 means "at the server's
    /// tick exactly", and a value greater than the tick itself is impossible
    /// by `saturating_sub` (an ahead-of-clock report reads 0, not a negative
    /// lag — it cannot happen through the dataflow anyway: a client applies
    /// ticks this server sent).
    pub fn applied_lag(&self, server_tick: u64) -> Option<[u64; LAYER_COUNT]> {
        if !self.report_seen.load(Ordering::Relaxed) {
            return None;
        }
        let reported = self.reported_applied.lock();
        Some(std::array::from_fn(|i| {
            server_tick.saturating_sub(reported[i])
        }))
    }

    pub fn is_timed_out(&self) -> bool {
        self.last_received.lock().elapsed() > self.config.connection_timeout
    }

    /// Bug №219: how long this connection has existed. Anchored at `new()`,
    /// not at the first datagram — the gate that waits for the player to be
    /// registered needs a clock the game layer cannot refresh.
    pub fn age_connected(&self) -> Duration {
        self.connected_since.elapsed()
    }

    #[cfg(test)]
    pub(crate) fn new_backdated(
        id: u32,
        addr: SocketAddr,
        config: ConnectionConfig,
        age: Duration,
    ) -> Self {
        let mut conn = Self::new(id, addr, config);
        conn.connected_since = Instant::now()
            .checked_sub(age)
            .unwrap_or(conn.connected_since);
        conn
    }

    pub fn get_channel(&self, channel_type: ChannelType) -> Option<&Channel> {
        self.channels
            .iter()
            .find(|c| c.config().channel_type == channel_type)
    }

    /// Bug №176: this connection's own send budget, replacing the single
    /// server-wide limiter.
    pub fn bandwidth_limiter(&self) -> &BandwidthLimiter {
        &self.bandwidth_limiter
    }
}
