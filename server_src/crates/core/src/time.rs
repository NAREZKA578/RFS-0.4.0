use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const TICK_RATE: u32 = 30;
/// Rounded millisecond value for displays and budget logs only. Never use it
/// to advance simulation time: 33 ms x 30 is 0.99 s, a 1% drift against the
/// wall clock and against `GameTime::from_tick`.
pub const TICK_DURATION_MS: u64 = 1000 / TICK_RATE as u64;
/// Stage II: the single authoritative tick duration. `from_nanos` keeps the
/// same value on every platform; `from_secs_f64(1.0 / 30.0)` would round
/// differently across targets and let a replay diverge by a tick.
pub const TICK_DURATION: Duration = Duration::from_nanos(1_000_000_000 / TICK_RATE as u64);
/// The same duration as one `f32` second fraction, derived FROM the tick so
/// physics, ballistics and network clocks cannot disagree about `1 / 30`.
pub const FIXED_DT: f32 = TICK_DURATION.as_secs_f32();

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Tick(pub u64);

impl Tick {
    pub fn new(value: u64) -> Self {
        Self(value)
    }

    /// The next tick, wrapping.
    ///
    /// `wrapping_add` rather than `+` and rather than `saturating_add`:
    /// plain `+` panics on overflow in a debug build and silently wraps in a
    /// release one, so the same tick sequence produced a crash in one profile
    /// and a corrupted `StateDeltaPacket.base_tick` in the other, while
    /// `prev`, `Sub` and `duration_since` all used `saturating_sub` — four
    /// operations over the same counter disagreeing about what to do at the
    /// edge. Wrapping is the intended semantics, so it is now stated rather
    /// than left to the build profile.
    ///
    /// Note that the derived `Ord` is *not* wrap correct: after a wrap,
    /// `Tick(0) < Tick(u64::MAX)`. Any comparison that must survive the wrap
    /// has to be written as an explicit difference. At 30 ticks per second the
    /// wrap is about 1.9 billion years away, so this is a statement of intent
    /// rather than a reachable case.
    pub fn next(&self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    pub fn prev(&self) -> Self {
        Self(self.0.saturating_sub(1))
    }

    pub fn value(&self) -> u64 {
        self.0
    }

    pub fn duration_since(&self, other: Tick) -> Duration {
        let ticks = self.0.saturating_sub(other.0);
        // Whole seconds are taken as seconds, not as 30 rounded ticks: that
        // makes `Tick(30).duration_since(Tick(0)) == 1s` exactly even though a
        // nanosecond `Duration` cannot express 1/30 s exactly.
        Duration::from_secs(ticks / TICK_RATE as u64)
            .saturating_add(TICK_DURATION.saturating_mul((ticks % TICK_RATE as u64) as u32))
    }
}

impl std::ops::Add<u64> for Tick {
    type Output = Self;
    /// Wrapping, for the same reason as [`Tick::next`]: the counter is a
    /// wrapping sequence, and the addition must not be the one operation on it
    /// that panics in debug builds.
    fn add(self, rhs: u64) -> Self {
        Self(self.0.wrapping_add(rhs))
    }
}

impl std::ops::Sub<u64> for Tick {
    type Output = Self;
    fn sub(self, rhs: u64) -> Self {
        Self(self.0.saturating_sub(rhs))
    }
}

impl std::ops::Sub<Tick> for Tick {
    type Output = u64;
    fn sub(self, rhs: Tick) -> u64 {
        self.0.saturating_sub(rhs.0)
    }
}

#[derive(Debug)]
pub struct TickTimer {
    last_tick: Instant,
    current_tick: Tick,
    accumulator: Duration,
}

impl Default for TickTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl TickTimer {
    pub fn new() -> Self {
        Self {
            last_tick: Instant::now(),
            current_tick: Tick(0),
            accumulator: Duration::ZERO,
        }
    }

    pub fn current_tick(&self) -> Tick {
        self.current_tick
    }

    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now - self.last_tick;
        self.last_tick = now;
        self.accumulator += elapsed;

        if self.accumulator >= TICK_DURATION {
            self.accumulator -= TICK_DURATION;
            self.current_tick = self.current_tick.next();
            true
        } else {
            false
        }
    }

    pub fn alpha(&self) -> f32 {
        (self.accumulator.as_secs_f32() / TICK_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub fn sleep_until_next_tick(&self) {
        let remaining = TICK_DURATION.saturating_sub(self.accumulator);
        if !remaining.is_zero() {
            std::thread::sleep(remaining);
        }
    }

    pub fn reset(&mut self) {
        self.last_tick = Instant::now();
        self.current_tick = Tick(0);
        self.accumulator = Duration::ZERO;
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GameTime {
    pub tick: Tick,
    pub time: f64,
    pub delta_time: f32,
}

impl GameTime {
    pub fn new(tick: Tick, time: f64, delta_time: f32) -> Self {
        Self {
            tick,
            time,
            delta_time,
        }
    }

    pub fn from_tick(tick: Tick) -> Self {
        Self {
            tick,
            time: tick.value() as f64 / TICK_RATE as f64,
            delta_time: FIXED_DT,
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct FrameTimer {
    last_frame: Instant,
    delta_time: f32,
    frame_count: u64,
    fps_timer: Instant,
    fps: f32,
}

impl Default for FrameTimer {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameTimer {
    pub fn new() -> Self {
        Self {
            last_frame: Instant::now(),
            delta_time: 0.0,
            frame_count: 0,
            fps_timer: Instant::now(),
            fps: 0.0,
        }
    }

    pub fn tick(&mut self) -> f32 {
        let now = Instant::now();
        self.delta_time = (now - self.last_frame).as_secs_f32();
        self.last_frame = now;
        self.frame_count += 1;

        if self.fps_timer.elapsed().as_secs_f32() >= 1.0 {
            self.fps = self.frame_count as f32;
            self.frame_count = 0;
            self.fps_timer = Instant::now();
        }

        self.delta_time
    }

    pub fn delta_time(&self) -> f32 {
        self.delta_time
    }

    pub fn fps(&self) -> f32 {
        self.fps
    }
}

pub fn lerp_tick(a: Tick, b: Tick, alpha: f32) -> Tick {
    let a_val = a.value() as f32;
    let b_val = b.value() as f32;
    let result = a_val + (b_val - a_val) * alpha;
    Tick(result.round() as u64)
}
#[cfg(test)]
mod tests {
    use super::{GameTime, Tick, FIXED_DT, TICK_DURATION, TICK_RATE};

    /// The bug: `next` and `Add` used a plain `+`, which panics on overflow in
    /// a debug build and wraps silently in a release one, while `prev`, `Sub`
    /// and `duration_since` used `saturating_sub`. The same counter had two
    /// different edge behaviours depending on which operation was used.
    #[test]
    fn advancing_past_the_last_tick_wraps_instead_of_panicking() {
        let last = Tick(u64::MAX);
        assert_eq!(last.next(), Tick(0), "next must wrap rather than overflow");
        assert_eq!(last + 1, Tick(0), "Add must wrap rather than overflow");
        assert_eq!(last + 10, Tick(9));
        // u64::MAX + u64::MAX wraps to u64::MAX - 1.
        assert_eq!(last + u64::MAX, Tick(u64::MAX - 1));
    }

    #[test]
    fn the_edge_behaviour_is_the_same_in_both_directions() {
        // Going back from zero saturates rather than wrapping, which is the
        // choice already made by `prev`. Pinned here so that the two directions
        // cannot drift apart again unnoticed.
        assert_eq!(Tick(0).prev(), Tick(0));
        assert_eq!(Tick(0) - 5, Tick(0));
    }

    #[test]
    fn ordinary_ticks_are_unaffected() {
        assert_eq!(Tick(0).next(), Tick(1));
        assert_eq!(Tick(41).next(), Tick(42));
        assert_eq!(Tick(41) + 2, Tick(43));
        assert_eq!(Tick(41).prev(), Tick(40));
        // 40 ticks is one second plus ten exact ticks, not forty rounded
        // 1/30-second durations (which would lose 13 ns every second).
        assert_eq!(
            Tick(41).duration_since(Tick(1)),
            std::time::Duration::from_secs(1).saturating_add(TICK_DURATION.saturating_mul(10))
        );
    }

    /// The whole-second path in `duration_since` would hide a rounded tick
    /// constant: `Tick(30)` is one second by construction there. This pins the
    /// single tick itself, which is what the fixed-step integrator uses.
    #[test]
    fn one_tick_is_the_exact_nanosecond_duration_in_every_clock() {
        assert_eq!(TICK_DURATION.as_nanos(), 33_333_333);
        assert_eq!(Tick(1).duration_since(Tick(0)), TICK_DURATION);
        assert_eq!(GameTime::from_tick(Tick(1)).delta_time, FIXED_DT);
    }

    #[test]
    fn thirty_ticks_are_exactly_one_second_in_every_clock() {
        assert_eq!(
            Tick(TICK_RATE as u64).duration_since(Tick(0)),
            std::time::Duration::from_secs(1)
        );
        assert_eq!(GameTime::from_tick(Tick(TICK_RATE as u64)).time, 1.0);
    }

    #[test]
    fn game_time_and_duration_since_agree_on_whole_seconds() {
        for tick in [0, 30, 60, 90, 300] {
            assert_eq!(
                GameTime::from_tick(Tick(tick)).time,
                Tick(tick).duration_since(Tick(0)).as_secs_f64()
            );
        }
    }
}
