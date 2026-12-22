//! The watch subscription: what it forwards, what it records, and the order
//! of its ack before the feed.

use super::*;
use serde_json::json;

#[tokio::test]
async fn a_watch_subscription_streams_the_ring_forward() {
    let (door, ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":11,"cmd":"watch"})).await;
    let ack = read_line(&mut stream).await.expect("the watch acks");
    assert!(ack.contains("\"ok\":true"), "{ack}");
    assert!(ack.contains("topics"), "{ack}");

    // An event recorded into the SAME ring the door serves reaches the
    // subscription — the tracing layer's own path in production, called
    // from the test through its handle.
    ring.record(&tracing::Level::INFO, "a line for the watcher");
    let event = read_line(&mut stream).await.expect("the event arrives");
    let event: Value = serde_json::from_str(&event).expect("the event is JSON");
    assert_eq!(event["event"], "log", "{event}");
    assert_eq!(event["level"], "INFO");
    assert_eq!(event["text"], "a line for the watcher");
    // And the refusal set's shape survived: the door still serves.
    send_command(&mut stream, json!({"id":12,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
    let _ = door;
}

#[tokio::test]
async fn the_hello_and_a_watch_are_written_to_the_action_journal() {
    // CTRL-06: authentication and subscription are door actions too. The
    // journal must name both, and it must never contain the token value.
    let (_status, _ring, env, _control_rx) = env();
    let journal = env.actions.clone();
    let door = spawn(default_test_settings(free_port()), env, EventHub::new())
        .await
        .expect("the door binds");
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":21,"cmd":"watch"})).await;
    let ack = read_line(&mut stream).await.expect("the watch acks");
    assert!(ack.contains("\"ok\":true"), "{ack}");

    let tail = journal.snapshot_tail(8);
    let commands: Vec<&str> = tail.iter().map(|entry| entry.command.as_str()).collect();
    assert!(
        commands.contains(&"hello"),
        "the authenticated hello must be audited: {commands:?}"
    );
    assert!(
        commands.iter().any(|command| command.starts_with("watch")),
        "the watch subscription must be audited: {commands:?}"
    );
    assert!(
        !tail.iter().any(|entry| {
            entry.command.contains(TEST_TOKEN) || entry.outcome.contains(TEST_TOKEN)
        }),
        "the journal must never contain the token"
    );
    let _ = door;
}

#[tokio::test]
async fn an_unknown_watch_topic_refuses_with_the_list_named() {
    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    send_command(
        &mut stream,
        json!({"id":13,"cmd":"watch","args":{"topics":["battle"]}}),
    )
    .await;
    let refusal = read_line(&mut stream).await.expect("the topic refuses");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "bad_arguments", "{refusal}");
    assert!(
        refusal["error"]["text"]
            .as_str()
            .unwrap_or("")
            .contains("log"),
        "the refusal names the known topics: {refusal}"
    );
}

// ---- watch: the ack is ordered before the feed ----

/// The ack is queued before the feed task exists. The old order spawned
/// first and let the caller send the ack after, so an event recorded in
/// between could reach the client before the ack of its own subscription.
#[tokio::test]
async fn the_watch_ack_is_queued_before_its_feed_starts() {
    let (_status, ring, env, _control_rx) = env();
    let (line_tx, mut line_rx) = mpsc::channel(8);
    let hub = EventHub::new();
    let mut watchers = Vec::new();

    let answer = answer_command(
        proto::Command {
            id: 5,
            cmd: "watch".into(),
            args: None,
        },
        &env,
        &hub,
        &mut watchers,
        &line_tx,
        8,
        Duration::from_secs(1),
    )
    .await;

    assert!(
        answer.is_none(),
        "the watch arm sends its own ack; the caller must not send a second line"
    );
    let ack = line_rx
        .try_recv()
        .expect("the ack must already be queued when the call returns");
    assert!(ack.contains("\"ok\":true"), "{ack}");

    // The feed is live only after the ack: an event recorded now is
    // forwarded behind it, never before.
    ring.record(&tracing::Level::INFO, "event after the ack");
    let event = tokio::time::timeout(Duration::from_secs(2), line_rx.recv())
        .await
        .expect("the feed forwards")
        .expect("the feed is alive");
    assert!(event.contains("event after the ack"), "{event}");

    for watcher in watchers {
        watcher.abort();
    }
}
