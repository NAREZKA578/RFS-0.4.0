//! Diagnostics for the render layer.
//!
//! Every failure in this layer used to be an `eprintln!` at the point it was
//! noticed. That has two problems, both of which showed up in practice while
//! bringing up the geometry pass:
//!
//! - The messages repeat once per frame. A missing presentation target produced
//!   two lines of stderr *per frame*, which buries everything else and looks
//!   like a crash rather than one condition.
//! - There is no level and no way to silence them, so a headless test run is as
//!   noisy as a broken window.
//!
//! So messages are counted rather than repeated, and each one names the
//! subsystem it came from. The format is `WARN/<subsystem>: <message>`, with a
//! repeat count appended once a message has been seen again.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;
use std::sync::OnceLock;

/// How serious a diagnostic is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    /// Something is broken and rendering is affected.
    Error = 0,
    /// Something is missing or wrong, but rendering continues.
    Warn = 1,
    /// Worth knowing, not worth stopping for.
    Info = 2,
}

impl Severity {
    fn prefix(self) -> &'static str {
        match self {
            Severity::Error => "ERROR/",
            Severity::Warn => "WARN/",
            Severity::Info => "INFO/",
        }
    }

    /// The prefix this severity prints.
    ///
    /// Exposed so the output format can be asserted. Nothing should format a
    /// message itself: a second place that builds the prefix is a second place
    /// that can get it wrong, which is how formats drift.
    pub fn prefix_for_test(self) -> &'static str {
        self.prefix()
    }
}

/// The lowest severity that is printed. Anything less severe is counted and
/// dropped, so raising this silences a whole class rather than needing call
/// sites changed.
static MIN_SEVERITY: AtomicU8 = AtomicU8::new(Severity::Warn as u8);

/// Set the lowest severity that is printed.
pub fn set_min_severity(severity: Severity) {
    MIN_SEVERITY.store(severity as u8, Ordering::Relaxed);
}

fn min_severity() -> Severity {
    match MIN_SEVERITY.load(Ordering::Relaxed) {
        0 => Severity::Error,
        1 => Severity::Warn,
        _ => Severity::Info,
    }
}

/// `(severity, subsystem, message) -> times seen`.
///
/// Severity is part of the key: the same text reported as a warning and as an
/// error is two different diagnostics, and counting them together made the
/// count lie about both.
fn seen() -> &'static Mutex<HashMap<(Severity, &'static str, String), u64>> {
    static SEEN: OnceLock<Mutex<HashMap<(Severity, &'static str, String), u64>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(HashMap::new()))
}

/// The most distinct messages the repeat table tracks.
///
/// Keyed by unique text, the table would otherwise grow with every message a
/// long session ever printed. Past the cap a new message is still printed, it
/// is just not counted: evicting an entry instead would restart a noisy
/// condition's count and reprint it as new.
pub const MAX_TRACKED_MESSAGES: usize = 4096;

/// Report a diagnostic.
///
/// The first time a given `(subsystem, message)` pair is seen it is printed on
/// its own. Every later report of the same pair increments a counter and prints
/// nothing, so a per-frame condition costs one line rather than sixty per
/// second. The count is readable with [`repeat_count`] and clearable with
/// [`reset`], so a test can assert on it instead of scraping stderr.
pub fn report(severity: Severity, subsystem: &'static str, message: impl std::fmt::Display) {
    if severity > min_severity() {
        return;
    }
    let message = message.to_string();
    let count = {
        let Ok(mut map) = seen().lock() else {
            // A poisoned diagnostics lock must not take the renderer with it.
            eprintln!("{}{subsystem}: {message}", severity.prefix());
            return;
        };
        let key = (severity, subsystem, message.clone());
        if !map.contains_key(&key) && map.len() >= MAX_TRACKED_MESSAGES {
            None
        } else {
            let entry = map.entry(key).or_insert(0);
            *entry += 1;
            Some(*entry)
        }
    };
    match count {
        Some(1) => eprintln!("{}{subsystem}: {message}", severity.prefix()),
        // Reported on the second sighting so a condition that resolves is not
        // permanently silent, then every hundredth so a long run still shows
        // that it is ongoing.
        Some(2) => eprintln!(
            "{}{subsystem}: {message} (now repeating)",
            severity.prefix()
        ),
        Some(n) if n % 100 == 0 => {
            eprintln!("{}{subsystem}: {message} (x{n})", severity.prefix())
        }
        Some(_) => {}
        // Past the cap: printed once, uncounted.
        None => eprintln!("{}{subsystem}: {message}", severity.prefix()),
    }
}

/// How many times this exact diagnostic has been reported at `severity`.
pub fn repeat_count_at(severity: Severity, subsystem: &str, message: &str) -> u64 {
    seen()
        .lock()
        .ok()
        .and_then(|map| {
            map.get(&(severity, subsystem, message.to_string()))
                .copied()
        })
        .unwrap_or(0)
}

/// How many times this exact text has been reported, at any severity.
///
/// The highest per-severity count: a caller asking "was this seen?" gets the
/// answer the severity-split table can honestly give.
pub fn repeat_count(subsystem: &str, message: &str) -> u64 {
    seen()
        .lock()
        .ok()
        .map(|map| {
            map.iter()
                .filter(|((_, s, m), _)| *s == subsystem && m == message)
                .map(|(_, count)| *count)
                .max()
                .unwrap_or(0)
        })
        .unwrap_or(0)
}

/// Report a diagnostic once per message, remembering it even at the table cap.
///
/// [`report`] stops tracking new messages past [`MAX_TRACKED_MESSAGES`] to keep
/// memory bounded, so a `warn_once` built on `repeat_count` printed every call
/// once the cap was reached - the exact spam it exists to prevent. This path
/// evicts the least repeated entry when the table is full: the cap still bounds
/// memory, and the message that was just seen is the one remembered. Evicting a
/// noisy condition can reprint it once later; an unbounded table or permanent
/// spam are both worse.
pub fn report_once(severity: Severity, subsystem: &'static str, message: impl std::fmt::Display) {
    if severity > min_severity() {
        return;
    }
    let message = message.to_string();
    let Ok(mut map) = seen().lock() else {
        eprintln!("{}{subsystem}: {message}", severity.prefix());
        return;
    };
    let key = (severity, subsystem, message.clone());
    if map.contains_key(&key) {
        return;
    }
    if map.len() >= MAX_TRACKED_MESSAGES {
        let least_seen = map
            .iter()
            .min_by_key(|(_, count)| **count)
            .map(|(key, _)| key.clone());
        if let Some(key) = least_seen {
            map.remove(&key);
        }
    }
    map.insert(key, 1);
    eprintln!("{}{subsystem}: {message}", severity.prefix());
}

/// Forget every count, so a later report prints in full again.
pub fn reset() {
    if let Ok(mut map) = seen().lock() {
        map.clear();
    }
}

/// Report a warning.
#[macro_export]
macro_rules! warn {
    ($subsystem:expr, $($arg:tt)*) => {
        $crate::render::diagnostics::report(
            $crate::render::diagnostics::Severity::Warn,
            $subsystem,
            format_args!($($arg)*),
        )
    };
}

/// Report something worth knowing.
///
/// `Severity::Info` existed without a way to emit it: the level, its prefix and
/// the threshold that drops it were all in place, and nothing could produce a
/// message at that level.
#[macro_export]
macro_rules! info {
    ($subsystem:expr, $($arg:tt)*) => {
        $crate::render::diagnostics::report(
            $crate::render::diagnostics::Severity::Info,
            $subsystem,
            format_args!($($arg)*),
        )
    };
}

/// Report an error.
#[macro_export]
macro_rules! error {
    ($subsystem:expr, $($arg:tt)*) => {
        $crate::render::diagnostics::report(
            $crate::render::diagnostics::Severity::Error,
            $subsystem,
            format_args!($($arg)*),
        )
    };
}

/// Report a warning once. For conditions that cannot usefully repeat.
///
/// Uses [`report_once`], which remembers the message even when the repeat
/// table is at its cap; the old `repeat_count == 0` check spammed there.
#[macro_export]
macro_rules! warn_once {
    ($subsystem:expr, $($arg:tt)*) => {
        $crate::render::diagnostics::report_once(
            $crate::render::diagnostics::Severity::Warn,
            $subsystem,
            format_args!($($arg)*),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test, not two: the repeat table is global, and two tests touching it
    // in parallel race on `reset`.
    #[test]
    fn the_repeat_table_is_capped_and_a_new_message_still_prints() {
        reset();
        // The same text at two severities is two diagnostics, not one.
        report(Severity::Warn, "severity-test", "same text");
        report(Severity::Error, "severity-test", "same text");
        assert_eq!(
            repeat_count_at(Severity::Warn, "severity-test", "same text"),
            1
        );
        assert_eq!(
            repeat_count_at(Severity::Error, "severity-test", "same text"),
            1
        );
        report(Severity::Warn, "severity-test", "same text");
        assert_eq!(
            repeat_count_at(Severity::Warn, "severity-test", "same text"),
            2
        );
        assert_eq!(
            repeat_count_at(Severity::Error, "severity-test", "same text"),
            1,
            "the warning's repeat must not leak into the error"
        );
        reset();

        for index in 0..MAX_TRACKED_MESSAGES {
            report(Severity::Warn, "cap-test", format!("message {index}"));
        }
        // One past the cap: printed, but not tracked.
        report(Severity::Warn, "cap-test", "one past the cap");
        assert_eq!(
            repeat_count("cap-test", "one past the cap"),
            0,
            "a message past the cap must not grow the table"
        );
        // A known message keeps counting normally.
        assert_eq!(repeat_count("cap-test", "message 0"), 1);
        report(Severity::Warn, "cap-test", "message 0");
        assert_eq!(repeat_count("cap-test", "message 0"), 2);
        // `warn_once`'s path must remember a new message even at the cap, or
        // it prints on every call.
        report_once(Severity::Warn, "cap-test", "once past the cap");
        assert_eq!(
            repeat_count_at(Severity::Warn, "cap-test", "once past the cap"),
            1
        );
        report_once(Severity::Warn, "cap-test", "once past the cap");
        assert_eq!(
            repeat_count_at(Severity::Warn, "cap-test", "once past the cap"),
            1,
            "a remembered message must not print again"
        );
        reset();
    }
}
