//! The wire itself over a real socket: a hello, a command, an answer, a
//! close, and the refusal set the framing owes.

use super::*;
use serde_json::json;
use tokio::net::TcpListener;

// ---- the real-socket test the plan demands once (section 10.2) ----

#[tokio::test]
async fn a_hello_a_command_an_answer_and_a_close() {
    let (door, _ring, status) = spawn_door(default_test_settings(free_port())).await;
    assert!(
        door.local_addr.ip().is_loopback(),
        "the bind is the loopback's"
    );
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":1,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    let answer: Value = serde_json::from_str(&answer).expect("the answer is JSON");
    assert_eq!(answer["id"], 1);
    assert_eq!(answer["ok"], true);
    assert_eq!(answer["data"]["players"], status.snapshot().players);
    assert_eq!(answer["data"]["tick"], 18450);
    drop(stream);
}

// ---- the negative set (section 10.3) ----

#[tokio::test]
async fn a_foreign_token_is_refused_and_the_door_survives() {
    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let _ = door; // the door's survival is what the later conn proves
    let port = door.local_addr.port();

    let mut stream = connect(port).await;
    send_line(
        &mut stream,
        r#"{"hello":{"token":"00000000000000000000000000000000","proto":1}}"#,
    )
    .await;
    let refusal = read_line(&mut stream).await.expect("the refusal answers");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "unauthorized", "{refusal}");
    assert!(
        !refusal.to_string().contains(TEST_TOKEN),
        "the refusal must not carry the real token: {refusal}"
    );
    // The wrong token must not come back either — the echo rule.
    assert!(
        !refusal.to_string().contains("0000000000000000"),
        "the refusal must not echo the attempted token: {refusal}"
    );
    // The server closes after the refusal; the socket's read ends.
    assert_eq!(
        read_line(&mut stream).await,
        None,
        "a refused connection is closed by the server"
    );

    // A fresh connection with the right token still works — one wrong
    // hello is not the day's quota spent.
    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":2,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

#[tokio::test]
async fn a_hello_without_the_token_is_refused_with_the_field_named() {
    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = connect(port).await;
    send_line(&mut stream, r#"{"hello":{"proto":1}}"#).await;
    let refusal = read_line(&mut stream).await.expect("the refusal answers");
    assert!(
        refusal.contains("token"),
        "the refusal must name the missing field: {refusal}"
    );
    assert!(refusal.contains("bad_arguments"), "{refusal}");
}

#[tokio::test]
async fn repeated_wrong_tokens_pause_the_door_until_the_cooldown_passes() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_bad_tokens: 3,
        bad_token_cooldown_s: 1,
        ..default_test_settings(free_port())
    })
    .await;
    let _ = door;
    let port = door.local_addr.port();

    for _ in 0..3 {
        let mut stream = connect(port).await;
        send_line(
            &mut stream,
            r#"{"hello":{"token":"00000000000000000000000000000000","proto":1}}"#,
        )
        .await;
        let refusal = read_line(&mut stream).await.expect("each failure answers");
        assert!(refusal.contains("unauthorized"), "{refusal}");
    }
    // Three failures later the door pauses: even the CORRECT token is
    // turned away, and the text says why.
    let mut stream = connect(port).await;
    send_line(&mut stream, &hello_line()).await;
    let refusal = read_line(&mut stream)
        .await
        .expect("the paused door answers");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "unauthorized", "{refusal}");
    assert!(
        refusal["error"]["text"]
            .as_str()
            .expect("text is present")
            .contains("paused"),
        "the pause must be explained: {refusal}"
    );

    // The pause lifts after its cooldown, without a timer task: the next
    // ask sees the clock move. Poll for the acceptance marker instead of
    // sleeping the cooldown blind (bug №1040).
    let mut stream = hello_until_accepted(port, Duration::from_secs(3)).await;
    send_command(&mut stream, json!({"id":4,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

#[tokio::test]
async fn an_overlong_line_is_refused_without_killing_the_door() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_line_bytes: 256,
        ..default_test_settings(free_port())
    })
    .await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = connect(port).await;
    let long = format!(r#"not json "{}""#, "x".repeat(600));
    send_line(&mut stream, &long).await;
    let refusal = read_line(&mut stream).await.expect("the cap answers");
    assert!(refusal.contains("bad_arguments"), "{refusal}");
    assert!(
        refusal.contains("256"),
        "the refusal names the cap: {refusal}"
    );
    assert_eq!(
        read_line(&mut stream).await,
        None,
        "the capped connection is closed"
    );

    // The door itself is alive: a fresh, small hello works.
    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":5,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

#[tokio::test]
async fn a_line_over_the_cap_during_commands_closes_only_that_connection() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_line_bytes: 128,
        ..default_test_settings(free_port())
    })
    .await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    let long = format!(
        r#"{{"id":9,"cmd":"log","args":{{"tail":{} }}}}"#,
        "9".repeat(200)
    );
    send_line(&mut stream, &long).await;
    let refusal = read_line(&mut stream).await.expect("the cap answers");
    assert!(refusal.contains("bad_arguments"), "{refusal}");
    assert_eq!(read_line(&mut stream).await, None, "the connection closes");
}

#[tokio::test]
async fn unknown_commands_and_bad_json_refuse_but_the_connection_survives() {
    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":9,"cmd":"explode"})).await;
    let refusal = read_line(&mut stream).await.expect("the unknown answers");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "unknown_command", "{refusal}");
    assert!(refusal["error"]["text"]
        .as_str()
        .unwrap_or("")
        .contains("status"));
    assert_eq!(refusal["id"], 9, "the id rides refusals too: {refusal}");

    // Malformed JSON: bad_arguments, and the loop keeps reading.
    send_line(&mut stream, "definitely not json").await;
    let refusal = read_line(&mut stream).await.expect("the malformed answers");
    assert!(refusal.contains("bad_arguments"), "{refusal}");

    // A second real command then works on the same connection.
    send_command(&mut stream, json!({"id":10,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

// ---- section 10.3, continued ----

#[tokio::test]
async fn a_mid_line_close_refuses_what_it_has_and_keeps_the_door_alive() {
    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let port = door.local_addr.port();

    // Half a command, no newline, then the client hangs up mid-line.
    let mut stream = connect(port).await;
    send_line(&mut stream, &hello_line()).await;
    let ack = read_line(&mut stream).await.expect("the hello answers");
    assert!(
        ack.contains("\"hello\":\"ok\""),
        "the hello must ack: {ack}"
    );
    stream
        .write_all(b"{\"id\":1,\"cmd\":\"status")
        .await
        .expect("the half-line writes");
    drop(stream); // the "обрыв посреди строки" case

    // The door itself is still alive: a fresh, fully-formed hello works.
    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id":2,"cmd":"status"})).await;
    let answer = read_line(&mut stream).await.expect("the status answers");
    assert!(answer.contains("\"ok\":true"), "{answer}");
}

// ---- the token never resurfaces ----

#[tokio::test]
async fn the_token_never_appears_in_answers_or_in_the_ring() {
    let (door, ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let _ = door;
    let port = door.local_addr.port();

    let mut stream = auth(port).await;
    for (id, cmd) in [(20, "status"), (21, "perf"), (22, "net"), (23, "config")] {
        send_command(&mut stream, json!({"id":id,"cmd":cmd})).await;
        let answer = read_line(&mut stream).await.expect("the command answers");
        assert!(
            !answer.contains(TEST_TOKEN),
            "command {cmd}'s answer carries the token: {answer}"
        );
    }
    // The door's own log lines reach this ring only through the tracing
    // layer, which this fixture does not install globally. Feed one known
    // line through the same handle first: the absence check below must run
    // over a ring that provably holds something.
    ring.record(&tracing::Level::INFO, "door test probe");
    // Every journal line the ring holds: the door's own logs included.
    let held: Vec<String> = ring
        .snapshot_tail(10_000, None)
        .iter()
        .map(|event| event.text.clone())
        .collect();
    assert!(
        held.iter().any(|text| text == "door test probe"),
        "the ring never received the probe, so the token check would be vacuous"
    );
    for text in held {
        assert!(
            !text.contains(TEST_TOKEN),
            "the ring carries the token: {text}"
        );
    }
}

// ---- pipelining: one TCP chunk may carry several lines ----

/// The defect at its source: the sender wrote three lines in one call, so
/// one read returns all of them. The old reader kept only the first line's
/// bytes and dropped the rest of the chunk.
#[tokio::test]
async fn read_line_capped_serves_every_line_of_one_chunk() {
    let listener = TcpListener::bind((LISTEN_ADDR, 0)).await.expect("bind");
    let addr = listener.local_addr().expect("the port is known");
    let client = TcpStream::connect(addr).await.expect("connect");
    let (mut reader, _server_writer) = listener.accept().await.expect("accept").0.into_split();
    let (_client_reader, mut client_writer) = client.into_split();
    client_writer
        .write_all(b"first\nsecond\nthird\n")
        .await
        .expect("one chunk with three lines");
    client_writer.shutdown().await.expect("half close");

    let mut pending = Vec::new();
    for expected in ["first", "second", "third"] {
        assert_eq!(
            read_line_capped(&mut reader, 64, &mut pending)
                .await
                .expect("a line is read"),
            Some(expected.to_string()),
            "the line after the first newline was lost"
        );
    }
    assert_eq!(
        read_line_capped(&mut reader, 64, &mut pending)
            .await
            .expect("EOF is a clean end"),
        None
    );
}

/// The same defect over the real door: a client that writes its hello and
/// two commands in one `write` must get the ack and both answers.
#[tokio::test]
async fn pipelined_lines_in_one_tcp_chunk_are_all_served() {
    use tokio::io::AsyncBufReadExt;

    // The plain `read_line` helper above has the same one-chunk
    // limitation the door used to have, so this test reads through a
    // BufReader that keeps the bytes after each newline.
    async fn line(reader: &mut tokio::io::BufReader<TcpStream>) -> String {
        let mut line = String::new();
        tokio::time::timeout(Duration::from_secs(3), reader.read_line(&mut line))
            .await
            .expect("the door must answer within the deadline")
            .expect("the connection is still open");
        line.trim_end().to_string()
    }

    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let port = door.local_addr.port();
    let mut stream = connect(port).await;
    let payload = format!(
        "{}\n{}\n{}\n",
        hello_line(),
        json!({"id": 1, "cmd": "status"}),
        json!({"id": 2, "cmd": "status"})
    );
    stream
        .write_all(payload.as_bytes())
        .await
        .expect("the batch writes");

    let mut reader = tokio::io::BufReader::new(stream);
    let ack = line(&mut reader).await;
    assert!(
        ack.contains("\"hello\":\"ok\""),
        "the hello must ack: {ack}"
    );
    for id in [1, 2] {
        let answer = line(&mut reader).await;
        let answer: Value = serde_json::from_str(&answer).expect("the answer is JSON");
        assert_eq!(answer["id"], id, "a pipelined command was lost: {answer}");
        assert_eq!(answer["ok"], true, "{answer}");
    }
}

// ---- the hello's own refusals ----

#[tokio::test]
async fn a_hello_for_another_control_proto_is_refused_naming_both_versions() {
    let (door, _ring, _status) = spawn_door(default_test_settings(free_port())).await;
    let port = door.local_addr.port();
    let mut stream = connect(port).await;
    send_line(
        &mut stream,
        &format!(r#"{{"hello":{{"token":"{TEST_TOKEN}","proto":2}}}}"#),
    )
    .await;

    let refusal = next_line(&mut stream).await;
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "unauthorized", "{refusal}");
    let text = refusal["error"]["text"].as_str().expect("text is present");
    assert!(
        text.contains('2') && text.contains('1'),
        "the refusal must name the version spoken and the one served: {refusal}"
    );
    assert_eq!(
        read_line(&mut stream).await,
        None,
        "a version mismatch closes the connection"
    );
}

/// The hello deadline covers the whole first line, not just the first
/// byte: a peer dribbling half a hello holds the permit exactly as long
/// as one saying nothing.
#[tokio::test]
async fn a_partial_hello_times_out_like_silence_and_frees_the_permit() {
    let (door, _ring, _status) = spawn_door(ControlSettings {
        max_connections: 1,
        hello_timeout_ms: 100,
        ..default_test_settings(free_port())
    })
    .await;
    let port = door.local_addr.port();

    let mut idle = connect(port).await;
    idle.write_all(br#"{"hello":{"token":""#)
        .await
        .expect("the half hello writes");
    let refusal = tokio::time::timeout(Duration::from_secs(3), read_line(&mut idle))
        .await
        .expect("the hello deadline must fire")
        .expect("the refusal arrives");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "timeout", "{refusal}");
    assert_eq!(
        read_line(&mut idle).await,
        None,
        "a hello past its deadline is not served; the connection closes"
    );

    let mut stream = auth(port).await;
    send_command(&mut stream, json!({"id": 61, "cmd": "status"})).await;
    let answer = next_line(&mut stream).await;
    assert!(answer.contains("\"ok\":true"), "{answer}");
}
