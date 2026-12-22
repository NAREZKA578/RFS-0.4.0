use super::*;
use tracing::warn;

/// Bug №1057: the RSW-1 key state of the current `connect()` attempt.
///
/// Connect carries this client's ephemeral X25519 public key and a nonce; the
/// server answers with its own public key and a challenge nonce; both derive
/// the same root from the shared secret. The PSK only authenticates those two
/// datagrams (MAC) and is never a cipher key. Everything is reset at the
/// `connect()` boundary, so a reconnect never reuses a previous connection's
/// keystream. The derived keys are cached here because every datagram uses
/// them.
pub(super) struct WireKeys {
    /// The shared secret; `None` is the unsigned dialect.
    psk: Option<Vec<u8>>,
    /// Ephemeral X25519 secret of this connect attempt.
    ephemeral: x25519_dalek::StaticSecret,
    /// Its public key, sent in Connect.
    pub(super) public: [u8; 32],
    /// The client's per-connect nonce, sent in Connect.
    pub(super) client_nonce: u128,
    /// The connection root, once ConnectChallenge supplied the server's
    /// public key.
    pub(super) root: Option<[u8; 32]>,
    /// The session from ConnectAccept, if the accept arrived.
    pub(super) session: Option<u128>,
    /// Cached C2S key for the next send.
    pub(super) send: Option<crate::auth::WireKey>,
    /// Cached S2C candidates, most specific first, for trial unsealing.
    recv: Vec<RecvKey>,
}

/// One receive candidate: the key and whether it is a per-connection key.
/// Only a per-connection key may re-base the replay window (bug №1057): the
/// PSK is shared, so a PSK holder could otherwise forge a far-future sequence
/// that re-bases somebody else's window.
struct RecvKey {
    key: Option<crate::auth::WireKey>,
    connection: bool,
}

impl WireKeys {
    pub(super) fn new(psk: Option<Vec<u8>>) -> Self {
        let (ephemeral, public) = crate::auth::ephemeral_pair();
        let mut keys = Self {
            psk,
            ephemeral,
            public,
            client_nonce: 0,
            root: None,
            session: None,
            send: None,
            recv: Vec::new(),
        };
        keys.reset();
        keys
    }

    /// A new connect attempt: fresh ephemeral pair and nonce, no root or
    /// session yet.
    pub(super) fn reset(&mut self) {
        let (ephemeral, public) = crate::auth::ephemeral_pair();
        self.ephemeral = ephemeral;
        self.public = public;
        self.client_nonce = Uuid::new_v4().as_u128();
        self.root = None;
        self.session = None;
        self.rebuild();
    }

    /// ConnectChallenge: the server's ephemeral public key closes the
    /// exchange. A later Challenge for another key replaces the root while
    /// the handshake is still open; the newest Challenge is the one the
    /// server will match a Confirm against.
    pub(super) fn set_challenge(&mut self, server_public: [u8; 32], challenge_nonce: u128) -> bool {
        if self.session.is_some() {
            // The Accept already proved a root; a late or duplicated
            // Challenge must not re-derive the session key from another one.
            return false;
        }
        match crate::auth::shared_root(
            &self.ephemeral,
            server_public,
            self.client_nonce,
            challenge_nonce,
        ) {
            Some(root) => {
                self.root = Some(root);
                self.rebuild();
                true
            }
            None => {
                warn!("ConnectChallenge carried a non-contributory server public key; ignoring it");
                false
            }
        }
    }

    /// ConnectAccept arrived: from here on the session key is the connection's.
    pub(super) fn set_session(&mut self, session: u128) {
        self.session = Some(session);
        self.rebuild();
    }

    fn rebuild(&mut self) {
        let Some(psk) = self.psk.as_deref() else {
            self.send = None;
            self.recv = vec![RecvKey {
                key: None,
                connection: false,
            }];
            return;
        };
        let mut recv = Vec::with_capacity(3);
        self.send = match (self.root, self.session) {
            (Some(root), Some(session)) => {
                recv.push(RecvKey {
                    key: Some(crate::auth::WireKey::derived(crate::auth::session_key(
                        &root,
                        crate::auth::Direction::ServerToClient,
                        session,
                    ))),
                    connection: true,
                });
                Some(crate::auth::WireKey::derived(crate::auth::session_key(
                    &root,
                    crate::auth::Direction::ClientToServer,
                    session,
                )))
            }
            (Some(root), None) => Some(crate::auth::WireKey::derived(crate::auth::handshake_key(
                &root,
                crate::auth::Direction::ClientToServer,
            ))),
            // Before the Challenge there is no root: only Connect leaves, and
            // it is on the PSK (see `send_key`).
            (None, _) => None,
        };
        if let Some(root) = self.root {
            // Kept after the Accept too: a retransmitted Accept and a late
            // Challenge are sealed with the handshake key, and the client must
            // still recognise them.
            recv.push(RecvKey {
                key: Some(crate::auth::WireKey::derived(crate::auth::handshake_key(
                    &root,
                    crate::auth::Direction::ServerToClient,
                ))),
                connection: true,
            });
        }
        // The bootstrap: authenticate-only, shared by every client, so it may
        // never re-base the replay window.
        recv.push(RecvKey {
            key: Some(crate::auth::WireKey::from_secret(psk)),
            connection: false,
        });
        self.recv = recv;
    }

    /// The key for one outbound datagram. Connect stays on the PSK: it carries
    /// the public key and nonce the handshake keys are derived from, so the
    /// server must be able to open it before it knows either. The PSK
    /// bootstrap is authenticate-only (see `auth::WireKey`), so the Connect is
    /// MACed but not encrypted: every fresh client sends its first Connect at
    /// seq 1, and a cipher there would hand all of them the same keystream.
    pub(super) fn send_key(&self, packet_type: u8) -> Option<crate::auth::WireKey> {
        if packet_type == PacketType::Connect as u8 {
            return self.psk.as_deref().map(crate::auth::WireKey::from_secret);
        }
        match self.send.clone() {
            Some(key) => Some(key),
            // Bug №1057: before the Challenge there is no derived key. A
            // farewell (or any answer) must not silently fall back to the
            // zero block while a PSK is configured: that is an unauthenticated
            // downgrade. The PSK bootstrap still MACs it; only the unsigned
            // dialect (no PSK at all) legitimately writes the zero block.
            None => self.psk.as_deref().map(crate::auth::WireKey::from_secret),
        }
    }

    /// Trial unsealing: the receiver cannot know the packet type (the header
    /// is encrypted), so it tries every key it could be listening on. The
    /// third value says whether a per-connection key opened it, which is the
    /// only case where the replay window may re-base (bug №1057).
    pub(super) fn unseal<'a>(
        &self,
        datagram: &'a [u8],
    ) -> Option<(u64, std::borrow::Cow<'a, [u8]>, bool)> {
        for candidate in &self.recv {
            if let Some((seq, packet)) = crate::auth::unseal_key(
                candidate.key.as_ref(),
                crate::auth::Direction::ServerToClient,
                datagram,
            ) {
                return Some((seq, packet, candidate.connection));
            }
        }
        None
    }

    /// Whether an opened datagram is a handshake answer to the current
    /// attempt: still in handshake state and either the Challenge echoing the
    /// nonce this `connect()` generated or a Reject while that attempt is
    /// live.
    ///
    /// This is the ONLY PSK-sealed traffic allowed to re-base the replay
    /// window (bug №1057 reconnect). The server's per-address sequence does
    /// not reset between sessions, so after a long one its answer is more
    /// than `MAX_REPLAY_JUMP` ahead of the freshly reset window; refusing it
    /// would hang every reconnect. The Challenge's echo makes a replay from
    /// an earlier attempt fail to match. A Reject carries no nonce to check,
    /// so it is only accepted as fresh while `connect()` has an attempt in
    /// flight (`attempt_live`) and the session is still unset: an old reject
    /// replayed outside that narrow window changes nothing.
    pub(super) fn is_fresh_handshake_answer(&self, data: &[u8], attempt_live: bool) -> bool {
        if self.session.is_some() {
            return false;
        }
        let Ok((header, payload)) = deserialize_packet(data) else {
            return false;
        };
        match PacketType::from_u8(header.packet_type) {
            Some(PacketType::ConnectChallenge) => matches!(
                deserialize_limited::<ConnectChallengePacket>(payload),
                Ok(challenge) if challenge.client_nonce == self.client_nonce
            ),
            Some(PacketType::ConnectReject) => attempt_live,
            _ => false,
        }
    }
}
