//! The match binary (plan H5, «Server structure»): thin wiring only — argument
//! parsing, the net server, the per-tick loop and its perf accounting run the
//! functions the `rfs_server` library exports, so tools can reuse them
//! untouched.

use anyhow::{Context, Result};
use rfs_core::entity::{EntityId, PlayerEntity, ProjectileEntity};
use rfs_core::math::{Quatf, Transform, Vec3f};
use rfs_core::ocean::OceanSpec;
use rfs_core::packet::{DisconnectReason, GameEvent, InputAckPacket, ServerCommand};
use rfs_core::spatial::InterestConfig;
use rfs_core::time::{TICK_DURATION, TICK_DURATION_MS};
use rfs_core::weather::WeatherState;
use rfs_net::*;
use rfs_server::config::MatchConfig;
use rfs_server::control::TickCadence;
use rfs_server::match_::{
    arg_value, broadcast_player_deaths, chat_allowed, despawn_player, handle_respawn,
    load_ship_classes, load_world, reset_match, resolve_input_target, resolve_ship_count,
    spawn_match_ships, spawn_player, PlayerMeta, ShipEntry, CHAT_COOLDOWN_TICKS,
};
use rfs_server::net::handle_command;
use rfs_server::tick::{apply_input, core_game_event, resolve_deferred_shots, DeferredShot};
use rfs_server::votes::{handle_vote_kick, VoteKickState};
use rfs_sim::tick::{GameEvent as SimGameEvent, TickSystem};
use serde_json::json;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tracing::{debug, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

use parking_lot::RwLock;
use rfs_server::control::banlist::BanList;
use rfs_server::control::commands::RedactedConfig;
use rfs_server::control::journal::ActionJournal;
use rfs_server::control::server::{
    ControlDoor, ControlEnv, ControlOrder, ControlSettings, EventHub, QUEUE_CAP,
};
use rfs_server::control::status::{
    EntitiesStatus, NetStatus, PerfStatus, PlayerStatus, ServerStatus, StatusHandle,
};

/// План H5 («Считать память сервера»): память сервера берётся у ОС, а не
/// оценивается. Рабочее множество читается раз за отчётное окно и едет в той
/// же `perf:` строке, что и фазы тика — рост памяти сравним с ходом тиков
/// того же окна.
#[cfg(windows)]
fn working_set_mb() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut pmc: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        pmc.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut pmc, pmc.cb) != 0 {
            pmc.WorkingSetSize as f64 / (1024.0 * 1024.0)
        } else {
            // Failed read is reported as zero — visible, not silently absent:
            // a stuck-at-zero series is distinguishable from real growth.
            0.0
        }
    }
}

#[cfg(not(windows))]
fn working_set_mb() -> f64 {
    0.0
}

/// The control token file's path: the config may name it; the default sits
/// next to the config. Same resolution `ctl` does on its side — the two
/// agreeing is what makes the operator's copy-and-run work like the plan
/// describes.
fn resolve_token_path(
    config_path: &std::path::Path,
    control: &rfs_server::config::ControlConfig,
) -> PathBuf {
    let name = control
        .token_file
        .clone()
        .unwrap_or_else(|| rfs_server::control::token::DEFAULT_TOKEN_FILE_NAME.to_string());
    config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join(&name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The action journal's path (stage 2, А.2 item 6): the config may name the
/// file (`control.action_log_file`), the default sits next to the config —
/// the same resolution shape `resolve_token_path` runs, so all three of a
/// run's operator files (config, token, journal) live together by default.
fn resolve_action_log_path(
    config_path: &std::path::Path,
    control: &rfs_server::config::ControlConfig,
) -> PathBuf {
    let name = control
        .action_log_file
        .clone()
        .filter(|file| !file.trim().is_empty())
        .unwrap_or_else(|| "control_actions.jsonl".to_string());
    config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join(&name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// The ban list's path (stage 3): `control.ban_file` names it, the default
/// sits next to the config — same shape as token and journal, all three
/// operator files together.
fn resolve_ban_path(
    config_path: &std::path::Path,
    control: &rfs_server::config::ControlConfig,
) -> PathBuf {
    let name = control
        .ban_file
        .clone()
        .filter(|file| !file.trim().is_empty())
        .unwrap_or_else(|| "control_bans.json".to_string());
    config_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(|parent| parent.join(&name))
        .unwrap_or_else(|| PathBuf::from(name))
}

/// Stage III / 6.3 + 6.4: install the AUTHORED sea and the one match weather.
/// `TickSystem::effective_ocean` applies the weather on every physics step, so
/// pre-scaling here would square the storm: the hull would heave against a
/// surface the client, which scales once, never draws.
fn install_match_sea(sim: &mut TickSystem, weather: WeatherState) {
    sim.set_weather(weather);
    sim.set_ocean(OceanSpec::default());
}

/// Stage III / 6.4: "detection range" is the network layer's ship-interest
/// radius. Weather owns that number: a storm shortens the same horizon the
/// client's fog draws, so nobody can see farther than the match's visibility.
/// Every other interest radius keeps its pre-weather value.
fn match_interest_config(weather: WeatherState) -> InterestConfig {
    let mut config = InterestConfig::default();
    config.ship_radius = weather.detection_range(config.ship_radius);
    config
}

/// Bug №751: the fair rotation (`connection_id % ships.len()`) may name a
/// hull the sim has already taken — №57 removes a sunk ship from the sim,
/// and a connection that arrives after that used to be skipped silently
/// (`if let Some`) with no player and no first full forever. The rule
/// №160 already runs for EXISTING players applies to the NEW connection:
/// walk the roster onward from the fair slot onto the first living hull.
/// `None` names the one honest dead end: every hull in the world is gone.
/// Pure via the `alive` lookup, so the rule is machine-checkable.
fn target_ship_for_connection(
    roster: &[EntityId],
    connection_id: u32,
    sim: &TickSystem,
) -> Option<EntityId> {
    if roster.is_empty() {
        return None;
    }
    let start = connection_id as usize % roster.len();
    (0..roster.len())
        .map(|k| (start + k) % roster.len())
        .map(|i| roster[i])
        .find(|id| hull_is_available(sim, *id))
}

/// Whether a hull can take a player: present in the sim AND operational.
/// A sinking wreck is still `get_ship`-able, so presence alone would seat a
/// player on a hull that is already going down — the same starvation №751
/// fixed for a hull the sim had removed.
fn hull_is_available(sim: &TickSystem, id: EntityId) -> bool {
    sim.get_ship(id).is_some_and(|ship| ship.is_operational())
}

/// How many roster hulls can still fight. The roster keeps a hull until the
/// match resets, so its length counts sunk ships too; `status.ships` means
/// the ones still fighting (Bug №353).
fn operational_ship_count<'a>(
    sim: &TickSystem,
    ids: impl IntoIterator<Item = &'a EntityId>,
) -> usize {
    ids.into_iter()
        .filter(|id| hull_is_available(sim, **id))
        .count()
}

/// One report window's sent deltas per layer, from the net's cumulative
/// counters, advancing `last` to `current` for the next window. A raw copy
/// made every report after the first look like the whole run happened in one
/// window (Bug №353).
fn window_sent_deltas(current: &[u64], last: &mut Vec<u64>) -> Vec<u64> {
    let window = current
        .iter()
        .enumerate()
        .map(|(layer, total)| total.saturating_sub(last.get(layer).copied().unwrap_or(0)))
        .collect();
    *last = current.to_vec();
    window
}

/// The connection ids a ban must drop right now.
///
/// The ban list holds what the operator typed, while a live session's address
/// carries an ephemeral port. Comparing the exact `SocketAddr` (the old code)
/// meant a ban on `10.1.2.3` never dropped the session already connected as
/// `10.1.2.3:5555`. This applies the ban list's own host rule to each live
/// address.
fn banned_connection_ids(
    sessions: impl IntoIterator<Item = (u32, std::net::SocketAddr)>,
    ban_list: &BanList,
) -> Vec<u32> {
    sessions
        .into_iter()
        .filter(|(_, addr)| ban_list.is_banned(&addr.to_string()))
        .map(|(connection_id, _)| connection_id)
        .collect()
}

/// The net half of the once-per-second refresh: every counter copied from
/// the net server's own tallies — computed once by their owner, read by the
/// door (plan section 6.3: a read never recomputes).
fn net_status_snapshot(net: &NetServer) -> NetStatus {
    let bandwidth = net.bandwidth_stats();
    let (rounds, packets) = net.snapshot_totals();
    NetStatus {
        sent_bps: bandwidth.sent_bps,
        received_bps: bandwidth.received_bps,
        sent_bytes_total: bandwidth.sent_bytes_total,
        received_bytes_total: bandwidth.received_bytes_total,
        sent_packets_total: bandwidth.sent_packets_total,
        received_packets_total: bandwidth.received_packets_total,
        avg_packet_size_sent: bandwidth.avg_packet_size_sent,
        avg_packet_size_received: bandwidth.avg_packet_size_received,
        snapshot_rounds_total: rounds,
        snapshot_packets_total: packets,
        sent_deltas_by_layer_total: net.sent_deltas_by_layer(),
        dropped_events: net.dropped_events(),
        dropped_outbox: net.dropped_outbox(),
        first_fulls_total: net.first_fulls_built(),
        session_rejects: net.session_rejects(),
        session_rejects_by_reason: net.session_reject_breakdown().to_vec(),
        pending_challenges: net.pending_challenges(),
    }
}

/// The players half of the same refresh: one row per connected player, from
/// the loop's own bookkeeping plus the net connection's live numbers. The
/// name is the one the bookkeeping holds today (the placeholder until the
/// entrance packet's name is threaded through — plan risk item 1; fixing
/// that is stage 3's work, and the row stays honest about it).
fn player_list_snapshot(net: &NetServer, players: &HashMap<u32, PlayerMeta>) -> Vec<PlayerStatus> {
    players
        .iter()
        .map(
            |(connection_id, meta)| match net.get_connection(*connection_id) {
                Some(connection) => PlayerStatus {
                    connection_id: *connection_id,
                    name: meta.name.clone(),
                    addr: connection.addr.to_string(),
                    ship_id: meta.ship_id.0,
                    ping_ms: connection.rtt.lock().as_secs_f64() * 1000.0,
                    age_s: connection.age_connected().as_secs(),
                },
                None => PlayerStatus {
                    connection_id: *connection_id,
                    name: meta.name.clone(),
                    ship_id: meta.ship_id.0,
                    ..PlayerStatus::default()
                },
            },
        )
        .collect()
}

#[tokio::main]
async fn main() -> Result<()> {
    // The console format is the one `fmt()` used to build (full lines to
    // stdout); the ring layer rides along in the same registry and copies
    // every emitted event into the control door's journal (plan А.1 item 2).
    // The EnvFilter sits on top of the stack and filters for the whole set —
    // the same directive the old single-layer subscriber applied.
    let (ring_layer, control_ring) =
        rfs_server::control::ring::RingLayer::new(rfs_server::control::ring::DEFAULT_RING_CAP);
    // The operator's RUST_LOG wins when it is set: appending a hard "info"
    // directive to it silently disabled every debug! line, which is exactly
    // the output someone debugging a handshake needs.
    let filter = if std::env::var_os("RUST_LOG").is_some() {
        tracing_subscriber::EnvFilter::from_default_env()
    } else {
        tracing_subscriber::EnvFilter::new("info")
    };
    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer())
        .with(ring_layer)
        .with(filter)
        .init();

    let args: Vec<String> = std::env::args().collect();
    // Bug №609: the default was 1, so the declared 15-40 ship scenario was
    // unreachable without knowing the flag, and a typo in the flag silently
    // produced the same one-ship match as no flag at all. Both are reported now.
    let ship_count = resolve_ship_count(&args)?;

    // Owner decision (2026-10-19): the config file is created with defaults
    // on the first run and read on every start; `--config` moves it off the
    // working directory's default name. A broken file is a hard stop, not a
    // silent-default run.
    let config_path = PathBuf::from(
        arg_value(&args, "--config")
            .unwrap_or_else(|| rfs_server::config::DEFAULT_CONFIG_PATH.to_string()),
    );
    let match_config = MatchConfig::load(&config_path).context("server config")?;
    info!(
        "config: {} (vote-kick enabled: {}, {} votes / {}% share / {} ticks)",
        config_path.display(),
        match_config.vote_kick.enabled,
        match_config.vote_kick.min_votes,
        (match_config.vote_kick.majority * 100.0) as u32,
        match_config.vote_kick.window_ticks
    );
    // Bug №700, the reading half, moved up with the config: whether the
    // receiver is born keyed is decided here. Bug №216: nothing is applied
    // after the fact — the secret travels in `ServerConfig`, so the very
    // first datagram the live receiver processes is already judged by it.
    // `validate()` has already refused a blank secret without the config's
    // explicit `allow_unsigned = true`; what remains is the log line saying
    // which dialect was actually born.
    let wire_token = match_config
        .auth_token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(String::from);
    if wire_token.is_none() {
        warn!(
            "auth: the server runs WITHOUT a shared secret — datagrams are \
             accepted on framing alone (the config file set `allow_unsigned`). \
             Set `auth_token` to require the HMAC key."
        );
    }
    // The boolean is decided before the token itself moves into the net
    // server's config — the control door's `config` answer only ever says
    // whether a secret is set, never what it was.
    let wire_token_set = wire_token.is_some();
    // Stage III / 6.4: ONE weighted draw for the whole match. The sim and the
    // net layer receive the same value: no client runs a private storm, and
    // the physics phase samples the same sea the renderer was told about.
    // `TickSystem::new` itself stays replay-frozen for the golden digest.
    // The draw happens before the listener exists so the interest radius is
    // born with the weather; no client can be admitted under the clear-weather
    // horizon before the storm is known.
    let weather = match_config.weather.draw();
    let interest_config = match_interest_config(weather);
    info!(
        "weather: kind={:?} seed={} storm_force={:.2} wind=({:.2},{:.2}) {:.1} m/s, \
         visibility={:.0} m, detection={:.0} m",
        weather.kind,
        weather.seed,
        weather.storm_force,
        weather.wind_x,
        weather.wind_z,
        weather.wind_speed,
        weather.visibility,
        interest_config.ship_radius
    );
    let net = Arc::new(
        NetServer::new(ServerConfig {
            // Cloned, not moved: the door's reload diff compares the running
            // key against the file's candidate (stage 2), so main keeps the
            // value after the net config took its copy.
            auth_token: wire_token.clone(),
            interest_config,
            ..ServerConfig::default()
        })
        .await?,
    );
    let mut events = net.get_event_receiver().expect("server event receiver");
    let interest = net.interest_manager();

    // The world is loaded before anything is placed in it, so every ship spawn
    // can be checked against it and nothing runs in an empty universe by
    // accident. It is loaded after the config: there is no point paying for
    // map validation if the config the operator chose cannot start at all.
    let world = load_world(&args, ship_count)?;

    let mut sim = TickSystem::new();
    // Stage III / 6.3 + 6.4: live matches float on the shared sea, scaled
    // exactly once by the tick against the same roll the client receives.
    install_match_sea(&mut sim, weather);
    sim.set_world(world.clone())
        .context("map validation failed")?;
    // Bug №698: the network layer holds the world's description and hands it
    // to every client that connects. The description is the wire form of the
    // loaded map — obstacles, bounds, name — and it goes out the moment a
    // client is accepted, before any snapshot.
    let description = world.to_description();
    net.set_world_description(description);
    // Stage III / 6.4: the identical roll goes out beside the map at accept,
    // so every client starts from the same authority (late joiners included).
    net.set_weather(weather);
    // Bug №667: ships are built from the class registry (disk-first, built-in
    // frigate fallback), not by calling `create_default_frigate()` per ship —
    // one door from a class to a ship, with the JSON path live.
    let classes = load_ship_classes(config_path.parent()).context("ship classes")?;
    // MATCH-02: the initial roster and every later match go through the same
    // spawn door, so a restart cannot drift from the placement rules, the
    // interest registration or the static tables captured here.
    let mut ships: Vec<ShipEntry> =
        spawn_match_ships(&classes, &world, ship_count, &sim, &interest, &net)?;
    net.start();
    info!(
        "server listening on {} (match {}), ships={}",
        net.local_addr()?,
        net.match_id(),
        ships.len(),
    );

    // ---- the control door (stage 1 of `server-interface-plan.md`) ----
    // The snapshot is built once here and handed to the door; the loop
    // below writes through the same handle. `ctl` needs the address and the
    // token — the config's own file and the token file next to it.
    //
    // Stage 2 (А.2): the queue into the tick loop and the loop's shared
    // pieces (the redacted config behind a lock the reload application
    // writes, the action journal) are built here too, whether or not the
    // door exists — the reader side must exist for a drained queue even on
    // a doorless run.
    let local_addr = net
        .local_addr()
        .context("reading the game listener's address")?;
    let status_handle = StatusHandle::new(ServerStatus::starting(
        net.match_id().to_string(),
        local_addr.to_string(),
        local_addr.port(),
    ));
    // One roll for the whole match, so it is published once here rather than
    // recomputed per tick.
    status_handle.set_weather(&format!(
        "{:?} (force {:.2}, visibility {:.0} m)",
        weather.kind, weather.storm_force, weather.visibility
    ));
    let hub = EventHub::new();
    let (control_tx, mut control_rx) = tokio::sync::mpsc::channel::<ControlOrder>(QUEUE_CAP);
    let loop_redacted = Arc::new(RwLock::new(RedactedConfig {
        auth_token_set: wire_token_set,
        allow_unsigned: match_config.allow_unsigned,
        vote_kick: match_config.vote_kick.clone(),
        control: match_config.control.clone(),
        weather: match_config.weather.clone(),
    }));
    // The action journal is the door's own record (А.2 item 6): a doorless
    // run mutates nothing, so it writes no journal — opening one for every
    // `--control disabled` start would be a file nobody asked for.
    let actions: Option<ActionJournal> = if match_config.control.enabled {
        let actions_path = resolve_action_log_path(&config_path, &match_config.control);
        let journal = ActionJournal::open(&actions_path)
            .with_context(|| format!("opening the action journal {}", actions_path.display()))?;
        info!("control: action journal at {}", actions_path.display());
        Some(journal)
    } else {
        None
    };
    // The ban list (stage 3): loaded once, shared with the control door and
    // checked when every player connects. Even when the door is disabled the
    // list still exists so a connection can be refused at the door.
    let ban_path = resolve_ban_path(&config_path, &match_config.control);
    let ban_list = BanList::load(&ban_path)
        .with_context(|| format!("loading the ban list {}", ban_path.display()))?;
    info!(
        "control: ban list at {} — {} entr{}",
        ban_path.display(),
        ban_list.len(),
        if ban_list.len() == 1 { "y" } else { "ies" }
    );
    let loop_ban_list = Arc::new(RwLock::new(ban_list));

    let control_door: Option<ControlDoor> = if match_config.control.enabled {
        let token_path = resolve_token_path(&config_path, &match_config.control);
        let token =
            rfs_server::control::token::ensure_token_file(&token_path).with_context(|| {
                format!("preparing the control token file {}", token_path.display())
            })?;
        let env = ControlEnv {
            status: status_handle.clone(),
            ring: control_ring.clone(),
            config: loop_redacted.clone(),
            auth_token: wire_token.clone(),
            // SEC-04: the door and every connection share this live value;
            // `rotate_token` swaps it after the new file is written.
            token: Arc::new(RwLock::new(token)),
            token_path: token_path.clone(),
            ban_transaction: Arc::new(tokio::sync::Mutex::new(())),
            queue: control_tx,
            actions: actions
                .clone()
                .expect("the journal exists when the door does"),
            config_path: config_path.clone(),
            ban_list: loop_ban_list.clone(),
            ban_path,
        };
        let door = rfs_server::control::server::spawn(
            ControlSettings::from(&match_config.control),
            env,
            hub.clone(),
        )
        .await
        .context("starting the control door")?;
        info!(
            "control: door open on {} — status, perf, net, players, config, log, watch, say, kick, stop, reload, audit",
            door.local_addr
        );
        Some(door)
    } else {
        info!("control: the door is disabled in the config; this run serves no commands");
        // The door goes nowhere, nothing will ever be queued, and the
        // receiver below expects to see a closed channel rather than one
        // that silently never answers.
        drop(control_tx);
        None
    };
    // The handle's whole job is finished (the log line above). The receive
    // side of the connection feed lives in `hub` — the loop below publishes
    // to it whether or not the door was enabled — and the accept task keeps
    // the listener alive as long as the process runs. Dropping this clone
    // changes nothing at the door.
    drop(control_door);
    let started = std::time::Instant::now();
    let mut last_status_refresh = std::time::Instant::now();

    let mut tick_interval = tokio::time::interval(TICK_DURATION);
    tick_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    // Bug №610 (analysis 3.6.4, plan step 6): the loop below had no exit at
    // all, so Ctrl-C killed the process outright — `NetServer::stop()` existed,
    // disconnected every client with `ServerShutdown`, and was called from
    // tests only. In production that path was dead: a stopping server dropped
    // its UDP socket without a word, so every client saw a transport error
    // rather than a shutdown, and nothing logged that the match ended. The
    // signal is awaited once and reused, not re-registered every tick.
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);

    // Bug №614: `MissedTickBehavior::Skip` drops a late deadline silently, so
    // the loop now asks `TickCadence` how many it ran against how many were due
    // and reports the difference instead of leaving it to be inferred from a
    // `loop avg` that cannot tell "slow" from "never happened".
    let mut cadence = TickCadence::new();
    let tick_period = TICK_DURATION;

    let mut players: HashMap<u32, PlayerMeta> = HashMap::new();
    // Bug №783: watermark по input.tick per player/connection — устаревшие
    // входы отбрасываются (ack при отказе всё равно отдаётся).
    let mut input_watermark: HashMap<u32, u32> = HashMap::new();
    // Chat is one broadcast per line; bound it per connection (№1037).
    let mut chat_cooldown: HashMap<u32, u64> = HashMap::new();
    // Bug №783: the two throttle trackers for the flap hunt. `published_throttle`
    // watches the value the interest grid is handed (what ship_data.throttle on
    // the wire is built from); `input_reject` watches the accepted→rejected
    // transitions a client cannot see (its ack counter counts refusals too).
    // Both log on CHANGE only, so a steady fleet stays silent.
    let mut published_throttle: HashMap<EntityId, f32> = HashMap::new();
    let mut input_reject: HashMap<u32, bool> = HashMap::new();
    // Bug №630: shots that wait for their turret. Match-scoped state next to
    // the players map — the same kind of plumbing the projectile id counter is.
    let mut deferred_shots: Vec<DeferredShot> = Vec::new();
    // Owner decision (2026-10-19): VoteKick lives and its strength is
    // config-driven; the machine runs on the sim's own tick count.
    let mut vote_kick = VoteKickState::new(match_config.vote_kick.clone());
    let mut projectile_ids: HashSet<EntityId> = HashSet::new();
    // Plan §19.1: measure tick cost as bots scale up.
    let mut tick_time_sum = Duration::ZERO;
    let mut tick_time_max = Duration::ZERO;
    let mut tick_time_count = 0u64;
    // Bug №265: the whole iteration, not just the simulation step.
    let mut loop_time_sum = Duration::ZERO;
    let mut loop_time_max = Duration::ZERO;
    // Per-phase breakdown. "sim+sync" alone is a sum, and a sum cannot be
    // acted on: the three phases have completely different fixes, so guessing
    // which one dominates is how effort gets aimed at the wrong subsystem.
    let mut sim_time_sum = Duration::ZERO;
    let mut entity_sync_time_sum = Duration::ZERO;
    let mut interest_time_sum = Duration::ZERO;
    let mut broadcast_time_sum = Duration::ZERO;
    // Bug №273: the event drain sits between `loop_start` and `tick_start`, so
    // it was inside `loop avg` but outside all four measured phases. At 200 bots
    // that gap was 66 ms against a 33 ms budget while every measured phase read
    // under 2 ms — the loop was twice over budget and the report could not say
    // where. Guessing is how effort gets aimed at the wrong subsystem, so it is
    // measured like the rest.
    let mut event_drain_time_sum = Duration::ZERO;
    // Bug №266: publication rate, counted separately from the tick rate so the
    // two can be compared instead of assumed equal.
    let mut last_rounds = 0u64;
    let mut last_packets = 0u64;
    // Bug №710: first-full builds admitted out of the join queue per report
    // window, the same monoton-then-difference shape as the rounds above.
    // During a connect storm this shows the queue draining at the budget
    // rate (~4 per 33 ms-report); after the storm it flatlines, and a value
    // STUCK at zero while clients connected is the discovery path starving.
    let mut last_first_fulls = 0u64;
    // Bug №614: the skipped total is monotonic, so the per-report figure is the
    // difference against the last one. Same shape as the round/packet counters
    // above, which is why it reads the same way in the log.
    let mut last_skipped = 0u64;
    // The ran count is monotonic exactly like skipped: reporting the cumulative
    // number as "ran" made the second window claim every tick since start.
    let mut last_ran = 0u64;
    // `sent_deltas_by_layer` is cumulative too; the window figure the perf line
    // and PerfStatus publish is the difference against the previous report.
    let mut last_sent_by_layer: Vec<u64> = Vec::new();

    // ---- stage 2: the soft-stop state (А.2 item 2) ----
    // `Some` from the moment a queued `stop` named a wait: the loop counts
    // the announcement thresholds down on its own cadence, and the
    // empty-server rule ends the wait early. `stop 0` / an empty server at
    // dequeue never opens a StopState — they stop the same iteration.
    struct StopState {
        delay_s: u64,
        deadline: Instant,
        /// One bit per STOP_THRESHOLDS entry: a threshold announces once.
        fired: u8,
    }
    // The plan's 60/30/10 s announcements, at their crossings; a wait that
    // starts below a threshold never says it (`stop 30` never claims
    // "через 60 с").
    const STOP_THRESHOLDS: [u64; 3] = [60, 30, 10];
    let mut stopping: Option<StopState> = None;
    let stop_records = |actions: &Option<ActionJournal>, command: &str, outcome: &str| {
        if let Some(journal) = actions {
            journal.record("loop", command, outcome);
        }
    };

    // Stage 2: the snapshot started as `starting`; the loop's first act
    // marks it `running`. From here the state word moves only where the
    // loop means it (the stop order below) — `update_tick` stopped
    // re-asserting `running` every tick exactly so this word survives.
    status_handle.set_state("running");

    loop {
        // Bug №610: the shutdown signal is raced against the tick instead of
        // being awaited after it. Awaiting the tick first would mean a Ctrl-C
        // still waits out a whole 33 ms iteration before anything happens, and
        // on a busy tick — the case where stopping matters most — that is the
        // iteration that is already over budget.
        tokio::select! {
            _ = &mut shutdown => {
                info!("shutdown signal received; stopping the match");
                break;
            }
            deadline = tick_interval.tick() => {
                // Bug №614: the deadline is the interval's own, not `now()` — it
                // is the value that reveals the skips.
                cadence.observe(deadline, tick_period);
            }
        }

        // ---- stage 2: the control queue (А.2 item 1) ----
        // Drained at the START of a tick, before anything measured — the
        // same "commands execute between ticks" section 6.3 fixes. The door
        // gated these orders; the loop still owns the live state, so a race
        // against a disconnect or a second stop resolves idempotently here,
        // and every outcome lands in the journal.
        let mut stop_at_once = false;
        // MATCH-02: `end_match` and `restart_match` both stand up a fresh
        // match; the option makes them share one teardown/bring-up path so the
        // two can never drift, and carries the state the new match ends in so
        // a `start_match` queued after either one is not overwritten with
        // "waiting".
        let mut reset_requested: Option<(&'static str, &'static str)> = None;
        while let Ok(order) = control_rx.try_recv() {
            // The journal line pairs door and loop by identical text —
            // computed before the destructure consumes the order.
            let order_line = order.journal_line();
            if stopping.is_some() {
                // A stop is already running: the door refuses new changes,
                // a snapshot-raced duplicate lands here and is ignored —
                // visible in the journal, not silently lost.
                stop_records(&actions, &order_line, "ignored: a stop is already running");
                continue;
            }
            match order {
                ControlOrder::Say { text } => {
                    net.broadcast_event(GameEvent::Announcement { text });
                    stop_records(&actions, &order_line, "announced to every connected player");
                }
                ControlOrder::Kick {
                    connection_id,
                    reason,
                } => {
                    // The reason rides first, then the boot: both leave this
                    // socket in enqueue order. Delivery is best effort (the
                    // event path is unreliable by №272), so the outcome says
                    // when the reason could not be counted on; the journal
                    // carries it either way.
                    let player_text = if reason.trim().is_empty() {
                        "Вы исключены с сервера.".to_string()
                    } else {
                        format!("Вы исключены с сервера: {reason}")
                    };
                    let told = net.send_event_to(
                        connection_id,
                        GameEvent::Announcement { text: player_text },
                    );
                    let removed = net.disconnect_client(connection_id, DisconnectReason::Kicked);
                    let outcome = if removed {
                        if told {
                            "kicked; the reason was queued"
                        } else {
                            "kicked; the reason may not have arrived (the event path is unreliable)"
                        }
                    } else if told {
                        "the target was already gone; only the reason rode the wire"
                    } else {
                        "the target was already gone; nothing was removed"
                    };
                    stop_records(&actions, &order_line, outcome);
                }
                ControlOrder::Stop { delay_s } => {
                    // А.2 item 2: a stop on an empty server, or with no
                    // delay, stops this iteration; a wait opens the
                    // announcement machinery instead. Either way the state
                    // moves here, where the loop means it.
                    status_handle.set_state("stopping");
                    hub.publish(json!({
                        "event": "state",
                        "state": "stopping",
                        "text": format!("the server stops in {delay_s} s (0 = now)"),
                    }));
                    if players.is_empty() || delay_s == 0 {
                        stop_records(
                            &actions,
                            &order_line,
                            "stopping immediately (empty server or zero delay)",
                        );
                        net.broadcast_event(GameEvent::Announcement {
                            text: "Сервер останавливается.".into(),
                        });
                        stop_at_once = true;
                    } else {
                        stop_records(
                            &actions,
                            &order_line,
                            "waiting with announcements at 60/30/10 s",
                        );
                        let now = Instant::now();
                        let deadline = now.checked_add(Duration::from_secs(delay_s));
                        if let Some(deadline) = deadline {
                            stopping = Some(StopState {
                                delay_s,
                                deadline,
                                fired: 0,
                            });
                        } else {
                            // Never panic on `Instant + Duration` overflow.
                            // `parse_stop` caps user input; this guards platform `Instant`
                            // range anyway. Record honestly and stop rather than schedule.
                            stop_records(
                                &actions,
                                &order_line,
                                "stop deadline overflow; stopping immediately",
                            );
                            stop_at_once = true;
                        }
                    }
                }
                ControlOrder::ReloadVoteKick {
                    vote_kick: reloaded,
                } => {
                    // The only live-applyable section (А.2 item 5): the open
                    // vote keeps its tally, the next ballot counts under the
                    // new strength, and the door's `config` answer reads the
                    // RUNNING arrangement again through the shared lock.
                    vote_kick.apply_config(reloaded.clone());
                    loop_redacted.write().vote_kick = reloaded;
                    stop_records(
                        &actions,
                        &order_line,
                        "applied live; an open vote keeps its tally",
                    );
                }
                ControlOrder::Ban {
                    target: _,
                    reason: _reason,
                } => {
                    // Stage 3: the ban list file was already written by the
                    // door. Bug №975: a session that is connected right now
                    // must be dropped too, or the ban only bites on the next
                    // reconnect. The match runs on the host, not the exact
                    // `ip:port` the old code parsed: a ban target is usually the
                    // bare address, which never equals a live peer's endpoint.
                    let sessions: Vec<(u32, std::net::SocketAddr)> = players
                        .keys()
                        .filter_map(|connection_id| {
                            net.get_connection(*connection_id)
                                .map(|connection| (*connection_id, connection.addr))
                        })
                        .collect();
                    let mut live = false;
                    for connection_id in banned_connection_ids(sessions, &loop_ban_list.read()) {
                        live |= net.disconnect_client(connection_id, DisconnectReason::Banned);
                    }
                    stop_records(
                        &actions,
                        &order_line,
                        if live {
                            "queued; ban list file updated, live session disconnected, reconnect refused at connect"
                        } else {
                            "queued; ban list file updated, reconnect refused at connect"
                        },
                    );
                }
                ControlOrder::Unban { target: _target } => {
                    // Stage 3: the list file was already updated by the door.
                    // Nothing live to do — a reconnect is now allowed.
                    stop_records(
                        &actions,
                        &order_line,
                        "queued; removed from the ban list file",
                    );
                }
                ControlOrder::EndMatch => {
                    // Stage 4: announce the end, then MATCH-02 replaces the
                    // match in place. The "ending" word is published first so
                    // watchers see the transition; the reset below ends at
                    // "waiting", which is the state of the match that now
                    // exists. Clients are disconnected with `MatchEnded` (not
                    // `ServerShutdown`) and may reconnect into the new match.
                    status_handle.set_match_state("ending");
                    hub.publish(json!({
                        "event": "state",
                        "state": "ending",
                        "text": "the match is ending",
                    }));
                    net.broadcast_event(GameEvent::Announcement {
                        text: "Матч завершается.".into(),
                    });
                    reset_requested = Some(("waiting", "the match is waiting for players"));
                    stop_records(
                        &actions,
                        &order_line,
                        "queued; match ended for every client, a fresh match is being built",
                    );
                }
                ControlOrder::StartMatch => {
                    if reset_requested.is_some() {
                        // A reset earlier in this drain will publish its state
                        // after building the new match; the start that came
                        // after it is the state the new match ends in.
                        reset_requested = Some(("in_progress", "the match is in progress"));
                    } else {
                        status_handle.set_match_state("in_progress");
                        hub.publish(json!({
                            "event": "state",
                            "state": "in_progress",
                            "text": "the match is in progress",
                        }));
                    }
                    stop_records(&actions, &order_line, "queued; match is now in progress");
                }
                ControlOrder::RestartMatch => {
                    // No separate teardown here: the shared block after the
                    // queue does the same reset `EndMatch` uses.
                    reset_requested = Some(("waiting", "the match is waiting for players"));
                    stop_records(
                        &actions,
                        &order_line,
                        "queued; match reset to a fresh waiting match",
                    );
                }
            }
        }
        if let Some((next_state, next_text)) = reset_requested {
            // MATCH-02: the one teardown/bring-up path for `end_match` and
            // `restart_match`.
            //
            // The farewell goes out before the state it names is deleted:
            // `disconnect_all` queues one `Disconnect(MatchEnded)` per
            // connection and emits `ClientDisconnected`. The event drain later
            // in this same iteration sees a cleared players map, so its
            // despawn is the idempotent no-op it is designed to be.
            let old_match = net.match_id();
            net.disconnect_all(DisconnectReason::MatchEnded);
            reset_match(
                &mut sim,
                &net,
                &interest,
                &classes,
                &world,
                ship_count,
                &mut ships,
                &mut players,
            )
            .context("building the next match")?;
            // Match-scoped state that lives in the loop, not in the library:
            // it has to go with the match it belonged to, or match N+1 starts
            // with match N's watermarks, pending shots and vote.
            input_watermark.clear();
            input_reject.clear();
            chat_cooldown.clear();
            deferred_shots.clear();
            projectile_ids.clear();
            published_throttle.clear();
            // The rules the door last applied, not the file's first read: a
            // `reload` between matches must survive the reset (the same live
            // value `config` answers with).
            vote_kick = VoteKickState::new(loop_redacted.read().vote_kick.clone());
            // The status snapshot names the live match, not the one the door
            // saw at startup.
            status_handle.set_match_id(&net.match_id().to_string());
            status_handle.set_match_state(next_state);
            hub.publish(json!({
                "event": "state",
                "state": next_state,
                "text": next_text,
            }));
            info!(
                "match {old_match} ended; new match {} has {} ship(s)",
                net.match_id(),
                ships.len(),
            );
            stop_records(
                &actions,
                "match reset",
                "new match id, zero tick, fresh roster; clients were disconnected with MatchEnded",
            );
        }
        if stop_at_once {
            break;
        }
        if let Some(wait) = &mut stopping {
            let remaining = wait
                .deadline
                .saturating_duration_since(Instant::now())
                .as_secs();
            // The thresholds announce on their crossings. `stop 60` says
            // "через 60 с" on the first check (the wait just crossed into
            // that bracket); `stop 30` never claims a minute.
            for (index, threshold) in STOP_THRESHOLDS.iter().enumerate() {
                if wait.fired & (1_u8 << index) != 0 {
                    continue;
                }
                if wait.delay_s < *threshold {
                    continue;
                }
                if remaining <= *threshold {
                    wait.fired |= 1_u8 << index;
                    net.broadcast_event(GameEvent::Announcement {
                        text: format!("Сервер будет остановлен через {threshold} с"),
                    });
                    stop_records(
                        &actions,
                        &format!("stop {}", wait.delay_s),
                        &format!("announcement: {threshold} s left"),
                    );
                }
            }
            // The empty-server rule holds during the wait: whoever left was
            // the case for keeping it.
            if players.is_empty() {
                stop_records(
                    &actions,
                    &format!("stop {}", wait.delay_s),
                    "the server emptied; stopping at once",
                );
                break;
            }
            if remaining == 0 {
                stop_records(
                    &actions,
                    &format!("stop {}", wait.delay_s),
                    "the deadline passed; shutting down",
                );
                break;
            }
        }

        // Bug №265: the `perf:` line below starts its timer at `sim.tick()`,
        // which is AFTER the event drain and input handling above. So it timed
        // "sim+sync" at 0.7 ms while the loop only reached 23 Hz against a
        // 33.3 ms budget — the unmeasured half of the iteration was where the
        // time actually went, and the report made the server look four times
        // faster than it was. `loop_start` covers the whole iteration, and the
        // two numbers are now reported together so the gap is visible instead
        // of being invisible by construction.
        let loop_start = std::time::Instant::now();
        net.check_timeouts();

        while let Ok(event) = events.try_recv() {
            match event {
                ServerEvent::ClientConnected {
                    connection_id,
                    addr,
                    player_name,
                } => {
                    // Stage 3: refuse a banned address before the player is
                    // admitted — the ban survives restarts, so a reconnect
                    // after a ban is still refused.
                    if loop_ban_list.read().is_banned(&addr.to_string()) {
                        warn!("client {connection_id} from {addr} is banned; connection refused");
                        net.disconnect_client(connection_id, DisconnectReason::Banned);
                        continue;
                    }
                    info!("client {connection_id} connected from {addr}");
                    // The connection feed for `watch` subscriptions (plan
                    // 6.1): the hub serves whoever is watching, publishing
                    // to nobody costs nothing.
                    hub.publish(json!({
                        "event": "conn",
                        "what": "connected",
                        "id": connection_id,
                        "addr": addr.to_string(),
                    }));
                    // Bug №751 (at the wave acceptance of the №748-750
                    // fixes): the fair rotation may land a fresh connection
                    // on a hull the sim has already removed — a ship №57
                    // sank between the start and this connection. The old
                    // `if let Some` skipped the spawn SILENTLY: the client
                    // was admitted, received the world description, and was
                    // left with no player — no first full snapshot ever, and
                    // every input answered `accepted = false` from the
                    // resolve that could never be satisfied. One dead hull
                    // name-for-name cost exactly one starving bot per wave
                    // (machine link, 2026-11-06: ships 14 → 19/20 live;
                    // ships 13 → 17/20). The rule №160 already runs for
                    // EXISTING players applies to the NEW connection too:
                    // walk the roster onward from the fair slot onto the
                    // first living hull; when no hull survives at all, the
                    // honest answer is a disconnect with a reason, never a
                    // silent skip.
                    let roster: Vec<EntityId> = ships.iter().map(|e| e.id).collect();
                    let target = target_ship_for_connection(&roster, connection_id, &sim);
                    match target {
                        Some(entity_id) => {
                            let ship = sim
                                .get_ship(entity_id)
                                .expect("the roster walk just confirmed it lives");
                            players.insert(
                                connection_id,
                                spawn_player(&net, &ship, connection_id, &player_name),
                            );
                        }
                        None => {
                            warn!(
                                "client {connection_id} connected but no living ship remains; \
                                 the connection is dropped with a reason"
                            );
                            net.disconnect_client(connection_id, DisconnectReason::Error);
                        }
                    }
                }
                ServerEvent::ClientDisconnected {
                    connection_id,
                    reason,
                } => {
                    info!("client {connection_id} disconnected");
                    hub.publish(json!({
                        "event": "conn",
                        "what": "disconnected",
                        "id": connection_id,
                        "reason": format!("{reason:?}"),
                    }));
                    input_watermark.remove(&connection_id);
                    input_reject.remove(&connection_id);
                    chat_cooldown.remove(&connection_id);
                    despawn_player(&sim, &net, connection_id, &mut players);
                }
                ServerEvent::ClientTimeout { connection_id } => {
                    info!("client {connection_id} timed out");
                    hub.publish(json!({
                        "event": "conn",
                        "what": "timeout",
                        "id": connection_id,
                    }));
                    input_watermark.remove(&connection_id);
                    input_reject.remove(&connection_id);
                    chat_cooldown.remove(&connection_id);
                    despawn_player(&sim, &net, connection_id, &mut players);
                }
                ServerEvent::ClientInput {
                    connection_id,
                    input,
                } => {
                    // Bug №82/#71: echo back the client's own input.tick so its
                    // pending map can be keyed by the same value, and always
                    // answer - reject with a negative ack when the client is
                    // unknown or the input is stale, so pending inputs cannot grow forever.
                    // Bug №783: watermark по input.tick per player/connection —
                    // устаревшие/дублирующие входы отбрасываются, ack при отказе отдаётся.
                    // Stage I: u32::MAX is a poison value, not a tick. Letting
                    // it into the watermark makes every later input look stale
                    // for the life of the connection. Refuse it, but still ack
                    // so the client's pending map does not grow forever.
                    let poisoned_tick = input.tick == u32::MAX;
                    let stale = !poisoned_tick
                        && input_watermark
                            .get(&connection_id)
                            .is_some_and(|&last| input.tick <= last);
                    // STATION-01: a dead crew member has no hands on the
                    // wheel. The death flag is set when the hull starts
                    // sinking and cleared by the fresh meta a respawn builds.
                    let dead = players.get(&connection_id).is_some_and(|meta| !meta.alive);
                    let accepted = if poisoned_tick || stale || dead {
                        false
                    } else {
                        match resolve_input_target(&players, &sim, connection_id) {
                            Some((player_id, ship)) => {
                                apply_input(&sim, &ship, player_id, &input);
                                input_watermark.insert(connection_id, input.tick);
                                true
                            }
                            None => false,
                        }
                    };
                    if input_reject.get(&connection_id).copied() != Some(accepted) {
                        input_reject.insert(connection_id, accepted);
                        if !accepted {
                            if poisoned_tick {
                                info!(
                                    "input rejected (poison tick): connection {connection_id} claimed u32::MAX; ack still flows"
                                );
                            } else if stale {
                                info!(
                                    "input rejected (stale): connection {connection_id} tick {} <= watermark; ack still flows",
                                    input.tick
                                );
                            } else if dead {
                                info!(
                                    "input rejected (dead): connection {connection_id} crew member is dead; ack still flows"
                                );
                            } else {
                                info!(
                                    "input rejected: connection {connection_id} has no resolvable \\
                                     target (input tick {}); the ack still flows, so the client's \\
                                     counter cannot see this",
                                    input.tick
                                );
                            }
                        }
                    }
                    net.send_input_ack(
                        connection_id,
                        InputAckPacket {
                            tick: input.tick,
                            accepted,
                        },
                    );
                }
                ServerEvent::ClientCommand {
                    connection_id,
                    command,
                } => {
                    // Bug №701: a player asking to respawn is by definition
                    // standing on nothing (№57 took the wreck out) or on a
                    // hull that is no longer operational. Both the per-ship
                    // answers below are wrong for that request — "ship not
                    // ready" refuses a legal command outright, and steering a
                    // listing wreck is a nonsense target — so the command
                    // routes to its glue first, exactly like VoteKick does.
                    if let ServerCommand::Respawn { .. } = &command.command {
                        handle_respawn(&net, &sim, connection_id, &command, &mut players);
                    } else if players.get(&connection_id).is_some_and(|meta| !meta.alive) {
                        // STATION-01: everything except Respawn is refused for
                        // a crew member whose hull has started to sink. The
                        // ack names the state instead of a misleading "ship
                        // not ready" or "station not found".
                        net.send_command_ack(
                            connection_id,
                            command.command_id,
                            false,
                            Some("player is dead".into()),
                        );
                    } else {
                        if matches!(&command.command, ServerCommand::ChatMessage { .. }) {
                            let now = sim.tick_now().0;
                            if !chat_allowed(
                                chat_cooldown.get(&connection_id).copied(),
                                now,
                                CHAT_COOLDOWN_TICKS,
                            ) {
                                net.send_command_ack(
                                    connection_id,
                                    command.command_id,
                                    false,
                                    Some("chat is rate-limited".into()),
                                );
                                continue;
                            }
                            // The cooldown starts with the attempt, like the
                            // repair window: a refused line still costs it.
                            chat_cooldown.insert(connection_id, now);
                        }
                        let actor = players
                            .get(&connection_id)
                            .map(|m| (m.ship_id, m.player_entity_id));
                        match actor.and_then(|(ship_id, _)| sim.get_ship(ship_id)) {
                            Some(ship) => {
                                let player_id = players
                                    .get(&connection_id)
                                    .map(|m| m.player_entity_id)
                                    .unwrap_or(EntityId::nil());
                                // VoteKick reads server-wide state (net, the players
                                // map) the per-ship command translator does not see,
                                // so it is routed here directly; everything else
                                // keeps the per-ship path.
                                if let ServerCommand::VoteKick { .. } = &command.command {
                                    handle_vote_kick(
                                        &net,
                                        &sim,
                                        connection_id,
                                        player_id,
                                        &command,
                                        &mut vote_kick,
                                        &mut players,
                                    );
                                } else {
                                    handle_command(
                                        &net,
                                        &sim,
                                        &ship,
                                        connection_id,
                                        player_id,
                                        &mut deferred_shots,
                                        &command,
                                    );
                                }
                            }
                            None => {
                                net.send_command_ack(
                                    connection_id,
                                    command.command_id,
                                    false,
                                    Some("ship not ready".into()),
                                );
                            }
                        }
                    }
                }
                ServerEvent::Error {
                    connection_id,
                    error,
                } => {
                    // Diagnostics used to fall into `_ => {}`: a failed send
                    // or a malformed datagram vanished from the operator's
                    // log entirely.
                    match connection_id {
                        Some(connection_id) => {
                            warn!("client {connection_id} error: {error}");
                        }
                        None => warn!("server error: {error}"),
                    }
                }
                _ => {}
            }
        }
        let event_drain_done = std::time::Instant::now();

        let tick_start = std::time::Instant::now();
        let result = sim.tick();
        let sim_done = std::time::Instant::now();
        // Bug №630: deferred shots resolve right after the tick's slew step
        // and before the entity sync, so a shell whose turret arrived during
        // this tick is part of this tick's published state, not the next
        // one's.
        resolve_deferred_shots(&sim, &mut deferred_shots);
        // VoteKick expiry rides the simulation's tick count for the same
        // reason the deferred shots do: a skipped cadence deadline must not
        // shorten either window (№614). An expired vote is logged, not lost
        // silently.
        if let Some(target) = vote_kick.resolve() {
            info!(
                "vote-kick against player {:?} expired with no verdict",
                target.0
            );
        }
        let entity_sync_start = sim_done;

        // Bug №160: a ship that sank was removed from the sim, but its crew
        // stayed orphaned in the players map — their meta pointed at a ship
        // that no longer exists, so inputs were rejected and the ghost player
        // entity lingered in the interest grid forever. Respawn them on a
        // live ship (or drop them when none is left).
        if !players.is_empty() {
            let orphaned: Vec<(u32, PlayerMeta)> = players
                .iter()
                .filter(|(_, m)| sim.get_ship(m.ship_id).is_none())
                .map(|(cid, m)| (*cid, m.clone()))
                .collect();
            if !orphaned.is_empty() {
                let live_ships: Vec<EntityId> = ships
                    .iter()
                    .map(|e| e.id)
                    .filter(|id| hull_is_available(&sim, *id))
                    .collect();
                for (cid, meta) in orphaned {
                    net.remove_player(cid, meta.player_entity_id);
                    if live_ships.is_empty() {
                        players.remove(&cid);
                    } else {
                        let idx = cid as usize % live_ships.len();
                        if let Some(ship) = sim.get_ship(live_ships[idx]) {
                            players.insert(cid, spawn_player(&net, &ship, cid, &meta.name));
                        }
                    }
                }
            }
        }

        for entry in &ships {
            let Some(ship) = sim.get_ship(entry.id) else {
                continue;
            };
            let state = ship.get_state();
            // Bug №783: publish tracker — change-only (see the declaration by
            // the players map). The reading here is exactly what the wire's
            // ship_data.throttle is built from, so a flap the client sees must
            // appear here first, or nowhere.
            let previous = published_throttle.insert(entry.id, state.throttle);
            if previous.is_none_or(|p| (p - state.throttle).abs() > f32::EPSILON) {
                // Debug: a change-only trace is still per-tick hot-path noise.
                debug!(
                    "throttle published: ship {:?} {:?} -> {:+.3} (tick {})",
                    entry.id.0, previous, state.throttle, result.tick.0
                );
            }
            let ship_entity = entry.tracked.ship_entity(
                &state,
                sim.ship_position_exact(entry.id).unwrap_or_else(|| {
                    rfs_core::world_position::WorldPosition::from_vec3(state.transform.position)
                }),
            );
            for compartment in ship_entity.compartments.iter() {
                interest.update_compartment(compartment.clone());
            }
            for station in ship_entity.stations.iter() {
                interest.update_station(station.clone());
            }
            net.add_entity_to_interest(ship_entity);

            for (connection_id, meta) in players.iter().filter(|(_, m)| m.ship_id == entry.id) {
                let occupied_station = state
                    .station_states
                    .iter()
                    .find(|(_, s)| s.occupant == Some(meta.player_entity_id))
                    .map(|(id, _)| *id);
                let transform = Transform::new(
                    ship.local_to_world(meta.spawn_local),
                    Quatf::IDENTITY,
                    Vec3f::ONE,
                );
                // The interest snapshot is the only player replication there
                // is: it must publish the meta's real state, not a hardcoded
                // healthy standing figure. A dead crew member (hull sinking)
                // is drawn dead at zero health until a respawn builds the
                // fresh meta.
                let (posture, health) = meta.replicated_vitals();
                let updated = PlayerEntity {
                    entity_id: meta.player_entity_id,
                    player_id: *connection_id,
                    name: meta.name.clone(),
                    team: 0,
                    transform,
                    velocity: state.velocity,
                    posture,
                    health,
                    max_health: 100.0,
                    stamina: 100.0,
                    max_stamina: 100.0,
                    current_station: occupied_station,
                    current_ship: Some(entry.id),
                    input_sequence: 0,
                    last_acknowledged_tick: result.tick.0 as u32,
                };
                interest.update_player(updated);
            }
        }

        // Bug №605: `remove_entity_from_interest` existed but had zero callers,
        // so a ship the sim had already dropped (sunk, removed) stayed in the
        // interest grids — and therefore in every player's visible set —
        // forever and was replicated every tick as a ghost. Take the hull and
        // its compartments and stations out as soon as the simulation no
        // longer knows the ship. Players on it were already respawned/dropped
        // just above, so this pass only clears the wreckage.
        for entry in &ships {
            if sim.get_ship(entry.id).is_some() {
                continue;
            }
            let compartments: Vec<EntityId> = entry.tracked.compartments.keys().copied().collect();
            let stations: Vec<EntityId> = entry.tracked.stations.keys().copied().collect();
            net.remove_entity_from_interest(entry.id, &compartments, &stations);
        }

        let mut next_ids: HashSet<EntityId> = HashSet::new();
        for projectile in sim.get_active_projectiles() {
            let entity = ProjectileEntity {
                entity_id: projectile.entity_id,
                projectile_type: projectile.projectile_type,
                position: projectile.position,
                position_exact: projectile.position_exact,
                velocity: projectile.velocity,
                spawn_tick: projectile.spawn_tick.0 as u32,
                lifetime: projectile.lifetime,
                max_lifetime: projectile.max_lifetime,
                owner: projectile.owner,
                weapon: projectile.weapon,
                damage: projectile.damage,
                penetration: projectile.penetration,
                explosion_radius: projectile.explosion_radius,
                has_exploded: false,
            };
            if projectile_ids.contains(&projectile.entity_id) {
                interest.update_projectile(entity);
            } else {
                interest.add_projectile(entity);
            }
            next_ids.insert(projectile.entity_id);
        }
        for removed in projectile_ids.difference(&next_ids) {
            interest.remove_projectile(*removed);
        }
        projectile_ids = next_ids;

        let entity_sync_done = std::time::Instant::now();

        interest.update_all_interests(result.tick.0);
        let interest_done = std::time::Instant::now();

        for event in &result.events {
            if let SimGameEvent::ShipSinkingStarted { ship } = event {
                // Bug №701: one `PlayerDied` per crew member, right beside the
                // world-visible sinking event. The deaths are a fact of this
                // tick; any later `Respawn` command rebinds AFTER they were
                // broadcast, so ordering here is what a respawned player's
                // client can rely on.
                broadcast_player_deaths(&net, &mut players, *ship);
            }
            net.broadcast_event(core_game_event(event));
        }
        let broadcast_done = std::time::Instant::now();

        // Bug №268: publish the simulation tick LAST, once every piece of this
        // tick's state is in the interest manager (entities, projectiles,
        // recomputed interest sets, events). The send loop reads this value and
        // stamps every packet with it, so a snapshot claiming to be tick N is
        // always built from state that is at least tick N.
        //
        // It used to keep its own counter and advance it at a steady 30 Hz
        // regardless of the simulation. Under load the main loop overran the
        // 33 ms budget, `MissedTickBehavior::Skip` dropped simulation ticks
        // silently, and clients were told the world had advanced ~5x further
        // than it had. Publishing here makes the two impossible to disagree.
        net.publish_tick(result.tick);

        // Per-phase accounting: the single "sim+sync" number hid whether the
        // cost was the simulation, the interest rebuild or the event
        // broadcast, and a wrong guess here sends the next fix at the wrong
        // subsystem.
        sim_time_sum += sim_done.duration_since(tick_start);
        entity_sync_time_sum += entity_sync_done.duration_since(entity_sync_start);
        interest_time_sum += interest_done.duration_since(entity_sync_done);
        // Bug №273: the drain belongs with the other phases — see the note on
        // `event_drain_time_sum`.
        event_drain_time_sum += event_drain_done.duration_since(loop_start);
        broadcast_time_sum += broadcast_done.duration_since(interest_done);

        let elapsed = tick_start.elapsed();
        let loop_elapsed = loop_start.elapsed();
        tick_time_sum += elapsed;
        tick_time_max = tick_time_max.max(elapsed);
        loop_time_sum += loop_elapsed;
        loop_time_max = loop_time_max.max(loop_elapsed);
        tick_time_count += 1;
        if result.tick.0.is_multiple_of(150) {
            let avg_ms = tick_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            let loop_avg_ms = loop_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            let sim_ms = sim_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            let entity_sync_ms =
                entity_sync_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            let interest_ms = interest_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            let broadcast_ms = broadcast_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            // Bug №273: the previously unmeasured half of the iteration.
            let event_drain_ms =
                event_drain_time_sum.as_secs_f64() * 1000.0 / tick_time_count as f64;
            let stats = interest.stats();
            // Bug №266: publication rate, counted apart from the tick rate so
            // the two can be compared instead of assumed equal. A round that
            // emits nothing is counted too — from the client it is
            // indistinguishable from a round that never happened.
            let (rounds, packets) = net.snapshot_totals();
            // Bug №175: sent deltas per layer. A low CLIENT-side per-layer count
            // has two possible causes, and only this distinguishes them: the
            // server diffed an unchanged layer to nothing, or the client dropped
            // something that was sent. The net counter is cumulative, so the
            // window figure is the per-layer difference (a raw copy made the
            // second report look like the whole run happened in one window).
            let sent_by_layer_now = net.sent_deltas_by_layer();
            let sent_by_layer = window_sent_deltas(&sent_by_layer_now, &mut last_sent_by_layer);
            let first_fulls = net.first_fulls_built();
            let first_fulls_delta =
                first_fulls.saturating_sub(std::mem::replace(&mut last_first_fulls, first_fulls));
            let rounds_delta = rounds.saturating_sub(std::mem::replace(&mut last_rounds, rounds));
            let packets_delta =
                packets.saturating_sub(std::mem::replace(&mut last_packets, packets));
            // Bug №614: the skipped count is reported next to the average, not
            // instead of it. `loop avg` over budget says the iteration was slow;
            // it cannot say whether the missing ticks were slow or skipped, and
            // those two have different fixes.
            let ran_this_report = cadence.ran().saturating_sub(last_ran);
            last_ran = cadence.ran();
            let skipped_this_report = cadence.skipped().saturating_sub(last_skipped);
            last_skipped = cadence.skipped();
            info!(
                "perf: tick={} sim+sync avg={:.2}ms max={:.2}ms | phases events={event_drain_ms:.2}ms sim={sim_ms:.2}ms entity_sync={entity_sync_ms:.2}ms interest={interest_ms:.2}ms broadcast={broadcast_ms:.2}ms | loop avg={loop_avg_ms:.2}ms max={:.2}ms budget={:.2}ms | ticks ran={ran_this_report} skipped={skipped_this_report} | publish rounds={rounds_delta} packets={packets_delta} rounds_per_tick={:.2} packets_per_round={:.2} sent_deltas_by_layer={sent_by_layer:?} first_fulls={first_fulls_delta} ships={} players={} entities={{ships:{},players:{},stations:{},compartments:{},projectiles:{}}} ws_mb={:.1}",
                result.tick.0,
                avg_ms,
                tick_time_max.as_secs_f64() * 1000.0,
                loop_time_max.as_secs_f64() * 1000.0,
                TICK_DURATION_MS as f64,
                rounds_delta as f64 / tick_time_count.max(1) as f64,
                packets_delta as f64 / rounds_delta.max(1) as f64,
                ships.len(),
                players.len(),
                stats.ships,
                stats.players,
                stats.stations,
                stats.compartments,
                stats.projectiles,
                working_set_mb(),
            );
            if skipped_this_report > 0 {
                // Bug №614: `MissedTickBehavior::Skip` drops these by
                // definition. Until now the only trace was an average over
                // budget, which reads the same whether the loop was slow or the
                // ticks were never run — and a server quietly at 23 Hz against a
                // 30 Hz contract looks like a network fault from every client.
                warn!(
                    "perf: {skipped_this_report} tick(s) skipped in {} ticks — the loop is not \
                     keeping up with its own budget, and clients cannot observe ticks that \
                     were never published",
                    ran_this_report,
                );
            }
            // A shell that hit a rock leaves no trace anywhere else: obstacle
            // health is not modelled, and the projectile is gone from the entity
            // list by the time this line runs. Without a running count, a map
            // full of asteroids swallows every shot aimed at one and the log looks
            // identical to a world where nothing was ever fired.
            if sim.obstacle_hits() > 0 {
                info!(
                    "map: {} projectile(s) spent on obstacles",
                    sim.obstacle_hits()
                );
            }
            if (rounds_delta as f64 / tick_time_count.max(1) as f64) < 0.95 {
                // A client cannot learn about a tick the server never published,
                // so this is the server-side half of an observed-tick shortfall
                // that would otherwise look like client or network loss.
                warn!(
                    "perf: only {rounds_delta} snapshot rounds for {} ticks; clients cannot \
                     observe ticks that were never published",
                    tick_time_count,
                );
            }
            if loop_avg_ms > TICK_DURATION_MS as f64 {
                // Stated plainly, because a `perf:` line that reports 0.7 ms
                // while the loop misses its budget is how this stayed hidden.
                // Name the dominant phase explicitly: the phases are measured
                // separately, so the message can point at one subsystem instead
                // of listing every candidate and leaving the reader to guess.
                // Bug №273: `events` participates in the comparison, because it was
                // the dominant cost while being excluded from it — every phase
                // it is compared against read under 2 ms while the loop was
                // twice over budget, and the warning named `sim`.
                let phases = [
                    ("events", event_drain_ms),
                    ("sim", sim_ms),
                    ("entity_sync", entity_sync_ms),
                    ("interest", interest_ms),
                    ("broadcast", broadcast_ms),
                ];
                let (dominant, dominant_ms) = *phases
                    .iter()
                    .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
                    .expect("phase list is never empty");
                warn!(
                    "perf: the whole tick iteration averages {loop_avg_ms:.2}ms against a \
                     {budget:.2}ms budget; dominant phase is {dominant} at {dominant_ms:.2}ms \
                     (events={event_drain_ms:.2}ms sim={sim_ms:.2}ms \
                     entity_sync={entity_sync_ms:.2}ms interest={interest_ms:.2}ms \
                     broadcast={broadcast_ms:.2}ms)",
                    budget = TICK_DURATION_MS as f64,
                );
            }
            // The same numbers the `perf:` line above just printed, as data
            // the control door serves: the panel and the log cannot change
            // their minds about what the last window measured, because both
            // read this window once.
            status_handle.publish_perf(
                PerfStatus {
                    sim_sync_avg_ms: avg_ms,
                    sim_sync_max_ms: tick_time_max.as_secs_f64() * 1000.0,
                    phase_events_ms: event_drain_ms,
                    phase_sim_ms: sim_ms,
                    phase_entity_sync_ms: entity_sync_ms,
                    phase_interest_ms: interest_ms,
                    phase_broadcast_ms: broadcast_ms,
                    loop_avg_ms,
                    loop_max_ms: loop_time_max.as_secs_f64() * 1000.0,
                    budget_ms: TICK_DURATION_MS as f64,
                    ticks_ran: ran_this_report,
                    ticks_skipped_cumulative: cadence.skipped(),
                    window_ticks: tick_time_count,
                    window_rounds: rounds_delta,
                    window_packets: packets_delta,
                    rounds_per_tick: rounds_delta as f64 / tick_time_count.max(1) as f64,
                    packets_per_round: packets_delta as f64 / rounds_delta.max(1) as f64,
                    window_sent_deltas_by_layer: sent_by_layer.clone(),
                    window_first_fulls: first_fulls_delta,
                    working_set_mb: working_set_mb(),
                },
                EntitiesStatus {
                    ships: stats.ships,
                    players: stats.players,
                    stations: stats.stations,
                    compartments: stats.compartments,
                    projectiles: stats.projectiles,
                },
            );
            tick_time_sum = Duration::ZERO;
            tick_time_max = Duration::ZERO;
            loop_time_sum = Duration::ZERO;
            loop_time_max = Duration::ZERO;
            // Bug №270: these four were missing from this reset, so the sums
            // kept accumulating across every report while `tick_time_count`
            // below restarted each time. The per-phase averages are computed as
            // sum / count, so from the second report on they read N times too
            // high and keep growing — the `dominant phase ... at {ms}ms`
            // warning named the right phase with a number that meant nothing,
            // two fields away from a correct `loop avg`. Reset them with the
            // others or the per-phase breakdown is worse than no breakdown.
            sim_time_sum = Duration::ZERO;
            entity_sync_time_sum = Duration::ZERO;
            interest_time_sum = Duration::ZERO;
            broadcast_time_sum = Duration::ZERO;
            // Bug №273: same reset requirement, same reason — added with the
            // measurement so the two cannot drift apart.
            event_drain_time_sum = Duration::ZERO;
            tick_time_count = 0;
        }

        // The cheap status numbers, every tick (plan А.1 item 3): the tick
        // counter, uptime and the two counts are the values the `status`
        // command names first. They are copied from values the loop already
        // holds — no new computation sits between one tick's end and the
        // next one's start.
        // The roster keeps a hull until the match resets, so its length counts
        // sunk ships too. `ships` in the status answer means hulls still
        // fighting, the same availability rule the spawn path uses.
        let operational_ships = operational_ship_count(&sim, ships.iter().map(|entry| &entry.id));
        status_handle.update_tick(
            result.tick.0,
            started.elapsed().as_secs(),
            players.len(),
            operational_ships,
        );
        // Once a second, and never inside a measured phase: the net half
        // and the player listing cost an iterator walk, and that walk must
        // not sit between two accumulators the `perf:` window averages
        // over. `refresh_world` updates net + players + connection count
        // together, so a reader cannot catch the halves disagreeing.
        if last_status_refresh.elapsed() >= Duration::from_secs(1) {
            last_status_refresh = std::time::Instant::now();
            status_handle.refresh_world(
                net_status_snapshot(&net),
                player_list_snapshot(&net, &players),
                net.connection_count(),
            );
        }
    }

    // Bug №610: `stop()` was only ever called from tests, so the one line that
    // disconnects clients with a `ServerShutdown` reason and closes the socket
    // cleanly never ran in a real server. Falling off the end of `main` without
    // it means every client sees a transport error instead of a shutdown, and
    // the match's end leaves no trace in the log. The graceful variant also
    // gives the outbox a window to actually deliver the farewells.
    net.stop_gracefully().await;
    info!("match stopped after {} ships", ships.len());
    Ok(())
}

#[cfg(test)]
mod match_sea_tests {
    //! Stage III / 6.3 + 6.4: the server must hand the tick the authored sea
    //! and the net layer the same weather's detection horizon. The tick applies
    //! the weather itself; installing an already-scaled spectrum put the hull
    //! two storm gains away from the surface the client draws, while every unit
    //! test around `WeatherState::ocean` still passed. The horizon is the other
    //! half of the same authority: a storm must shorten what replication shows.

    use super::*;

    #[test]
    fn a_live_match_applies_the_weather_to_the_sea_once() {
        let storm = WeatherState {
            storm_force: 0.9,
            wind_speed: 27.0,
            precipitation: 0.9,
            fog: 0.5,
            ..WeatherState::calm()
        };
        let mut sim = TickSystem::new();
        install_match_sea(&mut sim, storm);

        assert_eq!(
            sim.ocean().cloned(),
            Some(OceanSpec::default()),
            "the tick was given a pre-scaled sea"
        );
        let once = storm.sanitized().ocean(&OceanSpec::default());
        assert_eq!(
            sim.effective_ocean(),
            Some(once.clone()),
            "the authoritative sea is not the one the client draws"
        );
        let twice = storm.sanitized().ocean(&once);
        assert_ne!(
            sim.effective_ocean(),
            Some(twice),
            "the test cannot tell one application from two"
        );
    }

    #[test]
    fn a_storm_shrinks_the_live_detection_horizon() {
        let default = InterestConfig::default();
        let calm = match_interest_config(WeatherState::calm());
        let storm_weather = WeatherState {
            storm_force: 0.9,
            wind_speed: 27.0,
            precipitation: 0.9,
            fog: 0.5,
            ..WeatherState::calm()
        }
        .sanitized();
        let storm = match_interest_config(storm_weather);

        assert_eq!(calm.ship_radius, default.ship_radius);
        assert_eq!(
            storm.ship_radius,
            storm_weather.detection_range(default.ship_radius),
            "the network horizon must be the weather's answer, not a second scale"
        );
        assert!(
            storm.ship_radius < calm.ship_radius,
            "a storm cannot leave detection range unchanged"
        );
        assert_eq!(
            storm.projectiles_radius, default.projectiles_radius,
            "only the detection horizon follows the weather"
        );
    }
}

#[cfg(test)]
mod spawn_target_tests {
    //! Bug №751: a connection whose fair slot names a hull the sim already
    //! removed (№57 sank it) must not silently skip the spawn — that was
    //! the admitted-but-playerless starve: no first full snapshot, every
    //! input answered `accepted = false`. The roster walk guarantees a
    //! living hull when one exists and names `None` only when none does.
    //!
    //! "Living" is `is_operational`, not "present": a sinking wreck stays in
    //! the sim until the match resets, and seating a player on it is the same
    //! starvation with a different cause.

    use super::*;
    use rfs_damage::damage::DamageSystem;
    use rfs_server::match_::{SHIP_ID, SHIP_ID_STRIDE};
    use rfs_ship::ship::{Ship, ShipConfig};

    fn roster(n: u64) -> Vec<EntityId> {
        (0..n)
            .map(|i| EntityId::new(SHIP_ID + i * SHIP_ID_STRIDE))
            .collect()
    }

    fn sim_with(ships: &[EntityId]) -> TickSystem {
        let sim = TickSystem::new();
        for id in ships {
            sim.add_ship(Ship::new(
                ShipConfig::default(),
                *id,
                Arc::new(DamageSystem::new()),
            ));
        }
        sim
    }

    fn sink(sim: &TickSystem, id: EntityId) {
        let ship = sim.get_ship(id).expect("the hull exists");
        let mut state = ship.get_state();
        state.is_sinking = true;
        ship.apply_state(state);
    }

    #[test]
    fn a_connection_lands_on_its_fair_slot_while_every_ship_lives() {
        let ships = roster(4);
        let sim = sim_with(&ships);
        // The fair rotation kept: connection 6 of 4 ships → slot 2, not slot 0.
        let target = target_ship_for_connection(&ships, 6, &sim);
        assert_eq!(target, Some(ships[2]), "6 % 4 = 2 is the fair slot");
    }

    #[test]
    fn a_sunk_fair_slot_moves_the_connection_to_the_next_living_hull() {
        let ships = roster(4);
        let sim = sim_with(&ships);
        sink(&sim, ships[1]);
        let target = target_ship_for_connection(&ships, 1, &sim);
        assert_eq!(
            target,
            Some(ships[2]),
            "the walk moves onward from the fair slot onto the first living hull"
        );
    }

    /// The hull is still `get_ship`-able, so a presence check would hand it
    /// out; operational is the rule.
    #[test]
    fn a_sinking_hull_is_skipped_even_though_the_sim_still_has_it() {
        let ships = roster(2);
        let sim = sim_with(&ships);
        sink(&sim, ships[0]);
        assert!(
            sim.get_ship(ships[0]).is_some(),
            "a sinking hull is still present"
        );
        assert!(!hull_is_available(&sim, ships[0]));
        assert_eq!(target_ship_for_connection(&ships, 0, &sim), Some(ships[1]));
    }

    #[test]
    fn the_walk_wraps_around_the_end_of_the_roster() {
        let ships = roster(4);
        let sim = sim_with(&ships);
        sink(&sim, ships[3]);
        // Connection 11 → fair slot 3 (sunk); walking on wraps to slot 0.
        let target = target_ship_for_connection(&ships, 11, &sim);
        assert_eq!(target, Some(ships[0]), "the walk wraps to the roster head");
    }

    #[test]
    fn every_dead_hull_names_none_instead_of_guessing() {
        let ships = roster(3);
        let sim = sim_with(&ships);
        for id in &ships {
            sink(&sim, *id);
        }
        let target = target_ship_for_connection(&ships, 1, &sim);
        assert_eq!(
            target, None,
            "no living hull anywhere is the honest dead end, not a silent skip"
        );
    }

    #[test]
    fn an_empty_roster_is_none_not_a_panic() {
        let empty: Vec<EntityId> = Vec::new();
        let sim = sim_with(&[]);
        assert_eq!(target_ship_for_connection(&empty, 1, &sim), None);
    }

    /// The live-disconnect half of a ban: a session on `ip:port` must match a
    /// ban typed as the bare address (and the other way around), while an
    /// unrelated host stays connected.
    #[test]
    fn a_ban_drops_the_live_session_on_the_same_host() {
        let mut list = BanList::default();
        list.ban("10.1.2.3".into(), "test".into(), "console".into());
        let sessions = vec![
            (7u32, "10.1.2.3:5555".parse().expect("an address")),
            (8u32, "10.1.2.4:5555".parse().expect("an address")),
        ];
        assert_eq!(banned_connection_ids(sessions, &list), vec![7]);

        let mut list = BanList::default();
        list.ban("10.1.2.3:7777".into(), "test".into(), "console".into());
        assert_eq!(
            banned_connection_ids(
                vec![(9u32, "10.1.2.3:5555".parse().expect("an address"))],
                &list
            ),
            vec![9],
            "the stored port is ephemeral; the host is the identity"
        );
    }
}

#[cfg(test)]
mod status_source_tests {
    //! Bug №353: the status answer must carry window figures and fighting
    //! hulls, not run totals and the whole roster. `publish_perf` only copies
    //! what the loop computed, so the computation itself is what these pin.

    use super::*;
    use rfs_damage::damage::DamageSystem;
    use rfs_ship::ship::{Ship, ShipConfig};

    #[test]
    fn the_per_layer_figure_is_the_window_not_the_running_total() {
        let mut last = Vec::new();
        assert_eq!(
            window_sent_deltas(&[10, 20, 30], &mut last),
            vec![10, 20, 30]
        );
        assert_eq!(
            window_sent_deltas(&[15, 20, 35], &mut last),
            vec![5, 0, 5],
            "the second report repeated the running total instead of the window"
        );
        // A layer list that grows between windows keeps the old baseline.
        assert_eq!(
            window_sent_deltas(&[16, 21, 35, 4], &mut last),
            vec![1, 1, 0, 4]
        );
    }

    #[test]
    fn the_status_ship_count_is_the_operational_hulls_not_the_roster() {
        let sim = TickSystem::new();
        let living = EntityId::new(100);
        let sinking = EntityId::new(101);
        for id in [living, sinking] {
            sim.add_ship(Ship::new(
                ShipConfig::default(),
                id,
                Arc::new(DamageSystem::new()),
            ));
        }
        let wreck = sim.get_ship(sinking).expect("the hull exists");
        let mut state = wreck.get_state();
        state.is_sinking = true;
        wreck.apply_state(state);

        let roster = [living, sinking];
        assert_eq!(
            operational_ship_count(&sim, roster.iter()),
            1,
            "a sinking hull is still in the roster, but it is not fighting"
        );
        assert_eq!(roster.len(), 2, "the roster really did keep both hulls");
    }
}
