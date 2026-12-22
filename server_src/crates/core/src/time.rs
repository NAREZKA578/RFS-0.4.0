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

/// Bug №1005 / SIM-08: the most whole ticks one `TickTimer` call will apply.
///
/// A hitch longer than this (a debugger pause, a suspended laptop, a stalled
/// GPU wait) owes the simulation more ticks than it can usefully catch up on.
/// Applying all of them at once is the "spiral of death": each catch-up frame
/// takes longer than the ticks it owes, so the backlog grows instead of
/// shrinking. The cap keeps the sub-tick remainder and drops the rest, so the
/// clock resynchronises with wall time after one long frame.
pub const MAX_CATCH_UP_TICKS: u32 = 5;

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

    /// Advance the clock and return the number of whole ticks that elapsed.
    ///
    /// Bug №1005: the old `tick()` subtracted exactly one `TICK_DURATION` per
    /// call even when the accumulator held several. A caller written as
    /// `if timer.tick() { step_once() }` therefore walked one tick forward per
    /// loop iteration and silently fell behind wall time after every hitch.
    /// This method consumes every owed tick in one call (up to
    /// [`MAX_CATCH_UP_TICKS`]) and reports how many, which is the count a
    /// caller must feed to the fixed-step simulation.
    pub fn advance(&mut self) -> u32 {
        let now = Instant::now();
        let elapsed = now - self.last_tick;
        self.last_tick = now;
        self.accumulator += elapsed;

        let tick_nanos = TICK_DURATION.as_nanos();
        let owed = self.accumulator.as_nanos() / tick_nanos;
        let applied = owed.min(MAX_CATCH_UP_TICKS as u128) as u32;
        if applied > 0 {
            self.current_tick = self.current_tick + applied as u64;
        }
        // Keep the sub-tick remainder for interpolation. Whole ticks beyond
        // the cap are dropped deliberately (see `MAX_CATCH_UP_TICKS`): keeping
        // them would make the next call catch up again and never resynchronise.
        self.accumulator = Duration::from_nanos((self.accumulator.as_nanos() % tick_nanos) as u64);
        applied
    }

    /// Whether at least one tick elapsed. Retained for callers that only need
    /// a yes/no; it applies every owed tick (up to the cap) exactly like
    /// [`TickTimer::advance`], so using this form no longer loses catch-up.
    pub fn tick(&mut self) -> bool {
        self.advance() > 0
    }

    pub fn alpha(&self) -> f32 {
        (self.accumulator.as_secs_f32() / TICK_DURATION.as_secs_f32()).clamp(0.0, 1.0)
    }

    pub fn sleep_until_next_tick(&self) {
        // Bug №1019: a backlogged accumulator already owes a tick, so sleeping
        // would only add latency to the next catch-up.
        if self.accumulator >= TICK_DURATION {
            return;
        }
        let remaining = TICK_DURATION - self.accumulator;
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

        // The window is only *at least* one second: a hitch stretches it.
        // Reporting the raw frame count as fps then overstates the rate by
        // the window's own length, so the count is normalised by the real
        // elapsed time instead of an assumed 1 s.
        let window = self.fps_timer.elapsed().as_secs_f32();
        if window >= 1.0 {
            self.fps = self.frame_count as f32 / window;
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
    // Bug №1019: `Tick` is `u64`, but interpolating through `f32` collapses
    // distinct ticks once they pass 2^24 (~6.5 days at 30 tps), where the
    // spacing between `f32` values is already 2. `f64` has exact integers up
    // to 2^53, far past any reachable tick count, without changing the public
    // `f32` alpha contract.
    let a_val = a.value() as f64;
    let b_val = b.value() as f64;
    let result = a_val + (b_val - a_val) * alpha as f64;
    Tick(result.round() as u64)
}
#[cfg(test)]
mod tests {
    use super::{
        lerp_tick, FrameTimer, GameTime, Tick, TickTimer, FIXED_DT, MAX_CATCH_UP_TICKS,
        TICK_DURATION, TICK_RATE,
    };
    use std::time::Instant;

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

    /// Going back from zero saturates rather than wrapping, which is the
    /// choice already made by `prev`. The forward direction wraps instead
    /// (`advancing_past_the_last_tick_wraps_instead_of_panicking`) — the two
    /// directions deliberately differ, and this pins the backward half.
    #[test]
    fn going_back_from_zero_saturates() {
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

    /// Bug №1005: a single call has to consume every owed tick. The old form
    /// subtracted one `TICK_DURATION` per call and left the rest for later.
    #[test]
    fn one_advance_applies_every_owed_tick() {
        let mut timer = TickTimer::new();
        timer.last_tick = Instant::now() - TICK_DURATION * 3;

        let applied = timer.advance();

        assert_eq!(applied, 3, "one call must apply all three owed ticks");
        assert_eq!(timer.current_tick(), Tick(3));
        assert!(
            timer.alpha() >= 0.0 && timer.alpha() < 1.0,
            "only a sub-tick remainder may be left in the accumulator"
        );
    }

    /// SIM-08: a long stall must not create a spiral of death. The owed ticks
    /// are capped and the whole-tick backlog is dropped, so the next frame does
    /// not try to catch up again.
    #[test]
    fn catch_up_is_capped_and_the_backlog_is_dropped() {
        let mut timer = TickTimer::new();
        timer.last_tick = Instant::now() - TICK_DURATION * 30;

        let applied = timer.advance();

        assert_eq!(applied, MAX_CATCH_UP_TICKS);
        assert_eq!(timer.current_tick(), Tick(MAX_CATCH_UP_TICKS as u64));
        assert!(
            timer.accumulator < TICK_DURATION,
            "the backlog must be dropped, not carried into the next frame"
        );
        assert_eq!(
            timer.advance(),
            0,
            "after resynchronising, an ordinary frame owes nothing"
        );
    }

    /// The `bool` form keeps its contract (`did a tick happen?`) without
    /// reintroducing the lost catch-up that №1005 describes.
    #[test]
    fn tick_reports_whether_any_tick_elapsed_and_still_catches_up() {
        let mut timer = TickTimer::new();
        timer.last_tick = Instant::now() - TICK_DURATION * 2;

        assert!(timer.tick());
        assert_eq!(timer.current_tick(), Tick(2));
    }

    /// Bug №1019: a backlogged accumulator already owes a tick, so the sleep
    /// helper must return at once instead of sleeping most of a tick first.
    #[test]
    fn a_backlogged_timer_does_not_sleep_before_catching_up() {
        let mut timer = TickTimer::new();
        timer.accumulator = TICK_DURATION * 2;

        let started = Instant::now();
        timer.sleep_until_next_tick();

        assert!(
            started.elapsed() < TICK_DURATION,
            "a backlog owed a tick and must not add a sleep before it"
        );
    }

    /// Bug №1019: `f32` cannot represent consecutive integers above 2^24, so
    /// the old interpolation collapsed distinct ticks; `f64` keeps them exact.
    #[test]
    fn lerp_tick_keeps_integer_precision_past_the_f32_exact_range() {
        let a = Tick(16_777_216);
        let b = Tick(16_777_217);

        assert_eq!(lerp_tick(a, b, 0.0), a);
        assert_eq!(lerp_tick(a, b, 1.0), b);
    }

    /// The fps window is "at least one second", not exactly one: a hitch
    /// stretches it, and the raw frame count then overstates the rate. The
    /// count must be divided by the window's real length.
    #[test]
    fn the_fps_window_normalises_by_its_real_length() {
        let mut timer = FrameTimer::new();
        // 100 frames already counted, and the window opened two seconds ago
        // (a hitch kept the >= 1 s check from firing at the one-second mark).
        timer.frame_count = 100;
        timer.fps_timer = Instant::now() - std::time::Duration::from_secs(2);
        timer.last_frame = Instant::now();

        timer.tick();

        // 101 frames in ~2 s is ~50 fps. The old raw count reported 101.
        assert!(
            timer.fps() < 60.0,
            "fps must be per second, got {}",
            timer.fps()
        );
        assert!(
            timer.fps() > 40.0,
            "fps lost its frames, got {}",
            timer.fps()
        );
    }
}
