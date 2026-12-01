//! Stage I: the network's hard limits, in one place.
//!
//! These used to be scattered across `auth`, `fragment`, `server` and the
//! receive loops. Keeping them here makes the budget of one datagram, one
//! reassembly and one peer table auditable from a single file, and gives the
//! tests one place to assert that a bound is actually enforced rather than
//! merely documented.

use rfs_core::packet::PacketType;
use std::time::{Duration, Instant};

/// How far ahead of the last accepted sequence a keyed peer may jump.
///
/// 1024 is large enough for a burst of admitted packets between two sweeps,
/// small enough that one forged far-future sequence cannot brick a window.
pub const MAX_REPLAY_JUMP: u64 = 1024;

/// How far ahead of the authoritative server tick an Input may claim.
/// Reports are stamped by clients that can be a tick or two ahead on a lossy
/// link; anything further is either a bug or an attempt to poison the
/// per-connection watermark with `u32::MAX`.
pub const MAX_INPUT_FUTURE_TICKS: u64 = 2;

/// How far ahead of the authoritative server tick a LayerSync applied tick
/// may claim. The same reasoning as Input: a small slack absorbs send/report
/// races, a huge value would pin `reported_applied` forever and drain the
/// confirmation rings on bogus evidence.
pub const MAX_LAYER_SYNC_FUTURE_TICKS: u64 = 2;

/// Upper bound for a single reassembled message.
pub const MAX_REASSEMBLED_SIZE: usize = 4 * 1024 * 1024;

/// Upper bound for the chunk count of a single message.
pub const MAX_FRAGMENTS_PER_MESSAGE: u16 = 4096;

/// Incomplete fragment groups older than this are evicted.
pub const FRAGMENT_GROUP_TTL: Duration = Duration::from_secs(2);

/// Max number of incomplete groups held by ONE assembler.
pub const MAX_FRAGMENT_GROUPS: usize = 32;

/// Hard ceiling on chunk bytes buffered by ONE assembler.
///
/// 32 groups x 4096 chunks x ~1.4 KB could otherwise reach ~180 MB per
/// connection. Only bytes that actually arrive count against this budget.
pub const MAX_TOTAL_BUFFERED_BYTES: usize = 8 * 1024 * 1024;

/// Hard ceiling on chunk bytes buffered across ALL assemblers owned by a
/// server. The per-assembler cap above still applies to each peer; this adds
/// the missing global bound so N connections cannot hold N x 8 MB.
pub const MAX_SERVER_FRAGMENT_BYTES: usize = 64 * 1024 * 1024;

/// Address-keyed tables (connects, outbound sequences, replay windows) are
/// swept once they exceed this many entries.
pub const CONNECT_TABLE_CAP: usize = 4096;

/// An idle address entry is forgettable after this long.
pub const PEER_TABLE_TTL: Duration = Duration::from_secs(60);

/// Stage II: how many distinct commands one connection may submit per second.
///
/// A human at 30 Hz cannot legitimately issue more than a handful of game
/// commands per second; the rest of the client's traffic is Input. 60 is a
/// deliberately generous burst ceiling — a UI double-click or a macro will
/// fit, a script hammering RepairStation will not.
pub const MAX_COMMANDS_PER_SECOND: usize = 60;

/// Stage II: the rolling window those commands are counted in.
pub const COMMAND_RATE_WINDOW: Duration = Duration::from_secs(1);

/// Stage I: every admitted packet type has its own per-connection ceiling.
///
/// The byte budget bounds volume, and `CommandGate` bounds command identity,
/// but neither bounds a flood of distinct Input/LayerSync/Heartbeat packets
/// that all decode correctly. One connection must not be able to buy unbounded
/// dispatch work by rotating through types.
pub const PACKET_RATE_WINDOW: Duration = Duration::from_secs(1);
pub const DEFAULT_MAX_PACKETS_PER_SECOND_PER_TYPE: usize = 128;

/// A 30 Hz client may redundantly send more than one input per tick on a lossy
/// link; 240/s leaves eight copies per tick without opening the gate into a
/// flood. Commands are already identity-gated at 60/s, so their type ceiling
/// is deliberately higher and acts only as a hard backstop.
pub fn max_packets_per_second(kind: PacketType) -> usize {
    match kind {
        PacketType::Input => 240,
        PacketType::Heartbeat | PacketType::HeartbeatAck => 20,
        PacketType::Command => MAX_COMMANDS_PER_SECOND * 2,
        PacketType::Fragment => 120,
        PacketType::LayerSync => 120,
        PacketType::ResyncRequest => MAX_RESYNC_PER_SECOND,
        PacketType::Disconnect => 8,
        _ => DEFAULT_MAX_PACKETS_PER_SECOND_PER_TYPE,
    }
}

/// Default global inbound budget when the limit is enabled. Generous enough
/// for a busy 30 Hz game, finite enough to bound a datagram flood.
pub const DEFAULT_MAX_INBOUND_BPS: f64 = 4.0 * 1024.0 * 1024.0;

/// Hard ceiling for the configured inbound budget. A deployment may lower its
/// budget, but it cannot switch the authenticated receive path to "infinite":
/// an unbounded byte budget is what turns a forged-flood into a starvation of
/// legitimate traffic.
pub const MAX_INBOUND_BPS_CEILING: f64 = 64.0 * 1024.0 * 1024.0;

/// A single UDP datagram must fit the wire MTU, auth block included. Datagrams
/// above this are refused *before* HMAC, so a sprayer cannot spend CPU in the
/// verifier with a payload no client could ever produce.
pub const MAX_DATAGRAM_BYTES: usize = rfs_core::packet::MAX_PACKET_SIZE;

/// Cheap pre-auth admission per source IP. This is deliberately much looser
/// than the authenticated game budget: it only bounds HMAC work from one IP,
/// it never decides which admitted packets reach the game layer.
pub const MAX_PREAUTH_PACKETS_PER_SECOND_PER_IP: u64 = 1024;
/// A distributed spray can stay under the per-IP cap at every source and still
/// buy unbounded HMAC work. This is the second, global pre-auth ceiling.
pub const MAX_PREAUTH_PACKETS_PER_SECOND_GLOBAL: usize = 16_384;
pub const MAX_PREAUTH_ENTRIES: usize = CONNECT_TABLE_CAP;
pub const PREAUTH_WINDOW: Duration = Duration::from_secs(1);
pub const PREAUTH_ENTRY_TTL: Duration = Duration::from_secs(30);

/// Bug №880: a per-source packet bucket at the socket boundary. The pre-auth
/// windows above bound HMAC work by IP and globally; this one bounds how many
/// datagrams one UDP source can push into the parse/dispatch pipeline at all.
/// A full bucket absorbs 600 datagrams, then refills at 300/s — far above a
/// healthy 60 Hz client, far below a script hammering the front door.
pub const PACKET_BURST: usize = 600;
pub const PACKET_REFILL_PER_SEC: f64 = 300.0;
pub const PACKET_BUCKET_TTL: Duration = PREAUTH_ENTRY_TTL;
pub const MAX_PACKET_BUCKET_ENTRIES: usize = CONNECT_TABLE_CAP;

/// How often idle address-table entries are swept, even when the table is far
/// below its hard cap. Size-triggered-only cleanup lets stale state live
/// forever under a slow, distributed spray.
pub const TABLE_SWEEP_INTERVAL: Duration = Duration::from_secs(1);

/// An authenticated client may ask for a resync occasionally, not thousands of
/// times a second. The gate lives on the connection, before any resync flag is
/// set or any base is discarded.
pub const MAX_RESYNC_PER_SECOND: usize = 2;
pub const RESYNC_RATE_WINDOW: Duration = Duration::from_secs(1);

/// Repeated `Connect`/`ConnectConfirm` retries still get a cheap `ConnectAccept`,
/// but the expensive `MapDescription` is not rebuilt on every retry.
pub const MAP_DESCRIPTION_RESEND_COOLDOWN: Duration = Duration::from_secs(5);

/// Clamp the operator's inbound budget into a finite, always-on range.
///
/// `enable_inbound_limit = false` no longer means `INFINITY`: it means "use the
/// default finite budget", so a config typo cannot silently remove the hard
/// bound from the authenticated receive path.
pub fn effective_inbound_bps(configured: f64, enabled: bool) -> f64 {
    let chosen = if enabled && configured.is_finite() && configured > 0.0 {
        configured
    } else {
        DEFAULT_MAX_INBOUND_BPS
    };
    chosen.min(MAX_INBOUND_BPS_CEILING)
}

/// Ask whether `bytes` more may be received in the tracker's window without
/// exceeding `max_bps`. The caller passes a clamped, finite cap; a non-finite
/// or non-positive value is treated as unlimited only for callers that have
/// explicitly opted into an unbounded local test path.
pub fn inbound_budget_allows(window: Duration, current: usize, bytes: usize, max_bps: f64) -> bool {
    if !max_bps.is_finite() || max_bps <= 0.0 {
        return true;
    }
    let budget = max_bps * window.as_secs_f64();
    (current.saturating_add(bytes)) as f64 <= budget
}

/// A rolling count with a fixed window, used for pre-auth IP admission and for
/// per-connection resync requests. Unlike [`CommandGate`](crate::command::CommandGate)
/// it has no identity to deduplicate; it only answers "how many this window".
#[derive(Debug)]
pub struct RateWindow {
    window_start: Instant,
    count: usize,
}

impl Default for RateWindow {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl RateWindow {
    pub fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            count: 0,
        }
    }

    pub fn admit(&mut self, limit: usize, window: Duration, now: Instant) -> bool {
        if now.saturating_duration_since(self.window_start) >= window {
            self.window_start = now;
            self.count = 0;
        }
        if self.count >= limit {
            return false;
        }
        self.count += 1;
        true
    }

    pub fn count(&self) -> usize {
        self.count
    }

    /// Evict entries that have not been seen for `ttl`. Called on a timer by
    /// the owner, not only when the table happens to be above its cap.
    pub fn sweep<K, V>(
        table: &mut std::collections::HashMap<K, (Instant, V)>,
        now: Instant,
        ttl: Duration,
    ) where
        K: std::hash::Hash + Eq,
    {
        table.retain(|_, (last, _)| now.saturating_duration_since(*last) < ttl);
    }
}

/// Bug №880: a token bucket with a finite burst and a finite refill rate.
///
/// Unlike `RateWindow`, which only counts inside a sliding epoch, a bucket
/// gives a quiet source its burst back gradually. A source silent for a long
/// time cannot bank unlimited credit beyond `PACKET_BURST`, and a source that
/// spends its burst cannot buy more than `PACKET_REFILL_PER_SEC` per second.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    tokens: f64,
    last_refill: Instant,
}

impl TokenBucket {
    pub fn full(now: Instant) -> Self {
        Self {
            tokens: PACKET_BURST as f64,
            last_refill: now,
        }
    }

    pub fn admit(&mut self, now: Instant) -> bool {
        let elapsed = now
            .saturating_duration_since(self.last_refill)
            .as_secs_f64();
        if elapsed > 0.0 {
            self.tokens = (self.tokens + elapsed * PACKET_REFILL_PER_SEC).min(PACKET_BURST as f64);
            self.last_refill = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// A client-stamped tick is believable only if it is not the poison value and
/// does not claim more than `slack` ticks beyond the server's clock.
pub fn tick_within_future(tick: u32, now: u64, slack: u64) -> bool {
    tick != u32::MAX && u64::from(tick) <= now.saturating_add(slack)
}

/// The same rule for all four applied-layer clocks in a LayerSync report.
pub fn applied_ticks_within_future(applied: &[u32; 4], now: u64, slack: u64) -> bool {
    applied
        .iter()
        .all(|&tick| tick_within_future(tick, now, slack))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_finite_caps_are_unlimited() {
        assert!(inbound_budget_allows(
            Duration::from_secs(1),
            10,
            10,
            f64::INFINITY
        ));
        assert!(inbound_budget_allows(
            Duration::from_secs(1),
            10,
            10,
            f64::NAN
        ));
        assert!(inbound_budget_allows(Duration::from_secs(1), 10, 10, 0.0));
    }

    #[test]
    fn a_finite_cap_is_enforced_including_the_incoming_datagram() {
        let window = Duration::from_secs(1);
        assert!(inbound_budget_allows(window, 900, 100, 1_000.0));
        assert!(!inbound_budget_allows(window, 901, 100, 1_000.0));
    }

    #[test]
    fn poison_and_far_future_ticks_are_refused() {
        assert!(tick_within_future(10, 10, 2));
        assert!(tick_within_future(12, 10, 2));
        assert!(!tick_within_future(13, 10, 2));
        assert!(!tick_within_future(u32::MAX, u64::from(u32::MAX) - 1, 2));

        assert!(applied_ticks_within_future(&[5, 6, 7, 8], 8, 2));
        assert!(!applied_ticks_within_future(&[5, 6, u32::MAX, 8], 8, 2));
    }

    #[test]
    fn inbound_budget_is_always_finite_and_clamped() {
        assert_eq!(
            effective_inbound_bps(f64::INFINITY, true),
            DEFAULT_MAX_INBOUND_BPS
        );
        assert_eq!(effective_inbound_bps(0.0, true), DEFAULT_MAX_INBOUND_BPS);
        assert_eq!(effective_inbound_bps(-1.0, true), DEFAULT_MAX_INBOUND_BPS);
        assert_eq!(effective_inbound_bps(100.0, false), DEFAULT_MAX_INBOUND_BPS);
        assert_eq!(
            effective_inbound_bps(f64::INFINITY, false),
            DEFAULT_MAX_INBOUND_BPS
        );
        assert_eq!(
            effective_inbound_bps(MAX_INBOUND_BPS_CEILING * 10.0, true),
            MAX_INBOUND_BPS_CEILING
        );
        assert_eq!(effective_inbound_bps(1000.0, true), 1000.0);
    }

    #[test]
    fn a_rate_window_counts_only_its_own_window() {
        let now = Instant::now();
        let mut gate = RateWindow::new(now);
        assert!(gate.admit(2, Duration::from_secs(1), now));
        assert!(gate.admit(2, Duration::from_secs(1), now));
        assert!(!gate.admit(2, Duration::from_secs(1), now));
        let later = now + Duration::from_millis(1001);
        assert!(gate.admit(2, Duration::from_secs(1), later));
        assert_eq!(gate.count(), 1);
    }

    #[test]
    fn a_table_sweep_expires_idle_entries_below_the_cap() {
        let now = Instant::now();
        let mut table: std::collections::HashMap<u8, (Instant, u8)> =
            std::collections::HashMap::new();
        table.insert(1, (now, 1));
        table.insert(2, (now - Duration::from_secs(10), 2));
        RateWindow::sweep(&mut table, now, Duration::from_secs(5));
        assert!(table.contains_key(&1));
        assert!(!table.contains_key(&2));
    }

    #[test]
    fn a_source_bucket_spends_its_burst_and_refills_at_the_configured_rate() {
        let now = Instant::now();
        let mut bucket = TokenBucket::full(now);
        for _ in 0..PACKET_BURST {
            assert!(bucket.admit(now), "the burst must be fully spendable");
        }
        assert!(!bucket.admit(now), "the burst must not be exceeded");

        // 10 ms at 300/s buys exactly three tokens — no more.
        let later = now + Duration::from_millis(10);
        for _ in 0..3 {
            assert!(bucket.admit(later), "the refill must be usable");
        }
        assert!(!bucket.admit(later), "refill must not outrun 300/s");
    }

    #[test]
    fn a_long_idle_source_cannot_bank_more_than_one_burst() {
        let now = Instant::now();
        let mut bucket = TokenBucket::full(now);
        let much_later = now + Duration::from_secs(600);
        for _ in 0..PACKET_BURST {
            assert!(bucket.admit(much_later));
        }
        assert!(
            !bucket.admit(much_later),
            "idle time became unlimited credit"
        );
    }
}
