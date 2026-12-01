use anyhow::Result;
use rfs_core::packet::{InputActions, InputPacket, ServerCommand};
use rfs_core::time::FIXED_DT;
use rfs_net::*;
use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;
use tracing::{info, warn};

/// STATION-02: how long a bot holds one post before swapping, in server ticks
/// (30 Hz). Eight seconds each way keeps the fleet sailing and shooting half
/// the time apiece without flapping station commands onto the reliable channel.
const STATION_SWITCH_TICKS: u64 = 240;

// Plan №19.1: bot harness, no render. Many bot clients spread across ships,
// measuring server tick cost and per-client traffic as bots scale 20 -> 200.
struct BotReport {
    connected: bool,
    state_updates: u64,
    last_entities: usize,
    sent: u64,
    acks: u64,
    errors: u64,
    /// Bug №175: a `ServerFull` rejection is a legitimate measurement outcome,
    /// not a fault — the harness is there to find the connection ceiling. It
    /// is counted separately so `errors` stays meaningful.
    rejected_server_full: u64,
    rejected_other: u64,
    events_dropped: u64,
    bw_in_bps: f64,
    bw_out_bps: f64,
    server_tick: u64,
    /// Latency samples in milliseconds.
    ///
    /// `NetClient::rtt()` has existed all along; the harness never called it, so
    /// a "stress test" produced a bandwidth number and no latency at all, while
    /// latency is the first thing the plan asks for.
    rtt_samples_ms: Vec<f64>,
    /// The first server tick this bot ever saw, and the number of times the
    /// observed tick moved.
    ///
    /// A single end-of-run tick cannot answer "did the server keep up": a server
    /// that stalled at tick 40 and one that ran to tick 600 both report a number,
    /// and only the second is healthy. `tick_advances == 0` is a stalled server.
    first_tick: Option<u64>,
    tick_advances: u64,
    /// Bug №266 part (б): how many published ticks this bot never observed.
    ///
    /// A jump from tick N to N+k means k-1 published numbers arrived too late
    /// for the receiver loop or never at all: counting the jump as one
    /// advance hides them, and leaving them out of the report is exactly the
    /// "silent mismatch" the record forbids. This is the client-side half of
    /// the split; compare with the server's `rounds_per_tick`/`packets_per_round`.
    missed_tick_publishes: u64,
    /// Bug №267 (A): resync requests this bot put on the wire after a stall.
    /// Non-zero next to `stalled_deltas` shows the healing ask is live.
    resync_requests: u64,
    /// Bug №699: whether the one-off world description reached this bot, and
    /// how many structures it named. This is a connection event, not a stream
    /// property, so it is counted in the same row as the connections.
    has_map: bool,
    map_obstacles: u64,
    /// Wall-clock seconds the bot was connected and sampling, so the observed
    /// tick rate can be compared against the nominal one.
    observed_secs: f64,
    /// Packets this bot received and sent, for comparison against the server's
    /// own `packets_per_round`.
    ///
    /// Bug №266: the server publishes a snapshot round every tick and emits
    /// roughly one packet per client, but clients observed only ~20 tick
    /// advances per second against the server's 30. Whether packets are lost on
    /// the wire or pile up unread on the client is the difference between a
    /// network problem and a receive-loop problem, and only the received count
    /// tells them apart. `BandwidthStats` already keeps it.
    rx_packets: u64,
    tx_packets: u64,
    /// Bug #267: deltas this bot dropped for base mismatch. Each one stalls its
    /// layer until the next resync, so this is the direct measure of how much
    /// of the tick stream the client actually missed.
    stalled_deltas: u64,
    /// Bug #267 follow-up: deltas dropped purely as stale/out-of-order (tick
    /// already applied). Base-mismatch measured zero, so this is the other
    /// candidate for the gap between server 30 Hz and the observed ~20 Hz.
    stale_deltas: u64,
    /// Base-mismatch drops split per layer. The total alone cannot tell one
    /// busy layer apart from every layer stalling briefly, and the two have
    /// different causes.
    stalls_by_layer: Vec<u64>,
    /// Last tick applied per layer. Both drop counters are zero, so the gap is
    /// about which layers carry data, not about loss. This makes that visible.
    layers: [u64; LAYER_COUNT],
    /// Bug №175: deltas APPLIED, counted at the apply site.
    ///
    /// This is the honest delivery figure, and it is reported next to
    /// `state_updates` precisely because the two disagree. `state_updates`
    /// counts reads of the coalescing `latest_state` slot, so it under-reads
    /// whenever several layers land in one server tick — measured on the real
    /// harness, 1 bot reported 6.10 Hz this way while its layers had reached
    /// the server's own tick with zero stalls. Reading one number as
    /// "throughput" when it is really "consumption rate" is what produced the
    /// false conclusions about the 200-bot wall.
    applied_deltas: u64,
    /// Bug №175: the same, per layer, so a slow layer is distinguishable from a
    /// slow consumer.
    applied_deltas_by_layer: Vec<u64>,
}

impl BotReport {
    /// Bug №72: a refused connection is a MEASURED outcome, not an error, and
    /// it must be counted separately from the other refusals — a server that
    /// answered `ServerFull` is behaving correctly, and a summary that mixes
    /// the two hides the difference.
    ///
    /// Returns whether the refusal was `ServerFull` (the caller logs that one
    /// as a result, the rest as a failure).
    fn note_rejection(&mut self, reason: &rfs_core::packet::ConnectRejectReason) -> bool {
        match reason {
            rfs_core::packet::ConnectRejectReason::ServerFull => {
                self.rejected_server_full += 1;
                true
            }
            _ => {
                self.rejected_other += 1;
                false
            }
        }
    }
}

/// Bug №175: what the bot learned about the world from one snapshot.
///
/// A bot that only sends symmetric input leaves the world unchanged: ships
/// barely move, so layer 0 emits a delta every 2 ticks at best, and layer 2 —
/// players ride the ship through `local_to_world` — barely moves either.
/// Measured: layer 2 sent 155 deltas in 30 s where its 1-tick interval implies
/// ~900. The run then measures an idle world, not a loaded one, and every
/// conclusion drawn from it is about a system doing nothing.
///
/// So the bot has to actually fight. This walks the three links a real client
/// would walk to pick a post: the player's `current_ship` names the ship, the
/// ship's `stations` list names its stations, and each station's `station_type`
/// says what it is. It also picks a target ship to aim at, because a gun
/// firing into empty water produces no ballistics, no collision and no damage —
/// the entire combat path stays unexercised.
#[derive(Default)]
struct WorldView {
    /// A Gun station on the bot's own ship, if it found one.
    gun: Option<rfs_core::entity::EntityId>,
    /// A Helm station on the bot's own ship. STATION-02: only the helm
    /// occupant may steer, so the bot has to take the wheel to sail.
    helm: Option<rfs_core::entity::EntityId>,
    /// Whether the bot is sitting in that gun right now.
    at_gun: bool,
    /// Whether the bot is sitting at the helm right now.
    at_helm: bool,
    /// Position of an enemy ship to aim at, if any is in sight.
    target: Option<rfs_core::math::Vec3f>,
}

fn scan_world(snapshot: &Snapshot, connection_id: Option<u32>) -> WorldView {
    let me = match connection_id {
        Some(id) => id,
        None => return WorldView::default(),
    };

    let my_ship = snapshot
        .entities
        .iter()
        .find(|e| {
            e.player_data
                .as_ref()
                .map(|p| p.player_id == me)
                .unwrap_or(false)
        })
        .and_then(|e| e.player_data.as_ref())
        .and_then(|p| p.current_ship);

    let my_ship = match my_ship {
        Some(ship) => ship,
        None => return WorldView::default(),
    };

    let stations = snapshot
        .entities
        .iter()
        .find(|e| e.entity_id == my_ship)
        .and_then(|e| e.ship_data.as_ref())
        .map(|s| s.stations.clone())
        .unwrap_or_default();

    let gun = stations.iter().copied().find(|sid| {
        snapshot
            .entities
            .iter()
            .find(|e| e.entity_id == *sid)
            .and_then(|e| e.station_data.as_ref())
            .map(|s| s.station_type == rfs_core::packet::StationType::Gun)
            .unwrap_or(false)
    });

    let helm = stations.iter().copied().find(|sid| {
        snapshot
            .entities
            .iter()
            .find(|e| e.entity_id == *sid)
            .and_then(|e| e.station_data.as_ref())
            .map(|s| s.station_type == rfs_core::packet::StationType::Helm)
            .unwrap_or(false)
    });

    let my_station = snapshot
        .entities
        .iter()
        .find(|e| {
            e.player_data
                .as_ref()
                .map(|p| p.player_id == me)
                .unwrap_or(false)
        })
        .and_then(|e| e.player_data.as_ref())
        .and_then(|p| p.current_station);

    let at_gun = gun == my_station;
    let at_helm = helm == my_station;

    // Aim at the nearest OTHER ship. Cycling is unnecessary: the ships are
    // static in this scenario, so the nearest one stays the nearest one, and a
    // moving turret is itself load on layer 1.
    let my_pos = snapshot
        .entities
        .iter()
        .find(|e| e.entity_id == my_ship)
        .map(|e| e.transform.position);

    let target = my_pos.and_then(|from| {
        snapshot
            .entities
            .iter()
            .filter(|e| e.ship_data.is_some() && e.entity_id != my_ship)
            .map(|e| e.transform.position)
            .min_by(|a, b| {
                let da = (*a - from).length_squared();
                let db = (*b - from).length_squared();
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
    });

    WorldView {
        gun,
        helm,
        at_gun,
        at_helm,
        target,
    }
}

async fn run_bot(
    id: usize,
    server_addr: std::net::SocketAddr,
    duration: Duration,
    auth_token: Option<String>,
    connected_now: Arc<AtomicUsize>,
    updates_total: Arc<AtomicU64>,
    rejected_server_full: Arc<AtomicUsize>,
) -> BotReport {
    let mut report = BotReport {
        connected: false,
        state_updates: 0,
        last_entities: 0,
        sent: 0,
        acks: 0,
        errors: 0,
        rejected_server_full: 0,
        rejected_other: 0,
        events_dropped: 0,
        bw_in_bps: 0.0,
        bw_out_bps: 0.0,
        server_tick: 0,
        rtt_samples_ms: Vec::new(),
        first_tick: None,
        tick_advances: 0,
        missed_tick_publishes: 0,
        resync_requests: 0,
        has_map: false,
        map_obstacles: 0,
        observed_secs: 0.0,
        rx_packets: 0,
        tx_packets: 0,
        stalled_deltas: 0,
        stale_deltas: 0,
        stalls_by_layer: vec![0; LAYER_COUNT],
        layers: [0; LAYER_COUNT],
        // Bug №175: read from the client at report time.
        applied_deltas: 0,
        applied_deltas_by_layer: vec![0; LAYER_COUNT],
    };

    let client = match NetClient::new(ClientConfig {
        server_addr,
        player_name: format!("bot-{id}"),
        // Bug №700: bots must speak the same dialect the server was started
        // with; without the flag they run the unsigned one and connect only
        // to an unkeyed server.
        auth_token,
        ..ClientConfig::default()
    })
    .await
    {
        Ok(client) => client,
        Err(e) => {
            warn!("bot-{id} bind failed: {e}");
            report.errors += 1;
            return report;
        }
    };
    let mut events = match client.get_event_receiver() {
        Some(rx) => rx,
        None => return report,
    };
    client.connect();

    let start = Instant::now();
    let mut rtt_measured = false;
    let mut tick: u32 = 0;
    let mut last_server_tick: u64 = u64::MAX;
    let mut live_entities: HashSet<rfs_core::entity::EntityId> = HashSet::new();
    // Bug №175: load realism. See `scan_world` for why a bot that only sends
    // symmetric input measures an idle world.
    let mut world = WorldView::default();
    // STATION-02: only the helm occupant may steer and only the gun occupant
    // may fire, so a bot parked at one post for the whole run would exercise
    // half the paths and stop sailing. The bot alternates posts; this cooldown
    // throttles the switch so one unlucky round trip cannot flood the reliable
    // channel with station commands every tick.
    let mut station_cooldown: u32 = 0;
    let mut fire_cooldown: u32 = 0;

    loop {
        if start.elapsed() >= duration {
            break;
        }
        // Bug №175: 16 ms gave ~62 input packets per second against a 30 Hz
        // server, so the bots injected input at twice the simulation rate and
        // the measurement was of the wrong thing. Drain at 120 Hz and only
        // emit input when the server actually advanced a tick.
        tokio::time::sleep(Duration::from_millis(8)).await;

        while let Ok(event) = events.try_recv() {
            match event {
                ClientEvent::Connected { .. } => {
                    report.connected = true;
                    connected_now.fetch_add(1, Ordering::Relaxed);
                }
                ClientEvent::Disconnected { reason } => {
                    warn!("bot-{id} disconnected: {reason:?}");
                    client.disconnect(reason);
                    connected_now.fetch_sub(1, Ordering::Relaxed);
                    report.connected = false;
                    return finish(client, report, live_entities.len());
                }
                ClientEvent::ConnectionFailed { reason } => {
                    // Bug №175: a full server is a result, not an error.
                    // Bug №72: the refusal is COUNTED, so the summary can say
                    // how much of the requested fleet the server refused
                    // instead of quietly dividing by the bots that made it
                    // through.
                    if report.note_rejection(&reason) {
                        rejected_server_full.fetch_add(1, Ordering::Relaxed);
                        info!("bot-{id} rejected: server full");
                    } else {
                        warn!("bot-{id} connection failed: {reason:?}");
                    }
                    return report;
                }
                ClientEvent::StateUpdate { snapshot } => {
                    report.state_updates += 1;
                    updates_total.fetch_add(1, Ordering::Relaxed);
                    report.last_entities = snapshot.entities.len() + snapshot.projectiles.len();
                    live_entities.clear();
                    live_entities.extend(snapshot.entities.iter().map(|e| e.entity_id));
                    live_entities.extend(snapshot.projectiles.iter().map(|p| p.entity_id));
                    // Bug №175: re-scan on every state. The world changes as
                    // ships move and guns get occupied, and the bot needs the
                    // current gun and a current target to be worth anything.
                    world = scan_world(&snapshot, client.connection_id());
                }
                ClientEvent::EntityUpdate { entity_id, .. } => {
                    live_entities.insert(entity_id);
                }
                ClientEvent::EntityRemoved { entity_id } => {
                    live_entities.remove(&entity_id);
                }
                ClientEvent::ProjectileUpdate { projectile_id, .. } => {
                    live_entities.insert(projectile_id);
                }
                ClientEvent::ProjectileRemoved { projectile_id } => {
                    live_entities.remove(&projectile_id);
                }
                ClientEvent::InputAck { accepted, .. } => {
                    report.acks += 1;
                    if !accepted {
                        report.errors += 1;
                    }
                }
                ClientEvent::Error { .. } => {
                    report.errors += 1;
                }
                // The client starts with a placeholder RTT of 100 ms and only
                // replaces it once a heartbeat comes back. Sampling before that
                // records the placeholder, and with a long heartbeat interval
                // those placeholders dominate the tail — which is exactly what a
                // first run showed: p95, p99 and max all pinned at 100 ms.
                ClientEvent::RttUpdate { .. } => {
                    rtt_measured = true;
                }
                _ => {}
            }
        }

        // Bug №175: the client coalesces full snapshots, so the newest one sits
        // in a slot rather than the queue. Drain it here, or the harness would
        // under-count state updates by exactly the amount the client merged.
        if let Some(ClientEvent::StateUpdate { snapshot }) = client.take_latest_state() {
            report.state_updates += 1;
            updates_total.fetch_add(1, Ordering::Relaxed);
            report.last_entities = snapshot.entities.len() + snapshot.projectiles.len();
            live_entities.clear();
            live_entities.extend(snapshot.entities.iter().map(|e| e.entity_id));
            live_entities.extend(snapshot.projectiles.iter().map(|p| p.entity_id));
        }
        report.events_dropped = client.events_dropped();

        if client.is_connected() {
            // Bug №175: send one input per SERVER tick, not per harness
            // iteration. The loop runs at 120 Hz and the server simulates at
            // 30 Hz, so gating on the observed tick is what makes the offered
            // load match the simulation rate.
            let server_tick = client.server_tick().0;
            if server_tick != last_server_tick {
                last_server_tick = server_tick;
                // Per-bot phase offset so inputs differ across the fleet.
                let phase = (tick as f32) * 0.05 + id as f32 * 0.7;

                // Bug №175: asymmetric throttle. `phase.sin() * 0.6` averaged to
                // zero, so ships barely moved — and a ship that does not move
                // produces almost no deltas: layer 0 is on a 2-tick interval and
                // layer 2 rides the ship, so both went nearly silent. Measured:
                // layer 2 sent 155 deltas in 30 s where its 1-tick interval
                // implies ~900. Biasing the throttle positive makes the ship
                // actually sail, which is what loads layers 0 and 2.
                let throttle = (0.55 + 0.45 * phase.sin()).clamp(0.0, 1.0);

                let input = InputPacket {
                    tick,
                    delta_time: FIXED_DT,
                    move_forward: throttle,
                    move_right: (phase * 0.5).cos() * 0.3,
                    move_up: 0.0,
                    yaw: 0.0,
                    pitch: 0.0,
                    roll: 0.0,
                    actions: InputActions::NONE,
                    station_interaction: None,
                    // Bug №216: send_input stamps the real session; the bot
                    // only fills the movement itself.
                    session: 0,
                };
                client.send_input(input);
                report.sent += 1;
                tick = tick.wrapping_add(1);

                // Bug №175 → STATION-02: move between the helm and the gun.
                // The server now lets only the helm occupant steer, so a bot
                // that never takes the wheel sends throttle into a void and
                // the fleet stops moving — killing layers 0 and 2. Alternating
                // keeps both the sailing and the combat paths loaded.
                //
                // Occupancy is confirmed by the server echoing `current_station`
                // back (see `scan_world`), so the bot never assumes a move
                // landed. A refused/failed switch retries after the cooldown.
                if station_cooldown == 0 {
                    let want_gun = (server_tick / STATION_SWITCH_TICKS) % 2 == 1;
                    let desired = if want_gun { world.gun } else { world.helm };
                    let current = if world.at_gun {
                        world.gun
                    } else if world.at_helm {
                        world.helm
                    } else {
                        None
                    };
                    if desired.is_some() && desired != current {
                        // One post per player: leave the current seat before
                        // asking for the next one. Nothing to leave when the
                        // bot is between posts already.
                        if current.is_some() {
                            client.send_command(ServerCommand::ExitStation {
                                player: rfs_core::entity::EntityId::nil(),
                            });
                        }
                        if let Some(station) = desired {
                            // The server ignores this field: `EnterStation`
                            // occupies with the AUTHENTICATED connection's
                            // player id, never with the client-supplied one
                            // (spoofable). Nil is the honest value.
                            client.send_command(ServerCommand::EnterStation {
                                player: rfs_core::entity::EntityId::nil(),
                                station,
                            });
                        }
                        station_cooldown = 8;
                    }
                } else {
                    station_cooldown -= 1;
                }

                // Bug №175: fire at an enemy ship. This is what loads layer 3
                // (projectiles), ballistics, collision and damage — the whole
                // combat path. A gun firing into empty water exercises none of
                // it. `FireWeapon` also slews the turret to the target, so the
                // shot can actually land.
                //
                // Gated to ~7.5 shots/s per bot: the gun's own cooldown gates
                // the real rate, and 200 bots at 30 Hz would otherwise put
                // 6000 commands/s on the reliable channel for no extra load.
                if world.at_gun {
                    if fire_cooldown == 0 {
                        fire_cooldown = 4;
                        if let (Some(gun), Some(target)) = (world.gun, world.target) {
                            client.send_command(ServerCommand::FireWeapon {
                                station: gun,
                                target_pos: Some(target),
                            });
                        }
                    } else {
                        fire_cooldown -= 1;
                    }
                }
            }
        }

        // Latency and tick-number delivery, sampled alongside the input load.
        //
        // Both values are read from the client, which already tracks them; the
        // harness simply never asked, so a run could not answer "is the network
        // holding" or "is the server keeping up". Sampling is per harness
        // iteration and cheap, and the RTT list is bounded by the run length.
        if client.is_connected() {
            record_tick_observation(&mut report, client.server_tick().0);
            if rtt_measured {
                report
                    .rtt_samples_ms
                    .push(client.rtt().as_secs_f64() * 1000.0);
            }
            report.observed_secs = start.elapsed().as_secs_f64();
        }
    }

    finish(client, report, live_entities.len())
}

/// Bug №266 part (б): the shared counting path for "what did this bot see".
///
/// The first observation only anchors the tick; every later one counts a
/// single advance, and a jump of more than one counts the ticks the bot never
/// observed into `missed_tick_publishes` — those numbers were published and
/// lost or arrived too late for the receiver loop, and the jump-as-one-advance
/// framing used to hide them.
fn record_tick_observation(report: &mut BotReport, observed: u64) {
    if report.first_tick.is_none() {
        report.first_tick = Some(observed);
        report.server_tick = observed;
        return;
    }
    if observed == report.server_tick {
        return;
    }
    report.tick_advances += 1;
    if observed > report.server_tick {
        let hop = observed - report.server_tick;
        if hop > 1 {
            report.missed_tick_publishes += hop - 1;
        }
    }
    report.server_tick = observed;
}

fn finish(client: NetClient, mut report: BotReport, live: usize) -> BotReport {
    let stats = client.bandwidth_stats();
    report.bw_in_bps = stats.received_bps;
    report.bw_out_bps = stats.sent_bps;
    // Bug #266: the packet counts, not just the byte rates.
    report.rx_packets = stats.received_packets_total;
    report.tx_packets = stats.sent_packets_total;
    report.stalled_deltas = client.base_mismatch_drops();
    report.stale_deltas = client.stale_delta_drops();
    // Bug №267 (A): how many immediate-healing asks went out.
    report.resync_requests = client.resync_requests_sent();
    report.stalls_by_layer = client.base_mismatch_drops_by_layer();
    report.layers = client.applied_layer_ticks();
    // Bug №175: the honest delivery figure, read alongside `state_updates`.
    // If the two disagree sharply, the gap is coalescing in the state slot,
    // not loss on the wire.
    report.applied_deltas = client.applied_delta_count();
    report.applied_deltas_by_layer = client.applied_delta_count_by_layer();
    // Bug №699: read before shutdown — after it the description may already
    // be gone with the client.
    report.has_map = client.map_description().is_some();
    report.map_obstacles = client
        .map_description()
        .map(|d| d.obstacles.len() as u64)
        .unwrap_or(0);
    report.server_tick = client.server_tick().0;
    report.last_entities = report.last_entities.max(live);
    // Bug №175: capture backpressure before the client goes away.
    report.events_dropped = client.events_dropped();
    // Clean shutdown: abort recv/send tasks so the runtime can exit,
    // and let the server release the player immediately (not via timeout).
    client.disconnect(rfs_core::packet::DisconnectReason::ClientQuit);
    report
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env().add_directive("info".parse()?),
        )
        .init();

    let args: Vec<String> = std::env::args().collect();
    let server_addr = args
        .get(1)
        .map(|s| s.as_str())
        .unwrap_or("127.0.0.1:7777")
        .parse()?;
    let bots = args
        .get(2)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(20)
        .clamp(1, 1000);
    let duration = Duration::from_secs(
        args.get(3)
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(20),
    );

    info!(
        "stress: {bots} bots -> {server_addr} for {}s{}",
        duration.as_secs(),
        if args.get(4).map(|s| !s.is_empty()).unwrap_or(false) {
            " with an auth token"
        } else {
            " without an auth token (unsigned dialect)"
        }
    );

    let auth_token = args.get(4).cloned().filter(|s| !s.is_empty());

    let connected_now = Arc::new(AtomicUsize::new(0));
    let updates_total = Arc::new(AtomicU64::new(0));
    // Bug №175: ServerFull is measured, not an error.
    let rejected_server_full = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(bots);
    for id in 0..bots {
        let addr = server_addr;
        let connected = connected_now.clone();
        let updates = updates_total.clone();
        let full = rejected_server_full.clone();
        handles.push(tokio::spawn(run_bot(
            id,
            addr,
            duration,
            auth_token.clone(),
            connected,
            updates,
            full,
        )));
        // Stagger connects so the accept path isn't hit by a SYN-like burst.
        tokio::time::sleep(Duration::from_millis(15)).await;
        if id % 20 == 0 {
            info!(
                "stress progress: launched {}/{bots}, connected={}",
                id + 1,
                connected_now.load(Ordering::Relaxed)
            );
        }
    }

    let deadline = Instant::now() + duration + Duration::from_secs(10);
    let mut reports = Vec::with_capacity(bots);
    for (i, handle) in handles.into_iter().enumerate() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let abort = handle.abort_handle();
        match tokio::time::timeout(remaining, handle).await {
            Ok(Ok(report)) => reports.push(report),
            Ok(Err(e)) => warn!("bot task panicked: {e}"),
            Err(_) => {
                abort.abort();
                warn!("bot task {i} timed out and was aborted");
            }
        }
    }

    let connected_peak = reports.iter().filter(|r| r.connected).count();
    let updates: u64 = reports.iter().map(|r| r.state_updates).sum();
    let sent: u64 = reports.iter().map(|r| r.sent).sum();
    let acks: u64 = reports.iter().map(|r| r.acks).sum();
    let errors: u64 = reports.iter().map(|r| r.errors).sum();
    let rejected_full: u64 = reports.iter().map(|r| r.rejected_server_full).sum();
    let rejected_other: u64 = reports.iter().map(|r| r.rejected_other).sum();
    let dropped: u64 = reports.iter().map(|r| r.events_dropped).sum();
    let entities: usize = reports.iter().map(|r| r.last_entities).sum();
    let bw_in: f64 = reports.iter().map(|r| r.bw_in_bps).sum();
    let bw_out: f64 = reports.iter().map(|r| r.bw_out_bps).sum();
    // Bug №72: the denominator is the number of bots that were ASKED for, not
    // the number that happened to produce a report. A server that refuses
    // connections (ServerFull) must not make the per-bot figures look better
    // than they are — the refused bots are part of the requested fleet.
    let n = bots.max(1);
    let reports_collected = reports.len();
    // The two numbers the plan actually asks for.
    //
    // Latency: every bot's RTT samples pooled into one list, so a percentile is
    // over the whole run rather than over a per-bot average — an average of
    // averages hides exactly the tail the plan is looking for.
    let mut all_rtt: Vec<f64> = reports
        .iter()
        .flat_map(|r| r.rtt_samples_ms.clone())
        .collect();
    all_rtt.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let percentile = |p: f64| -> f64 {
        if all_rtt.is_empty() {
            return 0.0;
        }
        let idx = ((all_rtt.len() as f64 - 1.0) * p).round() as usize;
        all_rtt[idx.min(all_rtt.len() - 1)]
    };
    let rtt_mean = if all_rtt.is_empty() {
        0.0
    } else {
        all_rtt.iter().sum::<f64>() / all_rtt.len() as f64
    };

    // Tick-number delivery — renamed from "convergence" (plan item: the
    // metric measures how the client's observed tick number advanced, i.e.
    // whether tick numbers arrived, not whether the simulation converged;
    // the old name overclaimed).
    // A bot saw a live server if the tick it observed actually moved during
    // the run. `tick_advances == 0` means the server's tick never changed for
    // that client, whatever the final number happens to be.
    let live_bots = reports.iter().filter(|r| r.tick_advances > 0).count();
    let stalled_bots = reports
        .iter()
        .filter(|r| r.connected && r.tick_advances == 0)
        .count();
    let ticks_advanced: u64 = reports.iter().map(|r| r.tick_advances).sum();
    let observed_secs: f64 = reports.iter().map(|r| r.observed_secs).sum();
    let observed_hz = if observed_secs > 0.0 {
        ticks_advanced as f64 / observed_secs
    } else {
        0.0
    };
    // Per-bot rate against the nominal one: one shared figure would let a
    // handful of fast bots hide a crowd of stalled ones.
    let per_bot_hz: Vec<f64> = reports
        .iter()
        .filter(|r| r.observed_secs > 0.0 && r.tick_advances > 0)
        .map(|r| r.tick_advances as f64 / r.observed_secs)
        .collect();
    let per_bot_sorted = {
        let mut v = per_bot_hz.clone();
        v.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        v
    };
    let per_bot_p05 = per_bot_sorted.first().copied().unwrap_or(0.0);
    let per_bot_p50 = if per_bot_sorted.is_empty() {
        0.0
    } else {
        per_bot_sorted[per_bot_sorted.len() / 2]
    };
    // Bug №175: the cross-check that was previously computed and thrown away.
    // `updates_total` is maintained by every bot as events arrive, so the sum
    // of per-bot reports must match it; a mismatch means the harness lost
    // events somewhere and the numbers above cannot be trusted.
    let cross_checked = updates_total.load(Ordering::Relaxed);
    if cross_checked != updates {
        warn!(
            "stress: event accounting mismatch — updates_total={cross_checked} \
             but per-bot sum={updates}; some events were dropped or coalesced"
        );
    }
    if dropped > 0 {
        warn!("stress: {dropped} client events were dropped (bounded queue full)");
    }
    info!(
        "stress summary: bots={bots} reports_collected={reports_collected} connected_at_end={connected_peak} \
         state_updates={updates} avg_entities_per_bot={:.1} sent={sent} acks={acks} errors={errors} \
         rejected_server_full={rejected_full} rejected_other={rejected_other} events_dropped={dropped} \
         bw_in_total={:.1}KB/s bw_out_total={:.1}KB/s bw_in_per_bot={:.1}KB/s",
        per_requested_bot(entities as f64, bots),
        bw_in / 1024.0,
        bw_out / 1024.0,
        per_requested_bot(bw_in / 1024.0, bots),
    );
    info!(
        "stress network: rtt_mean={rtt_mean:.2}ms p50={:.2}ms p95={:.2}ms p99={:.2}ms max={:.2}ms samples={}",
        percentile(0.50),
        percentile(0.95),
        percentile(0.99),
        all_rtt.last().copied().unwrap_or(0.0),
        all_rtt.len(),
    );
    info!(
        "stress tick_delivery: live_bots={live_bots}/{bots} stalled_bots={stalled_bots} \
         ticks_advanced={ticks_advanced} observed_hz_aggregate={observed_hz:.2} \
         per_bot_hz_p05={per_bot_p05:.2} per_bot_hz_p50={per_bot_p50:.2} nominal_hz={}",
        rfs_core::time::TICK_RATE as f32,
    );
    // Bug #267: the client-apply rate, from events actually delivered to the
    // harness, not from the harness's own sampling loop (that loop is starved
    // under 30-bot load and under-reads the server). If this is ~30 while
    // observed_hz is ~20, the observed_hz gap is the sampling loop, not the
    // network.
    let updates: u64 = reports.iter().map(|r| r.state_updates).sum();
    let update_hz = updates as f64 / observed_secs;
    info!(
        "stress applied: state_updates_total={updates} state_updates_hz_aggregate={update_hz:.2}",
    );

    // Bug №175: the same figure measured where the deltas are actually applied,
    // next to the coalesced one above.
    //
    // `state_updates` counts reads of a single overwrite slot, so when several
    // layers land in one server tick they collapse into one observation. It is
    // a consumption rate, not a delivery rate. Reporting only the former is
    // what made a healthy 1-bot client look like it delivered 6 Hz, and it is
    // why the two numbers must never be compared against each other or against
    // the server's tick rate as if they measured the same thing.
    let applied_deltas: u64 = reports.iter().map(|r| r.applied_deltas).sum();
    let applied_deltas_hz = if observed_secs > 0.0 {
        applied_deltas as f64 / observed_secs
    } else {
        0.0
    };
    let applied_by_layer: Vec<u64> = (0..LAYER_COUNT)
        .map(|l| {
            reports
                .iter()
                .map(|r| r.applied_deltas_by_layer.get(l).copied().unwrap_or(0))
                .sum()
        })
        .collect();
    info!(
        "stress delivery: applied_deltas_total={applied_deltas} applied_deltas_hz={applied_deltas_hz:.2} \
         by_layer={applied_by_layer:?} (state_updates_hz={update_hz:.2} is a COALESCED consumption \
         rate, not delivery — see bug №175)",
    );
    // Name the discrepancy rather than leaving two numbers side by side.
    if applied_deltas > 0 && (updates as f64) < applied_deltas as f64 * 0.8 {
        warn!(
            "stress: state_updates ({updates}) is well below applied_deltas ({applied_deltas}) — \
             the state slot coalesced updates. Read applied_deltas_hz={applied_deltas_hz:.2} as the \
             delivery rate; state_updates_hz={update_hz:.2} under-reads it by design and is not a \
             network measurement"
        );
    }
    if stalled_bots > 0 {
        warn!(
            "stress: {stalled_bots} connected bot(s) never saw the server tick advance; \
             the server is not simulating, or these clients are starved"
        );
    }
    // Bug №266: received packets per second, next to the server's own
    // `packets_per_round`. If these match, nothing is lost on the wire and the
    // shortfall is the receive path; if received is materially lower, packets
    // are being dropped before the bot sees them.
    //
    // Per-bot, from per-bot totals over per-bot wall clock. An earlier version
    // summed the per-bot elapsed time and divided by that, which made the
    // divisor grow with the fleet and reported 645 packets/s as 3.1 — the
    // denominator was wrong by exactly the number of bots, and the number it
    // produced looked like catastrophic packet loss.
    let rx_total: u64 = reports.iter().map(|r| r.rx_packets).sum();
    let tx_total: u64 = reports.iter().map(|r| r.tx_packets).sum();
    let rx_per_bot = reports
        .iter()
        .map(|r| {
            if r.observed_secs > 0.0 {
                r.rx_packets as f64 / r.observed_secs
            } else {
                0.0
            }
        })
        .sum::<f64>()
        / n as f64;
    let tx_per_bot = reports
        .iter()
        .map(|r| {
            if r.observed_secs > 0.0 {
                r.tx_packets as f64 / r.observed_secs
            } else {
                0.0
            }
        })
        .sum::<f64>()
        / n as f64;
    // Bug #267: the direct measure of what the client missed. A non-zero value
    // here is a layer that will not advance until its next resync, which is the
    // mechanism behind a shortfall in the observed tick rate.
    let stalled: u64 = reports.iter().map(|r| r.stalled_deltas).sum();
    let bots_with_stalls = reports.iter().filter(|r| r.stalled_deltas > 0).count();
    let stale: u64 = reports.iter().map(|r| r.stale_deltas).sum();
    let bots_with_stale = reports.iter().filter(|r| r.stale_deltas > 0).count();
    let by_layer: Vec<u64> = (0..LAYER_COUNT)
        .map(|l| {
            reports
                .iter()
                .map(|r| r.stalls_by_layer.get(l).copied().unwrap_or(0))
                .sum()
        })
        .collect();
    info!(
        "stress packets: rx_total={rx_total} tx_total={tx_total} \
         rx_per_bot_per_s={rx_per_bot:.1} tx_per_bot_per_s={tx_per_bot:.1} \
         stalled_deltas={stalled} bots_with_stalls={bots_with_stalls} \
         stalls_by_layer={by_layer:?} \
         stale_deltas={stale} bots_with_stale={bots_with_stale}",
    );

    // Bug №266 part (б): the ticks nobody saw. Advances minus covered span
    // and missed counters are the client-side confluence; compare the totals
    // with the server's own `rounds_per_tick`/`packets_per_round` from its
    // perf line, following the record's (в) prescription.
    let advances: u64 = reports.iter().map(|r| r.tick_advances).sum();
    let missed: u64 = reports.iter().map(|r| r.missed_tick_publishes).sum();
    let bots_with_missed = reports
        .iter()
        .filter(|r| r.missed_tick_publishes > 0)
        .count();
    // Bug №267 (A): the healing asks tied to the stalls that caused them.
    let resync_requests: u64 = reports.iter().map(|r| r.resync_requests).sum();
    let stalled_deltas_diag: u64 = reports.iter().map(|r| r.stalled_deltas).sum();
    info!(
        "stress ticks: advances={advances} missed_tick_publishes={missed} \
         bots_with_missed={bots_with_missed}/{n} resync_requests={resync_requests} \
         stalled_deltas={stalled_deltas_diag} \
         (compare with the server's rounds_per_tick and packets_per_round)"
    );

    // Bug №699: did the map reach every connecting bot at all. A zero in
    // `bots_with_map` next to a running match is the case "the client knows
    // about ships but the world is somebody else's secret".
    let bots_with_map = reports.iter().filter(|r| r.has_map).count();
    let map_obstacles: u64 = reports.iter().map(|r| r.map_obstacles).sum();
    info!("stress map: bots_with_map={bots_with_map}/{n} map_obstacles_total={map_obstacles}");

    // Bug #267: which layers actually advance, and how far behind the server
    // each one is per client. If layer0 peaks at ~tick/2 and the others sit at
    // near-zero applied ticks, the gap is the layer cadence, not the channel.
    let l0 = reports.iter().map(|r| r.layers[0]).max().unwrap_or(0);
    let l1 = reports.iter().map(|r| r.layers[1]).max().unwrap_or(0);
    let l2 = reports.iter().map(|r| r.layers[2]).max().unwrap_or(0);
    let l3 = reports.iter().map(|r| r.layers[3]).max().unwrap_or(0);
    let srv_tick = reports.iter().map(|r| r.server_tick).max().unwrap_or(0);
    info!(
        "stress layers: server_tick_max={srv_tick} layer0_max={l0} layer1_max={l1} layer2_max={l2} layer3_max={l3}",
    );

    // Bug №750: a double-clicked window gobbles the totals the moment the
    // process exits. A bare launch — nothing typed after the program name,
    // exactly what a double-click produces — pauses before exiting so the
    // summary stays readable; a scripted launch always names something and
    // never pauses.
    if should_pause_on_exit(&args[1..]) {
        pause_for_console();
    }
    Ok(())
}

/// Bug №750 (double-click finding): a console window the operator launched
/// by double-clicking closes the instant the process exits, taking every
/// summary line with it. The boundary is the argument list alone, so the
/// rule is pure: nothing typed after the program name means double-click,
/// and double-click means pause. Nothing sniffs a tty and nothing else
/// guesses at being interactive.
fn should_pause_on_exit(args_after_program: &[String]) -> bool {
    args_after_program.is_empty()
}

/// The pause. A closed or empty stdin answers `read_line` with `Ok(0)` — a
/// clean end of input, not an error — so a paused process whose console is
/// gone (or whose caller piped an empty stdin) falls straight through and
/// exits instead of hanging. The Enter the operator presses is read and
/// discarded.
fn pause_for_console() {
    println!("press Enter to close...");
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
}

/// Bug №72: the per-bot figures divide by the fleet that was REQUESTED, not
/// by the number of reports that came back.
///
/// A server that admits 30 of 300 requested bots has served a tenth of the
/// load; dividing by the 30 makes every average look ten times better than
/// the run deserved. The refused bots are part of the requested fleet.
fn per_requested_bot(total: f64, requested_bots: usize) -> f64 {
    if requested_bots == 0 {
        return 0.0;
    }
    total / requested_bots as f64
}

#[cfg(test)]
mod summary_accounting_tests {
    //! Bug №72: the summary must not flatter a server that refuses
    //! connections.
    //!
    //! `ServerFull` is a legitimate answer, not an error — but it is still a
    //! refusal, and the per-bot figures have to be divided by the fleet that
    //! was ASKED for. Otherwise a server that admitted 30 of 300 requested
    //! bots looks like it served 300.

    use super::*;
    use rfs_core::packet::ConnectRejectReason;

    fn blank_report() -> BotReport {
        BotReport {
            connected: false,
            state_updates: 0,
            last_entities: 0,
            sent: 0,
            acks: 0,
            errors: 0,
            rejected_server_full: 0,
            rejected_other: 0,
            events_dropped: 0,
            bw_in_bps: 0.0,
            bw_out_bps: 0.0,
            server_tick: 0,
            rtt_samples_ms: Vec::new(),
            first_tick: None,
            tick_advances: 0,
            missed_tick_publishes: 0,
            resync_requests: 0,
            has_map: false,
            map_obstacles: 0,
            observed_secs: 0.0,
            rx_packets: 0,
            tx_packets: 0,
            stalled_deltas: 0,
            stale_deltas: 0,
            stalls_by_layer: vec![0; LAYER_COUNT],
            layers: [0; LAYER_COUNT],
            applied_deltas: 0,
            applied_deltas_by_layer: vec![0; LAYER_COUNT],
        }
    }

    #[test]
    fn a_server_full_refusal_is_counted_as_a_refusal_and_not_as_an_error() {
        let mut report = blank_report();
        let server_full = report.note_rejection(&ConnectRejectReason::ServerFull);
        assert!(server_full, "ServerFull is a measured outcome");
        assert_eq!(report.rejected_server_full, 1);
        assert_eq!(report.rejected_other, 0);
        assert_eq!(
            report.errors, 0,
            "a full server is a result, not an error of the run"
        );
    }

    #[test]
    fn other_refusals_are_counted_apart() {
        let mut report = blank_report();
        let other = report.note_rejection(&ConnectRejectReason::VersionMismatch);
        assert!(!other, "only ServerFull is a measured outcome");
        assert_eq!(report.rejected_other, 1);
        assert_eq!(report.rejected_server_full, 0);
    }

    #[test]
    fn the_per_bot_average_divides_by_the_requested_fleet() {
        // 300 bots requested, 30 admitted, 10 entities each: 300 entities
        // over 300 requested bots is 1 entity per requested bot, not 10.
        let entities = 300.0_f64;
        let per_bot = per_requested_bot(entities, 300);
        assert!(
            (per_bot - 1.0).abs() < 1e-9,
            "the average must be per REQUESTED bot, got {per_bot}"
        );
    }

    #[test]
    fn the_per_bot_average_of_an_empty_fleet_is_zero_not_a_division_by_zero() {
        assert_eq!(per_requested_bot(10.0, 0), 0.0);
    }
}

#[cfg(test)]
mod tick_observation_tests {
    //! Bug №266 part (б): the counter must not stay silent on a tick jump. A
    //! silent jump would once again present "one advance" where several
    //! published ticks were never observed, which is exactly the framing the
    //! record forbids.

    use super::*;

    fn blank_report() -> BotReport {
        BotReport {
            connected: false,
            state_updates: 0,
            last_entities: 0,
            sent: 0,
            acks: 0,
            errors: 0,
            rejected_server_full: 0,
            rejected_other: 0,
            events_dropped: 0,
            bw_in_bps: 0.0,
            bw_out_bps: 0.0,
            server_tick: 0,
            rtt_samples_ms: Vec::new(),
            first_tick: None,
            tick_advances: 0,
            missed_tick_publishes: 0,
            resync_requests: 0,
            has_map: false,
            map_obstacles: 0,
            observed_secs: 0.0,
            rx_packets: 0,
            tx_packets: 0,
            stalled_deltas: 0,
            stale_deltas: 0,
            stalls_by_layer: vec![0; LAYER_COUNT],
            layers: [0; LAYER_COUNT],
            applied_deltas: 0,
            applied_deltas_by_layer: vec![0; LAYER_COUNT],
        }
    }

    #[test]
    fn consecutive_ticks_are_advances_without_misses() {
        let mut report = blank_report();
        record_tick_observation(&mut report, 100);
        record_tick_observation(&mut report, 101);
        record_tick_observation(&mut report, 102);
        assert_eq!(report.tick_advances, 2);
        assert_eq!(report.missed_tick_publishes, 0);
        assert_eq!(report.server_tick, 102);
    }

    #[test]
    fn a_gapped_jump_counts_the_ticks_the_bot_never_saw() {
        let mut report = blank_report();
        record_tick_observation(&mut report, 100);
        // 100 -> 103: ticks 101 and 102 were published, the bot saw neither.
        record_tick_observation(&mut report, 103);
        assert_eq!(report.tick_advances, 1);
        assert_eq!(report.missed_tick_publishes, 2);
        assert_eq!(report.server_tick, 103);
    }

    #[test]
    fn a_bigger_gaps_count_is_the_sum_of_gaps() {
        let mut report = blank_report();
        record_tick_observation(&mut report, 100);
        record_tick_observation(&mut report, 101);
        record_tick_observation(&mut report, 104);
        record_tick_observation(&mut report, 105);
        record_tick_observation(&mut report, 110);
        assert_eq!(report.tick_advances, 4);
        // 101 -> 104 = 2 missed (102, 103); 105 -> 110 = 4 missed (106..109).
        assert_eq!(report.missed_tick_publishes, 2 + 4);
        assert_eq!(report.server_tick, 110);
    }

    #[test]
    fn a_tick_rollback_is_an_advance_but_not_missed_publishes() {
        let mut report = blank_report();
        record_tick_observation(&mut report, 100);
        record_tick_observation(&mut report, 99);
        assert_eq!(report.tick_advances, 1);
        assert_eq!(report.missed_tick_publishes, 0);
        assert_eq!(report.server_tick, 99);
    }

    #[test]
    fn the_first_observation_anchors_and_counts_nothing() {
        let mut report = blank_report();
        record_tick_observation(&mut report, 40);
        assert_eq!(report.tick_advances, 0);
        assert_eq!(report.missed_tick_publishes, 0);
        assert_eq!(report.first_tick, Some(40));
        assert_eq!(report.server_tick, 40);
    }
}

#[cfg(test)]
mod exit_pause_tests {
    //! Bug №750 (double-click finding): the summary a double-clicked window
    //! shows closes with the window in the same blink. The rule lives in
    //! `should_pause_on_exit` — pure, so it is machine-checkable: an
    //! argument list of nothing but the program name is the double-click
    //! shape, and that is the only shape that pauses.

    use super::*;

    #[test]
    fn a_bare_launch_pauses_so_the_totals_survive_the_window() {
        let args: Vec<String> = vec!["stress.exe".to_string()];
        assert!(
            should_pause_on_exit(&args[1..]),
            "nothing after the program name is the double-click shape"
        );
    }

    #[test]
    fn an_argument_means_a_script_and_no_pause() {
        let scripts = [
            vec!["stress.exe".to_string(), "127.0.0.1:7777".to_string()],
            vec![
                "stress.exe".to_string(),
                "127.0.0.1:7777".to_string(),
                "20".to_string(),
            ],
        ];
        for args in &scripts {
            assert!(
                !should_pause_on_exit(&args[1..]),
                "a scripted launch must exit immediately: {args:?}"
            );
        }
    }
}
