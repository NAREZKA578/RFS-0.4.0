//! The one inbound admission pipeline: every datagram walks the same gates
//! in the same order, from the wire shape to replay freshness.

use super::auth::WireAuth;
use super::handshake::PendingChallenge;
use super::tables::{sweep_peer_replay, PeerReplay};
use super::wire::deserialize_limited;
use crate::bandwidth::BandwidthTracker;
use crate::limits::{
    RateWindow, TokenBucket, MAX_DATAGRAM_BYTES, MAX_PACKET_BUCKET_ENTRIES, MAX_PREAUTH_ENTRIES,
    MAX_PREAUTH_PACKETS_PER_SECOND_GLOBAL, MAX_PREAUTH_PACKETS_PER_SECOND_PER_IP,
    PACKET_BUCKET_TTL, PREAUTH_ENTRY_TTL, PREAUTH_WINDOW, TABLE_SWEEP_INTERVAL,
};
use parking_lot::{Mutex, RwLock};
use rfs_core::packet::*;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Instant;
use tracing::{debug, warn};

/// Stage I: the ordered verdict of the one inbound admission pipeline.
///
/// Every datagram walks these gates in this order. Keeping the order in one
/// function is the point: a forged packet must not spend the byte budget, an
/// oversized packet must not spend HMAC work, and a replayed packet must not
/// reach the session gate. The variants are observable so a test can say
/// WHICH gate refused a datagram instead of only "something was dropped".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InboundRejection {
    Oversized,
    PacketRate,
    PreAuth,
    Authentication,
    Bandwidth,
    Replay,
}

#[derive(Debug)]
pub(super) struct ValidatedDatagram<'a> {
    pub(super) seq: u64,
    /// The payload: borrowed from the receive buffer in the unsigned dialect,
    /// owned once RSW-1 decrypted it.
    pub(super) packet: std::borrow::Cow<'a, [u8]>,
}

/// The single front door of the receive loop. All stateful gates are passed in
/// explicitly so the whole ordered pipeline is callable from a socket-free
/// unit test.
#[allow(clippy::too_many_arguments)]
pub(super) fn validate_inbound_datagram<'a>(
    datagram: &'a [u8],
    addr: SocketAddr,
    now: Instant,
    auth: &Arc<WireAuth>,
    global_preauth: &mut RateWindow,
    preauth: &mut HashMap<IpAddr, (Instant, RateWindow)>,
    preauth_swept: &mut Instant,
    packet_buckets: &mut HashMap<SocketAddr, (Instant, TokenBucket)>,
    packet_bucket_swept: &mut Instant,
    bandwidth: &BandwidthTracker,
    inbound_cap: f64,
    peer_replay: &Arc<Mutex<HashMap<SocketAddr, (Instant, PeerReplay)>>>,
    peer_replay_swept: &mut Instant,
    connection_by_addr: &Arc<RwLock<HashMap<SocketAddr, u32>>>,
    pending_challenges: &Arc<RwLock<HashMap<SocketAddr, PendingChallenge>>>,
) -> Result<ValidatedDatagram<'a>, InboundRejection> {
    // 1. Wire shape, before HMAC. The receive buffer is one byte over the cap
    // so an oversized datagram reports its real length here.
    if datagram.len() > MAX_DATAGRAM_BYTES {
        debug!("oversized datagram from {addr} refused before authentication");
        return Err(InboundRejection::Oversized);
    }

    // 2. Per-source packet bucket, before HMAC and before parse. Pre-auth
    // windows bound verifier work by IP and globally; this bounds how many
    // datagrams one UDP source can feed the pipeline at all, even when it
    // spreads them across source ports.
    if !admit_packet_bucket(packet_buckets, packet_bucket_swept, addr, now) {
        debug!("per-source packet bucket refused a datagram from {addr}");
        return Err(InboundRejection::PacketRate);
    }

    // 3. Cheap admission, still before HMAC. The global window bounds total
    // verifier work; the per-IP window stops one source from owning it all.
    // Neither spends anyone's game byte budget.
    if !admit_global_preauth(global_preauth, now) {
        debug!("global pre-auth packet budget refused a datagram from {addr}");
        return Err(InboundRejection::PreAuth);
    }
    if !admit_preauth(preauth, preauth_swept, addr.ip(), now) {
        debug!("pre-auth packet budget refused a datagram from {addr}");
        return Err(InboundRejection::PreAuth);
    }

    // 4. Authenticate and strip the block. Nothing after this point can be
    // reached by a forger, so the byte budget below is a protected resource.
    //
    // Bug №1057: the header is encrypted, so the packet type is unknown until
    // the block opens. Trial the keys this address could be on, most specific
    // first: the admitted session, the handshake key (a pending challenge, or
    // the one that admitted the peer), then the PSK. Each WireKey carries its
    // own MAC key, so a wrong candidate fails the tag before decryption.
    let psk = auth.psk_key();
    // The pending challenge is also the proof a Confirm may use below: its
    // nonce is random per attempt and only the real listener of this address
    // ever saw it. Capture it together with the handshake key.
    let (pending_nonce, pending_handshake) = {
        let pending = pending_challenges.read();
        match pending.get(&addr) {
            Some(pending) => (
                Some(pending.nonce),
                Some(crate::auth::WireKey::derived(crate::auth::handshake_key(
                    &pending.root,
                    crate::auth::Direction::ClientToServer,
                ))),
            ),
            None => (None, None),
        }
    };
    let handshake_key =
        pending_handshake.or_else(|| auth.handshake_inbound(addr).map(|key| (*key).clone()));
    let (opened, connection_key) = {
        let mut opened = None;
        let mut connection_key = false;
        if let Some(key) = auth.session_inbound(addr) {
            opened = crate::auth::unseal_key(
                Some(key.as_ref()),
                crate::auth::Direction::ClientToServer,
                datagram,
            );
            connection_key = opened.is_some();
        }
        if opened.is_none() {
            if let Some(key) = handshake_key {
                opened = crate::auth::unseal_key(
                    Some(&key),
                    crate::auth::Direction::ClientToServer,
                    datagram,
                );
                connection_key = opened.is_some();
            }
        }
        if opened.is_none() {
            // The bootstrap: authenticate-only, shared by every client.
            opened = crate::auth::unseal_key(
                psk.as_deref(),
                crate::auth::Direction::ClientToServer,
                datagram,
            );
        }
        (opened, connection_key)
    };
    let (seq, packet) = match opened {
        Some(opened) => opened,
        None => {
            debug!(
                "unauthenticated datagram ({} bytes) from {addr}",
                datagram.len()
            );
            return Err(InboundRejection::Authentication);
        }
    };

    // 5. Only an opened datagram spends the global inbound byte budget.
    if !bandwidth.admit_received(datagram.len(), inbound_cap) {
        debug!(
            "inbound bandwidth budget refused a verified {}-byte datagram from {addr}",
            datagram.len()
        );
        return Err(InboundRejection::Bandwidth);
    }

    // 6. Replay freshness. Handshake packets carry their own challenge proof
    // and deliberately bypass a window left by a previous client at this UDP
    // address. The table itself is swept on EVERY datagram, including those.
    sweep_peer_replay(peer_replay, peer_replay_swept);
    // A Connect always bypasses: it starts an attempt and owns no window yet.
    // A Confirm bypasses while the address has no admitted session (its
    // sequence is what arms the window), and when it answers the pending
    // challenge of this attempt: a fresh client on a reused UDP address
    // restarts its sequence at 1 while the address's window still sits on the
    // previous (zombie) session's thousands, and `accept_or_resync` only moves
    // forward. The nonce match is the proof a bare Connect is not; a replayed
    // Confirm cannot match a fresh random nonce, and the matched path re-arms
    // the window from this Confirm's authenticated sequence. Once no pending
    // challenge exists, a replayed Confirm must pass the window like any other
    // datagram.
    let answers_pending = match pending_nonce {
        Some(nonce) => match deserialize_packet(&packet) {
            Ok((header, payload))
                if PacketType::from_u8(header.packet_type) == Some(PacketType::ConnectConfirm) =>
            {
                matches!(
                    deserialize_limited::<ConnectConfirmPacket>(payload),
                    Ok(confirm) if confirm.nonce == nonce
                )
            }
            _ => false,
        },
        None => false,
    };
    let handshake = match packet.get(6).copied().and_then(PacketType::from_u8) {
        Some(PacketType::Connect) => true,
        Some(PacketType::ConnectConfirm) => {
            !connection_by_addr.read().contains_key(&addr) || answers_pending
        }
        _ => false,
    };
    // The window is not a signed-mode luxury: the wire sequence exists in
    // every dialect (both send paths advance their counters regardless of the
    // key), and an unsigned datagram is exactly as replayable as a signed
    // one. Applying it only when a MAC was present left the shipped unsigned
    // configuration with no replay protection at all: a captured heartbeat
    // could keep a connection alive forever. Sequence 0 is the unsigned
    // zero-block's initial value from callers that never advanced the
    // counter; it carries no freshness to check and stays admitted as before.
    if !handshake && seq != 0 {
        let known = connection_by_addr.read().contains_key(&addr)
            || pending_challenges.read().contains_key(&addr);
        let mut windows = peer_replay.lock();
        let admitted = if known {
            let entry = windows
                .entry(addr)
                .or_insert_with(|| (Instant::now(), PeerReplay::default()));
            let ok = entry
                .1
                .for_key(connection_key)
                .accept_or_resync(seq, connection_key);
            entry.0 = Instant::now();
            ok
        } else if let Some(entry) = windows.get_mut(&addr) {
            let ok = entry
                .1
                .for_key(connection_key)
                .accept_or_resync(seq, connection_key);
            entry.0 = Instant::now();
            ok
        } else {
            // Unknown, un-challenged address: do not allocate a window before
            // the session gate has decided whether this peer exists.
            true
        };
        if !admitted {
            warn!("replayed datagram from {addr}: sequence {seq} is stale for its peer window");
            return Err(InboundRejection::Replay);
        }
    }

    Ok(ValidatedDatagram { seq, packet })
}

/// Stage I: a global ceiling on datagrams that reach HMAC. Per-IP admission
/// alone is not enough when a sprayer spreads its traffic over many sources.
pub(super) fn admit_global_preauth(window: &mut RateWindow, now: Instant) -> bool {
    window.admit(MAX_PREAUTH_PACKETS_PER_SECOND_GLOBAL, PREAUTH_WINDOW, now)
}

/// Stage I: bound the amount of HMAC work one source IP can buy before the
/// datagram has been authenticated. This is NOT the game's byte budget: it is a
/// small, cheap per-IP packet gate. Authenticated bytes are charged only after
/// `unseal` succeeds, so a forger cannot starve legitimate peers by spending
/// somebody else's bandwidth allowance.
pub(super) fn admit_preauth(
    table: &mut HashMap<IpAddr, (Instant, RateWindow)>,
    last_sweep: &mut Instant,
    ip: IpAddr,
    now: Instant,
) -> bool {
    if now.saturating_duration_since(*last_sweep) >= TABLE_SWEEP_INTERVAL
        || table.len() >= MAX_PREAUTH_ENTRIES
    {
        RateWindow::sweep(table, now, PREAUTH_ENTRY_TTL);
        *last_sweep = now;
    }
    while table.len() >= MAX_PREAUTH_ENTRIES {
        let oldest = table
            .iter()
            .min_by_key(|(_, (last, _))| *last)
            .map(|(addr, _)| *addr);
        match oldest {
            Some(addr) => {
                table.remove(&addr);
            }
            None => break,
        }
    }
    let entry = table.entry(ip).or_insert((now, RateWindow::new(now)));
    entry.0 = now;
    entry.1.admit(
        MAX_PREAUTH_PACKETS_PER_SECOND_PER_IP as usize,
        PREAUTH_WINDOW,
        now,
    )
}

/// Bug №880: the per-source packet bucket on the socket boundary. This is the
/// only gate that bounds datagram COUNT before parsing, independently of who
/// the sender claims to be. It is swept with the same bounded-table shape as
/// the connect/peer tables so a spray over many source ports cannot grow it
/// without limit.
pub(super) fn admit_packet_bucket(
    table: &mut HashMap<SocketAddr, (Instant, TokenBucket)>,
    last_sweep: &mut Instant,
    addr: SocketAddr,
    now: Instant,
) -> bool {
    if now.saturating_duration_since(*last_sweep) >= TABLE_SWEEP_INTERVAL
        || table.len() >= MAX_PACKET_BUCKET_ENTRIES
    {
        RateWindow::sweep(table, now, PACKET_BUCKET_TTL);
        *last_sweep = now;
    }
    while table.len() >= MAX_PACKET_BUCKET_ENTRIES {
        let oldest = table
            .iter()
            .min_by_key(|(_, (last, _))| *last)
            .map(|(addr, _)| *addr);
        match oldest {
            Some(addr) => {
                table.remove(&addr);
            }
            None => break,
        }
    }
    let entry = table.entry(addr).or_insert((now, TokenBucket::full(now)));
    entry.0 = now;
    entry.1.admit(now)
}
