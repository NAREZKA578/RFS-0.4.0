use super::*;
use crate::bandwidth::BandwidthStats;
use crate::connection::ConnectionState;
use std::sync::atomic::Ordering;

impl NetClient {
    /// Bug №613: outbox entries dropped because the writer fell behind.
    pub fn dropped_outbox(&self) -> u64 {
        self.dropped_outbox.load(Ordering::Relaxed)
    }

    /// Bug №945: send attempts that failed or were not admitted by bandwidth/limiter.
    pub fn flush_send_failures(&self) -> u64 {
        self.flush_send_failures.load(Ordering::Relaxed)
    }

    pub fn current_tick(&self) -> Tick {
        *self.current_tick.lock()
    }

    /// Bug #267: deltas dropped for base mismatch since connect. See the field.
    pub fn base_mismatch_drops(&self) -> u64 {
        self.base_mismatch_drops.load(Ordering::Relaxed)
    }

    /// Per-layer breakdown of `base_mismatch_drops`.
    pub fn base_mismatch_drops_by_layer(&self) -> Vec<u64> {
        self.base_mismatch_drops_by_layer.lock().clone()
    }

    /// Bug №267 (A): resync requests this client put on the wire. Compare
    /// with `base_mismatch_drops`: every stalled layer should generate one
    /// request per cooldown, and the count shows the mechanism is live.
    pub fn resync_requests_sent(&self) -> u64 {
        self.resync_requests_sent.load(Ordering::Relaxed)
    }

    /// Bug №698: the world's static description, as the server told it.
    ///
    /// `None` until the server's description arrives — which it does right
    /// after the accept, before the first snapshot.
    pub fn map_description(&self) -> Option<rfs_core::world::MapDescription> {
        self.map_description.read().clone()
    }

    /// Stage III / 6.4: the match weather as the server told it. `None` until
    /// the accept-time packet arrives; a client with no weather never invents
    /// one — that is the negative control for every renderer effect.
    pub fn weather(&self) -> Option<rfs_core::weather::WeatherState> {
        *self.weather.read()
    }

    /// The last tick applied per layer. Both drop counters measure zero, so the
    /// ~20 Hz vs 30 Hz gap is not client-side loss. Per-layer values pin down
    /// which layers actually carry data and how often they advance.
    pub fn applied_layer_ticks(&self) -> [u64; LAYER_COUNT] {
        let guard = self.last_applied_layer.lock();
        *guard
    }

    /// Bug №175: how many deltas were APPLIED, counted at the point of
    /// application — never coalesced, never sampled.
    ///
    /// This exists because `applied rate`, measured from the `latest_state`
    /// slot, does not measure delivery. `StateUpdate` is written to a single
    /// overwrite slot, so when several layers' deltas land in one server tick
    /// they overwrite each other and the consumer sees one, not four. Measured
    /// on the real harness: 1 bot reported 6.10 Hz while its layers had actually
    /// reached the server's own tick with zero stalls — the network was fine
    /// and the number was an artefact of coalescing.
    ///
    /// The rate derived from THIS counter is the honest delivery figure, and it
    /// is independent of how fast the consumer polls.
    pub fn applied_delta_count(&self) -> u64 {
        self.applied_delta_count.load(Ordering::Relaxed)
    }

    /// Bug №175: `applied_delta_count` broken down per layer, so a slow layer
    /// can be told apart from a slow client.
    pub fn applied_delta_count_by_layer(&self) -> Vec<u64> {
        self.applied_delta_count_by_layer.lock().clone()
    }

    /// Bug #267 follow-up: deltas dropped purely as stale/out-of-order
    /// (their tick was already applied), the drop path that base_mismatch
    /// (measured 0) did not cover.
    pub fn stale_delta_drops(&self) -> u64 {
        self.stale_delta_drops.load(Ordering::Relaxed)
    }

    pub fn get_session_resets(&self) -> u64 {
        self.session_resets.load(Ordering::Relaxed)
    }

    pub fn get_stale_full_state_drops(&self) -> u64 {
        self.stale_full_state_drops.load(Ordering::Relaxed)
    }

    pub fn get_match_id(&self) -> Option<Uuid> {
        *self.match_id.lock()
    }

    pub fn server_tick(&self) -> Tick {
        *self.server_tick.lock()
    }

    pub fn server_time(&self) -> f64 {
        *self.server_time.lock()
    }

    pub fn rtt(&self) -> Duration {
        *self.rtt.lock()
    }

    pub fn connection_id(&self) -> Option<u32> {
        *self.connection_id.lock()
    }

    pub fn is_connected(&self) -> bool {
        self.connection
            .lock()
            .as_ref()
            .map(|c| c.state() == ConnectionState::Connected)
            .unwrap_or(false)
    }

    pub fn get_event_receiver(&self) -> Option<mpsc::Receiver<ClientEvent>> {
        self.event_receiver.lock().take()
    }

    /// Bug №175: take the newest coalesced snapshot, if one is pending.
    ///
    /// Drained after the bounded queue, so the consumer always ends up with
    /// the most recent world state even if intermediate ones were replaced.
    pub fn take_latest_state(&self) -> Option<ClientEvent> {
        self.latest_state.lock().take()
    }

    /// Bug №175: events the bounded queue refused. A non-zero value means the
    /// consumer is falling behind; it is reported, never silently absorbed.
    pub fn events_dropped(&self) -> u64 {
        self.events_dropped.load(Ordering::Relaxed)
    }

    /// Events refused because the receiver was gone.
    ///
    /// Counted apart from `events_dropped` because this is terminal, not
    /// backpressure: it means nothing was listening any more. A non-zero value
    /// while the process is otherwise idle points at a dropped receiver rather
    /// than a slow one.
    pub fn event_channel_closed(&self) -> u64 {
        self.events_closed.load(Ordering::Relaxed)
    }

    pub fn bandwidth_stats(&self) -> BandwidthStats {
        self.bandwidth_tracker.stats()
    }

    pub fn last_acknowledged_tick(&self) -> u32 {
        *self.last_acknowledged_tick.lock()
    }
}
