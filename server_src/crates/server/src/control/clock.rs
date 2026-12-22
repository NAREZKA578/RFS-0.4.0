//! The UTC wall-clock formatter shared by the control door's on-disk records.
//!
//! Both the action journal (`journal.rs`) and the ban list (`banlist.rs`) stamp
//! their entries with the same `…T…Z` shape, and both used to carry their own
//! verbatim copy of the civil-date conversion. Two copies of a calendar rule
//! are two chances to disagree about what a timestamp means, so the one
//! implementation lives here.
//!
//! The days-to-civil conversion is Howard Hinnant's `civil_from_days`; it is
//! written out instead of pulling a date dependency for the control port
//! (plan А.1 item 5: none needed).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The current UTC wall time, formatted for a journal or ban-list entry.
pub fn format_now() -> String {
    let wall = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format_utc(wall)
}

/// Format a duration since the Unix epoch as `2026-11-04T12:34:56.123Z`.
pub fn format_utc(wall: Duration) -> String {
    let secs = wall.as_secs();
    let millis = wall.subsec_millis();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, mo, d) = civil_from_days(days);
    let (h, mi, s) = (rem / 3_600, (rem % 3_600) / 60, rem % 60);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}.{millis:03}Z")
}

/// Count of whole days since 1970-01-01 → a (year, month, day) UTC triple.
/// `div_euclid` keeps `era` exact for negative (pre-epoch) day counts, so a
/// clock jumped behind 1970 formats something sane instead of wrapping.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m as u32, d)
}

#[cfg(test)]
mod clock_tests {
    use super::*;

    /// Format pins against dates chosen for their exposure: the epoch, a
    /// leap day (2000-02-29), a date past the 2100 non-leap century rule
    /// (2033 is still short of it — 2100 is where naive leap logic rots),
    /// and a known-good popular reference (1_700_000_000).
    #[test]
    fn the_utc_formatter_pins_known_dates() {
        let f = |s: u64| format_utc(Duration::from_secs(s));
        assert_eq!(f(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(f(951_782_400), "2000-02-29T00:00:00.000Z", "leap day");
        assert_eq!(f(1_700_000_000), "2023-11-14T22:13:20.000Z");
        // 2100 is not a leap year (century rule); 2100-01-01 = 47_482 days,
        // Jan(31)+Feb(28) puts Mar 1 on day 47_541 = 4_107_542_400. The naive
        // 400-year leap wrap would name 2100-02-29 here.
        assert_eq!(f(4_107_542_400), "2100-03-01T00:00:00.000Z");
    }

    /// A clock behind epoch (`unwrap_or_default` path) formats as 1970, not
    /// as a panic: a journal must never be the thing that takes the server
    /// down.
    #[test]
    fn the_formatter_survives_a_pre_epoch_clock() {
        let y = civil_from_days(-1_000).0;
        assert!(y < 1970, "a pre-epoch day belongs before 1970");
    }
}
