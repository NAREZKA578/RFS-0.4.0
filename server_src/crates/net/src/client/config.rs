use crate::connection::ConnectionConfig;
use rfs_core::time::TICK_RATE;
use std::net::SocketAddr;

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub bind_addr: SocketAddr,
    pub server_addr: SocketAddr,
    pub connection_config: ConnectionConfig,
    pub snapshot_history: usize,
    pub tick_rate: u32,
    pub max_bandwidth_bps: f64,
    pub enable_bandwidth_limit: bool,
    /// Stage I: opt-in cap on bytes received per bandwidth window. Checked
    /// before auth or parsing, so a datagram flood cannot buy work at all.
    pub max_inbound_bps: f64,
    pub enable_inbound_limit: bool,
    pub player_name: String,
    pub build_version: String,
    /// Bug №700: the shared secret with the server. `None` or blank is the
    /// unsigned dialect — the server answers in kind, so a client with a
    /// token must not talk to a server without one and vice versa.
    pub auth_token: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            bind_addr: "0.0.0.0:0".parse().unwrap(),
            server_addr: "127.0.0.1:7777".parse().unwrap(),
            connection_config: ConnectionConfig::default(),
            // №755: 512 slots — the same resident window as the server side
            // (the merge-base ring and the interpolator both size from it).
            snapshot_history: 512,
            tick_rate: TICK_RATE,
            max_bandwidth_bps: 512.0 * 1024.0,
            enable_bandwidth_limit: false,
            max_inbound_bps: crate::limits::DEFAULT_MAX_INBOUND_BPS,
            enable_inbound_limit: false,
            player_name: "Player".to_string(),
            build_version: env!("CARGO_PKG_VERSION").to_string(),
            auth_token: None,
        }
    }
}
