//! The caps the plan fixes: connections, bytes, commands per second, wrong
//! tokens, watchers, and the clocks behind them.

use super::*;
use serde_json::json;
use std::time::Instant;

#[tokio::test]
async fn the_connection_allowance_is_held_and_released() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_connections: 2,
        ..default_test_settings(free_port())
    })
    .await;
    let _ = door;
    let port = door.local_addr.port();

    let first = auth(port).await;
    let second = auth(port).await;
    let mut third = connect(port).await;
    send_line(&mut third, &hello_line()).await;
    let busy = read_line(&mut third).await.expect("the busy line answers");
    let busy: Value = serde_json::from_str(&busy).expect("the busy line is JSON");
    assert_eq!(busy["error"]["code"], "rate_limited", "{busy}");
    assert_eq!(
        read_line(&mut third).await,
        None,
        "the excess connection is closed"
    );

    // Free one and the door serves again: the allowance is a count of
    // live connections, not of the day's attempts.
    drop(first);
    // The real retry loop: give the server's read loop a beat to notice
    // the closed socket, then authenticate a new connection. A missed
    // release would show up as this poll never succeeding.
    let mut stream = None;
    for attempt in 0..40 {
        let mut candidate = connect(port).await;
        send_line(&mut candidate, &hello_line()).await;
        if let Some(ack) = read_line(&mut candidate).await {
            if ack.contains("\"hello\":\"ok\"") {
                stream = Some(candidate);
                break;
            }
        }
        drop(candidate);
        if attempt == 39 {
            panic!("the freed permit never served a new connection");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut stream = stream.expect("a freed permit serves a new connection");
    send_command(&mut stream, json!({"id":7,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
    drop(second);
}

#[tokio::test]
async fn the_command_rate_is_capped_per_connection() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        commands_per_second: 2,
        ..default_test_settings(free_port())
    })
    .await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    // Two commands, one right after the other: the bucket holds exactly
    // the allowance the plan grants, and it starts full.
    for id in 1..=2 {
        send_command(&mut stream, json!({"id":id,"cmd":"status"})).await;
        let answer = read_line(&mut stream).await.expect("the command answers");
        assert!(answer.contains("\"ok\":true"), "cmd {id}: {answer}");
    }
    // The third immediately: refused, and the connection lives.
    send_command(&mut stream, json!({"id":3,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the third answers");
    let answer: Value = serde_json::from_str(&answer).expect("the answer is JSON");
    assert_eq!(answer["error"]["code"], "rate_limited", "{answer}");

    // A pause refills the bucket: poll the same connection until the
    // marker command is accepted, within a deadline (bug №1040). A fixed
    // sleep would pass even if the refill never happened, as long as one
    // leftover token remained.
    let start = tokio::time::Instant::now();
    let mut id = 4;
    loop {
        send_command(&mut stream, json!({"id":id,"cmd":"status"})).await;
        let answer = read_line(&mut stream).await.expect("the command answers");
        if answer.contains("\"ok\":true") {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(3),
            "the bucket never refilled within the deadline: {answer}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
        id += 1;
    }
}

// ---- CTRL-02 / CTRL-03 / SEC-04: the remaining door caps ----

#[tokio::test]
async fn a_connection_without_a_hello_times_out_and_releases_its_permit() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_connections: 1,
        hello_timeout_ms: 100,
        ..default_test_settings(free_port())
    })
    .await;
    let port = door.local_addr.port();

    let mut idle = connect(port).await;
    let refusal = tokio::time::timeout(Duration::from_secs(3), read_line(&mut idle))
        .await
        .expect("the hello deadline must fire")
        .expect("the refusal arrives");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "timeout", "{refusal}");

    // The permit belongs to the next peer, not to a socket parked forever.
    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":30,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

/// After authentication the permit is still on the clock: a peer that
/// goes silent would otherwise own one of the few connection slots for
/// the lifetime of the process.
#[tokio::test]
async fn an_idle_authenticated_connection_times_out_and_releases_its_permit() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_connections: 1,
        idle_timeout_ms: 100,
        ..default_test_settings(free_port())
    })
    .await;
    let port = door.local_addr.port();

    let mut idle = auth(port).await;
    let refusal = tokio::time::timeout(Duration::from_secs(3), read_line(&mut idle))
        .await
        .expect("the idle deadline must fire")
        .expect("the refusal arrives");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "timeout", "{refusal}");
    assert_eq!(
        read_line(&mut idle).await,
        None,
        "an idle connection past its deadline is closed"
    );

    // The permit belongs to the next peer, not to a socket parked forever.
    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":31,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

#[tokio::test]
async fn watch_feeds_are_capped_per_connection() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_watchers_per_conn: 1,
        ..default_test_settings(free_port())
    })
    .await;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":31,"cmd":"watch"})).await;
    let ack = read_line(&mut stream).await.expect("the first watch acks");
    assert!(ack.contains("\"ok\":true"), "{ack}");

    send_command(&mut stream, json!({"id":32,"cmd":"watch"})).await;
    let refusal = read_line(&mut stream)
        .await
        .expect("the second watch answers");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "rate_limited", "{refusal}");
    assert!(
        refusal["error"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("watcher"),
        "the cap must be explained: {refusal}"
    );
}

/// The watch cap counts live feeds. A feed that ended on its own must not
/// keep its slot until the connection dies.
#[tokio::test]
async fn a_finished_watcher_stops_counting_against_the_cap() {
    let mut watchers = Vec::new();
    let done = tokio::spawn(async {});
    let done_handle = done.abort_handle();
    done.await.expect("the trivial task finishes");
    watchers.push(done_handle);
    let running = tokio::spawn(std::future::pending::<()>());
    watchers.push(running.abort_handle());

    prune_finished_watchers(&mut watchers);

    assert_eq!(
        watchers.len(),
        1,
        "the finished feed still counted against the cap"
    );
    assert!(
        !watchers[0].is_finished(),
        "the pruning kept the finished feed and dropped the live one"
    );
    watchers[0].abort();
}

// ---- the gates, without sockets ----

#[test]
fn the_auth_gate_pauses_after_the_cap_and_reopens_after_the_cooldown() {
    let gate = AuthGate::new(3, 1);
    // Bug №1040: the clock is handed in, so the cooldown is asserted
    // exactly at its boundary without sleeping for it.
    let t0 = Instant::now();
    gate.admitted_at(false, t0);
    gate.admitted_at(false, t0);
    assert!(!gate.is_locked_at(t0), "two failures do not pause");
    gate.admitted_at(false, t0);
    assert!(gate.is_locked_at(t0), "the cap's third failure pauses");
    assert!(
        gate.is_locked_at(t0 + Duration::from_millis(999)),
        "the pause lasts the whole cooldown"
    );
    assert!(
        !gate.is_locked_at(t0 + Duration::from_millis(1000)),
        "the cooldown unpauses without a timer"
    );
    // A success cleans the counter outright.
    gate.admitted_at(false, t0);
    gate.admitted_at(false, t0);
    gate.admitted_at(true, t0);
    gate.admitted_at(false, t0);
    assert!(
        !gate.is_locked_at(t0),
        "one failure after a success is a fresh streak"
    );
}

#[test]
fn an_unrepresentable_cooldown_locks_instead_of_panicking() {
    // `Instant + Duration` panics when the sum leaves the clock's range.
    // A direct caller can still hand the gate a huge cooldown even though the
    // config validator refuses one; the gate must fail closed, not crash.
    let gate = AuthGate::new(1, u64::MAX);
    let t0 = Instant::now();
    gate.admitted_at(false, t0);
    assert!(
        gate.is_locked_at(t0),
        "a pause whose end cannot be represented must keep the gate locked"
    );
    // A success is the one thing that clears it.
    gate.admitted_at(true, t0);
    assert!(!gate.is_locked_at(t0));
}

#[test]
fn the_bucket_grants_a_burst_of_the_allowance_then_refills() {
    let mut bucket = TokenBucket::new(2);
    let t0 = bucket.last_refill;
    assert!(bucket.try_take_at(t0), "a full bucket spends the first");
    assert!(bucket.try_take_at(t0), "and the second");
    assert!(
        !bucket.try_take_at(t0),
        "a third immediate command is past the rate"
    );
    assert!(
        bucket.try_take_at(t0 + Duration::from_millis(700)),
        "700 ms at 2/s refills the fourth"
    );
    assert!(
        !bucket.try_take_at(t0 + Duration::from_millis(700)),
        "and the fifth hits the same wall"
    );
}

#[test]
fn spawn_settings_come_from_the_config_untouched() {
    // The one piece of glue between the config file and the door: a
    // default ControlConfig becomes the same numbers at the door. A knob
    // translating itself silently is how a port change becomes a mystery.
    let config = ControlConfig::default();
    let settings = ControlSettings::from(&config);
    assert_eq!(settings.port, config.port);
    assert_eq!(settings.max_connections, config.max_connections);
    assert_eq!(settings.max_line_bytes, config.max_line_bytes);
    assert_eq!(settings.commands_per_second, config.commands_per_second);
    assert_eq!(settings.max_bad_tokens, config.max_bad_tokens);
    assert_eq!(settings.bad_token_cooldown_s, config.bad_token_cooldown_s);
    assert_eq!(settings.hello_timeout_ms, config.hello_timeout_s * 1000);
    assert_eq!(settings.max_watchers_per_conn, config.max_watchers);
}
