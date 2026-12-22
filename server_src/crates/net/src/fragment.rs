use rfs_core::packet::PacketType;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tracing::warn;

/// Wire layout of a [`PacketType::Fragment`] payload:
/// `[orig_type: u8][total_chunks: u16 LE][index: u16 LE][total_len: u32 LE][msg_id: u32 LE][chunk bytes...]`
pub const FRAGMENT_HEADER_SIZE: usize = 13;

// Stage I: the bounds themselves live in one auditable module; these
// re-exports keep the existing `fragment::MAX_*` paths intact for callers.
pub use crate::limits::{
    FRAGMENT_GROUP_TTL, MAX_FRAGMENTS_PER_MESSAGE, MAX_FRAGMENT_GROUPS, MAX_REASSEMBLED_SIZE,
    MAX_TOTAL_BUFFERED_BYTES,
};

/// Only these payloads are ever fragmented by either side. Anything else —
/// especially handshake, heartbeat and control types — is refused before it
/// can claim a slot in an assembler: a Fragment is a payload carrier, not a
/// way to smuggle an identity packet past its own gate.
pub fn is_fragmentable_packet_type(kind: PacketType) -> bool {
    matches!(
        kind,
        PacketType::Input
            | PacketType::Command
            | PacketType::State
            | PacketType::StateDelta
            | PacketType::StateFull
            | PacketType::Event
            | PacketType::CommandAck
            | PacketType::InputAck
            | PacketType::MapDescription
    )
}

/// Stage I: a client is only allowed to carry client-authored payloads
/// inside a Fragment. The outbound list above is wider (the server fragments
/// snapshots/events/map); accepting those from a client only buys an assembler
/// slot and a rate-limit charge for a message nothing dispatches.
pub fn is_client_fragmentable_packet_type(kind: PacketType) -> bool {
    matches!(kind, PacketType::Input | PacketType::Command)
}

/// Read a Fragment's declared payload type and message id WITHOUT touching an
/// assembler. The session gate uses this to refuse a carrier before it can
/// reserve any memory for a type the client is never allowed to send.
pub fn fragment_origin(payload: &[u8]) -> Option<(PacketType, u32)> {
    if payload.len() < FRAGMENT_HEADER_SIZE {
        return None;
    }
    let kind = PacketType::from_u8(payload[0])?;
    if !is_fragmentable_packet_type(kind) {
        return None;
    }
    let msg_id = u32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);
    Some((kind, msg_id))
}

/// A shared byte budget for every assembler that points at it. The server
/// gives all peer connections one budget; a standalone assembler owns one.
#[derive(Debug)]
pub struct FragmentBudget {
    used: AtomicUsize,
    capacity: usize,
}

impl FragmentBudget {
    pub fn new(capacity: usize) -> Self {
        Self {
            used: AtomicUsize::new(0),
            capacity,
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn used(&self) -> usize {
        self.used.load(Ordering::Relaxed)
    }

    pub fn available(&self) -> usize {
        self.capacity.saturating_sub(self.used())
    }

    /// Reserve `bytes` atomically, or refuse without changing the counter.
    pub fn try_reserve(&self, bytes: usize) -> bool {
        let mut current = self.used.load(Ordering::Relaxed);
        loop {
            let Some(next) = current.checked_add(bytes) else {
                return false;
            };
            if next > self.capacity {
                return false;
            }
            match self.used.compare_exchange_weak(
                current,
                next,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn release(&self, bytes: usize) {
        // Stage I: two parallel releases (writer + TTL sweep) used to read
        // the same `used` and both subtract it, wrapping the shared counter
        // to usize::MAX and refusing every future reservation forever.
        let _ = self
            .used
            .fetch_update(Ordering::AcqRel, Ordering::Relaxed, |value| {
                Some(value.saturating_sub(bytes))
            });
    }
}

impl Default for FragmentBudget {
    fn default() -> Self {
        Self::new(MAX_TOTAL_BUFFERED_BYTES)
    }
}

/// Approximate cost of ONE slot in `Vec<Option<Vec<u8>>>` plus the allocator
/// header of its separately owned chunk. Stage I: the old budgets counted
/// only payload bytes, so a `total_chunks = 4096` message of one-byte chunks
/// reserved 4 KiB while really holding ~100 KiB of slots and headers.
const FRAGMENT_CHUNK_OVERHEAD: usize = std::mem::size_of::<Option<Vec<u8>>>() + 16;

struct FragmentGroup {
    total_chunks: u16,
    total_len: usize,
    /// Only the chunks that actually arrived, keyed by their index.
    ///
    /// This used to be `vec![None; total_chunks]`: a message declaring 4096
    /// chunks allocated all 4096 slots (~98 KB) on the first arriving chunk,
    /// while the byte budget charged only the payload it received. Thirty-two
    /// such groups per connection held megabytes outside the shared budget.
    /// A sparse map makes the memory proportional to what arrived, which is
    /// exactly what the budget accounts for.
    chunks: HashMap<u16, Vec<u8>>,
    received: usize,
    /// Payload bytes only — used to validate the declared message length.
    buffered: usize,
    /// Payload + slot/allocator overhead — the amount charged to the budget.
    charged: usize,
    updated: Instant,
}

/// Reassembles messages split by [`crate::connection::Connection::fragment_large_packet`].
///
/// Keyed by `(original packet type, message id)`. When fragments of a newer message
/// of the same type arrive, older incomplete groups of that type are dropped: on
/// the sequenced channel a newer snapshot supersedes an older one, so keeping the
/// stale group would only waste memory.
#[derive(Default)]
pub struct FragmentAssembler {
    groups: HashMap<(u8, u32), FragmentGroup>,
    /// Highest msg_id seen per original type, and when it was last advanced.
    /// The timestamp bounds the anti-poison guard: a marker that has not moved
    /// for a whole group TTL is stale, so a far jump after it is a resumed
    /// stream rather than a poison attempt and may re-base it.
    latest_seen: HashMap<u8, (u32, Instant)>,
    /// Highest msg_id that fully assembled per original type.
    latest_completed: HashMap<u8, u32>,
    /// Chunk payload bytes currently held across all groups (bug №162).
    buffered_bytes: usize,
    /// Charged bytes (payload + overhead) across all groups (Stage I budget accounting).
    charged_bytes: usize,
    /// The shared accounting behind `buffered_bytes`. On a server every
    /// connection's assembler owns a clone of the same budget, so the sum of
    /// all peers' partial messages is bounded too.
    budget: Arc<FragmentBudget>,
}

/// Wrap-aware "is `a` newer than `b`?" for u32 message ids (bug №165): the
/// server wraps its msg_id at u32::MAX, but plain `>`/`<` would treat a fresh
/// post-wrap id as "older than MAX" and reject every new message — bricking
/// reassembly until latest_seen/latest_completed are reset.
fn frag_newer(a: u32, b: u32) -> bool {
    a != b && a.wrapping_sub(b) < (1 << 31)
}

impl FragmentAssembler {
    pub fn new() -> Self {
        Self::with_budget(Arc::new(FragmentBudget::default()))
    }

    /// Build an assembler that shares `budget` with other assemblers.
    pub fn with_budget(budget: Arc<FragmentBudget>) -> Self {
        Self {
            groups: HashMap::new(),
            latest_seen: HashMap::new(),
            latest_completed: HashMap::new(),
            buffered_bytes: 0,
            charged_bytes: 0,
            budget,
        }
    }

    /// The budget this assembler charges, exposed for server wiring and tests.
    pub fn budget(&self) -> Arc<FragmentBudget> {
        self.budget.clone()
    }

    /// Feed one `Fragment` payload. Returns `(original packet type, full message bytes)`
    /// once the last missing chunk arrives, `None` otherwise (including corrupt input).
    pub fn push(&mut self, payload: &[u8]) -> Option<(PacketType, Vec<u8>)> {
        self.evict_stale();

        if payload.len() < FRAGMENT_HEADER_SIZE {
            return None;
        }
        let orig_type = payload[0];
        let total_chunks = u16::from_le_bytes([payload[1], payload[2]]);
        let index = u16::from_le_bytes([payload[3], payload[4]]) as usize;
        let total_len =
            u32::from_le_bytes([payload[5], payload[6], payload[7], payload[8]]) as usize;
        let msg_id = u32::from_le_bytes([payload[9], payload[10], payload[11], payload[12]]);

        let chunk_len = payload.len() - FRAGMENT_HEADER_SIZE;
        if total_chunks == 0
            || total_chunks > MAX_FRAGMENTS_PER_MESSAGE
            || index >= total_chunks as usize
            || total_len == 0
            || total_len > MAX_REASSEMBLED_SIZE
            // Stage I: a message cannot be shorter than one non-empty byte per
            // chunk, and an empty chunk must never buy a slot in the group.
            || total_len < total_chunks as usize
            || chunk_len == 0
        {
            return None;
        }
        let packet_type = PacketType::from_u8(orig_type)?;
        if !is_fragmentable_packet_type(packet_type) {
            warn!("fragment carries non-fragmentable packet type {packet_type:?}, dropping");
            return None;
        }

        // Bug №17 / №165: a fragment of an *older* message must never evict a
        // fresher in-progress group. Only a strictly newer msg_id supersedes.
        // Comparison is wrap-aware, so the u32 wrap does not freeze the channel.
        if let Some(&completed) = self.latest_completed.get(&orig_type) {
            if !frag_newer(msg_id, completed) {
                // Retransmission / stale fragment of an already-delivered message.
                return None;
            }
        }
        match self.latest_seen.get(&orig_type).copied() {
            Some((seen, _)) if frag_newer(seen, msg_id) => {
                // Stale fragment of a message superseded by a newer one.
                return None;
            }
            Some((seen, seen_at)) if frag_newer(msg_id, seen) => {
                // Anti-poison: a single far-future msg_id (attacker-controlled)
                // must not brick reassembly by pinning latest_seen to MAX.
                // Only small forward jumps supersede; huge jumps are dropped
                // without advancing latest_seen. The marker is not pinned
                // forever though: once it has been still for a whole group TTL,
                // a far jump is the stream resuming after a long loss streak,
                // and refusing it would block this type until reconnect.
                const MAX_FORWARD_JUMP: u32 = 1024;
                if msg_id.wrapping_sub(seen) > MAX_FORWARD_JUMP
                    && seen_at.elapsed() < FRAGMENT_GROUP_TTL
                {
                    return None;
                }
                self.latest_seen.insert(orig_type, (msg_id, Instant::now()));
                let stale: Vec<(u8, u32)> = self
                    .groups
                    .keys()
                    .filter(|(t, m)| *t == orig_type && *m != msg_id)
                    .copied()
                    .collect();
                for key in stale {
                    self.drop_group(key);
                }
            }
            _ => {
                self.latest_seen.insert(orig_type, (msg_id, Instant::now()));
            }
        }

        let key = (orig_type, msg_id);
        // Check the group's contract before touching any budget. A chunk that
        // disagrees with the metadata already in progress is a lie, not a
        // reason to evict somebody else's honest group.
        if let Some(group) = self.groups.get(&key) {
            if group.total_chunks != total_chunks
                || group.total_len != total_len
                || group.chunks.contains_key(&(index as u16))
                || group.buffered.saturating_add(chunk_len) > group.total_len
            {
                return None;
            }
        } else if chunk_len > total_len {
            return None;
        }

        // Bug №162: enforce both budgets BEFORE storing. If existing groups
        // cannot make room (all fresh), the chunk is refused outright. Stage I
        // adds the shared budget so a server's peers cannot each hold 8 MB.
        // Stage I: a NEW slot also pays for its slot and allocator header.
        let new_slot = self
            .groups
            .get(&key)
            .is_none_or(|group| !group.chunks.contains_key(&(index as u16)));
        let needed = chunk_len.saturating_add(if new_slot { FRAGMENT_CHUNK_OVERHEAD } else { 0 });
        if needed > self.remaining_budget() || needed > self.budget.available() {
            self.evict_for(needed);
            if needed > self.remaining_budget() || needed > self.budget.available() {
                return None;
            }
        }
        if !self.budget.try_reserve(needed) {
            return None;
        }

        let group = self.groups.entry(key).or_insert_with(|| FragmentGroup {
            total_chunks,
            total_len,
            chunks: HashMap::new(),
            received: 0,
            buffered: 0,
            charged: 0,
            updated: Instant::now(),
        });
        let chunk = &payload[FRAGMENT_HEADER_SIZE..];
        group.chunks.insert(index as u16, chunk.to_vec());
        group.received += 1;
        group.buffered += chunk.len();
        group.charged += needed;
        self.buffered_bytes += chunk.len();
        self.charged_bytes += needed;
        // Only a *new* chunk refreshes the TTL. A duplicate chunk must not
        // keep an attacker-fed group alive past FRAGMENT_GROUP_TTL (bug №162).
        group.updated = Instant::now();

        if group.received == group.total_chunks as usize {
            return self.assemble(key);
        }
        None
    }

    fn remaining_budget(&self) -> usize {
        MAX_TOTAL_BUFFERED_BYTES.saturating_sub(self.charged_bytes)
    }

    /// Build the message once all chunks of a group are present.
    fn assemble(&mut self, key: (u8, u32)) -> Option<(PacketType, Vec<u8>)> {
        let orig_type = key.0;
        let msg_id = key.1;
        let mut group = self.groups.remove(&key)?;
        self.buffered_bytes = self.buffered_bytes.saturating_sub(group.buffered);
        self.charged_bytes = self.charged_bytes.saturating_sub(group.charged);
        self.budget.release(group.charged);

        // Bug №715: the type byte keys the group, and it is attacker-controlled
        // wire data. `from_u8(orig_type).unwrap()` used to turn one lying byte
        // into a panic of the packet worker; a completed group with an unknown
        // type is a drop with a report instead.
        let Some(packet_type) = PacketType::from_u8(orig_type) else {
            warn!("fragment group {key:?} carries an unknown packet type, dropping");
            return None;
        };

        // Stage I: validate the declared length BEFORE allocating. The old
        // code reserved `total_len` (up to 4 MiB) first and only then noticed
        // the chunks did not add up — a two-byte message could buy a 4 MiB
        // allocation on every completion.
        let mut assembled_len = 0usize;
        for index in 0..group.total_chunks {
            match group.chunks.get(&index) {
                Some(bytes) => assembled_len += bytes.len(),
                // Unreachable when received == total_chunks, kept as a total.
                None => {
                    warn!("fragment group {key:?} completed with a missing slot, dropping");
                    return None;
                }
            }
        }

        // Bug №166: a lying/corrupt total_len used to delete the whole group
        // AND the arriving chunks, so a retransmit had nothing to join. Reset
        // the slots instead: later chunks of the same message can rebuild it.
        // A sender that changes total_len is still refused by this check — only
        // the group's own declared length may complete it.
        // Stage I: the budget was already released once when the group was
        // removed above; releasing it here as well handed out free bytes.
        if assembled_len != group.total_len {
            warn!(
                "fragment reassembly length mismatch ({} != {}), resetting group {key:?}",
                assembled_len, group.total_len
            );
            group.chunks.clear();
            group.received = 0;
            group.buffered = 0;
            group.charged = 0;
            group.updated = Instant::now();
            self.groups.insert(key, group);
            return None;
        }

        let mut message = Vec::with_capacity(assembled_len);
        for index in 0..group.total_chunks {
            if let Some(bytes) = group.chunks.get(&index) {
                message.extend_from_slice(bytes);
            }
        }

        let last = self.latest_completed.entry(orig_type).or_insert(0);
        if frag_newer(msg_id, *last) {
            *last = msg_id;
        }
        Some((packet_type, message))
    }

    fn evict_stale(&mut self) {
        // Cap the number of in-flight groups: drop the oldest first.
        if self.groups.len() > MAX_FRAGMENT_GROUPS {
            let mut keys: Vec<((u8, u32), Instant)> =
                self.groups.iter().map(|(k, g)| (*k, g.updated)).collect();
            keys.sort_by_key(|(_, t)| *t);
            for (key, _) in keys
                .into_iter()
                .take(self.groups.len() - MAX_FRAGMENT_GROUPS)
            {
                self.drop_group(key);
            }
        }
        // Expire groups whose TTL ran out (only new chunks refresh it, so a
        // naive dup-chunk spammer cannot pin a group forever — bug №162).
        let now = Instant::now();
        let expired: Vec<(u8, u32)> = self
            .groups
            .iter()
            .filter(|(_, g)| now.duration_since(g.updated) >= FRAGMENT_GROUP_TTL)
            .map(|(k, _)| *k)
            .collect();
        for key in expired {
            self.drop_group(key);
        }
    }

    /// Stage I: drop one specific in-flight group. Used when the assembled
    /// message fails its session gate — a peer that lies about the echoed
    /// session must not keep its reserved share of the server's byte budget.
    pub fn discard_group(&mut self, orig_type: PacketType, msg_id: u32) {
        self.drop_group((orig_type as u8, msg_id));
    }

    /// Periodic maintenance: expire stale groups even when no further
    /// fragments arrive to call `push`.
    pub fn sweep(&mut self) {
        self.evict_stale();
    }

    /// Evict oldest groups until `needed` bytes would fit in the budget.
    fn evict_for(&mut self, needed: usize) {
        while (self.remaining_budget() < needed || self.budget.available() < needed)
            && !self.groups.is_empty()
        {
            let oldest = self
                .groups
                .iter()
                .min_by_key(|(_, g)| g.updated)
                .map(|(k, _)| *k);
            match oldest {
                Some(key) => self.drop_group(key),
                None => break,
            }
        }
    }

    fn drop_group(&mut self, key: (u8, u32)) {
        if let Some(group) = self.groups.remove(&key) {
            self.buffered_bytes = self.buffered_bytes.saturating_sub(group.buffered);
            self.charged_bytes = self.charged_bytes.saturating_sub(group.charged);
            self.budget.release(group.charged);
        }
    }
}

impl Drop for FragmentAssembler {
    /// Stage I: connections come and go; without this the shared server
    /// budget never got its bytes back when a peer disconnected with a
    /// half-finished message, and eventually every honest peer was refused.
    fn drop(&mut self) {
        let keys: Vec<(u8, u32)> = self.groups.keys().copied().collect();
        for key in keys {
            self.drop_group(key);
        }
    }
}

/// Split a serialized message into `Fragment` payloads with a 13-byte header each.
/// `msg_id` must be unique per message (per sender); receivers use it to tell
/// interleaved fragmented messages apart.
pub fn make_fragments(
    orig_type: PacketType,
    data: &[u8],
    msg_id: u32,
    max_payload: usize,
) -> Vec<Vec<u8>> {
    // Bug №17: `chunks.len() as u16` / `data.len() as u32` below used to
    // wrap silently on absurd inputs. Refuse loudly instead — the receiver
    // would reject such a message anyway (MAX_* guards in push).
    if !is_fragmentable_packet_type(orig_type) {
        warn!("make_fragments: {orig_type:?} is not fragmentable, dropping");
        return Vec::new();
    }
    if data.is_empty() {
        warn!("make_fragments: empty message, dropping");
        return Vec::new();
    }
    if data.len() > MAX_REASSEMBLED_SIZE {
        warn!(
            "make_fragments: message too large ({}), dropping",
            data.len()
        );
        return Vec::new();
    }
    let chunk_size = max_payload.saturating_sub(FRAGMENT_HEADER_SIZE).max(1);
    let chunks: Vec<&[u8]> = data.chunks(chunk_size).collect();
    if chunks.len() > MAX_FRAGMENTS_PER_MESSAGE as usize {
        warn!(
            "make_fragments: too many chunks ({}), dropping",
            chunks.len()
        );
        return Vec::new();
    }
    let total_chunks = chunks.len() as u16;
    let mut out = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.iter().enumerate() {
        let mut payload = Vec::with_capacity(chunk.len() + FRAGMENT_HEADER_SIZE);
        payload.push(orig_type as u8);
        payload.extend_from_slice(&total_chunks.to_le_bytes());
        payload.extend_from_slice(&(i as u16).to_le_bytes());
        payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
        payload.extend_from_slice(&msg_id.to_le_bytes());
        payload.extend_from_slice(chunk);
        out.push(payload);
    }
    out
}

#[cfg(test)]
mod hardening_tests {
    use super::*;

    fn fragment(
        kind: PacketType,
        total_chunks: u16,
        index: u16,
        total_len: u32,
        msg_id: u32,
        chunk: &[u8],
    ) -> Vec<u8> {
        let mut payload = Vec::with_capacity(FRAGMENT_HEADER_SIZE + chunk.len());
        payload.push(kind as u8);
        payload.extend_from_slice(&total_chunks.to_le_bytes());
        payload.extend_from_slice(&index.to_le_bytes());
        payload.extend_from_slice(&total_len.to_le_bytes());
        payload.extend_from_slice(&msg_id.to_le_bytes());
        payload.extend_from_slice(chunk);
        payload
    }

    #[test]
    fn an_empty_chunk_never_gets_a_slot() {
        let mut assembler = FragmentAssembler::new();
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 1, &[]))
            .is_none());
        assert_eq!(assembler.budget().used(), 0);
    }

    #[test]
    fn total_len_must_cover_one_byte_per_chunk() {
        let mut assembler = FragmentAssembler::new();
        // Three chunks cannot fit into a two-byte message.
        assert!(assembler
            .push(&fragment(PacketType::Event, 3, 0, 2, 1, &[1]))
            .is_none());
        assert_eq!(assembler.budget().used(), 0);
    }

    #[test]
    fn only_fragmentable_types_enter_an_assembler() {
        let mut assembler = FragmentAssembler::new();
        for kind in [
            PacketType::Connect,
            PacketType::ConnectAccept,
            PacketType::ConnectChallenge,
            PacketType::ConnectConfirm,
            PacketType::Fragment,
            PacketType::Heartbeat,
            PacketType::LayerSync,
        ] {
            assert!(
                !is_fragmentable_packet_type(kind),
                "{kind:?} must not ride inside a Fragment"
            );
            assert!(assembler.push(&fragment(kind, 1, 0, 1, 1, &[7])).is_none());
        }
        assert_eq!(assembler.budget().used(), 0);
        assert!(make_fragments(PacketType::Connect, &[1], 1, 64).is_empty());
    }

    #[test]
    fn a_periodic_sweep_returns_the_bytes_of_an_abandoned_group() {
        let budget = Arc::new(FragmentBudget::new(MAX_TOTAL_BUFFERED_BYTES));
        let mut assembler = FragmentAssembler::with_budget(budget.clone());
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 1, &[1, 2]))
            .is_none());
        assert_eq!(budget.used(), 2 + FRAGMENT_CHUNK_OVERHEAD);

        // Age the group WITHOUT feeding it another chunk. A size-only or
        // arrival-driven cleanup would leave its bytes pinned forever.
        let key = (PacketType::Event as u8, 1);
        assembler.groups.get_mut(&key).unwrap().updated =
            Instant::now() - FRAGMENT_GROUP_TTL - std::time::Duration::from_secs(1);
        assembler.sweep();

        assert_eq!(budget.used(), 0, "the sweep did not release the group");
        assert!(!assembler.groups.contains_key(&key));
    }

    #[test]
    fn a_later_chunk_cannot_inflate_the_declared_total_len() {
        let mut assembler = FragmentAssembler::new();
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 1, &[1, 2]))
            .is_none());
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 1, 64, 1, &[3, 4]))
            .is_none());
        assert_eq!(
            assembler.budget().used(),
            2 + FRAGMENT_CHUNK_OVERHEAD,
            "only the honest chunk is held, charged with its slot overhead"
        );
    }

    #[test]
    fn assemblers_share_the_same_byte_budget() {
        // Room for two charged chunks and their payloads, but not three: A's
        // chunk leaves less than B's first chunk costs, while B can complete
        // its message once A's group is gone.
        let capacity = 2 * FRAGMENT_CHUNK_OVERHEAD + 4;
        let budget = Arc::new(FragmentBudget::new(capacity));
        let mut a = FragmentAssembler::with_budget(budget.clone());
        let mut b = FragmentAssembler::with_budget(budget.clone());

        assert!(a
            .push(&fragment(PacketType::Event, 2, 0, 6, 1, &[1, 2, 3]))
            .is_none());
        assert_eq!(budget.used(), 3 + FRAGMENT_CHUNK_OVERHEAD);

        // B's own cap would allow two bytes, but the shared budget has only
        // two bytes and no slot left. Its eviction cannot touch A's group, so
        // the chunk is refused and A's honest partial message stays intact.
        assert!(b
            .push(&fragment(PacketType::State, 2, 0, 4, 2, &[4, 5]))
            .is_none());
        assert_eq!(budget.used(), 3 + FRAGMENT_CHUNK_OVERHEAD);

        // Dropping the other peer's group returns its bytes to the pool.
        a.drop_group((PacketType::Event as u8, 1));
        assert_eq!(budget.used(), 0);
        assert!(b
            .push(&fragment(PacketType::State, 2, 0, 4, 2, &[4, 5]))
            .is_none());
        assert_eq!(budget.used(), 2 + FRAGMENT_CHUNK_OVERHEAD);
        assert_eq!(
            b.push(&fragment(PacketType::State, 2, 1, 4, 2, &[6, 7])),
            Some((PacketType::State, vec![4, 5, 6, 7]))
        );
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn a_newer_message_supersedes_an_incomplete_older_one_and_returns_its_budget() {
        let budget = Arc::new(FragmentBudget::new(MAX_TOTAL_BUFFERED_BYTES));
        let mut assembler = FragmentAssembler::with_budget(budget.clone());

        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 1, &[1, 2]))
            .is_none());
        assert!(budget.used() > 0);

        // Message 2 is newer: message 1 is superseded and its bytes return.
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 2, &[3, 4]))
            .is_none());
        assert_eq!(
            budget.used(),
            2 + FRAGMENT_CHUNK_OVERHEAD,
            "only the newer group may hold bytes"
        );

        // The stale group cannot be completed by resending its old chunks.
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 1, 4, 1, &[5, 6]))
            .is_none());
        assert_eq!(
            assembler.push(&fragment(PacketType::Event, 2, 1, 4, 2, &[7, 8])),
            Some((PacketType::Event, vec![3, 4, 7, 8]))
        );
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn a_duplicate_chunk_does_not_extend_the_group_ttl() {
        let mut assembler = FragmentAssembler::new();
        let chunk = fragment(PacketType::Event, 2, 0, 4, 1, &[1, 2]);
        assert!(assembler.push(&chunk).is_none());

        let key = (PacketType::Event as u8, 1);
        // Older than fresh, younger than the TTL: the group must survive long
        // enough for the duplicate push to be the thing under test.
        let aged = Instant::now() - FRAGMENT_GROUP_TTL / 2;
        assembler
            .groups
            .get_mut(&key)
            .expect("the group exists")
            .updated = aged;

        // A duplicate of an already-held chunk is refused before the TTL
        // refresh, so an attacker cannot pin a group forever.
        assert!(assembler.push(&chunk).is_none());
        let moved = assembler.groups[&key].updated.duration_since(aged);
        assert!(
            moved < FRAGMENT_GROUP_TTL / 2,
            "a duplicate chunk moved the group's clock by {moved:?}"
        );
    }

    #[test]
    fn a_completed_message_refuses_stale_chunks_of_its_predecessor() {
        let mut assembler = FragmentAssembler::new();
        assert_eq!(
            assembler.push(&fragment(PacketType::Event, 1, 0, 2, 1, &[1, 2])),
            Some((PacketType::Event, vec![1, 2]))
        );
        // A late retransmit of the completed message is dropped.
        assert!(assembler
            .push(&fragment(PacketType::Event, 1, 0, 2, 1, &[1, 2]))
            .is_none());
        // An older id cannot supersede the completed one either.
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 0, &[3, 4]))
            .is_none());
    }

    #[test]
    fn dropping_an_assembler_returns_its_bytes_to_the_shared_budget() {
        let budget = Arc::new(FragmentBudget::new(MAX_TOTAL_BUFFERED_BYTES));
        {
            let mut assembler = FragmentAssembler::with_budget(budget.clone());
            assert!(assembler
                .push(&fragment(PacketType::Event, 2, 0, 4, 1, &[1, 2]))
                .is_none());
            assert!(budget.used() > 0);
        }
        assert_eq!(
            budget.used(),
            0,
            "a disconnected peer must release its half-finished message"
        );
    }

    /// A message declaring thousands of chunks must not reserve storage for
    /// all of them on the first arriving chunk: the byte budget charges what
    /// arrived, so the held memory has to be proportional to that too.
    ///
    /// The old representation was `vec![None; total_chunks]`, so this fixture
    /// held 4096 slots (~98 KB) while the budget charged one byte plus one
    /// slot overhead. The assertion on capacity is what the old vector would
    /// have failed (capacity == total_chunks by construction).
    #[test]
    fn a_huge_declared_message_reserves_only_what_arrived() {
        let mut assembler = FragmentAssembler::new();
        let total_chunks = MAX_FRAGMENTS_PER_MESSAGE;
        let total_len = total_chunks as u32; // one byte per chunk
        assert!(assembler
            .push(&fragment(
                PacketType::Event,
                total_chunks,
                0,
                total_len,
                1,
                &[7]
            ))
            .is_none());
        let key = (PacketType::Event as u8, 1);
        let group = assembler.groups.get(&key).expect("the group exists");
        assert_eq!(group.chunks.len(), 1, "only the arrived chunk is stored");
        assert!(
            group.chunks.capacity() < total_chunks as usize,
            "the group reserved {} slots for {} declared chunks",
            group.chunks.capacity(),
            total_chunks
        );
    }

    /// The anti-poison jump guard must not pin a type forever: after 1024
    /// consecutive lost messages the sender's next id is far ahead, and
    /// refusing it until reconnect would freeze that type permanently.
    #[test]
    fn a_far_forward_jump_is_allowed_once_the_marker_goes_stale() {
        let mut assembler = FragmentAssembler::new();
        // Message 1 is in progress: the marker sits at 1.
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 1, &[1, 2]))
            .is_none());
        // 2000 is beyond MAX_FORWARD_JUMP: refused while the marker is fresh.
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 2000, &[3, 4]))
            .is_none());
        assert_eq!(
            assembler.latest_seen[&(PacketType::Event as u8)].0,
            1,
            "a refused jump must not advance the marker"
        );
        // Age the marker as a long run of lost messages would.
        assembler
            .latest_seen
            .get_mut(&(PacketType::Event as u8))
            .unwrap()
            .1 = Instant::now() - FRAGMENT_GROUP_TTL - std::time::Duration::from_millis(1);
        // The same jump now re-bases the marker instead of being refused.
        assert!(assembler
            .push(&fragment(PacketType::Event, 2, 0, 4, 2000, &[3, 4]))
            .is_none());
        assert_eq!(
            assembler.latest_seen[&(PacketType::Event as u8)].0,
            2000,
            "a stale marker did not re-base on the resumed stream"
        );
        assert_eq!(
            assembler.push(&fragment(PacketType::Event, 2, 1, 4, 2000, &[5, 6])),
            Some((PacketType::Event, vec![3, 4, 5, 6])),
            "the resumed message must complete"
        );
    }
}
