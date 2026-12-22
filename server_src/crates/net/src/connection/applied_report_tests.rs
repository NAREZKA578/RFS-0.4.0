use super::*;

fn test_connection() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

#[test]
fn the_lag_gauge_says_nothing_until_the_first_report() {
    // Bug №742: before any LayerSync report there is no measurement — a
    // fabricated lag of the whole server tick count would read as if the
    // client were infinitely behind from the moment it connected.
    let conn = test_connection();
    assert!(conn.applied_lag(41).is_none(), "no report yet, no gauge");
    // After the first report the gauge is live, measured against the
    // caller's current tick.
    conn.report_applied([10, 9, 8, 7]);
    assert_eq!(conn.applied_lag(41), Some([31, 32, 33, 34]));
    // A later tick reads a fresher lag — the gauge samples now, it is
    // not a stamp frozen at report time.
    assert_eq!(conn.applied_lag(45), Some([35, 36, 37, 38]));
}

#[test]
fn an_all_zero_report_is_a_measurement_not_silence() {
    // Bug №742: applied tick 0 is real (a full state whose tick was 0);
    // a zero must not read as "never reported". NC for this ход removed
    // the flag and returned the array outright — this and the None test
    // above went red together.
    let conn = test_connection();
    conn.report_applied([0, 0, 0, 0]);
    assert_eq!(conn.applied_lag(40), Some([40; LAYER_COUNT]));
}

#[test]
fn an_ahead_of_clock_report_reads_zero_lag_not_underflow() {
    // Bug №742: impossible through the dataflow, but a wrap-adjacent or
    // otherwise ahead report must saturate, not flip into u64 arithmetic
    // garbage.
    let conn = test_connection();
    conn.report_applied([100, 100, 100, 100]);
    assert_eq!(conn.applied_lag(90), Some([0; LAYER_COUNT]));
}
