use std::time::Instant;

/// The command allowance (plan section 5, item 4): a bucket that refills at
/// `commands_per_second` continuously. A burst may spend the whole allowance
/// at once without ever making the server answer faster than the loop can
/// read — the cap exists to bound cost, not to schedule a metronome.
pub struct TokenBucket {
    tokens: f64,
    capacity: f64,
    pub(super) last_refill: Instant,
}

impl TokenBucket {
    /// The bucket starts full: the first burst is the allowance the plan
    /// grants per second, not an extra privilege above it.
    pub fn new(commands_per_second: u32) -> Self {
        let capacity = f64::from(commands_per_second);
        Self {
            tokens: capacity,
            capacity,
            last_refill: Instant::now(),
        }
    }

    pub fn try_take(&mut self) -> bool {
        self.try_take_at(Instant::now())
    }

    /// The same spend against an explicit clock (bug №1040): the refill is a
    /// rate over elapsed time, and a test can hand it the elapsed time instead
    /// of sleeping for it.
    pub(super) fn try_take_at(&mut self, now: Instant) -> bool {
        let elapsed = now.duration_since(self.last_refill).as_secs_f64();
        self.last_refill = now;
        // The refill rate is the capacity per second — this struct exists
        // because the plan's "N commands per second" is a rate, and a rate is
        // what a bucket refills with.
        self.tokens = (self.tokens + elapsed * self.capacity).min(self.capacity);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}
