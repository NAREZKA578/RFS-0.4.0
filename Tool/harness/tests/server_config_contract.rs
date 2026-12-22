//! The shipped `server_config.json` is a contract with the operator.
//!
//! The server's config loader ignores unknown fields on purpose (forward
//! compatibility), which means a misspelled key in the shipped file would be
//! accepted silently and the server would run a default the file appears to
//! have configured. These tests pin the exact field names and the values that
//! must stay valid, without depending on the server crate (the harness has no
//! such dependency).

use serde_json::Value;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn shipped_config() -> Value {
    let path = repo_root().join("server_config.json");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("reading {}: {error}", path.display()));
    serde_json::from_str(&text).expect("the shipped config is JSON")
}

fn sorted_keys(object: &serde_json::Map<String, Value>) -> Vec<&str> {
    let mut names: Vec<&str> = object.keys().map(String::as_str).collect();
    names.sort_unstable();
    names
}

#[test]
fn the_shipped_config_names_exactly_the_fields_the_server_reads() {
    let config = shipped_config();
    let top = config.as_object().expect("the config is an object");
    assert_eq!(
        sorted_keys(top),
        [
            "allow_unsigned",
            "auth_token",
            "control",
            "vote_kick",
            "weather"
        ],
        "a misspelled top-level section would be silently ignored"
    );

    let control = config["control"].as_object().expect("control is an object");
    assert_eq!(
        sorted_keys(control),
        [
            "action_log_file",
            "bad_token_cooldown_s",
            "ban_file",
            "commands_per_second",
            "enabled",
            "hello_timeout_s",
            "max_bad_tokens",
            "max_connections",
            "max_line_bytes",
            "max_watchers",
            "port",
            "token_file",
        ],
        "a misspelled control knob would silently run its default"
    );

    let vote = config["vote_kick"]
        .as_object()
        .expect("vote_kick is an object");
    assert_eq!(
        sorted_keys(vote),
        ["enabled", "majority", "min_votes", "window_ticks"]
    );

    let weather = config["weather"].as_object().expect("weather is an object");
    assert_eq!(sorted_keys(weather), ["seed"]);
}

/// The values the server's own validator would accept: the shipped file must
/// be a starting point that actually starts.
#[test]
fn the_shipped_config_values_pass_the_servers_rules() {
    let config = shipped_config();

    // Bug №216: a blank secret is only legal when the file states the
    // unsigned dialect itself.
    assert_eq!(config["auth_token"], Value::Null);
    assert_eq!(
        config["allow_unsigned"], true,
        "the shipped file must own the unsigned choice, not run it by accident"
    );

    let control = &config["control"];
    assert_eq!(control["enabled"], true);
    assert!(
        control["port"].as_u64().is_some_and(|port| port > 0),
        "ctl cannot discover a random port"
    );
    for knob in [
        "max_connections",
        "max_line_bytes",
        "commands_per_second",
        "max_bad_tokens",
        "bad_token_cooldown_s",
        "hello_timeout_s",
        "max_watchers",
    ] {
        assert!(
            control[knob].as_u64().is_some_and(|value| value > 0),
            "control.{knob} must be positive in the shipped file: {}",
            control[knob]
        );
    }

    let vote = &config["vote_kick"];
    assert!(vote["min_votes"].as_u64().is_some_and(|value| value > 0));
    assert!(vote["window_ticks"].as_u64().is_some_and(|value| value > 0));
    let majority = vote["majority"].as_f64().expect("majority is a number");
    assert!(
        (0.0..=1.0).contains(&majority),
        "majority {majority} is not a share"
    );
}
