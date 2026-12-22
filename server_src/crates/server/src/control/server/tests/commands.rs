//! The mutating commands: the state gate, the token rotation, the ban
//! transaction, and the orders the door queues for the loop.

use super::*;
use crate::control::commands::Request;
use serde_json::json;

#[tokio::test]
async fn a_command_during_stopping_refuses_with_shutting_down() {
    let (door, _ring, status) = spawn_door(default_test_settings(free_port())).await;
    let port = door.local_addr.port();

    // Mark the snapshot as stopping: the mutating path gates on it.
    status.set_state("stopping");

    let mut stream = auth(port).await;
    send_command(
        &mut stream,
        json!({"id":3,"cmd":"say","args":{"text":"nope"}}),
    )
    .await;
    let refusal = read_line(&mut stream).await.expect("the refusal answers");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "shutting_down", "{refusal}");

    let _ = door;
}

#[tokio::test]
async fn rotating_the_token_rejects_the_old_one_on_new_connections() {
    let (door, token, token_path) =
        spawn_door_with_token(default_test_settings(free_port()), fixture_token_path()).await;
    let port = door.local_addr.port();
    let _ = &token_path;

    // An authenticated client can ask for rotation even though the
    // fixture's status is `starting` — this is a door operation.
    let mut authed = auth(port).await;
    send_command(&mut authed, json!({"id":33,"cmd":"rotate_token"})).await;
    let answer = read_line(&mut authed).await.expect("rotation answers");
    let answer: Value = serde_json::from_str(&answer).expect("the answer is JSON");
    assert_eq!(answer["ok"], true, "{answer}");
    let new_token = token.read().clone();
    assert_ne!(new_token, TEST_TOKEN, "rotation must change the secret");
    assert!(
        !answer.to_string().contains(&new_token),
        "the answer must not carry the new token: {answer}"
    );
    assert_eq!(
        crate::control::token::ensure_token_file(&token_path)
            .expect("the rotated file is readable"),
        new_token,
        "the file and the live token must agree"
    );

    // The old secret is now just a wrong token on a fresh hello.
    let mut old = connect(port).await;
    send_line(&mut old, &hello_line()).await;
    let refusal = read_line(&mut old).await.expect("the old hello answers");
    let refusal: Value = serde_json::from_str(&refusal).expect("the refusal is JSON");
    assert_eq!(refusal["error"]["code"], "unauthorized", "{refusal}");
    assert!(
        !refusal.to_string().contains(TEST_TOKEN),
        "the refusal must not echo the old token: {refusal}"
    );

    // The new secret opens a fresh connection.
    let mut fresh = connect(port).await;
    send_line(&mut fresh, &hello_line_with(&new_token)).await;
    let ack = read_line(&mut fresh).await.expect("the new hello answers");
    assert!(ack.contains("\"hello\":\"ok\""), "{ack}");
}

// ---- Bug №994: a refused ban/unban leaves no half-applied state ----

#[tokio::test]
async fn a_ban_whose_order_cannot_be_queued_leaves_memory_and_disk_unchanged() {
    let path = temp_ban_path("queue_fail");
    let (env, control_rx) = running_env(path.clone());
    drop(control_rx); // no loop is serving the queue

    let answer = mutating_answer(
        41,
        Request::Ban {
            target: "steam:994".into(),
            reason: "test".into(),
        },
        &env,
    )
    .await;

    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "internal", "{answer}");
    assert!(
        !env.ban_list.read().is_banned("steam:994"),
        "a refused ban must not linger in memory"
    );
    let on_disk = std::fs::read_to_string(&path).expect("the restored list is readable");
    assert!(
        !on_disk.contains("steam:994"),
        "a refused ban must not linger on disk: {on_disk}"
    );
}

#[tokio::test]
async fn a_ban_that_cannot_be_persisted_is_not_published_in_memory() {
    let (env, _control_rx) = running_env(unwritable_ban_path());

    let answer = mutating_answer(
        42,
        Request::Ban {
            target: "steam:994".into(),
            reason: "test".into(),
        },
        &env,
    )
    .await;

    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "internal", "{answer}");
    assert!(
        !env.ban_list.read().is_banned("steam:994"),
        "a ban the file refused must not be live in memory"
    );
}

#[tokio::test]
async fn an_unban_whose_order_cannot_be_queued_restores_memory_and_disk() {
    let path = temp_ban_path("unban_queue_fail");
    let (env, control_rx) = running_env(path.clone());
    {
        let mut list = env.ban_list.write();
        list.ban("steam:994".into(), "test".into(), "fixture".into());
        list.save(&path).expect("the seed ban list writes");
    }
    drop(control_rx);

    let answer = mutating_answer(
        43,
        Request::Unban {
            target: "steam:994".into(),
        },
        &env,
    )
    .await;

    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "internal", "{answer}");
    assert!(
        env.ban_list.read().is_banned("steam:994"),
        "a refused unban must keep the ban in memory"
    );
    let on_disk = std::fs::read_to_string(&path).expect("the restored list is readable");
    assert!(
        on_disk.contains("steam:994"),
        "a refused unban must keep the ban on disk: {on_disk}"
    );
}

#[tokio::test]
async fn an_unban_that_cannot_be_persisted_keeps_the_ban_live() {
    let path = temp_ban_path("unban_save_fail");
    let (mut env, _control_rx) = running_env(path.clone());
    {
        let mut list = env.ban_list.write();
        list.ban("steam:994".into(), "test".into(), "fixture".into());
        list.save(&path).expect("the seed ban list writes");
    }
    // Point the save at a path that cannot be written, after seeding.
    env.ban_path = unwritable_ban_path();

    let answer = mutating_answer(
        44,
        Request::Unban {
            target: "steam:994".into(),
        },
        &env,
    )
    .await;

    assert_eq!(answer["ok"], false, "{answer}");
    assert_eq!(answer["error"]["code"], "internal", "{answer}");
    assert!(
        env.ban_list.read().is_banned("steam:994"),
        "an unban the file refused must not be live in memory"
    );
}

#[tokio::test]
async fn a_queued_ban_is_persisted_published_and_ordered() {
    let path = temp_ban_path("queued");
    let (env, mut control_rx) = running_env(path.clone());

    let answer = mutating_answer(
        45,
        Request::Ban {
            target: "steam:994".into(),
            reason: "test".into(),
        },
        &env,
    )
    .await;

    assert_eq!(answer["ok"], true, "{answer}");
    assert!(
        env.ban_list.read().is_banned("steam:994"),
        "a queued ban must be live in memory"
    );
    let on_disk = std::fs::read_to_string(&path).expect("the ban list is readable");
    assert!(
        on_disk.contains("steam:994"),
        "a queued ban must be on disk: {on_disk}"
    );
    assert!(
        matches!(
            control_rx.try_recv(),
            Ok(ControlOrder::Ban { target, .. }) if target == "steam:994"
        ),
        "the ban order must reach the loop"
    );
}

/// The loop acts on a Ban order the moment it takes it from the queue, and
/// it decides which live session to drop by reading the published list.
/// Queuing before publishing left a window where the order was visible
/// while the ban was not. This parks the ban's send on a full queue and
/// reads the list at the exact moment a slot frees.
#[tokio::test]
async fn a_queued_ban_is_published_before_the_loop_can_act_on_it() {
    let path = temp_ban_path("publish_before_queue");
    let (env, mut control_rx) = running_env(path.clone());

    // Fill the queue so the ban's send parks until the loop takes one.
    let filler = env.queue.clone();
    for i in 0..QUEUE_CAP {
        filler
            .try_send(ControlOrder::Say {
                text: format!("filler {i}"),
            })
            .expect("the queue takes its own capacity");
    }
    let task_env = env.clone();
    let handle = tokio::spawn(async move {
        mutating_answer(
            47,
            Request::Ban {
                target: "steam:4242".into(),
                reason: "race".into(),
            },
            &task_env,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!handle.is_finished(), "the ban's send must be parked");

    // The loop takes one order: the ban's send becomes ready. This task
    // does not yield before the read, so it sees exactly what the loop
    // could act on if it ran next.
    let _ = control_rx.recv().await.expect("the queue is served");
    assert!(
        env.ban_list.read().is_banned("steam:4242"),
        "the order is visible to the loop before its ban is published"
    );

    let answer = handle.await.expect("the ban task finishes");
    assert_eq!(answer["ok"], true, "{answer}");
}

#[tokio::test]
async fn ban_transactions_are_serialized() {
    let path = temp_ban_path("serialized");
    let (env, mut control_rx) = running_env(path.clone());
    // Hold the transaction lock: the next ban must wait, not interleave
    // its read-modify-write with this one.
    let guard = env.ban_transaction.clone().lock_owned().await;

    let task_env = env.clone();
    let handle = tokio::spawn(async move {
        mutating_answer(
            46,
            Request::Ban {
                target: "steam:1020".into(),
                reason: "test".into(),
            },
            &task_env,
        )
        .await
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !handle.is_finished(),
        "a ban must wait for the previous transaction instead of interleaving"
    );

    drop(guard);
    let answer = handle.await.expect("the ban task finishes");
    assert_eq!(answer["ok"], true, "{answer}");
    assert!(
        matches!(control_rx.try_recv(), Ok(ControlOrder::Ban { .. })),
        "the queued order must survive the wait"
    );
    assert!(env.ban_list.read().is_banned("steam:1020"));
}

// ---- the match orders the door queues ----

#[tokio::test]
async fn start_restart_and_end_orders_reach_the_loop_in_order() {
    let path = temp_ban_path("match_orders");
    let (env, mut control_rx) = running_env(path);

    for (id, request) in [
        (51, Request::StartMatch),
        (52, Request::RestartMatch),
        (53, Request::EndMatch),
    ] {
        let answer = mutating_answer(id, request, &env).await;
        assert_eq!(answer["id"], id, "{answer}");
        assert_eq!(answer["ok"], true, "{answer}");
    }

    assert!(
        matches!(control_rx.try_recv(), Ok(ControlOrder::StartMatch)),
        "start_match must reach the loop"
    );
    assert!(
        matches!(control_rx.try_recv(), Ok(ControlOrder::RestartMatch)),
        "restart_match must reach the loop after start_match"
    );
    assert!(
        matches!(control_rx.try_recv(), Ok(ControlOrder::EndMatch)),
        "end_match must reach the loop after restart_match"
    );

    let commands: Vec<String> = env
        .actions
        .snapshot_tail(3)
        .into_iter()
        .map(|entry| entry.command)
        .collect();
    for expected in ["start_match", "restart_match", "end_match"] {
        assert!(
            commands.iter().any(|command| command == expected),
            "{expected} missing from the journal: {commands:?}"
        );
    }
}
