use super::*;

#[test]
fn the_redundant_resend_is_floored() {
    let now = Instant::now();
    assert!(
        NetClient::input_resend_due(None, now),
        "the first pass must go"
    );
    assert!(!NetClient::input_resend_due(Some(now), now));
    assert!(!NetClient::input_resend_due(
        Some(now),
        now + INPUT_RESEND_FLOOR - Duration::from_millis(1)
    ));
    assert!(NetClient::input_resend_due(
        Some(now),
        now + INPUT_RESEND_FLOOR
    ));
}

#[test]
fn a_synthetic_input_never_claims_a_future_tick() {
    let applied = [100, 100, 100, 100];
    assert_eq!(
        NetClient::synthetic_input_tick(Tick(101), applied),
        Tick(101),
        "an in-range local tick is untouched"
    );
    assert_eq!(
        NetClient::synthetic_input_tick(Tick(500), applied),
        Tick(100 + crate::limits::MAX_INPUT_FUTURE_TICKS),
        "a drifted local clock must not outrun the server's"
    );
}

/// Bug №1030: the client clamp and the server gate are two halves of one
/// rule and must agree on the same slack. Whatever the clocks do, a tick
/// the client is allowed to stamp must pass `tick_within_future` on the
/// server; if either half's bound drifts, this pin breaks.
#[test]
fn the_clamped_input_tick_always_passes_the_servers_future_gate() {
    for server in [0u64, 7, 100, 1_000_000] {
        for applied_max in [0u64, server.saturating_sub(5), server] {
            let applied = [applied_max; LAYER_COUNT];
            for current in [0u64, server, server + 50] {
                let tick = NetClient::synthetic_input_tick(Tick(current), applied);
                assert!(
                    crate::limits::tick_within_future(
                        tick.0 as u32,
                        server,
                        crate::limits::MAX_INPUT_FUTURE_TICKS,
                    ),
                    "client stamped {tick:?} against server {server} (applied {applied_max})"
                );
            }
        }
    }
}
