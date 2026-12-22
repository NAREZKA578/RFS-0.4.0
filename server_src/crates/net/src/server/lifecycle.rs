//! The server's lifecycle and public surface: construction, start/stop, the
//! send-loop orchestrator, match/tick/state accessors, interest registration
//! and event fan-out.

use super::auth::WireAuth;
use super::config::{
    ServerConfig, CRITICAL_EVENT_QUEUE_LIMIT, CRITICAL_OUTBOX_QUEUE_LIMIT, EVENT_QUEUE_LIMIT,
    OUTBOX_OVERFLOW_LIMIT, OUTBOX_QUEUE_LIMIT, PENDING_CHALLENGE_CAP,
};
use super::events::{EventSink, ServerEventReceiver};
use super::session::SessionRejectCounters;
use super::snapshots::FirstFullQueue;
use super::NetServer;
use crate::bandwidth::{BandwidthStats, BandwidthTracker};
use crate::connection::{Connection, ConnectionState};
use crate::fragment::FragmentBudget;
use crate::interest::InterestManager;
use crate::limits::{CONNECT_TABLE_CAP, MAX_SERVER_FRAGMENT_BYTES};
use crate::snapshot::{DeltaCompressor, SnapshotBuffer};
use crate::socket::bind_udp_socket;
use parking_lot::{Mutex, RwLock};
use rfs_core::entity::{PlayerEntity, ShipEntity};
use rfs_core::packet::*;
use rfs_core::time::{Tick, TICK_DURATION};
use smallvec::SmallVec;
use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::info;
use uuid::Uuid;

impl NetServer {
    pub async fn new(config: ServerConfig) -> Result<Self, std::io::Error> {
        // Bug №879: the client and the server must apply the same configured
        // OS buffer sizes; a raw `UdpSocket::bind` silently kept platform
        // defaults and invalidated high-load delivery measurements.
        let socket = Arc::new(bind_udp_socket(
            config.bind_addr,
            config.connection_config.send_buffer_size,
            config.connection_config.receive_buffer_size,
        )?);
        // Bug №613: bounded, with a measured cap — the numbers are the
        // module-level №755 constants now; the flood property (drop rather
        // than buffer until the process dies) stays.
        let (event_sender, event_receiver) = EventSink::with_lane_capacities(
            CRITICAL_EVENT_QUEUE_LIMIT,
            EVENT_QUEUE_LIMIT,
            EVENT_QUEUE_LIMIT,
            EVENT_QUEUE_LIMIT,
        );
        // Bug №172: the outbox and the channel holding its receiving end. The
        // receiver is moved into the writer task when the server starts.
        // Bug №901: critical control queue is drained before normal outbox traffic.
        let (outbox, outbox_rx) = mpsc::channel(OUTBOX_QUEUE_LIMIT);
        let (outbox_critical, outbox_critical_rx) = mpsc::channel(CRITICAL_OUTBOX_QUEUE_LIMIT);
        let match_id = Uuid::new_v4();
        let server = Self {
            socket,
            config: config.clone(),
            // №755: the hot tables enter the world already resident — CAP
            // slots of buckets before the first connect, no regrowth sprees.
            connections: Arc::new(RwLock::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            connection_by_addr: Arc::new(RwLock::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            next_connection_id: Arc::new(Mutex::new(1)),
            snapshot_buffer: Arc::new(SnapshotBuffer::new(config.snapshot_history)),
            snapshot_rounds: Arc::new(AtomicU64::new(0)),
            snapshot_packets: Arc::new(AtomicU64::new(0)),
            delta_cache_hits: Arc::new(AtomicU64::new(0)),
            delta_cache_misses: Arc::new(AtomicU64::new(0)),
            flush_send_failures: Arc::new(AtomicU64::new(0)),
            first_fulls_built: Arc::new(AtomicU64::new(0)),
            first_full_queue: Arc::new(Mutex::new(FirstFullQueue::default())),
            // Bug №175: per-layer send counter, see the field.
            sent_deltas_by_layer: Arc::new(std::array::from_fn(|_| AtomicU64::new(0))),
            delta_compressor: Arc::new(DeltaCompressor::new()),
            client_layers: Arc::new(RwLock::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            pending_confirms: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            interest_manager: Arc::new(InterestManager::new(config.interest_config)),
            bandwidth_tracker: Arc::new(BandwidthTracker::with_window(config.bandwidth_window)),
            // Bug №31: tick_rate 0 panics on 1000/0 and >1000 busy-loops the
            // send task. Clamp to the sane interval of 1..=1000 ticks/sec.
            tick_rate: config.tick_rate.clamp(1, 1000),
            current_tick: Arc::new(Mutex::new(Tick(0))),
            server_time: Arc::new(Mutex::new(0.0)),
            running: Arc::new(Mutex::new(false)),
            send_handle: Mutex::new(None),
            recv_handle: Mutex::new(None),
            event_sender,
            event_receiver: Mutex::new(Some(event_receiver)),
            match_id: Arc::new(RwLock::new(match_id)),
            connect_limits: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            connect_swept: Arc::new(Mutex::new(Instant::now())),
            peer_replay: Arc::new(Mutex::new(HashMap::with_capacity(CONNECT_TABLE_CAP))),
            outbox,
            outbox_critical,
            outbox_handle: Mutex::new(None),
            outbox_rx: Mutex::new(Some(outbox_rx)),
            outbox_critical_rx: Mutex::new(Some(outbox_critical_rx)),
            outbox_overflow: Arc::new(Mutex::new(VecDeque::with_capacity(OUTBOX_OVERFLOW_LIMIT))),
            outbox_critical_overflow: Arc::new(Mutex::new(VecDeque::with_capacity(
                OUTBOX_OVERFLOW_LIMIT,
            ))),
            fragment_budget: Arc::new(FragmentBudget::new(MAX_SERVER_FRAGMENT_BYTES)),
            dropped_events: Arc::new(AtomicU64::new(0)),
            dropped_outbox: Arc::new(AtomicU64::new(0)),
            world_description: Arc::new(RwLock::new(None)),
            weather: Arc::new(RwLock::new(None)),
            // Bug №216: the token is part of construction, not an afterthought
            // — the receiver that exists the moment this struct does already
            // holds the key, so the unsigned window between "bind" and "apply
            // config" is closed by ordering alone.
            wire_auth: Arc::new({
                let auth = WireAuth::new();
                auth.set_token(config.auth_token.clone());
                auth
            }),
            pending_challenges: Arc::new(RwLock::new(HashMap::with_capacity(
                PENDING_CHALLENGE_CAP,
            ))),
            session_rejects: Arc::new(SessionRejectCounters::default()),
        };

        Ok(server)
    }

    pub fn match_id(&self) -> Uuid {
        *self.match_id.read()
    }

    /// MATCH-02: start a new match in this same process.
    ///
    /// The id changes first: a client admitted after this call must never be
    /// told the old session's id, because the client uses the id to decide
    /// whether its applied world belongs to the session it is joining (Bug
    /// №636). The replication state is then cleared in the same order the
    /// send/receive paths read it: snapshots, confirmed/queued layer bases,
    /// the join line, and finally the interest grids the next match's ships
    /// will populate. `current_tick`/`server_time` restart at zero so the new
    /// session's low ticks are not rejected by the old session's high-water
    /// guard.
    ///
    /// Returns the new id, for logs and the status snapshot.
    pub fn begin_new_match(&self) -> Uuid {
        let id = Uuid::new_v4();
        *self.match_id.write() = id;
        *self.current_tick.lock() = Tick(0);
        *self.server_time.lock() = 0.0;
        self.snapshot_buffer.reset();
        self.client_layers.write().clear();
        self.pending_confirms.lock().clear();
        self.first_full_queue.lock().clear();
        self.interest_manager.reset();
        id
    }

    /// Bug №698: the world this server runs, as the client is told about it.
    ///
    /// The server loads the map in the match binary; the network layer keeps
    /// the DESCRIPTION of it so it can hand it to every client that connects.
    pub fn set_world_description(&self, description: rfs_core::world::MapDescription) {
        *self.world_description.write() = Some(description);
    }

    /// The world description, if one was set.
    pub fn world_description(&self) -> Option<rfs_core::world::MapDescription> {
        self.world_description.read().clone()
    }

    /// Stage III / 6.4: publish the roll the match was started with. Called
    /// by the match binary, never by a client: weather is authoritative.
    pub fn set_weather(&self, weather: rfs_core::weather::WeatherState) {
        *self.weather.write() = Some(weather.sanitized());
    }

    /// The weather this server will tell the next client about.
    pub fn weather(&self) -> Option<rfs_core::weather::WeatherState> {
        *self.weather.read()
    }

    /// Bug №700: the shared secret the server's datagrams are keyed with.
    /// `None` or a blank string is the unsigned dialect — the caller warns
    /// the human about it; here only the wire is concerned.
    pub fn set_auth_token(&self, token: Option<String>) {
        self.wire_auth.set_token(token);
    }

    pub fn current_tick(&self) -> Tick {
        *self.current_tick.lock()
    }

    /// Publish the tick the simulation has just finished (bug №268).
    ///
    /// Called once per simulation iteration, after that tick's state has been
    /// written into the interest manager, so a snapshot stamped with this tick
    /// is built from state that is at least this tick. The send loop is the
    /// only reader and stamps every packet with what it finds here.
    ///
    /// Monotonic on purpose: a caller that reports an older tick is ignored
    /// rather than allowed to rewind the world for every connected client.
    pub fn publish_tick(&self, tick: Tick) {
        let mut current = self.current_tick.lock();
        if tick > *current {
            *current = tick;
            *self.server_time.lock() = tick.value() as f64 * TICK_DURATION.as_secs_f64();
        }
    }

    pub fn server_time(&self) -> f64 {
        *self.server_time.lock()
    }

    pub fn connection_count(&self) -> usize {
        self.connections.read().len()
    }

    /// Bug №710: first-full builds admitted out of the join queue so far.
    pub fn first_fulls_built(&self) -> u64 {
        self.first_fulls_built.load(Ordering::Relaxed)
    }

    /// Bug №216: inbound packets carrying a session echo that did not match
    /// the connection their source address is bound to. In signed mode the
    /// HMAC already proves the datagram's origin; the session gate catches
    /// the spoof shape in the unsigned dialect where the datagram itself
    /// proves nothing.
    pub fn session_rejects(&self) -> u64 {
        self.session_rejects.total()
    }

    /// The causes behind `session_rejects`, in `SESSION_REJECT_LABELS` order.
    pub fn session_reject_breakdown(&self) -> [u64; 5] {
        self.session_rejects.snapshot()
    }

    /// Bug №216: how many connects are awaiting their challenge confirmation.
    pub fn pending_challenges(&self) -> usize {
        self.pending_challenges.read().len()
    }

    pub fn get_connection(&self, connection_id: u32) -> Option<Arc<Connection>> {
        self.connections.read().get(&connection_id).cloned()
    }

    /// Bug №975: the live connection for `addr`, if any. The current ban
    /// target is an address string, and `ClientConnected` checks the ban with
    /// the same `SocketAddr::to_string` spelling, so this is the mapping the
    /// loop needs to disconnect a session that is already connected.
    pub fn connection_id_by_addr(&self, addr: SocketAddr) -> Option<u32> {
        self.connection_by_addr.read().get(&addr).copied()
    }

    pub fn start(&self) {
        *self.running.lock() = true;
        self.start_outbox_writer();
        self.start_receive_loop();
        self.start_send_loop();
        info!("NetServer started on {}", self.config.bind_addr);
    }

    pub fn stop(&self) {
        // Bug №610: the farewells have to be queued BEFORE the task that sends
        // them is aborted. The outbox has exactly one writer, and it was
        // aborted first, so every `Disconnect(ServerShutdown)` that
        // `disconnect_all` queued afterwards went into a channel with nobody
        // left reading it — the shutdown notice was dropped on the floor and
        // clients learned about the match ending from a silent socket.
        self.disconnect_all(DisconnectReason::ServerShutdown);
        *self.running.lock() = false;
        self.abort_tasks();
        info!("NetServer stopped");
    }

    /// `stop()`, but the outbox gets a bounded window to deliver the farewells.
    ///
    /// Bug №610: ordering alone is not enough — the farewell is queued, then the
    /// only task that can send it is aborted in the same breath. On a real
    /// socket that is a lost packet, which is exactly the case this path exists
    /// for. The pause is the drain window; it is short and it is paid once, at
    /// the end of a match.
    pub async fn stop_gracefully(&self) {
        const FLUSH_WINDOW: std::time::Duration = std::time::Duration::from_millis(100);
        self.disconnect_all(DisconnectReason::ServerShutdown);
        *self.running.lock() = false;
        tokio::time::sleep(FLUSH_WINDOW).await;
        self.abort_tasks();
        info!("NetServer stopped");
    }

    pub(super) fn abort_tasks(&self) {
        if let Some(handle) = self.send_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.recv_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.outbox_handle.lock().take() {
            handle.abort();
        }
    }

    pub(super) fn start_send_loop(&self) {
        let socket = self.socket.clone();
        let connections = self.connections.clone();
        let connection_by_addr = self.connection_by_addr.clone();
        let client_layers = self.client_layers.clone();
        // Bug №30 (B): the pass queues pending confirms and reads the live
        // diff anchor (the newest queued send) from here.
        let pending_confirms = self.pending_confirms.clone();
        let snapshot_buffer = self.snapshot_buffer.clone();
        // Bug №266: counted so the publication rate is measurable, not assumed.
        let snapshot_rounds = self.snapshot_rounds.clone();
        let snapshot_packets = self.snapshot_packets.clone();
        let delta_cache_hits = self.delta_cache_hits.clone();
        let delta_cache_misses = self.delta_cache_misses.clone();
        let flush_send_failures = self.flush_send_failures.clone();
        // Bug №175: shared per-layer send counter.
        let sent_deltas_by_layer = self.sent_deltas_by_layer.clone();
        let delta_compressor = self.delta_compressor.clone();
        let interest_manager = self.interest_manager.clone();
        let bandwidth_tracker = self.bandwidth_tracker.clone();
        let limit_enabled = self.config.enable_bandwidth_limit;
        let auth = self.wire_auth.clone();
        // Stage I: the timer-driven sweep and the receive loop share these
        // handles — including the ONE connect sweep clock. The same instant is
        // advanced by whichever loop sweeps first, so the other never skips a
        // stale-table pass while it is busy.
        let connect_limits = self.connect_limits.clone();
        let connect_swept = self.connect_swept.clone();
        let peer_replay = self.peer_replay.clone();
        let event_sender = self.event_sender.clone();
        let running = self.running.clone();
        // Bug №710: the join admission queue travels with the send loop; the
        // queue is shared with nothing else, so round N+1 continues round N's
        // line instead of restarting it.
        let first_full_queue = self.first_full_queue.clone();
        let first_fulls_built = self.first_fulls_built.clone();
        // Bug №216: challenge cells expire through the same sweep pass the
        // timeouts run.
        let pending_challenges = self.pending_challenges.clone();
        // Bug №613: as in the receive loop, the drop counter goes with the
        // sender into the task.
        let dropped_events = self.dropped_events.clone();
        let current_tick = self.current_tick.clone();
        let server_time = self.server_time.clone();
        let tick_rate = self.tick_rate;

        let handle = tokio::spawn(async move {
            let mut interval =
                tokio::time::interval(Duration::from_millis(1000 / tick_rate as u64));
            // Bug №268: this loop no longer owns a tick counter. It reads the
            // tick the simulation published and stamps every packet with it, so
            // a client is never told the world advanced past the state it was
            // actually built from.
            //
            // Snapshot work is skipped when the simulation has not reached a
            // new tick. That is the honest behaviour and it is also the cheap
            // one: the world did not move, so there is nothing new to say, and
            // re-sending the same tick would burn the tick budget saying so.
            // The wall-clock cadence is unchanged, so per-layer rates measured
            // in ticks (`LAYER_INTERVAL_TICKS`) still hold: when the simulation
            // keeps up, consecutive rounds differ by one tick and layer 0 still
            // goes out every second tick; when it falls behind, every round is
            // a fresh tick and the layers publish at whatever the simulation
            // actually achieved. Heartbeats and timeout reaping are NOT part of
            // that skip — see the notes at their call sites.
            //
            // Bug #267 follow-up (REVERTED): setting MissedTickBehavior::Delay
            // here to clamp runaway publish rounds regressed the healthy 50-bot
            // case from 18.5 to 0.82 Hz applied — the multi-round behaviour
            // (rounds_per_tick 4-5.5 under flood) is a symptom of the connect
            // storm, not its cause; throttling it starves clients even when the
            // loop can keep up. Left at the default Burst. Skipping unchanged
            // ticks is not that throttle: it removes rounds that carried no new
            // state in the first place. The real cost during the flood is
            // sim+sync 126-144ms with only 13-73 players registered: connect
            // handling / interest / event drain, not network serialization.
            // Queue: make Connect admission and the first-full per client cheap
            // and staggered so 200 joins do not dominate the tick budget.
            //
            // Bug #903: tick pacing remains Burst here by product/perf decision;
            // changing MissedTickBehavior needs measured evidence that it does
            // not regress healthy-client apply rate. Resync pacing is bounded by
            // LAYER_RESYNC_TICKS, the confirm self-shield, and lag-forced resync
            // (2x resync threshold) — any tighter pacing is a product decision.
            let mut last_published: Option<Tick> = None;
            let mut peer_replay_swept = Instant::now();
            // Timeout reaping is wall-clock work, not simulation work: it must
            // keep running at ~1 Hz even when the simulation is far behind.
            // Bug №268: this used to be derived from the tick counter, so a slow
            // simulation silently stopped reaping dead connections.
            let mut rounds: u64 = 0;

            while *running.lock() {
                interval.tick().await;
                rounds += 1;

                // Bug №28: reap silent connections once a second so dead
                // clients stop consuming snapshots, interest and ids.
                //
                // Bug №268: this runs BEFORE the unchanged-tick skip on
                // purpose. Reaping is wall-clock work — a connection that has
                // stopped answering is dead whether or not the world moved —
                // so it must not be tied to the simulation keeping up. Sitting
                // after the skip, a lagging simulation would also stop
                // reaping, and dead clients would keep consuming interest and
                // snapshot work forever, which is the exact leak the sweep
                // exists to prevent.
                if rounds.is_multiple_of(tick_rate as u64) {
                    Self::sweep_periodic_tables(
                        &connect_limits,
                        &connect_swept,
                        &peer_replay,
                        &mut peer_replay_swept,
                        &auth,
                        &connections,
                    );
                    Self::sweep_timeouts(
                        &connections,
                        &connection_by_addr,
                        &pending_confirms,
                        &client_layers,
                        &event_sender,
                        &dropped_events,
                        &pending_challenges,
                        &auth,
                    );
                    // Bug №902: an unanswered Challenge is repeated by the
                    // server itself while its TTL is open, not only when the
                    // client happens to retry Connect.
                    Self::resend_pending_challenges(
                        &socket,
                        &pending_challenges,
                        &bandwidth_tracker,
                        &auth,
                    )
                    .await;
                }

                // Bug №905: send urgent control traffic before heavy snapshot flush.
                // Heartbeats are liveness, not state. Bug №268: this used to
                // sit behind the snapshot work, so skipping a round also
                // skipped the heartbeat — and since the timeout sweep runs
                // unconditionally, a lagging simulation would have made every
                // connected client look dead and reaped it. The two must be
                // independent: the world can stand still while the server
                // still has to prove it is there.
                Self::send_heartbeats(
                    &socket,
                    &connections,
                    &bandwidth_tracker,
                    limit_enabled,
                    &auth,
                    &flush_send_failures,
                    &event_sender,
                    &dropped_events,
                )
                .await;

                // Bug №215: retransmit pass immediately after the heartbeat
                // pass. Wall-clock work next to wall-clock work; neither is
                // part of the unchanged-tick skip above.
                Self::send_retransmits(
                    &socket,
                    &connections,
                    &bandwidth_tracker,
                    limit_enabled,
                    &auth,
                    &flush_send_failures,
                    &event_sender,
                    &dropped_events,
                )
                .await;

                let tick = *current_tick.lock();
                if last_published != Some(tick) {
                    last_published = Some(tick);
                    let time = *server_time.lock();

                    let snapshot = Arc::new(Self::build_snapshot(tick, time, &interest_manager));
                    // Bug #868: write the shared snapshot into the ring and pass the
                    // same Arc to the send path, avoiding an extra ring read-back.
                    snapshot_buffer.write_arc(snapshot.clone());
                    snapshot_rounds.fetch_add(1, Ordering::Relaxed);

                    Self::send_snapshots(
                        &socket,
                        &connections,
                        &client_layers,
                        &pending_confirms,
                        snapshot,
                        &delta_compressor,
                        &interest_manager,
                        &bandwidth_tracker,
                        limit_enabled,
                        tick,
                        &snapshot_packets,
                        &delta_cache_hits,
                        &delta_cache_misses,
                        &flush_send_failures,
                        &sent_deltas_by_layer,
                        &auth,
                        &first_full_queue,
                        &first_fulls_built,
                        &event_sender,
                        &dropped_events,
                    )
                    .await;
                }
            }
        });

        *self.send_handle.lock() = Some(handle);
    }

    pub fn add_entity_to_interest(&self, entity: ShipEntity) {
        self.interest_manager.add_ship(entity);
    }

    /// Bug №605: until now this had zero callers, so a hull the sim had
    /// dropped was never taken out of the interest grids. `main` calls it the
    /// moment the simulation no longer knows the ship, passing the interior
    /// that hung off it so the wreck does not keep replicating as orphaned
    /// compartments and stations.
    pub fn remove_entity_from_interest(
        &self,
        entity_id: EntityId,
        compartment_ids: &[EntityId],
        station_ids: &[EntityId],
    ) {
        self.interest_manager
            .retire_ship(entity_id, compartment_ids, station_ids);
    }

    pub fn update_entity_interest(&self, entity: ShipEntity) {
        self.interest_manager.update_ship(entity);
    }

    pub fn add_player(&self, player: PlayerEntity, ship_id: EntityId) {
        self.interest_manager.add_player(player, ship_id);
    }

    pub fn remove_player(&self, player_id: u32, entity_id: EntityId) {
        self.interest_manager.remove_player(player_id, entity_id);
    }

    pub fn update_player(&self, player: PlayerEntity) {
        self.interest_manager.update_player(player);
    }

    /// The entities an event is about, for interest filtering.
    ///
    /// Every variant of `GameEvent` names the entity it happened to, and an
    /// event about a subject the viewer cannot see is exactly the leak Bug №635
    /// describes. The two global variants — team score and match state — name no
    /// entity at all; an empty list means "everyone", which is the only sensible
    /// answer for something that has no position in the world.
    pub(super) fn event_subjects(event: &GameEvent) -> SmallVec<[EntityId; 2]> {
        let mut subjects: SmallVec<[EntityId; 2]> = SmallVec::new();
        match event {
            GameEvent::ShipHit {
                target,
                projectile,
                hit_compartment,
                ..
            } => {
                subjects.push(*target);
                subjects.push(*projectile);
                if let Some(compartment) = hit_compartment {
                    subjects.push(*compartment);
                }
            }
            GameEvent::ShipSunk { ship, .. } => subjects.push(*ship),
            // Bug №701: the hull's loss is world-visible to exactly the same
            // viewers as the eventual removal is; the crew's own deaths ride
            // `PlayerDied` and need no ship subject of their own.
            GameEvent::ShipSinkingStarted { ship } => subjects.push(*ship),
            GameEvent::ShipRam { rammer, target, .. } => {
                subjects.push(*rammer);
                subjects.push(*target);
            }
            GameEvent::CompartmentFlooded { compartment, .. }
            | GameEvent::CompartmentSealed { compartment }
            | GameEvent::CompartmentBreached { compartment }
            | GameEvent::FireStarted { compartment, .. }
            | GameEvent::FireExtinguished { compartment } => subjects.push(*compartment),
            GameEvent::StationOccupied { station, player }
            | GameEvent::StationVacated { station, player } => {
                subjects.push(*station);
                subjects.push(*player);
            }
            GameEvent::PlayerSpawned { player, ship, .. } => {
                subjects.push(*player);
                subjects.push(*ship);
            }
            GameEvent::PlayerDied { player, killer } => {
                subjects.push(*player);
                if let Some(killer) = killer {
                    subjects.push(*killer);
                }
            }
            GameEvent::ProjectileFired { projectile, .. }
            | GameEvent::ProjectileImpact { projectile, .. } => subjects.push(*projectile),
            GameEvent::BulkheadStateChanged { bulkhead, .. } => subjects.push(*bulkhead),
            GameEvent::PumpStateChanged { pump, .. } => subjects.push(*pump),
            GameEvent::TeamScoreChanged { .. } | GameEvent::MatchStateChanged { .. } => {}
            GameEvent::ChatReceived {
                player, channel, ..
            } => {
                // Bug №634: "All" names no subject — everyone on the server is
                // in the chat. The narrower channels are about the sender, so
                // interest decides: the same-ship viewers can always see the
                // player, far-away viewers cannot. (Team/Whisper never reach
                // the wire as broadcasts — the command path refuses them.)
                match channel {
                    ChatChannel::All => {}
                    _ => subjects.push(*player),
                }
            }
            GameEvent::Announcement { .. } => {
                // Stage 2 (`say`): the operator's text names no entity, so it
                // takes the same no-subject rule as TeamScore/MatchState —
                // an empty list means every Connected viewer sees it.
            }
        }
        subjects
    }

    /// Fan an event out to the connections that can actually see what it is
    /// about.
    ///
    /// Bug №635: this used to send to every Connected connection while
    /// snapshots were built per interest. Two costs, both real. The fan-out ran
    /// as O(connections x events) whatever a client could physically see, and
    /// the event itself leaked the state of ships the snapshot deliberately
    /// omitted — a hull at the far end of the map was invisible to the client
    /// and fully described by its events.
    ///
    /// The rule now is the one the snapshot path already keeps: a client is told
    /// about an entity exactly when that entity would be in its snapshot. An
    /// untracked id is not a free pass; it must first be bound to a tracked
    /// owner through `InterestManager::register_subject_owner`, and an event
    /// with no subject goes to everyone.
    ///
    /// A viewer that is not tracked yet gets nothing, by the same rule that
    /// holds its first full state back (Bug №164): an event describes a world,
    /// and a client with no world yet should not be handed pieces of one.
    ///
    /// Whether a viewer should receive `event` at all.
    ///
    /// Kept separate from the fan-out so the policy is testable without a
    /// socket: `broadcast_event` decides *who* to write to, this decides *what*
    /// each of them is allowed to learn. One visible subject is enough — a
    /// player who can see the ship that was hit needs the hit even if the shell
    /// that made it has already flown out of range, and a player who can see
    /// the shell needs the impact. Requiring *all* subjects would fail both.
    pub(super) fn event_reaches(
        interest: &InterestManager,
        viewer_player_id: u32,
        event: &GameEvent,
    ) -> bool {
        if !interest.has_player(viewer_player_id) {
            return false;
        }
        let subjects = Self::event_subjects(event);
        if subjects.is_empty() {
            // Nothing is named: match and team state describes the world, not
            // an entity, so every tracked viewer hears it (Bug №635).
            return true;
        }
        subjects
            .iter()
            .any(|s| interest.should_replicate_subject(viewer_player_id, *s))
    }

    pub fn broadcast_event(&self, event: GameEvent) {
        // Bug №172: queue instead of spawning. A mass event to 256 conns is
        // now N queue pushes drained by the single writer task, not a task per
        // connection racing each other onto the wire.
        let conns: Vec<(u32, Arc<Connection>)> = {
            let conns = self.connections.read();
            conns
                .iter()
                .filter(|(_, c)| c.state() == ConnectionState::Connected)
                .map(|(client_id, conn)| (*client_id, conn.clone()))
                .collect()
        };
        for (client_id, conn) in conns {
            if !Self::event_reaches(&self.interest_manager, client_id, &event) {
                continue;
            }
            let packets = conn.send_event(EventPacket {
                events: vec![event.clone()],
            });
            if !packets.is_empty() {
                self.enqueue(conn, packets);
            }
        }
    }

    /// One event to exactly one connection — the stage-2 `kick` carries the
    /// operator's reason to the player it dismisses, and a fan-out is the
    /// wrong shape for one addressee.
    ///
    /// The guards are `broadcast_event`'s, applied to the single receiver:
    /// Connected state (a connection still handshaking gets nothing), the
    /// interest rule, and the same enqueue path, so the announcement and any
    /// `Disconnect` leave this socket in enqueue order. The delivery itself
    /// rides the unreliable event channel (bug №272 — canceled warnings registry: notifications, not
    /// state), so "the player read why" is best effort — the reason also
    /// lives in the journal where it cannot be lost.
    ///
    /// `false` means nothing reached the wire: a gone or unconnected id (the
    /// caller journals that) or an unrepresentable payload.
    pub fn send_event_to(&self, connection_id: u32, event: GameEvent) -> bool {
        let Some(conn) = self.get_connection(connection_id) else {
            return false;
        };
        if conn.state() != ConnectionState::Connected {
            return false;
        }
        if !Self::event_reaches(&self.interest_manager, connection_id, &event) {
            return false;
        }
        let packets = conn.send_event(EventPacket {
            events: vec![event],
        });
        if packets.is_empty() {
            return false;
        }
        self.enqueue(conn, packets);
        true
    }

    pub fn send_command_ack(
        &self,
        connection_id: u32,
        command_id: u64,
        success: bool,
        error: Option<String>,
    ) {
        if let Some(conn) = self.get_connection(connection_id) {
            let packets = conn.send_command_ack(command_id, success, error);
            if !packets.is_empty() {
                self.enqueue(conn, packets);
            }
        }
    }

    pub fn send_input_ack(&self, connection_id: u32, ack: InputAckPacket) {
        if let Some(conn) = self.get_connection(connection_id) {
            let packets = conn.send_input_ack(ack);
            if !packets.is_empty() {
                self.enqueue(conn, packets);
            }
        }
    }

    pub fn get_event_receiver(&self) -> Option<ServerEventReceiver> {
        self.event_receiver.lock().take()
    }

    /// Events dropped because the consumer fell behind (Bug №613).
    ///
    /// Exists so a bounded channel is not a new silent failure: the whole point
    /// of bounding the queue is that something has to be dropped, and a drop
    /// nobody can see has simply traded an OOM for a mystery.
    pub fn dropped_events(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Outbox entries dropped for the same reason (Bug №613).
    pub fn dropped_outbox(&self) -> u64 {
        self.dropped_outbox.load(Ordering::Relaxed)
    }

    pub fn bandwidth_stats(&self) -> BandwidthStats {
        self.bandwidth_tracker.stats()
    }

    /// Snapshot rounds run and packets emitted, for the publication-rate metric.
    ///
    /// Bug №266. Monotonic totals, so the caller differences them over a window
    /// to get a rate — an absolute count says nothing about rate.
    pub fn snapshot_totals(&self) -> (u64, u64) {
        (
            self.snapshot_rounds.load(Ordering::Relaxed),
            self.snapshot_packets.load(Ordering::Relaxed),
        )
    }

    /// Bug №927: flush/send failures (oversize/unadmitted/send errors).
    pub fn flush_send_failures(&self) -> u64 {
        self.flush_send_failures.load(Ordering::Relaxed)
    }

    /// Bug #818: delta cache observability counters (hits/misses).
    pub fn delta_cache_hits(&self) -> u64 {
        self.delta_cache_hits.load(Ordering::Relaxed)
    }

    /// Bug #818: delta cache observability counters (hits/misses).
    pub fn delta_cache_misses(&self) -> u64 {
        self.delta_cache_misses.load(Ordering::Relaxed)
    }

    /// Bug №175: deltas actually sent, per layer. Read together with the
    /// client's `applied_delta_count_by_layer`: sent-vs-applied separates "the
    /// server had nothing new to send" from "the client dropped it".
    pub fn sent_deltas_by_layer(&self) -> Vec<u64> {
        self.sent_deltas_by_layer
            .iter()
            .map(|c| c.load(Ordering::Relaxed))
            .collect()
    }

    // Bug №742's applied-lag gauge used to be exposed here; the metric moved
    // into `snapshot_totals`/the control status snapshot, so this accessor is
    // only the manager itself.
    pub fn interest_manager(&self) -> Arc<InterestManager> {
        self.interest_manager.clone()
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.socket.local_addr()
    }
}
