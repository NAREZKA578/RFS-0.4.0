//! Per-datagram authentication (bug №700, owner plan point 1).
//!
//! Every datagram going across the wire now carries, **before** the packet
//! header, an authentication block:
//!
//! ```text
//! [tag: 16 bytes][seq: 8 bytes big-endian][packet bytes: header + payload]
//! ```
//!
//! The tag is HMAC-SHA256 truncated to 16 bytes over
//! `direction || seq_be || packet_bytes`, keyed by the match's shared secret
//! during the bootstrap and by a per-connection key afterwards.
//! Length is integrity: a tampered or forged datagram refuses at the same
//! door a malformed one does, with no state allocated and no event emitted.
//!
//! The direction constants fold into the MAC input so a client-to-server
//! datagram cannot be replayed toward the client — the two sides would have
//! to agree on the secret anyway, and reflection against the same secret is
//! the first trick to try.
//!
//! The sequence numbers make a captured datagram useless: the receiver keeps
//! a small sliding window per sender and refuses anything older than it has
//! already seen or equal to it. UDP reorder is real, so the window is wide
//! rather than a strict "ever increasing" check.
//!
//! Bug №1057: the key is per connection and direction, not the match secret
//! alone. The connect handshake agrees on an ephemeral X25519 secret, mixes
//! it with both handshake nonces into a root, and derives the handshake and
//! session keys from that root (item 1.2); the PSK only authenticates the
//! bootstrap datagrams. Two senders therefore never share a (key, nonce)
//! pair even when their sequence counters line up.
//!
//! Without a token both sides speak the same unsigned dialect: the block is
//! still there (a zero tag over the ordinary, advancing send sequence) so the
//! framing files never fork, but nothing is verified, and the server says so
//! in its log at startup. Secrecy is explicitly out of scope — this layer
//! proves who sent the datagram and that it was not altered, and it proves
//! nothing else.
//!
//! ## Threat model (owner decision, 2026-12-18)
//!
//! In scope: passive interception and active tampering, injection, replay
//! and man-in-the-middle from parties outside a connection. The owner names
//! state actors as the expected adversary, so "active" counts, not only
//! reading.
//!
//! Out of scope for now: one match participant impersonating the server.
//! Every client holds the same pre-shared secret, so the PSK MAC proves
//! "holds the match secret", not "is the server". The connect handshake now
//! runs ephemeral X25519 authenticated by that PSK (bug №1057, item 1.2):
//! two clients never share a key, so a passive participant cannot read
//! another's traffic. An active one could still claim to be the server,
//! which keeps this clause open until the server has an identity of its own.
//! Bug №1057 was the keystream reuse this model exposed.

use hmac::{Hmac, Mac};
use sha2::Sha256;

type HmacSha256 = Hmac<Sha256>;
/// A pre-keyed HMAC-SHA256 context. Cloning is cheap enough for per-datagram
/// use and avoids repeating key normalization on the hot path (bug №941).
pub type KeyedMac = HmacSha256;

/// Builds a keyed MAC from raw key bytes. HMAC accepts any key length.
pub fn key_mac(key: &[u8]) -> KeyedMac {
    HmacSha256::new_from_slice(key).expect("HMAC accepts any key length")
}

/// The truncated HMAC over one datagram. 16 bytes is the standard margin for
/// a 256-bit hash in byte-oriented protocol wrappers.
pub const TAG_LEN: usize = 16;
/// The per-sender replay counter, one consumer of the same framing.
pub const SEQ_LEN: usize = 8;
/// The whole block every datagram grows by. Stated in the core budget where
/// the wire economy is defined along with it; this is the one statement, not a
/// second copy of the number.
pub const AUTH_WIRE_LEN: usize = rfs_core::packet::AUTH_WIRE_LEN;
// The block is a tag plus a sequence number. If either half is resized, the
// core budget and this framing must move together or the wire arithmetic lies.
const _: () = assert!(AUTH_WIRE_LEN == TAG_LEN + SEQ_LEN);

/// Which way a datagram travels, folded into the MAC input.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Direction {
    ServerToClient,
    ClientToServer,
}

impl Direction {
    fn byte(self) -> u8 {
        match self {
            Self::ServerToClient => b's',
            Self::ClientToServer => b'c',
        }
    }
}

fn tag_from_mac(mac: &KeyedMac, direction: Direction, seq: u64, packet: &[u8]) -> [u8; TAG_LEN] {
    let mut mac = mac.clone();
    mac.update(&[direction.byte()]);
    mac.update(&seq.to_be_bytes());
    mac.update(packet);
    let full = mac.finalize().into_bytes();
    let mut out = [0u8; TAG_LEN];
    out.copy_from_slice(&full[..TAG_LEN]);
    out
}

/// The HMAC tag over one packet, or the zero tag of the unsigned dialect.
pub fn tag(key: Option<&[u8]>, direction: Direction, seq: u64, packet: &[u8]) -> [u8; TAG_LEN] {
    match key {
        // Unsigned dialect: the block exists so the framing never forks,
        // and the zero tag is what both sides write and expect.
        None => [0u8; TAG_LEN],
        Some(key) => tag_from_mac(&key_mac(key), direction, seq, packet),
    }
}

/// Like [`tag`], but reuses a pre-keyed MAC (bug №941 hot path).
pub fn tag_mac(
    mac: Option<&KeyedMac>,
    direction: Direction,
    seq: u64,
    packet: &[u8],
) -> [u8; TAG_LEN] {
    match mac {
        None => [0u8; TAG_LEN],
        Some(mac) => tag_from_mac(mac, direction, seq, packet),
    }
}

/// The name of this wire construction: **RSW-1 (RFS Secure Wire)**.
///
/// Encrypt-then-MAC for per-connection keys: ChaCha20 (our own, RFC 8439,
/// `cipher`) over the payload, then HMAC-SHA256 over the ciphertext.
/// Verifying before decrypting is what keeps a forged datagram from ever
/// reaching the cipher. The PSK bootstrap is authenticate-only (see
/// [`WireKey`]): there is no stream cipher to reuse before a connection key
/// exists.
pub const SECURE_WIRE_VERSION: u8 = 1;

/// Domain separator for every RSW-1 key derivation (bug №1057).
const KEY_DOMAIN: &[u8] = b"rfs-net/rsw-1";

/// The per-connection root of the key schedule (bug №1057, item 1.2): the
/// X25519 shared secret mixed with both handshake nonces.
///
/// The PSK authenticates the transcript (the Connect and Challenge MACs), but
/// it is deliberately not an input here: every client of a match holds the
/// same PSK, and a root that included it would be the same for all of them.
/// The X25519 shared secret is what makes two clients' roots different.
pub fn handshake_root(ecdh: &[u8; 32], client_nonce: u128, challenge_nonce: u128) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(KEY_DOMAIN);
    hasher.update(b"/root");
    hasher.update(ecdh);
    hasher.update(client_nonce.to_le_bytes());
    hasher.update(challenge_nonce.to_le_bytes());
    hasher.finalize().into()
}

/// A handshake-direction key from the connection root (bug №1057, item 1.2).
pub fn handshake_key(root: &[u8; 32], direction: Direction) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(root);
    hasher.update(KEY_DOMAIN);
    hasher.update(b"/handshake");
    hasher.update([direction.byte()]);
    hasher.finalize().into()
}

/// A session-direction key: the same root, expanded with the session number
/// the accept carries (bug №1057, item 1.2).
pub fn session_key(root: &[u8; 32], direction: Direction, session: u128) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(root);
    hasher.update(KEY_DOMAIN);
    hasher.update(b"/session");
    hasher.update([direction.byte()]);
    hasher.update(session.to_le_bytes());
    hasher.finalize().into()
}

/// A fresh X25519 ephemeral pair for one connect attempt (bug №1057, item
/// 1.2). The randomness comes from the OS CSPRNG, like the control token.
pub(crate) fn ephemeral_pair() -> (x25519_dalek::StaticSecret, [u8; 32]) {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("the OS CSPRNG must supply the ephemeral key");
    let secret = x25519_dalek::StaticSecret::from(bytes);
    let public = x25519_dalek::PublicKey::from(&secret);
    (secret, public.to_bytes())
}

/// Agree with `peer_public` and mix the result with both handshake nonces
/// into the connection root. `None` when the shared secret is the all-zero
/// value: a low-order peer key would make the root predictable from the
/// public nonces alone, so it is refused rather than used.
pub(crate) fn shared_root(
    secret: &x25519_dalek::StaticSecret,
    peer_public: [u8; 32],
    client_nonce: u128,
    challenge_nonce: u128,
) -> Option<[u8; 32]> {
    let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(peer_public));
    if !shared.was_contributory() {
        return None;
    }
    Some(handshake_root(
        shared.as_bytes(),
        client_nonce,
        challenge_nonce,
    ))
}

/// One selected wire key: the MAC half and, for connection keys, the
/// ChaCha20 half (bug №1057).
///
/// A per-connection key is 32 derived bytes used for both the tag and the
/// cipher. The PSK bootstrap is authenticate-only: the shared secret
/// authenticates the handshake datagrams that establish the nonce, and every
/// encryption happens under a key derived from it. That is deliberate — the
/// first Connect of every fresh client leaves at sequence 1 under the shared
/// secret, so encrypting it would hand two clients the same (key, nonce) and
/// let each XOR away the other's Connect (client id, player name, nonce).
/// The Connect's contents are not confidential (the nonce is a uniqueness
/// salt, not a secret) and the MAC still proves the sender holds the PSK.
///
/// Because a connection key and the PSK key are different MAC keys, a
/// receiver trying candidates (connection key first, PSK fallback) can tell
/// them apart by the tag alone: a wrong candidate fails verification before
/// any decryption, and only the right one opens the datagram.
#[derive(Clone)]
pub struct WireKey {
    mac: KeyedMac,
    /// `None` for the authenticate-only PSK bootstrap.
    cipher: Option<[u8; 32]>,
}

impl WireKey {
    /// The shared-secret bootstrap: MAC on the secret, no encryption.
    pub fn from_secret(secret: &[u8]) -> Self {
        Self {
            mac: key_mac(secret),
            cipher: None,
        }
    }

    /// A key already derived by the handshake: `handshake_key` or
    /// `session_key` (bug №1057, item 1.2).
    pub fn derived(key: [u8; 32]) -> Self {
        Self {
            mac: key_mac(&key),
            cipher: Some(key),
        }
    }
}

/// The nonce: the direction byte, three zero bytes and the 8-byte sequence
/// the replay window already tracks.
///
/// Bug №1057: this is unique per SENDER, not per key, so the key must be per
/// sender too. [`handshake_root`] mixes in the X25519 shared secret and both
/// handshake nonces, [`handshake_key`] adds the direction; with one sender
/// per (connection, direction) the pair is never reused. The bare
/// match-secret key was shared by every participant and both directions,
/// which is what made the nonce collide.
fn cipher_nonce(direction: Direction, seq: u64) -> [u8; 12] {
    let mut nonce = [0u8; 12];
    nonce[0] = direction.byte();
    nonce[4..].copy_from_slice(&seq.to_be_bytes());
    nonce
}

/// Encrypt or decrypt `data` in place: ChaCha20 is its own inverse.
fn crypt(key: &[u8; 32], direction: Direction, seq: u64, data: &mut [u8]) {
    crate::cipher::xor(key, 1, &cipher_nonce(direction, seq), data);
}

/// Prefixes `packet` with the authentication block in `out`, encrypting it
/// first when the key has a cipher (RSW-1). The PSK bootstrap key has none:
/// it authenticates without hiding.
pub fn seal_key(
    key: Option<&WireKey>,
    direction: Direction,
    seq: u64,
    packet: &[u8],
    out: &mut Vec<u8>,
) {
    // RSW-1 is encrypt-then-MAC: the tag covers the ciphertext, so a tampered
    // byte is refused before anything is decrypted. A MAC-only bootstrap key
    // has no cipher: its payload stays plaintext by design (bug №1057).
    let mut sealed = packet.to_vec();
    if let Some(cipher) = key.and_then(|key| key.cipher.as_ref()) {
        crypt(cipher, direction, seq, &mut sealed);
    }
    let start = out.len();
    out.resize(start + AUTH_WIRE_LEN, 0u8);
    let tag = match key {
        None => [0u8; TAG_LEN],
        Some(key) => tag_from_mac(&key.mac, direction, seq, &sealed),
    };
    out[start..start + TAG_LEN].copy_from_slice(&tag);
    out[start + TAG_LEN..].copy_from_slice(&seq.to_be_bytes());
    out.extend_from_slice(&sealed);
}

/// [`seal_key`] for the match-secret dialect, where the key is raw bytes.
pub fn seal(key: Option<&[u8]>, direction: Direction, seq: u64, packet: &[u8], out: &mut Vec<u8>) {
    let key = key.map(WireKey::from_secret);
    seal_key(key.as_ref(), direction, seq, packet, out);
}

/// Constant-time tag equality (bug №791): the fold runs over all TAG_LEN
/// bytes before collapsing to a bool, so a forged tag costs the same work
/// no matter which byte first differs and the refusal carries no timing
/// hint about how many leading bytes a forger got right. The naive `!=`
/// on slices short-circuits at the first differing byte — exactly the
/// oracle a forger wants. Both arguments are TAG_LEN long at the call
/// site, so there is no length leak either.
fn tags_equal(a: &[u8; TAG_LEN], b: &[u8]) -> bool {
    let mut diff = 0u8;
    for i in 0..TAG_LEN {
        diff |= a[i] ^ b[i];
    }
    diff == 0
}

/// Verifies and strips the block. `None` means the datagram is refused as
/// forged, tampered, or shaped like nothing this layer ever sent — the
/// caller drops it the same way it drops a packet too small to parse.
///
/// The plaintext is borrowed in the unsigned dialect (nothing to decrypt) and
/// owned once it was decrypted, which is why the payload is a `Cow`.
pub fn unseal_key<'a>(
    key: Option<&WireKey>,
    direction: Direction,
    datagram: &'a [u8],
) -> Option<(u64, std::borrow::Cow<'a, [u8]>)> {
    if datagram.len() < AUTH_WIRE_LEN {
        return None;
    }
    let (block, packet) = datagram.split_at(AUTH_WIRE_LEN);
    let seq = u64::from_be_bytes(block[TAG_LEN..].try_into().expect("SEQ_LEN = 8"));
    // Authenticate the ciphertext first: a forged datagram never reaches the
    // cipher.
    let tag = match key {
        None => [0u8; TAG_LEN],
        Some(key) => tag_from_mac(&key.mac, direction, seq, packet),
    };
    if !tags_equal(&tag, &block[..TAG_LEN]) {
        return None;
    }
    match key.and_then(|key| key.cipher.as_ref()) {
        None => Some((seq, std::borrow::Cow::Borrowed(packet))),
        Some(cipher) => {
            let mut plain = packet.to_vec();
            crypt(cipher, direction, seq, &mut plain);
            Some((seq, std::borrow::Cow::Owned(plain)))
        }
    }
}

/// [`unseal_key`] for the match-secret dialect, where the key is raw bytes.
pub fn unseal<'a>(
    key: Option<&[u8]>,
    direction: Direction,
    datagram: &'a [u8],
) -> Option<(u64, std::borrow::Cow<'a, [u8]>)> {
    let key = key.map(WireKey::from_secret);
    unseal_key(key.as_ref(), direction, datagram)
}

/// Largest forward step the replay window will believe. A packet is allowed
/// to arrive before older ones (UDP reorder is real), but one authenticated
/// datagram with a wildly future sequence must not be able to move the
/// high-water mark past legitimate traffic — that was a self-inflicted denial
/// of service: after a single far-future packet every honest sequence looked
/// stale. 1024 matches the forward-jump bound the fragment assembler already
/// uses for message ids.
pub use crate::limits::MAX_REPLAY_JUMP;

/// A 64-wide replay window, the classic anti-replay structure: bit `i` of
/// `seen` says whether `highest - i` was accepted. Sequence numbers start at
/// 1 on both senders and advance in EVERY dialect (the wire block exists
/// unsigned too); 0 is only the untouched counter's value and `accept`
/// refuses it because it proves no freshness. The window is consulted
/// whether or not a key is configured.
#[derive(Debug, Clone, Default)]
pub struct ReplayWindow {
    highest: u64,
    seen: u64,
}

impl ReplayWindow {
    /// Start a window whose sender is already at `seq` — a resumed session
    /// whose high-water mark came from state, not from observing traffic.
    pub fn starting_at(seq: u64) -> Self {
        Self {
            highest: seq,
            // Everything at or below the resumed high-water mark is already
            // behind us. Marking only `seq` itself left the 63 preceding
            // numbers "unseen", so a replay from before the resume could be
            // accepted; the whole window is marked instead (bug №1057).
            seen: if seq == 0 { 0 } else { u64::MAX },
        }
    }

    /// Whether this sequence may be applied now. Accepting a number marks
    /// it, so a second appearance refuses even inside the window.
    pub fn accept(&mut self, seq: u64) -> bool {
        if seq == 0 {
            return false;
        }
        // Senders wrap MAX -> 1 (zero is reserved for the unsigned dialect).
        // A small number right after a high-water mark near MAX is a new
        // epoch, not a massively stale packet; start a fresh window on it.
        if self.highest > u64::MAX - MAX_REPLAY_JUMP && seq <= MAX_REPLAY_JUMP {
            self.highest = seq;
            self.seen = 1;
            return true;
        }
        if seq > self.highest {
            let shift = seq - self.highest;
            // Anti-poison: refuse an implausible leap instead of letting one
            // authenticated datagram make all later honest packets look old.
            if shift > MAX_REPLAY_JUMP {
                return false;
            }
            // Everything older than the previous high falls out of the
            // window; a jump past it empties the mask entirely.
            let shift = shift as u32;
            self.seen = if shift >= 64 { 0 } else { self.seen << shift };
            self.seen |= 1;
            self.highest = seq;
            return true;
        }
        let back = self.highest - seq;
        if back >= 64 {
            return false;
        }
        let bit = 1u64 << back;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }

    /// Forget every sequence ever seen. Called only when the identity behind
    /// the window is replaced — a new session, a new server instance, or a
    /// fresh client socket — never as a reaction to an incoming packet.
    pub fn reset(&mut self) {
        self.highest = 0;
        self.seen = 0;
    }

    /// Like [`accept`], but an authenticated leap beyond [`MAX_REPLAY_JUMP`]
    /// re-bases the window on `seq` instead of locking the peer out forever
    /// (bug №1058). A long drop streak used to push the sender past the jump
    /// bound, after which every later datagram looked stale and the link was
    /// dead until a reconnect.
    ///
    /// `allow_resync` must only be true when the datagram's sequence is
    /// covered by a MAC of a PER-CONNECTION key, not the shared PSK
    /// (bug №1057). Any PSK holder can mint a valid PSK-MAC at any sequence,
    /// so accepting its leap would let one peer re-base another peer's
    /// window; a derived key belongs to this connection alone. In the
    /// unsigned dialect anyone can write the sequence, and re-basing on it
    /// would hand an off-path spoofer a remote off-switch for the victim's
    /// link.
    pub fn accept_or_resync(&mut self, seq: u64, allow_resync: bool) -> bool {
        if allow_resync && seq > self.highest && seq - self.highest > MAX_REPLAY_JUMP {
            self.highest = seq;
            self.seen = 1;
            return true;
        }
        self.accept(seq)
    }

    /// Highest accepted sequence, for diagnostics and window hand-off tests.
    pub fn highest(&self) -> u64 {
        self.highest
    }
}

#[cfg(test)]
mod auth_tests {
    use super::*;

    fn key() -> Vec<u8> {
        b"match-secret-for-tests".to_vec()
    }

    #[test]
    fn a_sealed_datagram_opens_to_its_packet() {
        let packet = b"packet bytes".as_slice();
        let mut wire = Vec::new();
        seal(
            Some(&key()),
            Direction::ClientToServer,
            1,
            packet,
            &mut wire,
        );
        assert_eq!(AUTH_WIRE_LEN + packet.len(), wire.len(), "framing");
        let (seq, rest) =
            unseal(Some(&key()), Direction::ClientToServer, &wire).expect("the block opens");
        assert_eq!(seq, 1);
        assert_eq!(rest, packet);
    }

    #[test]
    fn a_tampered_datagram_opens_to_nothing() {
        let packet = b"packet bytes".as_slice();
        let mut wire = Vec::new();
        seal(
            Some(&key()),
            Direction::ClientToServer,
            1,
            packet,
            &mut wire,
        );
        let last = wire.len() - 1;
        wire[last] ^= 0x80;
        assert!(unseal(Some(&key()), Direction::ClientToServer, &wire).is_none());
    }

    #[test]
    fn a_wire_from_the_other_direction_opens_to_nothing() {
        let packet = b"packet bytes".as_slice();
        let mut wire = Vec::new();
        seal(
            Some(&key()),
            Direction::ClientToServer,
            1,
            packet,
            &mut wire,
        );
        assert!(unseal(Some(&key()), Direction::ServerToClient, &wire).is_none());
    }

    #[test]
    fn a_foreign_secret_opens_to_nothing() {
        let packet = b"packet bytes".as_slice();
        let mut wire = Vec::new();
        seal(
            Some(&key()),
            Direction::ClientToServer,
            1,
            packet,
            &mut wire,
        );
        assert!(
            unseal(
                Some(b"the other match's secret".as_ref()),
                Direction::ClientToServer,
                &wire
            )
            .is_none(),
            "a datagram whose tag was made under a different secret must refuse"
        );
    }

    #[test]
    fn a_wrong_tag_refuses_at_every_offset() {
        // Bug №791: a forged tag must be refused no matter which byte is
        // wrong. Flips one tag byte at a time over all TAG_LEN offsets and
        // pins the refusal at each, then restores the datagram byte for
        // byte and pins that it still opens. The constant-time property
        // itself is by construction (the xor-fold in tags_equal), not by
        // timing measurement.
        let packet = b"packet bytes".as_slice();
        let mut wire = Vec::new();
        seal(
            Some(&key()),
            Direction::ClientToServer,
            1,
            packet,
            &mut wire,
        );
        for offset in 0..TAG_LEN {
            wire[offset] ^= 0x01;
            assert!(
                unseal(Some(&key()), Direction::ClientToServer, &wire).is_none(),
                "a tag differing only at byte {offset} must be refused"
            );
            wire[offset] ^= 0x01;
        }
        assert!(
            unseal(Some(&key()), Direction::ClientToServer, &wire).is_some(),
            "the loop must leave the datagram byte-identical to the sealed form"
        );
    }

    #[test]
    fn without_a_key_the_zero_block_passes_without_verification() {
        let packet = b"packet bytes".as_slice();
        let mut wire = Vec::new();
        seal(None, Direction::ClientToServer, 0, packet, &mut wire);
        assert_eq!(
            &tag(None, Direction::ClientToServer, 0, packet),
            &[0u8; TAG_LEN]
        );
        let (seq, rest) = unseal(None, Direction::ClientToServer, &wire).expect("unsigned opens");
        assert_eq!(seq, 0);
        assert_eq!(rest, packet);
    }

    #[test]
    fn a_window_refuses_the_same_sequence_twice() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(5));
        assert!(!window.accept(5));
        assert!(window.accept(6), "the next number still lands");
        assert!(!window.accept(6));
    }

    #[test]
    fn a_window_refuses_a_sequence_older_than_it_remembers() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(1));
        for n in 2..=64 {
            assert!(window.accept(n), "filling the window must hold, n={n}");
        }
        // Move the high-water mark far enough forward that 1 is genuinely
        // OUTSIDE the 64-wide window. Merely filling 1..=64 and asking for 1
        // again would hit the duplicate bit, not the window edge, and would
        // pass even if the eviction rule were broken.
        assert!(window.accept(100), "a legitimate forward jump");
        assert!(
            !window.accept(1),
            "99 behind the high-water mark must fall out of the window"
        );
        assert!(
            window.accept(65),
            "an unseen sequence INSIDE the window must still land"
        );
    }

    #[test]
    fn an_authenticated_leap_rebases_the_window_instead_of_locking_out() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(1));
        let leap = 1 + MAX_REPLAY_JUMP + 5;
        assert!(
            window.accept_or_resync(leap, true),
            "a MAC-covered leap must re-base, not kill the link (bug №1058)"
        );
        assert_eq!(window.highest(), leap);
        assert!(window.accept_or_resync(leap + 1, true));
    }

    #[test]
    fn an_unauthenticated_leap_still_cannot_poison_the_window() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(5));
        assert!(
            !window.accept_or_resync(u64::MAX - 1, false),
            "without a MAC the sequence is attacker-written: no re-basing"
        );
        assert_eq!(window.highest(), 5);
    }

    #[test]
    fn a_new_high_number_walks_the_window_forward() {
        let mut window = ReplayWindow::default();
        for n in 1..=64 {
            assert!(window.accept(n), "filling the window must hold, n={n}");
        }
        assert!(window.accept(65), "one past the high still lands");
        assert!(
            !window.accept(2),
            "2 is exactly on the outgoing edge of the window"
        );
        assert!(!window.accept(65), "and the new high is already marked");
    }

    #[test]
    fn a_window_absorbs_reorder_around_a_leap() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(1));
        assert!(window.accept(100));
        // 99 is inside the window and unseen, then 100 must stay marked.
        assert!(window.accept(99));
        assert!(!window.accept(100));
    }

    #[test]
    fn a_far_future_sequence_cannot_poison_the_window() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(5));
        assert!(
            !window.accept(u64::MAX - 1),
            "one absurd jump must not move the high-water mark"
        );
        assert_eq!(window.highest(), 5, "the rejected leap leaves no trace");
        assert!(window.accept(6), "honest traffic still lands");
        assert!(!window.accept(5), "and a real replay is still refused");
    }

    #[test]
    fn a_jump_at_the_bound_is_allowed_but_one_more_is_not() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(1));
        assert!(window.accept(1 + MAX_REPLAY_JUMP));
        assert_eq!(window.highest(), 1 + MAX_REPLAY_JUMP);
        assert!(!window.accept(2), "the far side of the window fell out");
    }

    #[test]
    fn resetting_the_window_opens_it_for_a_new_session() {
        let mut window = ReplayWindow::default();
        assert!(window.accept(900));
        window.reset();
        assert_eq!(window.highest(), 0);
        assert!(window.accept(1), "a fresh session starts at its own seq 1");
        assert!(
            !window.accept(1),
            "but replays in that session still refuse"
        );
    }

    #[test]
    fn a_sender_wrap_from_max_to_one_is_a_new_epoch() {
        let mut window = ReplayWindow::starting_at(u64::MAX - 1);
        assert!(window.accept(u64::MAX));
        assert!(window.accept(1), "the sender skips zero, so MAX wraps to 1");
        assert!(!window.accept(1), "the wrapped number is already marked");
        assert!(
            !window.accept(u64::MAX),
            "sequences from the previous epoch are now stale"
        );
    }

    /// Bug №1057: a resumed window starts with everything at or below its
    /// high-water mark already behind it. Marking only `seq` itself left the
    /// 63 preceding numbers acceptable, so a pre-resume replay could land.
    #[test]
    fn a_resumed_window_does_not_reopen_older_sequences() {
        let mut window = ReplayWindow::starting_at(100);
        assert!(!window.accept(100), "the resume point itself is consumed");
        assert!(
            !window.accept(99),
            "a sequence from before the resume must stay behind the window"
        );
        assert!(!window.accept(37), "the whole 64-wide window is marked");
        assert!(window.accept(101), "only the future is open");
    }

    /// Bug №1057 (item 1.2): the root is a function of the X25519 shared
    /// secret and both handshake nonces. Equal transcripts must agree (or the
    /// two sides could never talk); any difference must separate the key (or
    /// the keystream repeats).
    #[test]
    fn handshake_keys_separate_ephemeral_secrets_nonces_and_direction() {
        let ecdh = [7u8; 32];
        let same = handshake_root(&ecdh, 11, 22);
        assert_eq!(
            same,
            handshake_root(&ecdh, 11, 22),
            "the two sides of one handshake must derive the same root"
        );
        assert_ne!(
            same,
            handshake_root(&[8u8; 32], 11, 22),
            "a different ECDH secret must separate the root"
        );
        assert_ne!(
            same,
            handshake_root(&ecdh, 12, 22),
            "the client nonce is in the root"
        );
        assert_ne!(
            same,
            handshake_root(&ecdh, 11, 23),
            "the challenge nonce is in the root"
        );

        let c2s = handshake_key(&same, Direction::ClientToServer);
        assert_ne!(c2s, handshake_key(&same, Direction::ServerToClient));
        let session_one = session_key(&same, Direction::ClientToServer, 1);
        assert_ne!(
            session_one,
            session_key(&same, Direction::ClientToServer, 2)
        );
        assert_ne!(
            session_one,
            session_key(&same, Direction::ServerToClient, 1)
        );
        assert_ne!(session_one, c2s, "session and handshake keys are distinct");
    }

    /// Bug №1057 (item 1.2, the main property): two clients of one match hold
    /// the SAME PSK, but each has its own ephemeral secret. Against the same
    /// server key their roots differ, so at the same sequence they encrypt the
    /// same plaintext with different keystreams and neither key opens the
    /// other's datagram. This is what the PSK-only scheme could not do.
    #[test]
    fn two_clients_with_one_psk_cannot_derive_each_others_keys() {
        let (server_secret, server_public) = ephemeral_pair();
        let (client_a, client_a_public) = ephemeral_pair();
        let (client_b, client_b_public) = ephemeral_pair();

        let root_a = shared_root(&client_a, server_public, 11, 22).expect("a real key agrees");
        let root_b = shared_root(&client_b, server_public, 11, 22).expect("a real key agrees");
        // Each client's view equals the server's view of the same exchange.
        assert_eq!(
            root_a,
            shared_root(&server_secret, client_a_public, 11, 22).unwrap()
        );
        assert_eq!(
            root_b,
            shared_root(&server_secret, client_b_public, 11, 22).unwrap()
        );
        assert_ne!(root_a, root_b, "one PSK must not collapse two ephemerals");

        // A low-order peer key is refused, not turned into a guessable root.
        assert!(shared_root(&client_a, [0u8; 32], 11, 22).is_none());

        let seq = 7;
        let plaintext = b"the same packet bytes".as_slice();
        let first = WireKey::derived(handshake_key(&root_a, Direction::ClientToServer));
        let second = WireKey::derived(handshake_key(&root_b, Direction::ClientToServer));

        let mut wire_first = Vec::new();
        let mut wire_second = Vec::new();
        seal_key(
            Some(&first),
            Direction::ClientToServer,
            seq,
            plaintext,
            &mut wire_first,
        );
        seal_key(
            Some(&second),
            Direction::ClientToServer,
            seq,
            plaintext,
            &mut wire_second,
        );

        let cipher_first = &wire_first[AUTH_WIRE_LEN..];
        let cipher_second = &wire_second[AUTH_WIRE_LEN..];
        assert_ne!(
            cipher_first, cipher_second,
            "same seq under different clients produced the same ciphertext"
        );
        // Equal plaintexts cancel in the XOR, so a zero result would mean the
        // keystreams are equal; anything else proves they differ.
        assert!(
            cipher_first
                .iter()
                .zip(cipher_second)
                .any(|(a, b)| a ^ b != 0),
            "the two ciphertexts XOR to the plaintext XOR, i.e. one keystream"
        );

        assert!(
            unseal_key(Some(&first), Direction::ClientToServer, &wire_first).is_some(),
            "each datagram still opens under its own key"
        );
        assert!(
            unseal_key(Some(&first), Direction::ClientToServer, &wire_second).is_none(),
            "a candidate key that is not the sender's must fail the tag"
        );
        assert!(unseal_key(Some(&second), Direction::ClientToServer, &wire_first).is_none());
    }

    /// Bug №1057 (item 1.2): a Challenge whose server public key was swapped
    /// by a MITM is refused by the PSK MAC, and even a forged key would not
    /// agree with the server's root.
    #[test]
    fn a_swapped_public_key_breaks_the_psk_mac_and_the_root() {
        let secret = key();
        let challenge = rfs_core::packet::encode(&rfs_core::packet::ConnectChallengePacket {
            nonce: 5,
            server_pubkey: [3u8; 32],
            client_nonce: 0x1057,
        })
        .expect("challenge encodes");
        let mut wire = Vec::new();
        seal(
            Some(&secret),
            Direction::ServerToClient,
            1,
            &challenge,
            &mut wire,
        );
        assert!(unseal(Some(&secret), Direction::ServerToClient, &wire).is_some());
        // The public key is the tail of the postcard payload; a MITM has to
        // change it, and the PSK MAC covers it.
        let last = wire.len() - 1;
        wire[last] ^= 1;
        assert!(
            unseal(Some(&secret), Direction::ServerToClient, &wire).is_none(),
            "a swapped server public key must fail the PSK MAC"
        );

        // Even with the MAC out of the picture, the roots would disagree.
        let (server_secret, _) = ephemeral_pair();
        let (client_secret, client_public) = ephemeral_pair();
        let (_, mitm_public) = ephemeral_pair();
        let server_root = shared_root(&server_secret, client_public, 1, 2).unwrap();
        let client_root = shared_root(&client_secret, mitm_public, 1, 2).unwrap();
        assert_ne!(
            server_root, client_root,
            "a substituted public key must not yield the same connection root"
        );
    }

    /// Bug №1057 (г): every fresh client's first Connect leaves at sequence 1
    /// under the shared PSK. The bootstrap is authenticate-only, so the wire
    /// carries the plaintext and there is no keystream for a second client's
    /// payload to cancel: nothing is hidden behind a peer's Connect.
    ///
    /// The old encrypted bootstrap reused the keystream here, which is why the
    /// naive "ciphertext XOR differs from plaintext XOR" assertion cannot be
    /// the pin: with no cipher the payload IS the plaintext. This test pins
    /// that design decision and that the MAC still binds the content.
    #[test]
    fn two_connect_packets_at_sequence_one_carry_no_keystream() {
        use rfs_core::packet::{encode, ConnectPacket, PROTOCOL_VERSION};

        let secret = key();
        let key = WireKey::from_secret(&secret);
        let first = encode(&ConnectPacket {
            client_id: uuid::Uuid::new_v4(),
            protocol_version: PROTOCOL_VERSION,
            player_name: "first-client".into(),
            build_version: "test".into(),
            client_nonce: 0x1057,
            client_pubkey: [1u8; 32],
        })
        .expect("connect encodes");
        let second = encode(&ConnectPacket {
            client_id: uuid::Uuid::new_v4(),
            protocol_version: PROTOCOL_VERSION,
            player_name: "second-client".into(),
            build_version: "test".into(),
            client_nonce: 0x1058,
            client_pubkey: [2u8; 32],
        })
        .expect("connect encodes");

        let mut wire_first = Vec::new();
        let mut wire_second = Vec::new();
        seal_key(
            Some(&key),
            Direction::ClientToServer,
            1,
            &first,
            &mut wire_first,
        );
        seal_key(
            Some(&key),
            Direction::ClientToServer,
            1,
            &second,
            &mut wire_second,
        );

        assert_eq!(
            &wire_first[AUTH_WIRE_LEN..],
            &first[..],
            "the bootstrap must not invent a keystream to XOR away"
        );
        assert_eq!(&wire_second[AUTH_WIRE_LEN..], &second[..]);
        assert_ne!(
            &wire_first[..TAG_LEN],
            &wire_second[..TAG_LEN],
            "the MAC still distinguishes the two Connects"
        );

        wire_first[AUTH_WIRE_LEN] ^= 1;
        assert!(
            unseal_key(Some(&key), Direction::ClientToServer, &wire_first).is_none(),
            "a flipped payload byte must fail the MAC"
        );
    }
}
