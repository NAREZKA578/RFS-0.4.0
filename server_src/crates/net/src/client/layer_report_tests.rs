use super::*;

/// Bug №30 (B): an applied change after the floor fires the report.
#[test]
fn a_new_applied_tick_reports_once_the_floor_has_elapsed() {
    let last_reported = [3u32, 7, 5, 9];
    let applied = [4u64, 7, 5, 9];
    assert!(NetClient::layer_report_due(
        &last_reported,
        &applied,
        LAYER_REPORT_INTERVAL
    ));
}

#[test]
fn an_unchanged_state_never_reports() {
    let last_reported = [3u32, 7, 5, 9];
    let applied = [3u64, 7, 5, 9];
    assert!(!NetClient::layer_report_due(
        &last_reported,
        &applied,
        Duration::from_secs(60)
    ));
}

#[test]
fn a_change_within_the_floor_waits() {
    let last_reported = [3u32, 7, 5, 9];
    let applied = [8u64, 7, 5, 9];
    assert!(!NetClient::layer_report_due(
        &last_reported,
        &applied,
        LAYER_REPORT_INTERVAL - Duration::from_millis(1)
    ));
}

#[test]
fn a_regression_is_not_reported() {
    // applied never rewinds per the apply-path guards; the throttle must
    // not treat a stale lower value as news — the server's merge is
    // `max` anyway, and a rewind story belongs to the session machinery.
    let last_reported = [9u32, 7, 5, 9];
    let applied = [3u64, 7, 5, 9];
    assert!(!NetClient::layer_report_due(
        &last_reported,
        &applied,
        LAYER_REPORT_INTERVAL
    ));
}

#[test]
fn the_report_floor_is_fifty_milliseconds() {
    // Bug №742: the floor was measured down from 100 ms to 50 — a 60 ms
    // gap now rides inside its gate as long as a layer progressed. NC
    // for this ход: with the old 100 ms constant re-injected, the first
    // assert goes red.
    let last_reported = [5u32, 4, 3, 2];
    let progressed = [6u64, 4, 3, 2];
    assert!(NetClient::layer_report_due(
        &last_reported,
        &progressed,
        Duration::from_millis(60)
    ));
    assert!(
        !NetClient::layer_report_due(&last_reported, &[5u64, 4, 3, 2], Duration::from_millis(60)),
        "progress, not the clock, still owns firing"
    );
    assert!(
        !NetClient::layer_report_due(&last_reported, &progressed, Duration::from_millis(30)),
        "below the floor nothing goes out, progress or not"
    );
}
