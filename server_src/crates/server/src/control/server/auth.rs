use parking_lot::Mutex;
use std::time::{Duration, Instant};

/// The wrong-token counter behind the whole door (plan section 5, item 3):
/// `max_bad_tokens` consecutive failures pause authentication for the
/// cooldown. Counted door-wide, not per connection — a reconnected spray
/// must count on, or a patient script walks under the counter forever.
pub struct AuthGate {
    state: Mutex<GateState>,
    max_bad_tokens: u32,
    cooldown: Duration,
}

#[derive(Default)]
struct GateState {
    consecutive_failures: u32,
    /// `Some` while paused; the expiry is checked lazily — a paused gate
    /// unpauses itself the first time anything asks, no timer task and no
    /// drift.
    locked_until: Option<Instant>,
    /// Set when `now + cooldown` overflowed `Instant`. Dropping the deadline
    /// would fail OPEN, so the gate stays closed until a successful hello
    /// clears it. The config validator caps the knob; this is the door's own
    /// answer to a caller that bypassed it.
    locked_without_deadline: bool,
}

impl AuthGate {
    pub fn new(max_bad_tokens: u32, cooldown_s: u64) -> Self {
        Self {
            state: Mutex::new(GateState::default()),
            max_bad_tokens,
            cooldown: Duration::from_secs(cooldown_s),
        }
    }

    /// `true` while paused. The expiry check clears the flag when it notices
    /// time has passed — the same lock, reapplied from nothing.
    pub fn is_locked(&self) -> bool {
        self.is_locked_at(Instant::now())
    }

    /// The same check against an explicit clock, so the cooldown is testable
    /// without sleeping a wall-clock second (bug №1040: a test that waits out
    /// the timer is slow and proves the wait, not the gate).
    pub(super) fn is_locked_at(&self, now: Instant) -> bool {
        let mut state = self.state.lock();
        if state.locked_without_deadline {
            return true;
        }
        if let Some(until) = state.locked_until {
            if now < until {
                return true;
            }
            state.locked_until = None;
        }
        false
    }

    /// Records one evaluated hello. A success forgets the streak; a failure
    /// extends it, and tripping the cap starts the pause and zeroes the
    /// streak — the next window is judged on its own behaviour.
    pub fn admitted(&self, ok: bool) {
        self.admitted_at(ok, Instant::now())
    }

    pub(super) fn admitted_at(&self, ok: bool, now: Instant) {
        let mut state = self.state.lock();
        if ok {
            state.consecutive_failures = 0;
            state.locked_until = None;
            state.locked_without_deadline = false;
            return;
        }
        state.consecutive_failures = state.consecutive_failures.saturating_add(1);
        if state.consecutive_failures >= self.max_bad_tokens {
            // `Instant + Duration` panics on overflow; a long (but finite)
            // config value must not crash the door. checked_add either names
            // the deadline or the gate stays locked without one.
            match now.checked_add(self.cooldown) {
                Some(until) => state.locked_until = Some(until),
                None => {
                    state.locked_until = None;
                    state.locked_without_deadline = true;
                }
            }
            state.consecutive_failures = 0;
        }
    }
}
