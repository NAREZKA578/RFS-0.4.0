//! The server config file.
//!
//! Owner decision (2026-10-19, VoteKick question of №634): the match keeps the
//! feature and its strength lives in a config file that the server creates
//! with defaults when missing and reads at start. Nothing here guesses: a file
//! that exists but cannot be parsed, or that specifies an unusable value, is
//! refused with the value named — a server that silently ran a different
//! arrangement than the file claims is indistinguishable from a server the
//! operator did not configure.

use anyhow::{Context, Result};
use rfs_core::weather::WeatherState;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// The file's path default: the working directory, the way `--ships` defaults
/// to the current match.
pub const DEFAULT_CONFIG_PATH: &str = "server_config.json";

/// Everything an operator can set for a match so far. New sections are added
/// as `#[serde(default)]` fields — an older file then keeps loading, which is
/// the direction a config file should evolve in: added knobs must not require
/// rewriting every existing file.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct MatchConfig {
    #[serde(default)]
    pub vote_kick: VoteKickConfig,
    /// Bug №700: the shared secret HMAC-SHA256 keys every datagram with.
    /// A blank value or a missing field runs the server in the unsigned
    /// dialect — accepted framing, no key — and `main` says so in the log.
    ///
    /// Bug №216: blank is also a *decision* now. See `allow_unsigned`.
    #[serde(default)]
    pub auth_token: Option<String>,
    /// Bug №216: the operator's explicit answer to "the shared secret is
    /// blank". `false` (the serde default — a missing field means it) refuses
    /// to start a server the config file cannot name as keyed; `true` states
    /// the unsigned dialect deliberately, and the log still announces it.
    /// Fail-closed by construction: convenience cannot silently outrun the
    /// №700 hole every fresh install would otherwise reopen.
    #[serde(default)]
    pub allow_unsigned: bool,
    /// The control port (stage 1 of `server-interface-plan.md`, Приложение А).
    /// Every field keeps an old file loading untouched: a file that never
    /// mentioned `control` runs the defaults — port on, listening on the
    /// loopback only.
    #[serde(default)]
    pub control: ControlConfig,
    /// Stage III / 6.4: one weather for the whole match, drawn once at start.
    #[serde(default)]
    pub weather: WeatherConfig,
}

/// Stage III / 6.4: the seed behind the one weighted draw.
///
/// An absent seed is a fresh clock-derived roll every start: a new match
/// really is a new sea. Naming a seed pins the weather so two runs (or two
/// servers in a test) can be compared — but it remains ONE draw at start,
/// never a per-tick drift and never a per-player choice.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct WeatherConfig {
    #[serde(default)]
    pub seed: Option<u64>,
}

impl WeatherConfig {
    /// Draw the match weather. The seed is resolved here and recorded in the
    /// state itself, so a log line or a client can prove which roll was used.
    pub fn draw(&self) -> WeatherState {
        let seed = self.seed.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                // A clock before the epoch cannot name a wall-clock seed.
                // Zero is a fixed roll, still drawn once at match start.
                .unwrap_or(0)
        });
        WeatherState::from_seed(seed)
    }
}

/// The control door's knobs (plan section 5 + А.1 item 4). The numbers here
/// are the plan author's proposals the owner left adjustable; the *shape*
/// (loopback-only, one token file, capped) is the owner's accepted decision
/// and is not a knob.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ControlConfig {
    /// `false` — nothing is bound, the door does not exist for this run.
    pub enabled: bool,
    /// The TCP port, loopback (`127.0.0.1`) only by construction. Zero is
    /// refused: a random-assigned port is one `ctl` cannot discover from the
    /// file the plan says it reads.
    pub port: u16,
    /// The token file's name, resolved relative to the config file's
    /// directory by `main`. Created on first start; never regenerated behind
    /// tools that already read it.
    pub token_file: Option<String>,
    /// Concurrent connections the port serves (plan: 4); the excess is
    /// answered busy and closed.
    pub max_connections: usize,
    /// One line's byte cap (plan: 64 KiB). Longer input answers
    /// `bad_arguments` and closes — never a read with no bound.
    pub max_line_bytes: usize,
    /// Commands per second per connection (plan: 20); a token bucket refills
    /// continuously, so a burst may spend the allowance without a spike
    /// reaching the command layer.
    pub commands_per_second: u32,
    /// Consecutive wrong tokens before the door pauses authentication
    /// (plan: 5). Counted across connections: a reconnected spray counts on.
    pub max_bad_tokens: u32,
    /// How long the pause lasts once tripped (plan: 60 s).
    pub bad_token_cooldown_s: u64,
    /// CTRL-02: how long a connection may sit on the door without sending a
    /// hello before its permit is taken back. Defaults keep old config files
    /// valid; zero is refused by `validate_control`.
    #[serde(default = "default_hello_timeout_s")]
    pub hello_timeout_s: u64,
    /// CTRL-03: maximum `watch` feeds one connection may open. Every feed is
    /// a task with two broadcast receivers, so an unbounded client could
    /// multiply the door's work without sending another command.
    #[serde(default = "default_max_watchers")]
    pub max_watchers: usize,
    /// The action journal's file name (stage 2, А.2 item 6), resolved
    /// relative to the config file's directory like `token_file`. `None`
    /// keeps the default name; a blank string is refused by
    /// `validate_control` — an operator who named the field named a file.
    #[serde(default)]
    pub action_log_file: Option<String>,
    /// The ban list's file name (stage 3), resolved relative to the config
    /// file's directory like `token_file`. `None` keeps the default name.
    #[serde(default)]
    pub ban_file: Option<String>,
}

impl Default for ControlConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            port: 7778,
            token_file: None,
            max_connections: 4,
            max_line_bytes: 64 * 1024,
            commands_per_second: 20,
            max_bad_tokens: 5,
            bad_token_cooldown_s: 60,
            hello_timeout_s: default_hello_timeout_s(),
            max_watchers: default_max_watchers(),
            action_log_file: None,
            ban_file: None,
        }
    }
}

fn default_hello_timeout_s() -> u64 {
    5
}

fn default_max_watchers() -> usize {
    8
}

/// Ceiling for the control door's second-based clocks (`hello_timeout_s`,
/// `bad_token_cooldown_s`).
///
/// Both feed arithmetic that an unbounded `u64` overflows: the hello timeout is
/// multiplied by 1000 into milliseconds (a debug-build panic, a wrapped value
/// in release), and the auth cooldown is added to an `Instant` (always a
/// panic). A day is already far past any real hello deadline or auth pause and
/// matches the server's other long-delay cap (`stop`'s), so it is the ceiling
/// rather than a value chosen by the arithmetic alone.
pub const MAX_CONTROL_TIMEOUT_S: u64 = 86_400;

/// The VoteKick feature: master switch, counting rule and window rule.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VoteKickConfig {
    /// `false` — the command is refused with a named reason, votes never open.
    pub enabled: bool,
    /// The floor on votes needed, whatever the online count is. This is what
    /// stops a single player from self-kicking at 100 % majority.
    pub min_votes: u32,
    /// When online count × majority exceeds `min_votes`, that number wins:
    /// 0.6 asks for six of ten players.
    pub majority: f32,
    /// The vote lives this many simulation ticks after its last ballot, then
    /// expires without a verdict.
    pub window_ticks: u64,
}

impl Default for VoteKickConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            min_votes: 2,
            majority: 0.6,
            window_ticks: 600,
        }
    }
}

impl MatchConfig {
    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            // The create-on-first-start the owner asked for: the default file
            // is written so there is something to edit, and the same defaults
            // are used for this run.
            //
            // Bug №748 (double-click finding): the seeded file must pass the
            // same `validate()` every later start runs. The derived default
            // keeps №216's fail-closed shape for FILES a missing field means,
            // so the seeded default states the unsigned dialect itself — the
            // file on disk owns that choice, and the first start and every
            // later one run exactly the arrangement it records.
            let default = MatchConfig {
                allow_unsigned: true,
                ..Self::default()
            };
            default
                .validate()
                .context("the seeded default must pass the same validation a later start runs")?;
            default
                .write(path)
                .with_context(|| format!("writing the default config to {}", path.display()))?;
            return Ok(default);
        }
        let text = fs::read_to_string(path)
            .with_context(|| format!("reading the server config from {}", path.display()))?;
        let config: Self =
            serde_json::from_str(&text).context(format!("parsing {}", path.display()))?;
        config
            .validate()
            .context(format!("checking {}", path.display()))?;
        Ok(config)
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && !parent.exists() {
                fs::create_dir_all(parent).context(format!("creating {}", parent.display()))?;
            }
        }
        let text = serde_json::to_string_pretty(self).context("serializing the config")?;
        fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        let vk = &self.vote_kick;
        if !(0.0..=1.0).contains(&vk.majority) {
            anyhow::bail!("vote_kick.majority {} is outside 0..=1", vk.majority);
        }
        if vk.min_votes == 0 {
            anyhow::bail!("vote_kick.min_votes must be at least 1");
        }
        if vk.window_ticks == 0 {
            anyhow::bail!("vote_kick.window_ticks must be at least 1");
        }
        // Bug №216 (fail closed): a blank secret is a choice the file must
        // own. `main` cannot tell "the operator never wrote a token" from
        // "the operator declines auth", and the №700 hole was exactly the
        // first of those running as the second — so the distinction lives
        // here, in the only gate that runs before the network starts.
        let token_set = self
            .auth_token
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty());
        if !token_set && !self.allow_unsigned {
            anyhow::bail!(
                "auth_token is empty and allow_unsigned is false — every datagram would \
                 be accepted on framing alone. Set `auth_token` to a shared secret, or \
                 set \"allow_unsigned\": true explicitly if the unsigned dialect is the \
                 intended arrangement"
            );
        }
        self.validate_control().context("control")?;
        Ok(())
    }

    /// The control section's own rules. Every refusal names its field, like
    /// the vote_kick ones above — a server that starts with a knob it
    /// silently clamped is a server running an arrangement the operator did
    /// not configure.
    fn validate_control(&self) -> Result<()> {
        let c = &self.control;
        if c.enabled {
            if c.port == 0 {
                anyhow::bail!(
                    "control.port must be a fixed port, not 0 — ctl reads the \
                               port from this file and cannot discover a random one"
                );
            }
            if c.max_connections == 0 {
                anyhow::bail!("control.max_connections must be at least 1");
            }
            if c.max_connections > 32 {
                anyhow::bail!(
                    "control.max_connections {} exceeds the plan's ceiling of 32; \
                     the door serves a panel and ctl, not a fleet",
                    c.max_connections
                );
            }
            if c.max_line_bytes < 1024 {
                anyhow::bail!(
                    "control.max_line_bytes must be at least 1024 — a smaller \
                               cap breaks the `perf:` line's own length on its way in"
                );
            }
            if c.max_line_bytes > 4 * 1024 * 1024 {
                anyhow::bail!("control.max_line_bytes {} exceeds 4 MiB", c.max_line_bytes);
            }
            if c.commands_per_second == 0 {
                anyhow::bail!("control.commands_per_second must be at least 1");
            }
            if c.max_bad_tokens == 0 {
                anyhow::bail!("control.max_bad_tokens must be at least 1");
            }
            if c.bad_token_cooldown_s == 0 {
                anyhow::bail!("control.bad_token_cooldown_s must be at least 1");
            }
            // Both clocks are turned into other time units downstream; an
            // unbounded u64 overflows the millisecond conversion and the
            // `Instant + Duration` sum. The refusal names the ceiling, like
            // every other cap in this section.
            if c.bad_token_cooldown_s > MAX_CONTROL_TIMEOUT_S {
                anyhow::bail!(
                    "control.bad_token_cooldown_s {} exceeds the ceiling of {MAX_CONTROL_TIMEOUT_S} seconds",
                    c.bad_token_cooldown_s
                );
            }
            if c.hello_timeout_s == 0 {
                anyhow::bail!("control.hello_timeout_s must be at least 1");
            }
            if c.hello_timeout_s > MAX_CONTROL_TIMEOUT_S {
                anyhow::bail!(
                    "control.hello_timeout_s {} exceeds the ceiling of {MAX_CONTROL_TIMEOUT_S} seconds",
                    c.hello_timeout_s
                );
            }
            if c.max_watchers == 0 {
                anyhow::bail!("control.max_watchers must be at least 1");
            }
            if c.max_watchers > 64 {
                anyhow::bail!("control.max_watchers {} exceeds 64", c.max_watchers);
            }
            if let Some(file) = &c.token_file {
                if file.trim().is_empty() {
                    anyhow::bail!("control.token_file must name a file, not a blank string");
                }
            }
            if let Some(file) = &c.action_log_file {
                if file.trim().is_empty() {
                    anyhow::bail!("control.action_log_file must name a file, not a blank string");
                }
            }
            if let Some(file) = &c.ban_file {
                if file.trim().is_empty() {
                    anyhow::bail!("control.ban_file must name a file, not a blank string");
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "rfs_server_config_tests_{}_{}",
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock is before epoch")
                .as_nanos()
        ));
        std::fs::create_dir_all(&base).expect("temp dir is creatable");
        base
    }

    #[test]
    fn a_missing_file_is_created_with_defaults_and_loaded_back() {
        let dir = temp_dir("created");
        let path = dir.join("server_config.json");
        assert!(!path.exists(), "the fixture must start without a file");

        let config = MatchConfig::load(&path).expect("a missing file loads the defaults");
        assert!(
            path.exists(),
            "the first run must leave a file the operator can edit"
        );

        let on_disk: MatchConfig =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("the file was written"))
                .expect("the written file must parse");
        assert_eq!(config, on_disk);

        // Bug №748: the seeded file owns the №216 choice itself — the
        // unsigned dialect is stated in the file, so the first start and
        // every later one run the same arrangement without bypassing
        // `validate()`. Everything else stays the derived default.
        let seeded = MatchConfig {
            allow_unsigned: true,
            ..MatchConfig::default()
        };
        assert_eq!(config, seeded);
        assert!(config.vote_kick.enabled);
    }

    #[test]
    fn an_unusable_value_is_refused_instead_of_reconfigured() {
        let dir = temp_dir("invalid");
        let path = dir.join("server_config.json");
        let text = r#"{"vote_kick": {"enabled": true, "min_votes": 2, "majority": 1.5, "window_ticks": 600}}"#;
        std::fs::write(&path, text).expect("fixture file is writable");

        let err = MatchConfig::load(&path).expect_err("1.5 is not a share");
        assert!(
            format!("{err:#}").contains("vote_kick.majority"),
            "the refusal must name the field: {err:#}"
        );
    }

    #[test]
    fn a_broken_file_is_refused_with_its_path() {
        let dir = temp_dir("broken");
        let path = dir.join("server_config.json");
        std::fs::write(&path, "not json at all").expect("fixture file is writable");

        let err = MatchConfig::load(&path).expect_err("a broken file must not load");
        assert!(
            err.to_string()
                .contains(&path.to_string_lossy().to_string()),
            "the refusal must name the file: {err}"
        );
    }

    /// A second section the config format does not know yet must not require a
    /// full rewrite of every existing file — the direction of evolution the
    /// struct comment promises.
    #[test]
    fn an_unknown_section_keeps_the_file_loadable() {
        let dir = temp_dir("forward");
        let path = dir.join("server_config.json");
        // The fixture names a token (bug №216): a file that predates the auth
        // fields loads blank and is refused at that door by design — the
        // fail-closed contract — so this legacy-format test carries it.
        let text = r#"{"vote_kick": {"enabled": false, "min_votes": 3, "majority": 0.5, "window_ticks": 10}, "auth_token": "station-secret", "future_section": {}}"#;
        std::fs::write(&path, text).expect("fixture file is writable");

        let config = MatchConfig::load(&path).expect("an unknown section is not fatal");
        assert!(!config.vote_kick.enabled);
        assert_eq!(config.vote_kick.min_votes, 3);
    }

    /// Two defaults that would make the feature a lie must be refused at the
    /// same door: a zero window expires instantly, a zero floor lets one ballot
    /// pass whatever the online count says.
    #[test]
    fn zero_window_and_zero_floor_are_refused() {
        for (field, json) in [
            (
                "window_ticks",
                r#"{"enabled": true, "min_votes": 2, "majority": 0.6, "window_ticks": 0}"#,
            ),
            (
                "min_votes",
                r#"{"enabled": true, "min_votes": 0, "majority": 0.6, "window_ticks": 600}"#,
            ),
        ] {
            let dir = temp_dir("zero");
            let path = dir.join("server_config.json");
            std::fs::write(&path, format!(r#"{{"vote_kick": {json}}}"#))
                .expect("fixture file is writable");
            let err = MatchConfig::load(&path).expect_err("a zero knob is unusable");
            assert!(
                format!("{err:#}").contains(field),
                "the refusal must name {field}: {err:#}"
            );
        }
    }

    /// Bug №216: a blank secret with no explicit opt-out refuses to start —
    /// that exact combination was the №700 hole running live. The explicit
    /// `allow_unsigned = true` is the operator's deliberate answer and is
    /// honoured; a named secret needs no opt-out at all.
    #[test]
    fn a_blank_token_is_refused_unless_unsigned_is_explicit() {
        let blank = MatchConfig::default();
        assert!(
            blank.validate().is_err(),
            "a blank secret without the opt-out must refuse to start"
        );

        let explicit = MatchConfig {
            allow_unsigned: true,
            ..MatchConfig::default()
        };
        assert!(
            explicit.validate().is_ok(),
            "the explicit unsigned dialect is the operator's choice"
        );

        let keyed = MatchConfig {
            auth_token: Some("station-secret".to_string()),
            allow_unsigned: false,
            ..MatchConfig::default()
        };
        assert!(keyed.validate().is_ok(), "a named secret courts no opt-out");
    }

    // ---- the control section (stage 1, Приложение А) ----

    /// Defaults are legal: a file without a `control` section starts the door
    /// on 7778, and the defaults survive a validate round.
    #[test]
    fn the_control_defaults_are_valid_and_the_door_is_on() {
        let config = MatchConfig {
            allow_unsigned: true,
            ..MatchConfig::default()
        };
        config.validate().expect("the control defaults are valid");
        assert!(config.control.enabled);
        assert_eq!(config.control.port, 7778);
        assert_eq!(config.control.max_connections, 4);
        assert_eq!(config.control.token_file, None);
    }

    /// An old file that never mentioned `control` loads into the same
    /// defaults — the forward-compat rule the config module promises for
    /// every new section.
    #[test]
    fn a_file_without_the_control_section_still_loads() {
        let dir = temp_dir("no-control");
        let path = dir.join("server_config.json");
        let text = r#"{"vote_kick": {"enabled": false, "min_votes": 2, "majority": 0.5, "window_ticks": 10}, "allow_unsigned": true}"#;
        std::fs::write(&path, text).expect("fixture file is writable");
        let config = MatchConfig::load(&path).expect("an old file loads");
        assert_eq!(config.control, ControlConfig::default());
    }

    /// The same forward-compat rule one level deeper: a file that mentions
    /// SOME control fields must load for the rest, exactly like a missing
    /// whole section does. Before the container `#[serde(default)]` a partial
    /// object failed on the first absent field.
    #[test]
    fn a_partial_control_section_fills_the_missing_fields_from_defaults() {
        let dir = temp_dir("partial-control");
        let path = dir.join("server_config.json");
        let text = r#"{"allow_unsigned": true, "control": {"port": 9999}}"#;
        std::fs::write(&path, text).expect("fixture file is writable");
        let config = MatchConfig::load(&path).expect("a partial control section loads");
        assert_eq!(config.control.port, 9999);
        assert_eq!(config.control.enabled, ControlConfig::default().enabled);
        assert_eq!(
            config.control.max_connections,
            ControlConfig::default().max_connections
        );
    }

    /// Every knob's nonsense value is refused with the field named — the
    /// module's own rule, applied to the new section one field at a time.
    #[test]
    fn unusable_control_values_are_refused_with_the_field_named() {
        let cases: Vec<(&str, ControlConfig)> = vec![
            (
                "control.port",
                ControlConfig {
                    port: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_connections",
                ControlConfig {
                    max_connections: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_connections",
                ControlConfig {
                    max_connections: 33,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_line_bytes",
                ControlConfig {
                    max_line_bytes: 512,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.commands_per_second",
                ControlConfig {
                    commands_per_second: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_bad_tokens",
                ControlConfig {
                    max_bad_tokens: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.bad_token_cooldown_s",
                ControlConfig {
                    bad_token_cooldown_s: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.token_file",
                ControlConfig {
                    token_file: Some("   ".into()),
                    ..ControlConfig::default()
                },
            ),
            // Stage 2 (А.2 item 6): a journal the operator named but did not
            // name a file for is the same nonsense any other blank field is.
            (
                "control.action_log_file",
                ControlConfig {
                    action_log_file: Some("   ".into()),
                    ..ControlConfig::default()
                },
            ),
            // Bug №995: the ban list's path is validated like the other two.
            (
                "control.ban_file",
                ControlConfig {
                    ban_file: Some("   ".into()),
                    ..ControlConfig::default()
                },
            ),
        ];
        for (field, control) in cases {
            let config = MatchConfig {
                allow_unsigned: true,
                control,
                ..MatchConfig::default()
            };
            let err = config
                .validate()
                .expect_err(&format!("{field} must refuse"));
            assert!(
                format!("{err:#}").contains(field),
                "the refusal must name {field}: {err:#}"
            );
        }
    }

    /// The caps added after the first control tests are refused the same
    /// way: a zero deadline parks the door forever, zero watchers makes
    /// `watch` dead, and an over-large line cap is a memory claim the plan
    /// does not make.
    #[test]
    fn the_hello_timeout_and_watcher_caps_are_validated_with_the_field_named() {
        let cases: Vec<(&str, ControlConfig)> = vec![
            (
                "control.hello_timeout_s",
                ControlConfig {
                    hello_timeout_s: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_watchers",
                ControlConfig {
                    max_watchers: 0,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_watchers",
                ControlConfig {
                    max_watchers: 65,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.max_line_bytes",
                ControlConfig {
                    max_line_bytes: 4 * 1024 * 1024 + 1,
                    ..ControlConfig::default()
                },
            ),
        ];
        for (field, control) in cases {
            let config = MatchConfig {
                allow_unsigned: true,
                control,
                ..MatchConfig::default()
            };
            let err = config
                .validate()
                .expect_err(&format!("{field} must refuse"));
            assert!(
                format!("{err:#}").contains(field),
                "the refusal must name {field}: {err:#}"
            );
        }
    }

    /// The ceilings added after the first control tests: an unbounded clock
    /// overflows the millisecond conversion (`hello_timeout_s * 1000`) and the
    /// `Instant + Duration` sum (`bad_token_cooldown_s`). The refusal names the
    /// field and the ceiling; one past it must not load.
    #[test]
    fn an_unbounded_control_clock_is_refused_at_the_ceiling() {
        for (field, control) in [
            (
                "control.hello_timeout_s",
                ControlConfig {
                    hello_timeout_s: MAX_CONTROL_TIMEOUT_S + 1,
                    ..ControlConfig::default()
                },
            ),
            (
                "control.bad_token_cooldown_s",
                ControlConfig {
                    bad_token_cooldown_s: MAX_CONTROL_TIMEOUT_S + 1,
                    ..ControlConfig::default()
                },
            ),
        ] {
            let config = MatchConfig {
                allow_unsigned: true,
                control,
                ..MatchConfig::default()
            };
            let err = config
                .validate()
                .expect_err(&format!("{field} must refuse past its ceiling"));
            let text = format!("{err:#}");
            assert!(
                text.contains(field),
                "the refusal must name {field}: {text}"
            );
            assert!(
                text.contains(&MAX_CONTROL_TIMEOUT_S.to_string()),
                "the refusal must name the ceiling: {text}"
            );
        }

        // Exactly at the ceiling is legal: the cap is a bound, not a fence
        // one short of it.
        let at_ceiling = MatchConfig {
            allow_unsigned: true,
            control: ControlConfig {
                hello_timeout_s: MAX_CONTROL_TIMEOUT_S,
                bad_token_cooldown_s: MAX_CONTROL_TIMEOUT_S,
                ..ControlConfig::default()
            },
            ..MatchConfig::default()
        };
        at_ceiling
            .validate()
            .expect("the ceiling itself must stay usable");
    }

    /// The nested section follows the same forward-compat rule as the file:
    /// a knob a newer build wrote must not make an older one refuse the whole
    /// config.
    #[test]
    fn an_unknown_control_field_keeps_the_section_loadable() {
        let dir = temp_dir("forward-control");
        let path = dir.join("server_config.json");
        let text = r#"{"allow_unsigned": true, "control": {"port": 9999, "future_knob": true}}"#;
        std::fs::write(&path, text).expect("fixture file is writable");
        let config = MatchConfig::load(&path).expect("an unknown control field is not fatal");
        assert_eq!(config.control.port, 9999);
        assert_eq!(config.control.max_connections, 4);
    }

    /// The defaults of the caps added later are the plan's proposals, not
    /// whatever serde fills in: a removed `#[serde(default = …)]` would
    /// silently become 0 and the validator would refuse every old file.
    #[test]
    fn the_later_caps_default_to_the_plans_proposals() {
        let control = ControlConfig::default();
        assert_eq!(control.hello_timeout_s, 5);
        assert_eq!(control.max_watchers, 8);
        // The same values an old file (no such fields) loads.
        let parsed: ControlConfig =
            serde_json::from_str(r#"{"port": 7778}"#).expect("a partial section parses");
        assert_eq!(parsed.hello_timeout_s, 5);
        assert_eq!(parsed.max_watchers, 8);
    }

    /// Disabled is simply off: every knob may be nonsense, nothing is
    /// validated, nothing is bound. A refused disabled section would make
    /// the off switch unusable with a stale file.
    #[test]
    fn a_disabled_control_section_validates_regardless_of_its_knobs() {
        let config = MatchConfig {
            allow_unsigned: true,
            control: ControlConfig {
                enabled: false,
                port: 0,
                max_connections: 0,
                ..ControlConfig::default()
            },
            ..MatchConfig::default()
        };
        config.validate().expect("off is off");
    }

    /// The written default file carries the section — the first-run file an
    /// operator opens names the knobs without a plan document open.
    #[test]
    fn the_created_default_file_contains_the_control_section() {
        let dir = temp_dir("default-control");
        let path = dir.join("server_config.json");
        MatchConfig::load(&path).expect("first run creates the file");
        let text = std::fs::read_to_string(&path).expect("the file was written");
        assert!(
            text.contains("\"control\""),
            "the default file must expose the section: {text}"
        );
    }

    /// Bug №748 (double-click finding): the file the FIRST start seeds must
    /// pass the same gate every later start runs. Before the fix the seeded
    /// default was returned unvalidated and every second start died on the
    /// file's own `auth_token is empty and allow_unsigned is false` refusal.
    #[test]
    fn the_file_created_on_the_first_start_is_accepted_on_the_next_start() {
        let dir = temp_dir("double-click-748");
        let path = dir.join("server_config.json");
        let first = MatchConfig::load(&path).expect("first run creates the file");
        assert!(
            first.allow_unsigned,
            "the seeded default must state the unsigned dialect itself: {first:?}"
        );
        let text = std::fs::read_to_string(&path).expect("the file was written");
        assert!(
            text.contains("\"allow_unsigned\": true"),
            "the seeded file must own the choice on disk: {text}"
        );
        let second = MatchConfig::load(&path)
            .expect("the seeded file must pass the same gate a later start runs");
        assert_eq!(first, second);
    }

    // ---- the weather section (stage III / 6.4) ----

    /// A named seed pins the one draw: the operator can reproduce a storm,
    /// and two processes given the same file must agree on it exactly.
    #[test]
    fn a_pinned_weather_seed_draws_the_same_match_weather() {
        let pinned = WeatherConfig { seed: Some(1234) };
        assert_eq!(pinned.draw(), WeatherState::from_seed(1234));
        assert_eq!(pinned.draw(), pinned.draw());
    }

    /// An old config with no weather section keeps loading, and its weather
    /// defaults to a fresh roll rather than a silent permanent calm.
    #[test]
    fn a_file_without_the_weather_section_still_rolls_one() {
        let dir = temp_dir("no-weather");
        let path = dir.join("server_config.json");
        let text = r#"{"vote_kick": {"enabled": false, "min_votes": 2, "majority": 0.5, "window_ticks": 10}, "allow_unsigned": true}"#;
        std::fs::write(&path, text).expect("fixture file is writable");
        let config = MatchConfig::load(&path).expect("an old file loads");
        assert_eq!(config.weather, WeatherConfig::default());
        assert_eq!(config.weather.seed, None);
        // The draw is formed at match start, not at config load: this only
        // asserts that the absent field does not disable the roll.
        let drawn = config.weather.draw();
        assert_eq!(drawn, WeatherState::from_seed(drawn.seed));
    }
}
