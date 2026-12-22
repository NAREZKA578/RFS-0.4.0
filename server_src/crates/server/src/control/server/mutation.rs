use super::env::ControlEnv;
use super::order::ControlOrder;
use super::reply::refusal_body;
use crate::config::MatchConfig;
use crate::control::banlist::BanList;
use crate::control::commands::{self, Request};
use serde_json::{json, Value};

/// Bug №994: one ban-list mutation, named once so `ban` and `unban` share
/// the same stage/persist/publish order.
enum BanListChange {
    Ban { target: String, reason: String },
    Unban { target: String },
}

impl BanListChange {
    /// Apply the change to `list`; returns the mutation's own flag: `ban`
    /// says "this is a new entry", `unban` says "the target was present".
    fn apply(&self, list: &mut BanList) -> bool {
        match self {
            Self::Ban { target, reason } => list.ban(target.clone(), reason.clone(), "door".into()),
            Self::Unban { target } => list.unban(target),
        }
    }

    fn order(&self) -> ControlOrder {
        match self {
            Self::Ban { target, reason } => ControlOrder::Ban {
                target: target.clone(),
                reason: reason.clone(),
            },
            Self::Unban { target } => ControlOrder::Unban {
                target: target.clone(),
            },
        }
    }

    fn target(&self) -> &str {
        match self {
            Self::Ban { target, .. } | Self::Unban { target } => target,
        }
    }
}

/// Bug №994: commit a ban-list mutation so a refused command leaves neither
/// memory nor the file half-changed.
///
/// The live list is not touched until the new list is on disk and the order
/// is in the queue. A save failure changes nothing. A queue refusal restores
/// the file to the pre-request snapshot, which memory never left. Returns the
/// mutation's flag so the caller can word its journal line.
async fn commit_ban_list_change(
    id: u64,
    env: &ControlEnv,
    change: &BanListChange,
    command: &str,
) -> Result<bool, Value> {
    // One ban transaction at a time: read, stage, save, queue and publish
    // must not interleave with another command's same sequence.
    let _transaction = env.ban_transaction.lock().await;
    let journal = |outcome: &str| env.actions.record("door", command, outcome);
    let previous = env.ban_list.read().clone();
    let mut staged = previous.clone();
    let changed = change.apply(&mut staged);

    if matches!(change, BanListChange::Unban { .. }) && !changed {
        journal("refused: target is not banned");
        return Err(refusal_body(
            id,
            "bad_arguments",
            &format!("{} is not in the ban list", change.target()),
        ));
    }

    if let Err(error) = staged.save(&env.ban_path) {
        journal(&format!("refused: {error}"));
        return Err(refusal_body(
            id,
            "internal",
            &format!("ban list file could not be written: {error}"),
        ));
    }

    // Publish BEFORE the order. The loop may handle the order the instant it
    // is queued, and it disconnects a live session by reading the live list;
    // publishing after the send raced that read and could leave the banned
    // session connected. The ban transaction makes this publication
    // exclusive, so `previous` is exact for the rollback below.
    change.apply(&mut env.ban_list.write());
    match env.queue.send(change.order()).await {
        Ok(()) => Ok(changed),
        Err(_) => {
            *env.ban_list.write() = previous.clone();
            match previous.save(&env.ban_path) {
                Ok(()) => {
                    journal("refused: the queue is not served; ban list file restored");
                    Err(refusal_body(
                        id,
                        "internal",
                        "the command queue is not being served; the match is not ticking",
                    ))
                }
                Err(error) => {
                    journal(&format!(
                        "refused: the queue is not served and the ban list file could not be restored: {error}"
                    ));
                    Err(refusal_body(
                        id,
                        "internal",
                        &format!(
                            "the command queue is not being served and the ban list file could not be restored: {error}"
                        ),
                    ))
                }
            }
        }
    }
}

/// The stage-2 mutating path. Gates first (the snapshot's state word, the
/// players listing for a kick), the reload's file decision next, and one
/// journal line per attempt — a refused attempt is as real an entry in the
/// action history as a queued one. The order into the queue is the LAST
/// step: an order the journal never named leaves no trail anyone could
/// read back.
pub(super) async fn mutating_answer(id: u64, request: Request, env: &ControlEnv) -> Value {
    let journal = |command: &str, outcome: &str| {
        env.actions.record("door", command, outcome);
    };

    // SEC-04 / CTRL-05: rotation is a door-level security operation, not a
    // match mutation — it must work while the loop is starting or stopping,
    // otherwise a token the operator needs to revoke is stuck until a restart.
    if matches!(request, Request::RotateToken) {
        return rotate_token_answer(id, env);
    }

    // The state gate: only the loop's `running` accepts changes.
    let snapshot = env.status.snapshot();
    if let Err((code, text)) = commands::gate_state(&snapshot.state) {
        journal(&describe(&request), &format!("refused: {code}"));
        return refusal_body(id, code, &text);
    }

    match request {
        Request::Say { text } => {
            // The queue is bounded; a send waits, so a wedged loop surfaces
            // as a slow door, not as a lie about what got queued.
            match env
                .queue
                .send(ControlOrder::Say { text: text.clone() })
                .await
            {
                Ok(()) => {
                    journal(&format!("say {}", quote_text(&text)), "queued");
                    json!({ "id": id, "ok": true, "data": { "queued": true, "bytes": text.len() } })
                }
                Err(_) => {
                    journal(
                        &describe(&Request::Say { text }),
                        "refused: the queue is not served",
                    );
                    refusal_body(
                        id,
                        "internal",
                        "the command queue is not being served; the match is not ticking",
                    )
                }
            }
        }
        Request::Kick { player, reason } => {
            if let Err((code, text)) = commands::gate_kick_target(player, &snapshot.player_list) {
                journal(
                    &describe(&Request::Kick { player, reason }),
                    &format!("refused: {code}"),
                );
                return refusal_body(id, code, &text);
            }
            match env
                .queue
                .send(ControlOrder::Kick {
                    connection_id: player,
                    reason: reason.clone(),
                })
                .await
            {
                Ok(()) => {
                    journal(&format!("kick {player} {}", quote_text(&reason)), "queued");
                    json!({ "id": id, "ok": true, "data": { "queued": true } })
                }
                Err(_) => {
                    journal(
                        &format!("kick {player}"),
                        "refused: the queue is not served",
                    );
                    refusal_body(
                        id,
                        "internal",
                        "the command queue is not being served; the match is not ticking",
                    )
                }
            }
        }
        Request::Stop { delay_s } => match env.queue.send(ControlOrder::Stop { delay_s }).await {
            Ok(()) => {
                journal(
                    &format!("stop {delay_s}"),
                    if delay_s == 0 {
                        "queued; the loop stops immediately"
                    } else {
                        "queued; the loop announces 60/30/10 s"
                    },
                );
                json!({ "id": id, "ok": true, "data": { "queued": true, "delay_s": delay_s } })
            }
            Err(_) => {
                journal("stop", "refused: the queue is not served");
                refusal_body(
                    id,
                    "internal",
                    "the command queue is not being served; the match is not ticking",
                )
            }
        },
        Request::Reload => {
            // The whole-file decision (А.2 item 5): missing file — refuse
            // (reload never creates one; `MatchConfig::load` would), broken
            // file — refuse with the field the validator named, valid file —
            // diff and queue the live-applyable difference.
            if !env.config_path.exists() {
                journal("reload", "refused: the config file is missing");
                return refusal_body(
                    id,
                    "bad_arguments",
                    &format!(
                        "the config file {} is missing; reload refuses to create one in its place",
                        env.config_path.display()
                    ),
                );
            }
            let file = match MatchConfig::load(&env.config_path) {
                Ok(file) => file,
                Err(error) => {
                    journal("reload", &format!("refused: {error:#}"));
                    return refusal_body(
                        id,
                        "bad_arguments",
                        &format!(
                            "reload refused the file; the server keeps running on the old settings: {error:#}"
                        ),
                    );
                }
            };
            let running = env.config.read().clone();
            let decision = commands::reload_decide(&running, &env.auth_token, &file);
            if let Some(vote_kick) = &decision.vote_kick {
                if let Err(error) = env
                    .queue
                    .send(ControlOrder::ReloadVoteKick {
                        vote_kick: vote_kick.clone(),
                    })
                    .await
                {
                    journal(
                        "reload",
                        &format!("refused: the queue is not served: {error}"),
                    );
                    return refusal_body(
                        id,
                        "internal",
                        "the command queue is not being served; the match is not ticking",
                    );
                }
            }
            let summary = format!(
                "applied={} restart_required={} rejected=0",
                decision.applied.len(),
                decision.restart_required.len()
            );
            journal("reload", &summary);
            json!({
                "id": id,
                "ok": true,
                "data": {
                    "applied": decision.applied,
                    "restart_required": decision.restart_required,
                    "rejected": [],
                    "note": if decision.vote_kick.is_some() { "vote_kick applies at the next tick; the rest waits for a restart" } else { "nothing live-applyable; nothing queued" },
                },
            })
        }
        Request::Ban { target, reason } => {
            // Bug №994: stage the change, write it, queue it, and only then
            // make it visible in memory. A refused ban leaves no trace.
            let change = BanListChange::Ban {
                target: target.clone(),
                reason: reason.clone(),
            };
            let command = format!("ban {target} {}", quote_text(&reason));
            match commit_ban_list_change(id, env, &change, &command).await {
                Ok(is_new) => {
                    journal(
                        &command,
                        if is_new {
                            "queued; new ban written to the list file"
                        } else {
                            "queued; existing ban updated"
                        },
                    );
                    json!({ "id": id, "ok": true, "data": { "queued": true, "target": target } })
                }
                Err(answer) => answer,
            }
        }
        Request::Unban { target } => {
            // Bug №994: same transaction as `ban`, just the other direction.
            let change = BanListChange::Unban {
                target: target.clone(),
            };
            let command = format!("unban {target}");
            match commit_ban_list_change(id, env, &change, &command).await {
                Ok(_) => {
                    journal(&command, "queued; removed from the ban list file");
                    json!({ "id": id, "ok": true, "data": { "queued": true, "target": target } })
                }
                Err(answer) => answer,
            }
        }
        Request::EndMatch => match env.queue.send(ControlOrder::EndMatch).await {
            Ok(()) => {
                journal("end_match", "queued; the loop moves the match to ending");
                json!({ "id": id, "ok": true, "data": { "queued": true } })
            }
            Err(_) => {
                journal("end_match", "refused: the queue is not served");
                refusal_body(
                    id,
                    "internal",
                    "the command queue is not being served; the match is not ticking",
                )
            }
        },
        Request::StartMatch => match env.queue.send(ControlOrder::StartMatch).await {
            Ok(()) => {
                journal(
                    "start_match",
                    "queued; the loop moves the match to in_progress",
                );
                json!({ "id": id, "ok": true, "data": { "queued": true } })
            }
            Err(_) => {
                journal("start_match", "refused: the queue is not served");
                refusal_body(
                    id,
                    "internal",
                    "the command queue is not being served; the match is not ticking",
                )
            }
        },
        Request::RestartMatch => match env.queue.send(ControlOrder::RestartMatch).await {
            Ok(()) => {
                journal(
                    "restart_match",
                    "queued; the loop resets the match to waiting",
                );
                json!({ "id": id, "ok": true, "data": { "queued": true } })
            }
            Err(_) => {
                journal("restart_match", "refused: the queue is not served");
                refusal_body(
                    id,
                    "internal",
                    "the command queue is not being served; the match is not ticking",
                )
            }
        },
        // The read commands cannot arrive here — the mutating variants were
        // all destructured above, so `_` here serves exactly the reads.
        _ => refusal_body(id, "internal", "a read command reached the mutating path"),
    }
}

/// SEC-04 / CTRL-05: rotate the file and the shared live value under the
/// live token's own write lock (token.rs: `rotate_live_token`), so two
/// concurrent rotations cannot leave the file and the door demanding
/// different secrets. A failure leaves the old token accepted, so a
/// half-written file can never lock the operator out of their own server.
/// Neither the old nor the new value is journaled, logged or returned — only
/// the fact of rotation.
fn rotate_token_answer(id: u64, env: &ControlEnv) -> Value {
    match crate::control::token::rotate_live_token(&env.token, &env.token_path) {
        Ok(_new_token) => {
            env.actions.record(
                "door",
                "rotate_token",
                "rotated; the previous token is rejected on new connections",
            );
            json!({
                "id": id,
                "ok": true,
                "data": {
                    "rotated": true,
                    "note": "read the new value from the token file; it is never sent on this port",
                },
            })
        }
        Err(error) => {
            env.actions.record(
                "door",
                "rotate_token",
                &format!("refused: the token file could not be written: {error:#}"),
            );
            refusal_body(
                id,
                "internal",
                &format!("the control token could not be rotated: {error:#}"),
            )
        }
    }
}

/// The journal's `command` field keeps the arguments the operator typed —
/// visible arguments only; nothing here is a secret, everything here is
/// what a scan needs to reconstruct the decision.
fn quote_text(text: &str) -> String {
    format!("{text:?}")
}

/// The same one-line description for the paths that refused before quoting
/// anything.
fn describe(request: &Request) -> String {
    match request {
        Request::Say { text } => format!("say {}", quote_text(text)),
        Request::Kick { player, reason } => format!("kick {player} {}", quote_text(reason)),
        Request::Stop { delay_s } => format!("stop {delay_s}"),
        Request::Reload => "reload".into(),
        Request::Ban { target, reason } => format!("ban {target} {}", quote_text(reason)),
        Request::Unban { target } => format!("unban {target}"),
        Request::BanList { .. } => "banlist".into(),
        Request::RotateToken => "rotate_token".into(),
        Request::EndMatch => "end_match".into(),
        Request::StartMatch => "start_match".into(),
        Request::RestartMatch => "restart_match".into(),
        other => format!("{other:?}"),
    }
}
