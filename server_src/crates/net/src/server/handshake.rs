//! The challenge half of the handshake: the pending-challenge cell, the
//! X25519 root agreement and the server's own Challenge resend pass.

use super::auth::WireAuth;
use super::config::{CHALLENGE_RESEND_INTERVAL, CHALLENGE_TTL};
use super::send::send_reject;
use super::NetServer;
use crate::bandwidth::BandwidthTracker;
use parking_lot::RwLock;
use rfs_core::packet::*;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use tokio::net::UdpSocket;
use tracing::debug;

/// Bug №216: a Connect whose source address has not answered a challenge
/// yet. The recorded ConnectPacket is the one that carries the claimed
/// identity — when the nonce comes back, the admission proceeds with THESE
/// packets, not with the confirm's (a Confirm carries no identity at all).
pub(super) struct PendingChallenge {
    pub(super) nonce: u128,
    pub(super) connect: ConnectPacket,
    pub(super) since: Instant,
    /// Bug №902: when the Challenge was last put on the wire (first answer
    /// or a sweep resend). The TTL runs from `since`; this only paces the
    /// proactive resend.
    pub(super) last_sent: Instant,
    /// Bug №1057 (item 1.2): the server's ephemeral public key for this
    /// handshake, resent with every Challenge so a retry gets the same answer.
    pub(super) server_pubkey: [u8; 32],
    /// The X25519 connection root. Handshake keys derive from it now, and the
    /// session keys at admission; it lives no longer than the challenge.
    pub(super) root: [u8; 32],
}

/// Server side of the X25519 exchange for one handshake attempt (bug №1057,
/// item 1.2): a fresh ephemeral pair, agreement with the client's public key,
/// and the connection root mixed with both handshake nonces. `None` when the
/// client's key is non-contributory (a low-order point would make the root
/// predictable from the public nonces).
pub(super) fn server_root(
    connect: &ConnectPacket,
    challenge_nonce: u128,
) -> Option<([u8; 32], [u8; 32])> {
    let (secret, public) = crate::auth::ephemeral_pair();
    let root = crate::auth::shared_root(
        &secret,
        connect.client_pubkey,
        connect.client_nonce,
        challenge_nonce,
    )?;
    Some((public, root))
}

impl NetServer {
    /// Bug №902: repeat unanswered Challenges while their TTL is open.
    ///
    /// The handshake is UDP: a lost Challenge used to be recoverable only by
    /// the client's own Connect retry. The server already answers a retried
    /// Connect idempotently with the same nonce; this pass makes it repeat the
    /// answer on its own clock too, so a client that is waiting (or slow to
    /// retry) still gets through. The datagram is rebuilt from the stored
    /// attempt, so a resend is byte-identical in meaning to the first answer
    /// and a duplicated Challenge is idempotent on the client.
    pub(super) async fn resend_pending_challenges(
        socket: &Arc<UdpSocket>,
        pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
        bandwidth: &BandwidthTracker,
        auth: &Arc<WireAuth>,
    ) {
        // Snapshot the datagrams under the lock, then send with it released:
        // this future runs inside the receive loop and must stay `Send`.
        let mut resends: Vec<(SocketAddr, Vec<u8>)> = Vec::new();
        {
            let mut pending = pending_challenges.write();
            for (addr, challenge) in pending.iter_mut() {
                if challenge.since.elapsed() > CHALLENGE_TTL
                    || challenge.last_sent.elapsed() < CHALLENGE_RESEND_INTERVAL
                {
                    continue;
                }
                let packet = ConnectChallengePacket {
                    nonce: challenge.nonce,
                    server_pubkey: challenge.server_pubkey,
                    client_nonce: challenge.connect.client_nonce,
                };
                let header = PacketHeader::new(
                    PacketType::ConnectChallenge,
                    ChannelType::ReliableOrdered,
                    0,
                    0,
                    0,
                    0,
                );
                if let Ok(bytes) = serialize_packet(&packet, header) {
                    challenge.last_sent = Instant::now();
                    resends.push((*addr, bytes));
                }
            }
        }
        for (addr, bytes) in resends {
            if let Err(e) = send_reject(socket, addr, &bytes, auth, bandwidth).await {
                debug!("challenge resend to {addr} failed: {e}");
            }
        }
    }
}
