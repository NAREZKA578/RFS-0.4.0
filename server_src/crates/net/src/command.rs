//! Stage II: the per-connection command gate.
//!
//! The transport layer already suppresses a retransmitted reliable datagram
//! (bug №215), but that verdict is about a *datagram*, not about the game
//! command inside it. A client can put the same `command_id` in two different
//! datagrams — a buggy retry, an old queued command, or a script replaying a
//! captured payload — and the transport ledger has no opinion about that.
//! Likewise, nothing at the net layer capped how many game commands a peer
//! could submit per second: byte-rate limits still let a flood of tiny
//! commands through to the game layer, where each one may touch world state.
//!
//! Both rules live here, next to the limits they enforce, and the state is
//! owned by one `Connection` so it dies with the connection instead of
//! growing a server-wide table of addresses.

use crate::limits::{COMMAND_RATE_WINDOW, MAX_COMMANDS_PER_SECOND};
use std::collections::HashSet;
use std::time::Instant;

/// What the server decided about one inbound command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandAdmission {
    /// Genuinely new in this window; dispatch to the game layer.
    Accepted,
    /// The same `command_id` was already admitted in this window.
    Duplicate,
    /// More distinct commands than the window allows.
    RateLimited,
}

impl CommandAdmission {
    /// A short, wire-safe reason for the negative ack sent on rejection.
    pub fn rejection_reason(self) -> Option<&'static str> {
        match self {
            Self::Accepted => None,
            Self::Duplicate => Some("duplicate command id"),
            Self::RateLimited => Some("command rate limit exceeded"),
        }
    }
}

/// Rolling-window dedup and quota for one connection's game commands.
#[derive(Debug)]
pub struct CommandGate {
    window_start: Instant,
    admitted: usize,
    seen: HashSet<u64>,
}

impl Default for CommandGate {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

impl CommandGate {
    pub fn new(now: Instant) -> Self {
        Self {
            window_start: now,
            admitted: 0,
            seen: HashSet::with_capacity(MAX_COMMANDS_PER_SECOND),
        }
    }

    /// Decide whether `command_id` may reach the game layer.
    ///
    /// Dedup is checked before the quota: a retransmitted command that already
    /// got an ack must not consume somebody's budget, and a negative ack for a
    /// duplicate is more useful than "rate limited" when both would apply.
    pub fn admit(&mut self, command_id: u64, now: Instant) -> CommandAdmission {
        if now.saturating_duration_since(self.window_start) >= COMMAND_RATE_WINDOW {
            self.roll_window(now);
        }
        if !self.seen.insert(command_id) {
            return CommandAdmission::Duplicate;
        }
        if self.admitted >= MAX_COMMANDS_PER_SECOND {
            // Do not keep the rejected id in `seen`: a client whose burst was
            // refused must be able to retry the same command in the next
            // window without looking like a replay forever.
            self.seen.remove(&command_id);
            return CommandAdmission::RateLimited;
        }
        self.admitted += 1;
        CommandAdmission::Accepted
    }

    fn roll_window(&mut self, now: Instant) {
        self.window_start = now;
        self.admitted = 0;
        self.seen.clear();
    }

    /// Counters for the server's observability surfaces. `admitted` is the
    /// number of commands that actually reached the game layer this window.
    pub fn snapshot(&self) -> (usize, usize) {
        (self.admitted, self.seen.len())
    }

    /// For tests that drive the gate with a synthetic clock: how long until
    /// the current window expires.
    #[cfg(test)]
    pub(crate) fn window_start(&self) -> Instant {
        self.window_start
    }

    /// Advance the window explicitly in tests that do not want to sleep.
    #[cfg(test)]
    pub(crate) fn roll_for_test(&mut self, now: Instant) {
        self.roll_window(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn gate() -> (CommandGate, Instant) {
        let now = Instant::now();
        (CommandGate::new(now), now)
    }

    #[test]
    fn the_first_command_is_admitted() {
        let (mut gate, now) = gate();
        assert_eq!(gate.admit(1, now), CommandAdmission::Accepted);
        assert_eq!(gate.snapshot(), (1, 1));
    }

    #[test]
    fn the_same_id_twice_in_one_window_is_a_duplicate() {
        let (mut gate, now) = gate();
        assert_eq!(gate.admit(7, now), CommandAdmission::Accepted);
        assert_eq!(gate.admit(7, now), CommandAdmission::Duplicate);
        assert_eq!(gate.snapshot().0, 1, "a duplicate must not spend quota");
    }

    #[test]
    fn distinct_ids_are_admitted_up_to_the_quota() {
        let (mut gate, now) = gate();
        for id in 0..MAX_COMMANDS_PER_SECOND as u64 {
            assert_eq!(gate.admit(id, now), CommandAdmission::Accepted);
        }
        assert_eq!(
            gate.admit(MAX_COMMANDS_PER_SECOND as u64, now),
            CommandAdmission::RateLimited
        );
    }

    #[test]
    fn a_new_window_restores_the_quota() {
        let (mut gate, now) = gate();
        for id in 0..MAX_COMMANDS_PER_SECOND as u64 {
            assert_eq!(gate.admit(id, now), CommandAdmission::Accepted);
        }
        let later = now + COMMAND_RATE_WINDOW + Duration::from_millis(1);
        assert_eq!(gate.admit(0, later), CommandAdmission::Accepted);
        assert_eq!(gate.snapshot(), (1, 1));
    }

    #[test]
    fn a_rejected_id_can_retry_in_the_next_window() {
        let (mut gate, now) = gate();
        for id in 0..MAX_COMMANDS_PER_SECOND as u64 {
            assert_eq!(gate.admit(id, now), CommandAdmission::Accepted);
        }
        let overflow = MAX_COMMANDS_PER_SECOND as u64;
        assert_eq!(gate.admit(overflow, now), CommandAdmission::RateLimited);
        let later = now + COMMAND_RATE_WINDOW + Duration::from_millis(1);
        assert_eq!(gate.admit(overflow, later), CommandAdmission::Accepted);
    }

    #[test]
    fn every_rejection_has_a_reason_and_acceptance_does_not() {
        assert_eq!(CommandAdmission::Accepted.rejection_reason(), None);
        assert_eq!(
            CommandAdmission::Duplicate.rejection_reason(),
            Some("duplicate command id")
        );
        assert_eq!(
            CommandAdmission::RateLimited.rejection_reason(),
            Some("command rate limit exceeded")
        );
    }

    #[test]
    fn a_clock_that_moves_backwards_does_not_roll_the_window() {
        let (mut gate, now) = gate();
        assert_eq!(gate.admit(1, now), CommandAdmission::Accepted);
        let earlier = now - Duration::from_secs(60);
        assert_eq!(gate.admit(1, earlier), CommandAdmission::Duplicate);
        assert_eq!(gate.window_start(), now);
    }

    #[test]
    fn an_explicit_roll_clears_both_quota_and_dedup() {
        let (mut gate, now) = gate();
        assert_eq!(gate.admit(1, now), CommandAdmission::Accepted);
        let later = now + COMMAND_RATE_WINDOW;
        gate.roll_for_test(later);
        assert_eq!(gate.admit(1, later), CommandAdmission::Accepted);
    }
}
