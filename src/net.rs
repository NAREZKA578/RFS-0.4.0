//! The bridge between the game loop and the server protocol stack.
//!
//! The client's render loop is a single winit thread that never awaits. The
//! server protocol stack (`rfs_net`) is async: its client runs three tasks
//! (receive, send, outbox writer) on a tokio reactor. This module is the
//! seam between the two:
//!
//! ```text
//! menu Play -> NetBridge::start(config)
//!                |  a "rfs-net" worker thread owns a current-thread runtime,
//!                |  binds the UDP socket, calls connect(), and reports the
//!                |  live client back to the render thread through a channel
//!                v
//! render loop: poll() drains ClientEvents and maps them to NetUpdates
//!              send_input() once per observed server tick while Playing
//! menu Quit to Menu / Back -> shutdown() stops the worker and the reactor
//! ```
//!
//! One bridge at a time. The render thread owns the [`NetBridge`]; dropping
//! it (or an explicit `shutdown`) disconnects cleanly and joins the worker.
//!
//! The client itself already stamps what only the connection knows: the
//! session echo (`send_input` overwrites the field) and the wire sequence.
//! This module stays at the level of "what does the loop do with an event".

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rfs_core::packet::{
    ConnectRejectReason, DisconnectReason, GameEvent, InputActions, InputPacket, StationInteraction,
};
use rfs_net::client::{ClientConfig, ClientEvent, NetClient};
use rfs_net::Snapshot;
use tokio::sync::mpsc as tokio_mpsc;

use crate::render::camera::controller::CameraMovement;

/// Where the menu's Play connects when `RFS_SERVER` is unset: the dedicated
/// server's default port on the same machine.
pub const DEFAULT_SERVER_ADDR: &str = "127.0.0.1:7777";

/// How long the worker has to report the live client back. Binding a UDP
/// socket is instant; the connection *attempt* itself has the net client's
/// own 5 s timeout, and this deadline is only about the thread answering.
const STARTUP_REPORT_TIMEOUT: Duration = Duration::from_secs(3);

/// The bridge's own settings, gathered from the environment by the caller.
#[derive(Debug, Clone)]
pub struct NetBridgeConfig {
    pub server_addr: SocketAddr,
    pub player_name: String,
    /// `None` or blank is the unsigned dialect, which matches the shipped
    /// `server_config.json` (`allow_unsigned: true`, blank token); a keyed
    /// server wants the same secret here — see `server_src/README.md`.
    pub auth_token: Option<String>,
}

/// Resolve a `host:port` / `ip:port` string the way the loop can use it.
///
/// `ToSocketAddrs` does the work, so both literal addresses and host names
/// are accepted. One endpoint is wanted, not a fan-out, and the IPv4 answer
/// is preferred when the resolver returns both: `localhost` commonly resolves
/// to `::1` first while the shipped server listens on IPv4, and connecting the
/// wrong family fails before a packet is sent.
pub fn resolve_server_addr(spec: &str) -> Result<SocketAddr, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("the server address is empty".to_string());
    }
    match spec.to_socket_addrs() {
        Ok(addrs) => prefer_ipv4(addrs).ok_or_else(|| format!("'{spec}' resolved to no address")),
        Err(e) => Err(format!("'{spec}' is not a host:port address ({e})")),
    }
}

/// The first IPv4 address, or the first address when there is no IPv4 one.
fn prefer_ipv4(addrs: impl IntoIterator<Item = SocketAddr>) -> Option<SocketAddr> {
    let mut first = None;
    for addr in addrs {
        if addr.is_ipv4() {
            return Some(addr);
        }
        first.get_or_insert(addr);
    }
    first
}

/// The local bind address whose family matches the server's.
///
/// A UDP socket bound to `0.0.0.0` is IPv4-only; connecting it to an IPv6
/// peer fails with "cannot bind the client socket" before anything is sent.
/// The wildcard of the server's own family is what a client wants.
pub fn bind_addr_for(server: SocketAddr) -> SocketAddr {
    match server {
        SocketAddr::V4(_) => (Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (Ipv6Addr::UNSPECIFIED, 0).into(),
    }
}

/// Emit at least one input packet per this interval even when the observed
/// server tick has not moved (bug №962). The server's connection timeout is
/// 10 s and is refreshed by any packet, so one per second is comfortably
/// inside it while staying silent enough not to act as a flood.
pub const INPUT_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(1);

/// How long a live link may stay silent before the bridge declares it lost.
///
/// Snapshots arrive at the server's tick rate (30 Hz by default) and the
/// server refreshes its own 10 s connection timeout on any packet, so a
/// quarter of a minute of silence is a dead peer (crashed, partitioned,
/// black-holed), not a busy wire. Without this the game sat in "connected"
/// forever after the server stopped answering: nothing arrives, and nothing
/// turned that into a `NetUpdate::Lost`.
pub const LINK_SILENCE_TIMEOUT: Duration = Duration::from_secs(15);

/// Tracks "the link is up but has said nothing for too long".
///
/// One `Lost` line per silence: the flag is not reset by mere polling, so a
/// caller that keeps polling does not get the same event every frame. Any
/// real contact re-arms it.
#[derive(Debug, Default)]
struct LinkWatchdog {
    last_contact: Option<Instant>,
    reported: bool,
}

impl LinkWatchdog {
    fn connected(&mut self, now: Instant) {
        self.last_contact = Some(now);
        self.reported = false;
    }

    fn contact(&mut self, now: Instant) {
        if self.last_contact.is_some() {
            self.last_contact = Some(now);
            self.reported = false;
        }
    }

    fn disconnected(&mut self) {
        self.last_contact = None;
        self.reported = false;
    }

    /// Whether this poll should report the link lost.
    ///
    /// The first observation of a connected link starts the clock rather than
    /// expiring it: the bridge may have missed the `Connected` event only
    /// because the caller polls the lifecycle separately.
    fn expired(&mut self, connected: bool, now: Instant, timeout: Duration) -> bool {
        if !connected {
            self.disconnected();
            return false;
        }
        let Some(last) = self.last_contact else {
            self.last_contact = Some(now);
            return false;
        };
        if self.reported || now.saturating_duration_since(last) < timeout {
            return false;
        }
        self.reported = true;
        true
    }
}

/// Whether the loop should emit an input packet now.
///
/// The normal cadence is one packet per observed server tick. That cadence
/// has a hole: the observed tick comes from received snapshots, so a client
/// whose snapshots stop arriving (loss, a stalled send path) also stops
/// sending. The server then times it out for silence and the client never
/// learns why. A time-based heartbeat with the last observed tick keeps the
/// connection alive; the server treats the duplicate tick as stale, still
/// acks it, and no simulation input is applied twice.
pub fn input_packet_due(
    observed_tick: u32,
    last_sent_tick: u32,
    since_last_send: Duration,
    heartbeat: Duration,
) -> bool {
    observed_tick != last_sent_tick || since_last_send >= heartbeat
}

/// Build the input packet the loop sends while playing.
///
/// The movement flags come straight from the camera controller, so what the
/// player sees moving is what the server simulates. `tick` is the observed
/// server tick (the server keys its ack by this value) and `session` is left
/// zero: `send_input` overwrites it with the negotiated session, and a
/// caller that never negotiated cannot poison the field.
pub fn input_packet(tick: u32, delta_time: f32, movement: &CameraMovement) -> InputPacket {
    input_packet_with_station(tick, delta_time, movement, None)
}

/// Same packet, carrying one station interaction (fire, reload, ammo choice…).
///
/// One-shot by contract: the server acts on whatever interaction is present in
/// every packet it receives, so the caller passes it on exactly one packet and
/// clears it afterwards (see the key handling in `main.rs`).
pub fn input_packet_with_station(
    tick: u32,
    delta_time: f32,
    movement: &CameraMovement,
    station_interaction: Option<StationInteraction>,
) -> InputPacket {
    let signed = |pressed: bool, positive: f32| if pressed { positive } else { 0.0 };
    InputPacket {
        tick,
        delta_time: delta_time.clamp(0.0, 0.25),
        move_forward: signed(movement.forward, 1.0) + signed(movement.backward, -1.0),
        move_right: signed(movement.right, 1.0) + signed(movement.left, -1.0),
        move_up: signed(movement.up, 1.0) + signed(movement.down, -1.0),
        // The ship's rudder is a later slice: rotation stays camera-side for
        // now, so the packet carries no rotation intent rather than a wrong
        // one.
        yaw: 0.0,
        pitch: 0.0,
        roll: 0.0,
        actions: InputActions::NONE,
        station_interaction,
        session: 0,
    }
}

/// One event the loop acts on. The mapping from `ClientEvent` lives in
/// [`NetBridge::poll`]; this type is what the loop matches on.
#[derive(Debug, Clone, PartialEq)]
pub enum NetUpdate {
    /// The server answered ConnectAccept. The world clock starts here.
    Connected { server_tick: u64 },
    /// The attempt is over and it did not connect (refused, timed out, or
    /// the socket could not be used). The text is for the connecting panel.
    Failed(String),
    /// There was a connection and it is gone (remote disconnect or kick).
    Lost(String),
    /// The server answered a command. A refusal carries its reason so the
    /// UI can show why instead of the ack vanishing.
    CommandResult {
        command_id: u64,
        success: bool,
        error: Option<String>,
    },
    /// The operator's `say` announcement, world news for every player.
    Announcement(String),
}

/// The line a refused command gets in the log, or `None` when it succeeded.
///
/// Kept separate from the event plumbing so the "a refusal must say why"
/// contract is testable without a live link.
pub fn command_failure_line(command_id: u64, success: bool, error: Option<&str>) -> Option<String> {
    if success {
        return None;
    }
    Some(format!(
        "command {command_id} was refused: {}",
        error.unwrap_or("the server gave no reason")
    ))
}

/// One command the render thread can send the worker.
enum NetCommand {
    /// Stop the reactor: disconnect (if still up) and let the runtime drop,
    /// which aborts the net client's internal tasks.
    Shutdown,
}

/// The live link between the render loop and the server.
pub struct NetBridge {
    client: Arc<NetClient>,
    events: tokio_mpsc::Receiver<ClientEvent>,
    commands: Option<tokio_mpsc::UnboundedSender<NetCommand>>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Counters for the stats line: how much the bridge consumed silently.
    input_acks: u64,
    /// How many times the loop pulled a fresh world state (see
    /// [`NetBridge::take_latest_state`]).
    snapshots_seen: u64,
    /// Chat and announcement lines seen since the last drain, formatted for
    /// the on-screen log.
    chat_lines: Vec<String>,
    /// Every game event seen since the last drain, for local consumers such
    /// as the sound engine.
    game_events: Vec<GameEvent>,
    /// Declares a silent live link lost instead of waiting forever.
    watchdog: LinkWatchdog,
}

impl NetBridge {
    /// Start the net worker and put a connect attempt on the wire.
    ///
    /// The worker thread owns the runtime and the client for the tasks'
    /// lifetime; the render thread receives `Arc<NetClient>` handles for its
    /// synchronous calls (`send_input`, `is_connected`, `server_tick`). The
    /// `connect()` call happens inside the reactor context on purpose: the
    /// net client spawns its tasks with `tokio::spawn`, which panics outside
    /// a runtime.
    pub fn start(config: NetBridgeConfig) -> Result<Self, String> {
        let (report_tx, report_rx) = std::sync::mpsc::channel::<
            Result<(Arc<NetClient>, tokio_mpsc::Receiver<ClientEvent>), String>,
        >();
        let (commands_tx, mut commands_rx) = tokio_mpsc::unbounded_channel::<NetCommand>();

        let worker = std::thread::Builder::new()
            .name("rfs-net".to_string())
            .spawn(move || {
                let runtime = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(runtime) => runtime,
                    Err(e) => {
                        let _ = report_tx.send(Err(format!("tokio runtime: {e}")));
                        return;
                    }
                };
                runtime.block_on(async move {
                    let net_config = ClientConfig {
                        server_addr: config.server_addr,
                        // The local socket must be of the server's family:
                        // the default IPv4 wildcard cannot reach an IPv6 peer.
                        bind_addr: bind_addr_for(config.server_addr),
                        player_name: config.player_name.clone(),
                        // The dialect must pair with what the server was
                        // started with: the shipped config runs unsigned,
                        // and a keyed operator supplies the same secret
                        // through RFS_TOKEN (server_src/README.md). The
                        // build_version is announced on the wire, not
                        // enforced by a comparison.
                        build_version: env!("CARGO_PKG_VERSION").to_string(),
                        auth_token: config.auth_token.clone(),
                        ..ClientConfig::default()
                    };
                    let client = match NetClient::new(net_config).await {
                        Ok(client) => Arc::new(client),
                        Err(e) => {
                            let _ = report_tx.send(Err(format!(
                                "cannot bind the client socket for {}: {e}",
                                config.server_addr
                            )));
                            return;
                        }
                    };
                    let Some(events) = client.get_event_receiver() else {
                        let _ = report_tx
                            .send(Err("the net client produced no event receiver".to_string()));
                        return;
                    };

                    // The attempt starts here and its retry/timeout machinery
                    // lives on this reactor; the menu shows "Connecting..."
                    // until the first event answers it.
                    client.connect();
                    let _ = report_tx.send(Ok((client.clone(), events)));

                    // Park until the render thread asks to shut down (or drops
                    // the command channel). This keeps the reactor driving the
                    // net client's tasks.
                    let _ = commands_rx.recv().await;

                    // Local farewell. The server frees the slot either on this
                    // datagram or on its timeout sweep; the client itself is
                    // deliberately silent on a local disconnect (bug №245).
                    client.disconnect(DisconnectReason::ClientQuit);
                    // The farewell can fall back to the outbox writer's queue;
                    // dropping the runtime right after `disconnect` would abort
                    // that task before it flushed. One short turn of the
                    // reactor is enough and is not a wait on the network.
                    tokio::time::sleep(Duration::from_millis(20)).await;
                });
            })
            .map_err(|e| format!("cannot spawn the net thread: {e}"))?;

        match report_rx.recv_timeout(STARTUP_REPORT_TIMEOUT) {
            Ok(Ok((client, events))) => Ok(Self {
                client,
                events,
                commands: Some(commands_tx),
                worker: Some(worker),
                input_acks: 0,
                snapshots_seen: 0,
                chat_lines: Vec::new(),
                game_events: Vec::new(),
                watchdog: LinkWatchdog::default(),
            }),
            Ok(Err(message)) => {
                // The worker already exited; join to be sure.
                let _ = worker.join();
                Err(message)
            }
            Err(_) => {
                // Nothing reported in time: tell the worker to stop and wait
                // for it, so no bridge can outlive its owner.
                let _ = commands_tx.send(NetCommand::Shutdown);
                let _ = worker.join();
                Err(format!(
                    "the net thread did not report within {}",
                    STARTUP_REPORT_TIMEOUT.as_secs_f32()
                ))
            }
        }
    }

    /// Drain the events the worker delivered since the last call.
    ///
    /// The world is deliberately NOT among these: the net client coalesces
    /// world state into one slot (bug №175) and hands it out through
    /// [`NetBridge::take_latest_state`], because a queue of stale worlds is
    /// useless — only the newest one is ever rendered. What rides the event
    /// channel is the lifecycle (connect, refuse, disconnect), the
    /// per-entity traffic, and the operator's announcements. Counters cover
    /// the rest, the honest proof the wire is alive.
    pub fn poll(&mut self) -> Vec<NetUpdate> {
        let mut updates = Vec::new();
        let now = Instant::now();
        while let Ok(event) = self.events.try_recv() {
            match event {
                ClientEvent::Connected { server_tick, .. } => {
                    self.watchdog.connected(now);
                    updates.push(NetUpdate::Connected { server_tick });
                }
                ClientEvent::ConnectionFailed { reason } => {
                    self.watchdog.disconnected();
                    updates.push(NetUpdate::Failed(describe_reject(reason)));
                }
                ClientEvent::Disconnected { reason } => {
                    self.watchdog.disconnected();
                    updates.push(NetUpdate::Lost(describe_disconnect(reason)));
                }
                // An error on a LIVE link is transient protocol noise (a
                // malformed datagram is counted and dropped by the client);
                // ending the session for it would turn one bad packet into a
                // disconnect. Only a failed ATTEMPT maps to Failed, which is
                // what opens the failure dialog.
                ClientEvent::Error { error } => {
                    self.watchdog.contact(now);
                    match error_update(self.client.is_connected(), &error) {
                        Some(update) => updates.push(update),
                        None => eprintln!("[net] transient error on a live link: {error}"),
                    }
                }
                ClientEvent::GameEvent { event } => {
                    self.watchdog.contact(now);
                    match &event {
                        GameEvent::Announcement { text } => {
                            self.chat_lines.push(format!("[SERVER] {text}"));
                            updates.push(NetUpdate::Announcement(text.clone()));
                        }
                        GameEvent::ChatReceived {
                            message, channel, ..
                        } => {
                            self.chat_lines.push(format!("[{channel:?}] {message}"));
                        }
                        // The rest has no consumer on this bridge yet; the
                        // event still leaves through `take_game_events`.
                        _ => {}
                    }
                    self.game_events.push(event);
                }
                ClientEvent::InputAck { .. } => {
                    self.watchdog.contact(now);
                    self.input_acks += 1;
                }
                ClientEvent::CommandAck {
                    command_id,
                    success,
                    error,
                } => {
                    self.watchdog.contact(now);
                    updates.push(NetUpdate::CommandResult {
                        command_id,
                        success,
                        error,
                    });
                }
                _ => {}
            }
        }
        // The server can go quiet without closing the socket: a crash, a
        // partition or a black hole leaves the client "connected" with no
        // events at all. Turn that silence into the Lost the loop acts on.
        if self.watchdog.expired(
            self.client.is_connected(),
            Instant::now(),
            LINK_SILENCE_TIMEOUT,
        ) {
            updates.push(NetUpdate::Lost(format!(
                "the server has been silent for more than {} s",
                LINK_SILENCE_TIMEOUT.as_secs()
            )));
        }
        updates
    }

    /// The live client, for the loop's synchronous calls.
    pub fn client(&self) -> &NetClient {
        &self.client
    }

    /// Whether the server has accepted the connection.
    pub fn is_connected(&self) -> bool {
        self.client.is_connected()
    }

    /// Our own id on the wire, once the server answered ConnectAccept. The
    /// server echoes it in every player snapshot's `player_id`, which is
    /// what binds "our" crew member to us: the display name is not unique
    /// (the server names every connection `player`).
    pub fn connection_id(&self) -> Option<u32> {
        self.client.connection_id()
    }

    /// The newest world state the client holds, if any has arrived.
    ///
    /// Pulled, not pushed: the net client coalesces the whole-world state
    /// into one slot (bug №175), so the loop asks for the latest instead of
    /// draining a queue of worlds that are already stale. Every pull that
    /// returns a snapshot counts in [`NetBridge::snapshots_seen`].
    ///
    /// The main loop consumes the latest snapshot for world sync/rendering
    /// (see `src/main.rs`, server-world apply path) and also uses bridge
    /// stats for diagnostics. This returns the newest coalesced snapshot,
    /// if any has arrived since the previous pull.
    pub fn take_latest_state(&mut self) -> Option<Arc<Snapshot>> {
        match self.client.take_latest_state() {
            Some(ClientEvent::StateUpdate { snapshot }) => {
                self.snapshots_seen += 1;
                // A pulled snapshot is contact even when no lifecycle event
                // rode the channel this frame.
                self.watchdog.contact(Instant::now());
                Some(snapshot)
            }
            // The slot only ever holds a StateUpdate or `None` (the writers
            // are the snapshot/delta apply paths); the catch-all keeps the
            // contract honest if that ever changes.
            Some(_) => None,
            None => None,
        }
    }

    /// How many times a fresh world state was pulled since the bridge was
    /// created.
    pub fn snapshots_seen(&self) -> u64 {
        self.snapshots_seen
    }

    /// Chat and announcement lines seen since the last call, already
    /// formatted for the on-screen log.
    pub fn take_chat_lines(&mut self) -> Vec<String> {
        std::mem::take(&mut self.chat_lines)
    }

    /// Every game event seen since the last call, for local consumers such as
    /// the sound engine.
    pub fn take_game_events(&mut self) -> Vec<GameEvent> {
        std::mem::take(&mut self.game_events)
    }

    /// How many input acks arrived since the bridge was created.
    pub fn input_acks(&self) -> u64 {
        self.input_acks
    }

    /// Events the net client had to drop because its channel was full.
    pub fn events_dropped(&self) -> u64 {
        self.client.events_dropped()
    }

    /// Outgoing packets the net client's outbox had to drop.
    pub fn dropped_outbox(&self) -> u64 {
        self.client.dropped_outbox()
    }

    /// Stop the worker and tear the link down. Idempotent: a second call is
    /// a no-op, and `Drop` runs it too.
    pub fn shutdown(&mut self) {
        if let Some(worker) = self.worker.take() {
            if let Some(commands) = &self.commands {
                let _ = commands.send(NetCommand::Shutdown);
            }
            self.commands = None;
            // The worker wakes, disconnects, and drops the runtime, which
            // aborts the net client's tasks.
            let _ = worker.join();
        }
    }
}

impl Drop for NetBridge {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// What a `ClientEvent::Error` means for the loop: a failed attempt when the
/// link never came up, nothing (just a diagnostic) when it is live.
fn error_update(connected: bool, error: &str) -> Option<NetUpdate> {
    (!connected).then(|| NetUpdate::Failed(error.to_string()))
}

/// A human line for a connect refusal, for the connecting panel.
fn describe_reject(reason: ConnectRejectReason) -> String {
    match reason {
        ConnectRejectReason::VersionMismatch => "version mismatch".to_string(),
        ConnectRejectReason::ServerFull => "the server is full".to_string(),
        ConnectRejectReason::Banned => "banned".to_string(),
        ConnectRejectReason::InvalidData => "the server refused the data".to_string(),
        ConnectRejectReason::MatchNotFound => "no match is running".to_string(),
        ConnectRejectReason::MatchFull => "the match is full".to_string(),
        ConnectRejectReason::InternalError => "server error".to_string(),
    }
}

/// A human line for a remote disconnect, for the connecting panel.
fn describe_disconnect(reason: DisconnectReason) -> String {
    match reason {
        DisconnectReason::ClientQuit => "the client quit".to_string(),
        DisconnectReason::Kicked => "kicked by the operator".to_string(),
        DisconnectReason::Timeout => "timed out".to_string(),
        DisconnectReason::ServerShutdown => "the server is shutting down".to_string(),
        DisconnectReason::Error => "the server closed the link".to_string(),
        DisconnectReason::Banned => "banned by the operator".to_string(),
        DisconnectReason::MatchEnded => "the match ended".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_literal_address_resolves_to_itself() {
        assert_eq!(
            resolve_server_addr("127.0.0.1:7777").unwrap(),
            "127.0.0.1:7777".parse().unwrap()
        );
        assert_eq!(
            resolve_server_addr(" 127.0.0.1:7777 ").unwrap(),
            "127.0.0.1:7777".parse().unwrap()
        );
    }

    #[test]
    fn a_host_name_resolves_through_the_system() {
        // `localhost` needs no network: the resolver answers from the hosts
        // file, so this holds on a machine with no link at all.
        let resolved = resolve_server_addr("localhost:7777").unwrap();
        assert_eq!(resolved.port(), 7777);
        // Whatever the system answered, the local socket is bound in the
        // same family - the IPv4 wildcard cannot reach an IPv6 peer.
        assert_eq!(
            bind_addr_for(resolved).is_ipv4(),
            resolved.is_ipv4(),
            "the bind family must follow the resolved server family"
        );
    }

    /// `localhost` commonly resolves to `::1` first; the shipped server
    /// listens on IPv4, so an IPv4 answer must win when there is one.
    #[test]
    fn an_ipv6_first_resolution_prefers_ipv4() {
        let v6: SocketAddr = "[::1]:7777".parse().unwrap();
        let v4: SocketAddr = "127.0.0.1:7777".parse().unwrap();
        assert_eq!(prefer_ipv4(vec![v6, v4]), Some(v4));
        // Only IPv6: it is still used, not discarded.
        assert_eq!(prefer_ipv4(vec![v6]), Some(v6));
        assert_eq!(prefer_ipv4(Vec::new()), None);
    }

    #[test]
    fn the_bind_address_matches_the_server_family() {
        let v4 = bind_addr_for("127.0.0.1:7777".parse().unwrap());
        assert!(v4.is_ipv4() && v4.port() == 0, "{v4}");
        let v6 = bind_addr_for("[::1]:7777".parse().unwrap());
        assert!(v6.is_ipv6() && v6.port() == 0, "{v6}");
    }

    /// A live link that stops answering must be declared lost exactly once,
    /// and any real contact must re-arm it.
    #[test]
    fn a_silent_link_is_declared_lost_exactly_once() {
        let timeout = LINK_SILENCE_TIMEOUT;
        let base = Instant::now();
        let mut watchdog = LinkWatchdog::default();

        // The first observation starts the clock; it does not expire it.
        assert!(!watchdog.expired(true, base, timeout));
        assert!(!watchdog.expired(true, base + timeout / 2, timeout));

        assert!(watchdog.expired(true, base + timeout, timeout));
        assert!(
            !watchdog.expired(true, base + timeout * 2, timeout),
            "one silence must produce one Lost line, not one per poll"
        );

        // A late packet proves the link is alive again: re-arm.
        watchdog.contact(base + timeout * 2);
        assert!(!watchdog.expired(true, base + timeout * 2, timeout));
        assert!(watchdog.expired(true, base + timeout * 3, timeout));

        // A link that is down is not "silent": nothing to report.
        let mut down = LinkWatchdog::default();
        down.connected(base);
        down.disconnected();
        assert!(!down.expired(false, base + timeout * 2, timeout));
    }

    #[test]
    fn a_bad_spec_is_a_message_not_a_panic() {
        assert!(resolve_server_addr("").is_err());
        assert!(resolve_server_addr("no-port-here").is_err());
        assert!(resolve_server_addr("127.0.0.1:99999").is_err());
    }

    #[test]
    fn wasd_map_onto_the_throttle_axes() {
        let mut movement = CameraMovement::default();
        movement.forward = true;
        movement.right = true;
        let packet = input_packet(7, 0.016, &movement);
        assert_eq!(packet.tick, 7);
        assert!((packet.move_forward - 1.0).abs() < 1e-6, "W is full ahead");
        assert!((packet.move_right - 1.0).abs() < 1e-6, "D is full right");
        assert!((packet.move_up).abs() < 1e-6, "no vertical keys pressed");

        let mut movement = CameraMovement::default();
        movement.backward = true;
        movement.left = true;
        let packet = input_packet(8, 0.016, &movement);
        assert!((packet.move_forward + 1.0).abs() < 1e-6, "S is full astern");
        assert!((packet.move_right + 1.0).abs() < 1e-6, "A is full left");
    }

    #[test]
    fn no_keys_is_a_neutral_packet() {
        let movement = CameraMovement::default();
        let packet = input_packet(1, 1.0, &movement);
        assert!((packet.move_forward).abs() < 1e-6);
        assert!((packet.move_right).abs() < 1e-6);
        // A dragged window must not report a second-long step.
        assert!((packet.delta_time - 0.25).abs() < 1e-6);
        assert_eq!(packet.actions, InputActions::NONE);
        assert!(packet.station_interaction.is_none());
        // The session is stamped by send_input, never by this constructor.
        assert_eq!(packet.session, 0);
    }

    /// A one-shot station action travels in the packet it was pressed for,
    /// and the plain constructor carries none.
    #[test]
    fn a_station_interaction_rides_exactly_one_packet() {
        use rfs_core::entity::EntityId;
        use rfs_core::packet::StationAction;

        let packet = input_packet_with_station(
            7,
            0.016,
            &CameraMovement::default(),
            Some(StationInteraction {
                station_id: EntityId::new(2001),
                action: StationAction::Fire,
                value: 0.0,
            }),
        );
        let interaction = packet.station_interaction.expect("the action rides along");
        assert_eq!(interaction.station_id, EntityId::new(2001));
        assert_eq!(interaction.action, StationAction::Fire);

        // The plain constructor is the same packet with nothing to act on.
        assert!(input_packet(7, 0.016, &CameraMovement::default())
            .station_interaction
            .is_none());
    }

    /// Bug №962: a quiet client must still emit a packet after the heartbeat
    /// interval even if no snapshot advanced the observed tick.
    #[test]
    fn a_quiet_client_still_sends_on_the_heartbeat() {
        let heartbeat = INPUT_HEARTBEAT_INTERVAL;
        // Same tick, before the interval: no packet.
        assert!(!input_packet_due(
            10,
            10,
            heartbeat - Duration::from_millis(1),
            heartbeat
        ));
        // Same tick, at the interval: the liveness packet goes out.
        assert!(input_packet_due(10, 10, heartbeat, heartbeat));
        // A new tick always sends, no matter how recently the last one went.
        assert!(input_packet_due(11, 10, Duration::ZERO, heartbeat));
    }

    #[test]
    fn every_refusal_reads_as_a_line() {
        for reason in [
            ConnectRejectReason::VersionMismatch,
            ConnectRejectReason::ServerFull,
            ConnectRejectReason::Banned,
            ConnectRejectReason::InvalidData,
            ConnectRejectReason::MatchNotFound,
            ConnectRejectReason::MatchFull,
            ConnectRejectReason::InternalError,
        ] {
            let line = describe_reject(reason);
            assert!(!line.is_empty(), "{reason:?} must have a line");
        }
    }

    #[test]
    fn every_disconnect_reason_reads_as_a_line() {
        for reason in [
            DisconnectReason::ClientQuit,
            DisconnectReason::Kicked,
            DisconnectReason::Timeout,
            DisconnectReason::ServerShutdown,
            DisconnectReason::Error,
            DisconnectReason::Banned,
            DisconnectReason::MatchEnded,
        ] {
            let line = describe_disconnect(reason);
            assert!(!line.is_empty(), "{reason:?} must have a line");
        }
    }

    /// A refused command must keep its reason: the ack used to be dropped in
    /// the bridge's catch-all, so the UI could never say why.
    #[test]
    fn a_refused_command_keeps_its_reason() {
        assert_eq!(command_failure_line(7, true, None), None);
        let line = command_failure_line(7, false, Some("no ammo")).expect("a refusal is a line");
        assert!(line.contains("no ammo"), "{line}");
        assert!(line.contains('7'), "{line}");
        let line = command_failure_line(8, false, None).expect("a refusal is a line");
        assert!(line.contains("no reason"), "{line}");
    }

    #[test]
    fn an_error_on_a_live_link_does_not_end_the_session() {
        assert_eq!(
            error_update(false, "connect timeout"),
            Some(NetUpdate::Failed("connect timeout".into())),
            "a failed attempt must reach the failure dialog"
        );
        assert_eq!(
            error_update(true, "a malformed datagram was dropped"),
            None,
            "a transient protocol error must not disconnect a live session"
        );
    }

    #[test]
    fn a_fresh_bridge_holds_no_world_state() {
        // The address has no server behind it, but the bridge is created
        // the moment its thread reports — the report does not wait for the
        // handshake — which is the state the loop holds during the first
        // frames of any attempt.
        let mut bridge = NetBridge::start(NetBridgeConfig {
            server_addr: "127.0.0.1:1".parse().unwrap(),
            player_name: "unit-test".to_string(),
            auth_token: None,
        })
        .expect("bridge start");

        assert!(
            bridge.take_latest_state().is_none(),
            "no world state before the server has sent any"
        );
        assert_eq!(bridge.snapshots_seen(), 0);

        bridge.shutdown();
    }
}
