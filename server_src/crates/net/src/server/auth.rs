//! The shared wire key and its per-address tables: the PSK, the outbound
//! sequence namespace and the derived handshake/session key generations.

use super::tables::sweep_address_table;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

/// Bug №700: the shared key and its outbound sequence table live in ONE
/// struct, so no send path re-implements "empty means unsigned" on its own.
pub(super) struct WireAuth {
    /// The PSK's own wire key, pre-keyed for the datagrams that stay on it:
    /// Connect (the server does not know the client nonce yet), rejects, and
    /// the fallback candidate.
    pub(super) psk: Arc<RwLock<Option<Arc<crate::auth::WireKey>>>>,
    pub(super) out_seq: Arc<Mutex<HashMap<SocketAddr, (Instant, u64)>>>,
    /// Stage I: when the outbound sequence table was last swept. A size-only
    /// sweep leaves stale addresses resident forever below the cap.
    pub(super) out_seq_swept: Arc<Mutex<Instant>>,
    /// Bug №1057: per-address connection keys. The handshake key is derived
    /// from the client's Connect nonce, the session keys from the session the
    /// accept carries. Bounded and TTL-swept exactly like `out_seq`.
    pub(super) peer_keys: Arc<Mutex<HashMap<SocketAddr, (Instant, PeerKeys)>>>,
    pub(super) peer_keys_swept: Arc<Mutex<Instant>>,
}

/// The key generations of one admitted address (bug №1057).
pub(super) struct PeerKeys {
    /// The client nonce of the attempt that admitted it. A retried Connect
    /// with the same nonce is the same attempt, not a new handshake.
    pub(super) client_nonce: u128,
    /// Handshake keys, kept so a retransmitted Confirm, or an Accept (and the
    /// world description) the client missed, still opens after the session
    /// key exists.
    pub(super) handshake_inbound: Arc<crate::auth::WireKey>,
    pub(super) handshake_outbound: Arc<crate::auth::WireKey>,
    /// C2S key for opening this peer's settled datagrams.
    pub(super) inbound: Arc<crate::auth::WireKey>,
    /// S2C key for sealing to this peer.
    pub(super) outbound: Arc<crate::auth::WireKey>,
}

impl WireAuth {
    pub(super) fn new() -> Self {
        Self {
            psk: Arc::new(RwLock::new(None)),
            out_seq: Arc::new(Mutex::new(HashMap::new())),
            out_seq_swept: Arc::new(Mutex::new(Instant::now())),
            peer_keys: Arc::new(Mutex::new(HashMap::new())),
            peer_keys_swept: Arc::new(Mutex::new(Instant::now())),
        }
    }

    /// Bug №700: the secret every datagram is keyed with. `None` or a
    /// blank token means the unsigned dialect — the caller says so in the
    /// log; here only the wire is concerned.
    pub(super) fn set_token(&self, token: Option<String>) {
        let token = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        *self.psk.write() = token
            .as_ref()
            .map(|t| Arc::new(crate::auth::WireKey::from_secret(t.as_bytes())));
    }

    pub(super) fn psk_key(&self) -> Option<Arc<crate::auth::WireKey>> {
        self.psk.read().clone()
    }

    /// Install the key generations of an admitted peer. Replaces any earlier
    /// entry for the address (a reconnect claims it) and sweeps the table.
    ///
    /// `root` is the X25519 connection root; the handshake keys come from it
    /// directly, the session keys add the session number.
    pub(super) fn install_peer(
        &self,
        addr: SocketAddr,
        client_nonce: u128,
        root: &[u8; 32],
        session: u128,
    ) {
        // The unsigned dialect has no keys at all: the zero block is the
        // whole framing, so there is nothing to install or trial.
        if self.psk_key().is_none() {
            return;
        }
        let handshake_inbound = Arc::new(crate::auth::WireKey::derived(
            crate::auth::handshake_key(root, crate::auth::Direction::ClientToServer),
        ));
        let handshake_outbound = Arc::new(crate::auth::WireKey::derived(
            crate::auth::handshake_key(root, crate::auth::Direction::ServerToClient),
        ));
        let inbound = Arc::new(crate::auth::WireKey::derived(crate::auth::session_key(
            root,
            crate::auth::Direction::ClientToServer,
            session,
        )));
        let outbound = Arc::new(crate::auth::WireKey::derived(crate::auth::session_key(
            root,
            crate::auth::Direction::ServerToClient,
            session,
        )));
        let now = Instant::now();
        let mut table = self.peer_keys.lock();
        let mut swept = self.peer_keys_swept.lock();
        sweep_address_table(&mut table, &mut swept, now);
        table.insert(
            addr,
            (
                now,
                PeerKeys {
                    client_nonce,
                    handshake_inbound,
                    handshake_outbound,
                    inbound,
                    outbound,
                },
            ),
        );
    }

    /// Forget a peer's keys when its connection goes away.
    pub(super) fn remove_peer(&self, addr: SocketAddr) {
        self.peer_keys.lock().remove(&addr);
    }

    /// The session key that opens this peer's datagrams, if it is admitted.
    /// Inbound traffic counts as use for the TTL, like an outbound send.
    pub(super) fn session_inbound(&self, addr: SocketAddr) -> Option<Arc<crate::auth::WireKey>> {
        let mut table = self.peer_keys.lock();
        let (last, keys) = table.get_mut(&addr)?;
        *last = Instant::now();
        Some(keys.inbound.clone())
    }

    /// The handshake key for opening this peer's retried handshake datagrams
    /// after the session key exists.
    pub(super) fn handshake_inbound(&self, addr: SocketAddr) -> Option<Arc<crate::auth::WireKey>> {
        self.peer_keys
            .lock()
            .get(&addr)
            .map(|(_, keys)| keys.handshake_inbound.clone())
    }

    /// The client nonce of the attempt this address was admitted under.
    pub(super) fn peer_client_nonce(&self, addr: SocketAddr) -> Option<u128> {
        self.peer_keys
            .lock()
            .get(&addr)
            .map(|(_, keys)| keys.client_nonce)
    }

    /// The key an ordinary outbound datagram to `addr` uses: the session key
    /// once the peer is admitted, the PSK before that.
    pub(super) fn outbound_key(&self, addr: SocketAddr) -> Option<Arc<crate::auth::WireKey>> {
        {
            let mut table = self.peer_keys.lock();
            if let Some((last, keys)) = table.get_mut(&addr) {
                *last = Instant::now();
                return Some(keys.outbound.clone());
            }
        }
        self.psk_key()
    }

    /// The S2C handshake key of a peer: the only key its client can hold
    /// before it parses ConnectAccept (and the reliable ledger may retransmit
    /// the accept, and the world description may overtake it, until it does).
    pub(super) fn handshake_outbound(&self, addr: SocketAddr) -> Option<Arc<crate::auth::WireKey>> {
        let handshake = self
            .peer_keys
            .lock()
            .get(&addr)
            .map(|(_, keys)| keys.handshake_outbound.clone());
        handshake.or_else(|| self.psk_key())
    }
}

/// Bug №700: the outbound sequence a peer's next datagram gets. Wrap skips
/// 0: 0 is the untouched counter's value, which the receiver refuses as
/// carrying no freshness, in every dialect (the unsigned one advances this
/// same counter).
///
/// Stage I: this is now the ONE server-to-client sequence namespace. The
/// handshake (Challenge/Reject) and every admitted connection's packets
/// consume the same per-address counter. Two counters used to restart at 1
/// on admit, so the Challenge and the very first ConnectAccept collided and
/// the client's replay window dropped the Accept as a duplicate. A single
/// continuous counter also keeps same-address reconnects ahead of the
/// client's window instead of behind it.
pub(super) fn next_out_seq(auth: &WireAuth, addr: SocketAddr) -> u64 {
    let now = Instant::now();
    let mut table = auth.out_seq.lock();
    let mut swept = auth.out_seq_swept.lock();
    sweep_address_table(&mut table, &mut swept, now);
    let entry = table.entry(addr).or_insert((now, 0));
    entry.0 = now;
    entry.1 = entry.1.wrapping_add(1);
    if entry.1 == 0 {
        entry.1 = 1;
    }
    entry.1
}
