use crate::entity::HitMark;
use crate::math::{Quatf, Transform, Vec3f};
pub use crate::spatial::EntityId;
use crate::world_position::WirePosition;
use serde::{Deserialize, Serialize};
use smallvec::SmallVec;
use uuid::Uuid;

// Bug №700: the authentication block (bug №700, owner plan point 1) changes
// the framing of every datagram — an HMAC block now precedes the header — so
// the version moves and an old client is refused at the version door it
// already reaches (bug №176) instead of being misparsed as datagrams.
// Bug №216: the version moves again — the session fields (`session` on
// Accept/Heartbeat/Input/Command) and the Challenge/Confirm variants change
// the meaning of every replicated packet, so a cross-version pair must not
// try to talk: the old client would send session-less packets that the new
// server honestly drops, and the game would look like random lag.
// Bug №732: the version moves a third time — payloads now encode with
// postcard (varint framing) instead of bincode's fixed-width fixint, so a
// cross-version pair would be two encoders saying the same words in different
// shapes. The header itself stays a hand-rolled 24 bytes (see HEADER_SIZE);
// the bump is for the payload half.
// Bug №746: the version moves again — EntityState/EntityStateUpdate carry the
// compact `WireTransform` instead of the core `Transform` (40 bytes → 20 bytes
// at scale == ONE, the measured ~99-100% case): position f32×3, rotation
// smallest-three (largest axis as u8, the other three quantized i16), scale
// present only when it is not ONE. Cross-version agrees are impossible by the
// same logic as №732 — the two sides would misread each other's transforms.
// Bug №1057: the version moves once more — Connect now carries the client's
// handshake nonce, which both sides fold into the RSW-1 key. An older peer
// would read the old, shorter Connect and then key every datagram from the
// bare shared secret, exactly the keystream reuse this field ends.
// Bug №1057 (item 1.2): the version moves again for the ephemeral X25519
// public keys in Connect and ConnectChallenge. A peer that does not read them
// would derive its keys from the nonces alone, so a cross-version pair must
// not try to talk at all.
// Bug №1057 (reconnect): ConnectChallenge now echoes the client's Connect
// nonce. A Challenge is the one PSK-authenticated datagram allowed to re-base
// the client's replay window after a long session (the server's per-address
// sequence does not reset), and the echo is what makes a replayed Challenge
// distinguishable from the answer to this attempt.
// Bug №1059: the version moves once more — the header's `sequence` is now
// counted per sequence space (reliable and unreliable separately) instead of
// one shared counter. The receiver acknowledges only the reliable stream, so
// a shared counter left permanent holes there; a peer that still numbers both
// from one counter would look exactly like the bug. The two spaces are not
// distinguishable on the wire, hence the version door rather than silent
// mis-acknowledgement.
// A12 stage 4: the version moves again for the fixed-point projectile
// positions (`ProjectileState`/`ProjectileStateUpdate` carry `WirePosition`,
// millimetres as i64, instead of an f32 `Vec3f`). A cross-version pair would
// decode 12 bytes as a varint triple and read nonsense, so it must not talk.
pub const PROTOCOL_VERSION: u16 = 13;
/// Bug №239: the single statement of the per-datagram wire budget. It does
/// not deliberately enforce itself inside core — core only serializes — but
/// the net crate re-exports exactly this value as `connection::MAX_PACKET_SIZE`
/// and takes its default config MTU from it, so a change made here is the
/// change the wire really enforces. Restating the number anywhere else is a
/// defect, not a convenience.
pub const MAX_PACKET_SIZE: usize = 1400;
pub const HEADER_SIZE: usize = 24;
/// Bug №700: what every datagram grows by before the header — a 16-byte
/// truncated HMAC plus an 8-byte replay sequence. Both sides pay it in both
/// modes (the unsigned dialect writes a zero block) so the framing itself
/// has exactly one statement, here, next to the budget it eats into.
pub const AUTH_WIRE_LEN: usize = 24;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
// Bug №60: this enum's wire code is POSITIONAL in the declaration order —
// bincode 1.3 (which carried the wire across №9..№700) ignored the `= N`
// discriminants, and postcard since bug №732 does the same (an enum encodes
// as the varint ordinal of the declaration order). Keep declaration order
// stable (pinned by Tool/harness/tests/protocol.rs); a reorder requires a
// PROTOCOL_VERSION bump.
pub enum PacketType {
    Connect = 0x01,
    ConnectAccept = 0x02,
    ConnectReject = 0x03,
    Disconnect = 0x04,
    Heartbeat = 0x05,
    HeartbeatAck = 0x06,
    Input = 0x10,
    InputAck = 0x11,
    State = 0x20,
    StateDelta = 0x21,
    StateFull = 0x22,
    /// NET-12: this carrier is pure framing and carries no session of its own.
    /// The reassembled message keeps its original type and is put through the
    /// same session gate again before dispatch — the nested echo is what
    /// authenticates it, not the outer fragment. Do not add a second auth
    /// scheme to the carrier; that would re-check the wrong bytes.
    Fragment = 0x23,
    Event = 0x30,
    /// NET-12: a delivery receipt for `Event` ids. It deliberately carries no
    /// session and is a no-op on the server (`connection.rs`): a receipt
    /// reports what a client already saw, it never mutates world state. Do not
    /// add a session field to "fix" it — there is nothing here to authorize.
    EventAck = 0x31,
    Command = 0x40,
    CommandAck = 0x41,
    Rpc = 0x50,
    RpcResponse = 0x51,
    /// Bug №267 (A): the client asks the server to resync one replication
    /// layer immediately. Appended after RpcResponse so the positional
    /// coding of every earlier variant stays exactly where it was (bug №60)
    /// — no PROTOCOL_VERSION bump is needed for an append.
    ResyncRequest = 0x52,
    /// Bug №698: the world's static description, sent once when a client
    /// connects. The world is not a layer and does not change, so there is
    /// nothing to stream — a client that never hears of the structures cannot
    /// draw them, and a shell that vanishes at an invisible rock looks like a
    /// bug in the shooter.
    MapDescription = 0x53,
    /// Bug №216: the server-to-client challenge of the connect handshake.
    /// An address claim proves nothing over UDP; the challenge proves the
    /// sender actually listens on the socket it wrote, because the nonce —
    /// an off-path attacker cannot guess — travels back in Confirm. Appended
    /// after MapDescription so the positional coding of every earlier
    /// variant stays exactly where it was (bug №60) — no enum reorder.
    ConnectChallenge = 0x54,
    /// Bug №216: the client's answer. Carries back the nonce from the
    /// challenge; only a matching nonce promotes Connect to a real
    /// connection.
    ConnectConfirm = 0x55,
    /// Bug №30 (B): the client's per-layer applied report. Appended after
    /// ConnectConfirm, so the positional coding of every earlier variant
    /// stays exactly where it was — no PROTOCOL_VERSION bump is needed for
    /// an append (the same contract ResyncRequest documents above). An
    /// older binary receiving it drops it at the type gate (degrade to the
    /// pre-№30 behavior); an older SENDER simply never emits it.
    LayerSync = 0x56,
    /// Stage III / 6.4: the match's one authoritative weather state. Appended
    /// after LayerSync so every earlier positional code stands; an older
    /// reader drops it at the type gate and keeps playing in its old weather.
    Weather = 0x57,
    /// Reachability probe: "are you there?". Handled before any session
    /// exists, so the browser can tell a live server from a configured
    /// address. Appended after Weather: no earlier code moves.
    ServerPing = 0x58,
    /// The answer: the ping's nonce echoed. Stateless on both sides.
    ServerPong = 0x59,
}

impl PacketType {
    pub fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0x01 => Self::Connect,
            0x02 => Self::ConnectAccept,
            0x03 => Self::ConnectReject,
            0x04 => Self::Disconnect,
            0x05 => Self::Heartbeat,
            0x06 => Self::HeartbeatAck,
            0x10 => Self::Input,
            0x11 => Self::InputAck,
            0x20 => Self::State,
            0x21 => Self::StateDelta,
            0x22 => Self::StateFull,
            0x23 => Self::Fragment,
            0x30 => Self::Event,
            0x31 => Self::EventAck,
            0x40 => Self::Command,
            0x41 => Self::CommandAck,
            0x50 => Self::Rpc,
            0x51 => Self::RpcResponse,
            0x52 => Self::ResyncRequest,
            0x53 => Self::MapDescription,
            0x54 => Self::ConnectChallenge,
            0x55 => Self::ConnectConfirm,
            0x56 => Self::LayerSync,
            0x57 => Self::Weather,
            0x58 => Self::ServerPing,
            0x59 => Self::ServerPong,
            _ => return None,
        })
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PingPacket {
    /// Opaque to the server: it is echoed, never interpreted.
    pub nonce: u64,
}

/// The answer to [`PingPacket`]: the same nonce, nothing else.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PongPacket {
    pub nonce: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelType {
    Unreliable = 0,
    UnreliableSequenced = 1,
    ReliableUnordered = 2,
    ReliableOrdered = 3,
}

impl ChannelType {
    pub const POSITION: Self = Self::UnreliableSequenced;
    pub const COMMAND: Self = Self::ReliableOrdered;
    pub const EVENT: Self = Self::ReliableUnordered;
    pub const RPC: Self = Self::ReliableOrdered;
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PacketHeader {
    pub magic: u32,
    pub version: u16,
    pub packet_type: u8,
    pub channel: u8,
    pub sequence: u32,
    pub ack: u32,
    pub ack_bitfield: u32,
    pub payload_size: u16,
    pub flags: u16,
}

impl PacketHeader {
    pub const MAGIC: u32 = 0x52465300;

    pub fn new(
        packet_type: PacketType,
        channel: ChannelType,
        sequence: u32,
        ack: u32,
        ack_bitfield: u32,
        payload_size: u16,
    ) -> Self {
        Self {
            magic: Self::MAGIC,
            version: PROTOCOL_VERSION,
            packet_type: packet_type as u8,
            channel: channel as u8,
            sequence,
            ack,
            ack_bitfield,
            payload_size,
            flags: 0,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.magic == Self::MAGIC && self.version == PROTOCOL_VERSION
    }

    /// Bug №732: the header's wire form, written by hand and a constant
    /// [`HEADER_SIZE`] bytes.
    ///
    /// It used to be `bincode::serialize(&self)` — fixint, big-endian, the
    /// exact bytes this writer emits. Moving payloads to postcard cannot
    /// move the header: postcard frames integers as varints, the header
    /// would stop being a fixed-width slice, and every MTU, fragmentation
    /// and size-cap argument built on `HEADER_SIZE` across the net crate
    /// would have to be rewritten for nothing. Nine plain integers carry no
    /// schema that a self-describing format could compact.
    ///
    /// The layout matches what bincode 1.3 emitted (fields in declaration
    /// order, big-endian), so the constant, the reader below and any wire
    /// dump agree field for field:
    /// `magic u32, version u16, packet_type u8, channel u8, sequence u32,
    /// ack u32, ack_bitfield u32, payload_size u16, flags u16`.
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let start = out.len();
        out.resize(start + HEADER_SIZE, 0);
        out[start..start + 4].copy_from_slice(&self.magic.to_be_bytes());
        out[start + 4..start + 6].copy_from_slice(&self.version.to_be_bytes());
        out[start + 6] = self.packet_type;
        out[start + 7] = self.channel;
        out[start + 8..start + 12].copy_from_slice(&self.sequence.to_be_bytes());
        out[start + 12..start + 16].copy_from_slice(&self.ack.to_be_bytes());
        out[start + 16..start + 20].copy_from_slice(&self.ack_bitfield.to_be_bytes());
        out[start + 20..start + 22].copy_from_slice(&self.payload_size.to_be_bytes());
        out[start + 22..start + 24].copy_from_slice(&self.flags.to_be_bytes());
    }

    /// The fixed wire bytes on their own, for the call sites that build a
    /// raw datagram header-first and append the payload after it.
    pub fn to_wire(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEADER_SIZE);
        self.encode_into(&mut out);
        out
    }

    /// Parses exactly [`HEADER_SIZE`] prefix bytes as the fixed header. The
    /// bytes have to agree with [`PacketHeader::encode_into`] field for
    /// field; a datagram shorter than the header is refused the same way
    /// `deserialize_packet` refused it before the hand codec existed.
    pub fn decode(data: &[u8]) -> Result<Self, bincode::Error> {
        if data.len() < HEADER_SIZE {
            return Err(bincode::Error::new(bincode::ErrorKind::Custom(
                "Packet too small".into(),
            )));
        }
        Ok(Self {
            magic: u32::from_be_bytes(data[0..4].try_into().unwrap()),
            version: u16::from_be_bytes(data[4..6].try_into().unwrap()),
            packet_type: data[6],
            channel: data[7],
            sequence: u32::from_be_bytes(data[8..12].try_into().unwrap()),
            ack: u32::from_be_bytes(data[12..16].try_into().unwrap()),
            ack_bitfield: u32::from_be_bytes(data[16..20].try_into().unwrap()),
            payload_size: u16::from_be_bytes(data[20..22].try_into().unwrap()),
            flags: u16::from_be_bytes(data[22..24].try_into().unwrap()),
        })
    }
}

pub trait Serializable: Serialize + for<'de> Deserialize<'de> {
    fn serialize(&self) -> Result<Vec<u8>, bincode::Error> {
        // Bug №732: payload wire is postcard — the error still boxes into the
        // `bincode::Error` carrier every signature on the path declares.
        // (NCPC-732-TEMP proved the wire reacts: bincode reintroduced here
        // and in `encode` left the loopback pair timing out at Connect.)
        postcard::to_allocvec(self).map_err(encoding_error)
    }

    fn deserialize(data: &[u8]) -> Result<Self, bincode::Error>
    where
        Self: Sized,
    {
        // Stage II: the comment above used to claim that postcard refuses
        // trailing bytes. `from_bytes` does not — it decodes the first value
        // and silently ignores the tail. Use `take_from_bytes` and insist the
        // remainder is empty, so one payload slice is exactly one message.
        let (value, rest) = postcard::take_from_bytes::<Self>(data).map_err(encoding_error)?;
        if !rest.is_empty() {
            return Err(bincode::Error::new(bincode::ErrorKind::Custom(format!(
                "{} trailing bytes after the decoded payload",
                rest.len()
            ))));
        }
        Ok(value)
    }
}

impl<T: Serialize + for<'de> Deserialize<'de>> Serializable for T {}

/// Bug №732: postcard's error, boxed into the error carrier the wire stack
/// already speaks. `Serialization(#[from] bincode::Error)` and the dozen
/// `Result<_, bincode::Error>` signatures across connection/client/server
/// stay as they are; nothing downstream matches on the finer bincode kinds —
/// the failure sites log or wrap, never branch — so `Custom` is lossless.
pub fn encoding_error(error: postcard::Error) -> bincode::Error {
    bincode::Error::new(bincode::ErrorKind::Custom(error.to_string()))
}

/// Bug №732: the one payload encoder for the wire. Every production call
/// site funnels here (or through the identical `Serializable` trait default),
/// so a future format change is this one spot plus a protocol bump.
pub fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, bincode::Error> {
    // Bug №732: the one payload encoder for the wire. Every production call
    // site funnels here (or through the identical `Serializable` trait
    // default), so a future format change is this one spot plus a protocol
    // bump. (NCPC-732-TEMP proved the tests react: with bincode here the
    // loopback pair's handshake goes red.)
    postcard::to_allocvec(value).map_err(encoding_error)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectPacket {
    pub client_id: Uuid,
    pub protocol_version: u16,
    pub player_name: String,
    pub build_version: String,
    /// Bug №1057: the client's per-connect handshake nonce. The Connect itself
    /// travels under the pre-shared secret (the server cannot know this value
    /// before it opens the packet), but every later handshake datagram is
    /// keyed by the handshake root, so two clients that never share a nonce
    /// never share a keystream. A reconnect generates a fresh one. Appended
    /// after `build_version`: the earlier fields keep their postcard
    /// positions.
    pub client_nonce: u128,
    /// Bug №1057 (item 1.2): the client's ephemeral X25519 public key for
    /// this connect attempt. The server answers with its own in
    /// ConnectChallenge; both derive the connection root from the shared
    /// secret, so one client can never derive another's keys even though
    /// every client holds the same PSK. The Connect is MAC-only, so this is
    /// visible on the wire — it is a public key, and the PSK MAC binds it.
    pub client_pubkey: [u8; 32],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectAcceptPacket {
    pub server_tick: u64,
    pub server_time: f64,
    pub assigned_client_id: u32,
    pub match_id: Uuid,
    pub tick_rate: u32,
    /// Bug №216: the per-connection session number the server minted for
    /// this connection. The client echoes it in every inbound packet
    /// (Heartbeat, Input, Command); the server drops packets whose echo does
    /// not match the session it issued over the accept — which only the real
    /// listener of the claimed address ever saw.
    pub session: u128,
}

/// Bug №216: the server-to-client challenge. `nonce` is unpredictable and
/// single-use; the client proves it lives on the claimed socket by echoing
/// it back in ConnectConfirm. An off-path forger that claimed a victim's
/// source address never receives this packet and never answers it.
#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
pub struct ConnectChallengePacket {
    pub nonce: u128,
    /// Bug №1057 (item 1.2): the server's ephemeral X25519 public key for this
    /// handshake. It travels under the PSK MAC (the Challenge is MAC-only,
    /// because the client cannot derive a key from the shared secret before it
    /// has this value), and the client mixes it with its own secret into the
    /// connection root. A swapped key changes the root, so the Confirm and
    /// every later datagram fail to open.
    pub server_pubkey: [u8; 32],
    /// Bug №1057 (reconnect): the client nonce this Challenge answers. The
    /// client generates a fresh one per `connect()`, so a replayed Challenge
    /// from an earlier attempt cannot match it. That is what lets a
    /// PSK-authenticated Challenge re-base the replay window after a long
    /// session, when the server's per-address sequence has moved past the
    /// window's forward-jump bound.
    pub client_nonce: u128,
}

/// Bug №216: the client's answer to ConnectChallenge, the proof of life on
/// the claimed socket.
#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
pub struct ConnectConfirmPacket {
    pub nonce: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ConnectRejectPacket {
    pub reason: ConnectRejectReason,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConnectRejectReason {
    VersionMismatch = 0,
    ServerFull = 1,
    Banned = 2,
    InvalidData = 3,
    MatchNotFound = 4,
    MatchFull = 5,
    InternalError = 6,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DisconnectPacket {
    pub reason: DisconnectReason,
    /// Connection session minted by the server; required for spoof-resistant disconnect.
    pub session: u128,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisconnectReason {
    ClientQuit = 0,
    Kicked = 1,
    Timeout = 2,
    ServerShutdown = 3,
    Error = 4,
    /// Stage 3: the player was banned by an operator through the control
    /// port. Added last so the positional coding of every earlier variant
    /// stays where it was (bug №60).
    Banned = 5,
    /// MATCH-02: the match ended and the server is starting a new one. The
    /// client is not at fault and may reconnect; the new `match_id` it gets on
    /// the next accept is what tells it to discard the old applied world.
    MatchEnded = 6,
}

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize)]
pub struct HeartbeatPacket {
    pub client_time: f64,
    pub server_time: f64,
    /// Bug №216: the session echo. A heartbeat without the session the
    /// accept carried cannot refresh a connection's liveness — a spoofed
    /// beat would otherwise keep any registered address alive forever.
    pub session: u128,
}

#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
pub struct InputPacket {
    pub tick: u32,
    pub delta_time: f32,
    pub move_forward: f32,
    pub move_right: f32,
    pub move_up: f32,
    pub yaw: f32,
    pub pitch: f32,
    pub roll: f32,
    pub actions: InputActions,
    pub station_interaction: Option<StationInteraction>,
    /// Bug №216: the session echo. Input is accepted only with the session
    /// the server delivered in ConnectAccept — an off-path forger that fakes
    /// the victim's source address cannot echo a value it never saw.
    pub session: u128,
}

bitflags::bitflags! {
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct InputActions: u32 {
        const NONE = 0;
        const JUMP = 1 << 0;
        const CROUCH = 1 << 1;
        const SPRINT = 1 << 2;
        const USE = 1 << 3;
        const RELOAD = 1 << 4;
        const FIRE_PRIMARY = 1 << 5;
        const FIRE_SECONDARY = 1 << 6;
        const STATION_ENTER = 1 << 7;
        const STATION_EXIT = 1 << 8;
        const INTERACT = 1 << 9;
        const TOGGLE_MAP = 1 << 10;
        const TOGGLE_SCOREBOARD = 1 << 11;
        const CHAT = 1 << 12;
        const VOICE = 1 << 13;
    }
}

#[derive(Copy, Clone, Debug, Serialize, Deserialize)]
pub struct StationInteraction {
    pub station_id: EntityId,
    pub action: StationAction,
    pub value: f32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StationAction {
    SetYaw = 0,
    SetPitch = 1,
    SetThrottle = 2,
    SetRudder = 3,
    Fire = 4,
    Reload = 5,
    SetAmmoType = 6,
    PumpWater = 7,
    SealBulkhead = 8,
    OpenBulkhead = 9,
    Repair = 10,
    ExtinguishFire = 11,
}

#[derive(Copy, Clone, Debug, Default, Serialize, Deserialize)]
pub struct InputAckPacket {
    pub tick: u32,
    pub accepted: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StatePacket {
    pub server_tick: u32,
    pub server_time: f64,
    pub entities: Vec<EntityState>,
    pub projectiles: Vec<ProjectileState>,
}

/// Bug №746: the wire form of a replicated transform.
///
/// The core [`Transform`] keeps its derived serde form — that form is the file
/// format of ship-class JSON (`rfs_ship::loader` reads `serde_json::ShipClass`
/// with `local_transform: Transform`), so changing it under this struct would
/// silently break user ship files. The wire gets its own compact shape here.
///
/// Layout (postcard, field order below): position as three `i32` millimetres
/// (zigzag varint), rotation as
/// smallest-three — the axis byte (largest |component|, 0..=3) plus the other
/// three quantized — and the scale only when it differs from ONE. The No.746
/// probe measured ~99-100% of layer-2 records carrying the full transform
/// with scale == ONE, so the common case is 12 + 7 + 1 = 20 B against the
/// 40 B a four-f32 `Transform` costs; the measured layer-2 payload averages
/// (1049-1427 B over the fragmentation threshold 1352 B = MAX_PACKET_SIZE −
/// HEADER_SIZE − AUTH_WIRE_LEN) fall back under it.
///
/// Rotation law (smallest-three, 15 bits): a unit quaternion's largest
/// component is recoverable — encode drops it, stores the other three as
/// shares of that largest (`v_i / |v_axis|` rounded to i16, every share fits
/// by construction: no |v_i| exceeds |v_axis|) plus its index; binary sign
/// flip (q and −q are the same rotation) fixates the largest component
/// non-negative, so equal rotations always encode to equal bytes — the
/// server's delta cache keys on serialized bytes. Decode restores the
/// largest via `1/sqrt(1 + Σ share²)` == Σ q_i² + q_axis² = 1 and scales the
/// shares back by it. The residual is ~1e-5 per component, three orders
/// below the server's own replication-diff epsilon (0.001 in snapshot.rs),
/// so a server-visible rotation change always survives one encode/decode
/// hop: the 0.001 component step is ~30 quantization steps.
///
/// Wire budget of this type is pinned by the №746 test set at
/// Tool/harness/tests/protocol.rs: identity rides exact 17 B, the ONE-scale
/// form stays under 23 B worst-case (12 + 1 + up to 9 varint-backed share
/// bytes + 1 None tag), a non-ONE scale under 36 B, a transform-only delta
/// record under 32 B — every byte above the pins means a PROTOCOL_VERSION
/// bump with a note about who depends on it.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireTransform {
    /// Millimetres, `i32` (A12 stage 4): exact to 1 mm out to ±2147 km.
    ///
    /// It used to be three `f32`s, which resolve ~4 mm at 50 km and ~8 m at
    /// 100 km. postcard encodes `i32` as a zigzag varint, so an ordinary
    /// position is not longer than the three fixed f32s it replaces, and a
    /// near-origin one is much shorter.
    pub position: [i32; 3],
    /// Index of the largest absolute rotation component in `(x, y, z, w)`.
    /// The decoder recovers its value from the unit constraint; the sign
    /// convention fixates it non-negative.
    pub rot_axis: u8,
    /// The three non-largest rotation components as shares of the largest,
    /// quantized to 15 bits (±32767, no i16-min asymmetry).
    pub rot_others: [i16; 3],
    /// `None` at scale == ONE (the probe's ~99-100% of the wire); otherwise
    /// the exact scale a user ship-JSON station may set.
    pub non_uniform_scale: Option<[f32; 3]>,
}

impl WireTransform {
    /// Quantization denominator: the three stored components are shares of
    /// the largest, scaled to 15 bits. Zero shares decode to an exact
    /// identity (amax = 1/sqrt(1+0) = 1), so the common IDENTITY case
    /// round-trips bit-exact.
    pub const QUANT_MAX: f32 = 32767.0;

    /// Encode `t` for the wire. The rotation is normalized first —
    /// replication sources build it from rotors, drift is sub-epsilon —
    /// and a degenerate (near-zero) rotation falls back to IDENTITY, which
    /// is what `normalize` promises.
    pub fn from_transform(t: &Transform) -> Self {
        let q = t.rotation.normalize();
        let v = [q.x, q.y, q.z, q.w];
        // The largest absolute component drives the shares; after the flip
        // below it is at least sqrt(1/4) = 0.5 (equality when all four
        // components coincide), so the division is never a zero division.
        let mut axis = 0usize;
        for i in 1..4 {
            if v[i].abs() > v[axis].abs() {
                axis = i;
            }
        }
        // q and −q are the same rotation: one canonical sign per rotation
        // means one canonical byte sequence per value.
        let flip = if v[axis] < 0.0 { -1.0 } else { 1.0 };
        let amax = v[axis].abs();
        let mut rot_others = [0i16; 3];
        let mut oi = 0usize;
        for (i, &c) in v.iter().enumerate() {
            if i != axis {
                // No |v_i| exceeds |v_axis| — the share is in ±1 by
                // construction; the clamp only tolerates the f32 rounding
                // that could otherwise land a hair outside the i16 range.
                let share = (c * flip / amax * Self::QUANT_MAX)
                    .round()
                    .clamp(-Self::QUANT_MAX, Self::QUANT_MAX) as i16;
                rot_others[oi] = share;
                oi += 1;
            }
        }
        let non_uniform_scale = if t.scale == Vec3f::ONE {
            None
        } else {
            Some([t.scale.x, t.scale.y, t.scale.z])
        };
        // Millimetres through f64: the f32 product loses a millimetre before
        // the cast would. A non-finite or absurd coordinate saturates at the
        // i32 ends (Rust's cast), which is the honest clamp for a wire field.
        let mm = |value: f32| (f64::from(value) * 1000.0).round() as i32;
        Self {
            position: [mm(t.position.x), mm(t.position.y), mm(t.position.z)],
            rot_axis: axis as u8,
            rot_others,
            non_uniform_scale,
        }
    }

    /// Decode from the wire. `rot_axis` rides as two bits of a u8 — a value of
    /// four or more is corrupt or forged data (the encoder can only emit 0..3).
    /// Masking it silently hides bad packets; fall back to IDENTITY instead,
    /// the same way a degenerate quaternion normalizes to IDENTITY.
    pub fn into_transform(self) -> Transform {
        let position = Vec3f::new(
            self.position[0] as f32 / 1000.0,
            self.position[1] as f32 / 1000.0,
            self.position[2] as f32 / 1000.0,
        );
        let scale = match self.non_uniform_scale {
            Some(s) => Vec3f::new(s[0], s[1], s[2]),
            None => Vec3f::ONE,
        };
        if self.rot_axis >= 4 {
            // Corrupt rotation falls back to IDENTITY, but position and scale
            // are independent fields and must survive the fallback.
            return Transform::new(position, Quatf::IDENTITY, scale);
        }
        let axis = (self.rot_axis % 4) as usize;
        let mut sum_sq = 0.0f32;
        for share in &self.rot_others {
            let share_n = f32::from(*share) / Self::QUANT_MAX;
            sum_sq += share_n * share_n;
        }
        let amax = (1.0 / (1.0 + sum_sq)).sqrt();
        let mut v = [0.0f32; 4];
        let mut oi = 0usize;
        for (i, slot) in v.iter_mut().enumerate() {
            if i != axis {
                *slot = f32::from(self.rot_others[oi]) / Self::QUANT_MAX * amax;
                oi += 1;
            }
        }
        v[axis] = amax;
        Transform::new(position, Quatf::new(v[0], v[1], v[2], v[3]), scale)
    }

    /// The position as an f64 world position. The millimetres are exact, so
    /// this is the one place the client recovers f64 from the wire.
    pub fn position_world(&self) -> crate::world_position::WorldPosition {
        crate::world_position::WorldPosition::from_fixed_mm([
            i64::from(self.position[0]),
            i64::from(self.position[1]),
            i64::from(self.position[2]),
        ])
    }

    /// Encode `t` with its position taken from the f64 authority instead of
    /// the f32 view. Rotation and scale still come from `t`.
    ///
    /// The wire position is i32 millimetres (the world is 50 km; i32 spans
    /// +-2147 km), so the authority is narrowed with saturation, never by
    /// wrapping.
    pub fn from_exact_position(
        position: crate::world_position::WorldPosition,
        t: &Transform,
    ) -> Self {
        let mut wire = Self::from_transform(t);
        let mm = position.to_fixed_mm();
        let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        wire.position = [clamp(mm[0]), clamp(mm[1]), clamp(mm[2])];
        wire
    }
}

impl From<&Transform> for WireTransform {
    fn from(t: &Transform) -> Self {
        Self::from_transform(t)
    }
}

impl From<Transform> for WireTransform {
    fn from(t: Transform) -> Self {
        Self::from_transform(&t)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EntityState {
    pub entity_id: EntityId,
    pub entity_type: EntityType,
    pub transform: WireTransform,
    pub velocity: Vec3f,
    pub angular_velocity: Vec3f,
    pub health: f32,
    pub max_health: f32,
    pub flags: EntityFlags,
    pub ship_data: Option<ShipStateData>,
    pub station_data: Option<StationStateData>,
    pub player_data: Option<PlayerStateData>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntityType {
    Ship = 0,
    Station = 1,
    Player = 2,
    Projectile = 3,
    Compartment = 4,
}

bitflags::bitflags! {
    #[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(transparent)]
    pub struct EntityFlags: u32 {
        const NONE = 0;
        const ON_FIRE = 1 << 0;
        const FLOODING = 1 << 1;
        const DISABLED = 1 << 2;
        const SINKING = 1 << 3;
        const CAPTURED = 1 << 4;
        const PLAYER_CONTROLLED = 1 << 5;
        const AI_CONTROLLED = 1 << 6;
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ShipStateData {
    pub ship_class_id: u32,
    pub compartments: Vec<CompartmentState>,
    pub stations: Vec<EntityId>,
    pub fuel: f32,
    pub max_fuel: f32,
    pub speed: f32,
    pub max_speed: f32,
    pub heading: f32,
    pub rudder_angle: f32,
    pub throttle: f32,
    /// Bug №272: the last hit, replicated so the impact survives a lost event.
    pub last_hit: Option<HitMark>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CompartmentState {
    pub compartment_id: EntityId,
    pub water_level: f32,
    pub max_water_level: f32,
    pub is_sealed: bool,
    pub is_breached: bool,
    pub fire_intensity: f32,
    /// Bug №61: pump activity used to be dropped on the wire, so the client
    /// could never show whether a pump is running.
    pub pump_active: bool,
    pub connected_compartments: SmallVec<[EntityId; 4]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StationStateData {
    pub station_type: StationType,
    pub occupant: Option<EntityId>,
    pub yaw: f32,
    pub pitch: f32,
    pub reload_progress: f32,
    pub ammo_type: u8,
    /// Bug №61: the full station suite — the client had no access to
    /// ammunition, health or cooldown before.
    pub ammo_count: u32,
    pub max_ammo: u32,
    pub health: f32,
    pub max_health: f32,
    pub cooldown: f32,
    pub max_cooldown: f32,
    pub is_operational: bool,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StationType {
    Helm = 0,
    Gun = 1,
    Engine = 2,
    Pump = 3,
    DamageControl = 4,
    Radar = 5,
    Comms = 6,
    Captain = 7,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayerStateData {
    pub player_id: u32,
    pub name: String,
    pub team: u8,
    pub current_station: Option<EntityId>,
    /// Which ship this player rides. The player's position is derived
    /// from the ship's transform, so without this a client cannot tell which
    /// ship it is on — it has to reverse-engineer the ship's station list.
    pub current_ship: Option<EntityId>,
    pub posture: PlayerPosture,
    pub health: f32,
    pub stamina: f32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlayerPosture {
    Standing = 0,
    Crouching = 1,
    Prone = 2,
    Seated = 3,
    Unconscious = 4,
    Dead = 5,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectileState {
    pub entity_id: EntityId,
    pub projectile_type: ProjectileType,
    /// A12 stage 4: millimetres, not f32. The server owns an f64 authority for
    /// this position; rounding it to f32 here would lose ~4 mm at 50 km.
    pub position: WirePosition,
    pub velocity: Vec3f,
    pub spawn_tick: u32,
    pub lifetime: f32,
    pub owner: EntityId,
    pub damage: f32,
    pub penetration: f32,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProjectileType {
    Cannonball = 0,
    ExplosiveShell = 1,
    ArmorPiercing = 2,
    ChainShot = 3,
    GrapeShot = 4,
    Torpedo = 5,
    DepthCharge = 6,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateDeltaPacket {
    /// Replication layer (§3.2/§3.4 of the plan): 0 ships, 1 compartments/stations,
    /// 2 players, 3 projectiles. Each layer is an independent delta stream.
    pub layer: u8,
    pub base_tick: u32,
    pub server_tick: u32,
    pub server_time: f64,
    /// Bug №23/№78: true when the server diffed against an empty base, so this
    /// delta is a complete replacement for the layer. The client applies it
    /// even when its base tick does not match (healing lost deltas) and prunes
    /// everything it previously held for this layer as a full replace.
    pub is_resync: bool,
    pub created: Vec<EntityState>,
    pub updated: Vec<EntityStateUpdate>,
    pub destroyed: Vec<EntityId>,
    pub projectile_created: Vec<ProjectileState>,
    pub projectile_updated: Vec<ProjectileStateUpdate>,
    pub projectile_destroyed: Vec<EntityId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectileStateUpdate {
    pub entity_id: EntityId,
    /// Bug №24: Options preserve "unchanged" — the old non-Option fields
    /// zeroed position/velocity/lifetime on every partial update.
    pub position: Option<WirePosition>,
    pub velocity: Option<Vec3f>,
    pub lifetime: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EntityStateUpdate {
    pub entity_id: EntityId,
    pub transform: Option<WireTransform>,
    pub velocity: Option<Vec3f>,
    pub angular_velocity: Option<Vec3f>,
    pub health: Option<f32>,
    pub flags: Option<EntityFlags>,
    pub ship_data: Option<ShipStateData>,
    pub station_data: Option<StationStateData>,
    pub player_data: Option<PlayerStateData>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventPacket {
    pub events: Vec<GameEvent>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum GameEvent {
    ShipHit {
        target: EntityId,
        projectile: EntityId,
        position: Vec3f,
        normal: Vec3f,
        damage: f32,
        penetration: f32,
        hit_compartment: Option<EntityId>,
    },
    ShipSunk {
        ship: EntityId,
        position: Vec3f,
    },
    CompartmentFlooded {
        compartment: EntityId,
        water_level: f32,
    },
    CompartmentSealed {
        compartment: EntityId,
    },
    CompartmentBreached {
        compartment: EntityId,
    },
    StationOccupied {
        station: EntityId,
        player: EntityId,
    },
    StationVacated {
        station: EntityId,
        player: EntityId,
    },
    PlayerSpawned {
        player: EntityId,
        ship: EntityId,
        position: Vec3f,
    },
    PlayerDied {
        player: EntityId,
        killer: Option<EntityId>,
    },
    ProjectileFired {
        projectile: EntityId,
        position: Vec3f,
        velocity: Vec3f,
        weapon: EntityId,
    },
    ProjectileImpact {
        projectile: EntityId,
        position: Vec3f,
        normal: Vec3f,
    },
    BulkheadStateChanged {
        bulkhead: EntityId,
        is_sealed: bool,
    },
    PumpStateChanged {
        pump: EntityId,
        is_active: bool,
    },
    FireStarted {
        compartment: EntityId,
        intensity: f32,
    },
    FireExtinguished {
        compartment: EntityId,
    },
    TeamScoreChanged {
        team: u8,
        score: u32,
    },
    MatchStateChanged {
        state: MatchState,
    },
    /// Bug №634: a chat message accepted from an authenticated player. The
    /// command carries a spoofable `player` field; by the time this event is
    /// broadcast, the server has already replaced it with the connection's
    /// authenticated player. Interest filtering applies at the server:
    /// `All` reaches everyone (no subject), every narrower channel is about
    /// the sender.
    ChatReceived {
        player: EntityId,
        message: String,
        channel: ChatChannel,
    },
    /// A ramming hit: two hulls met and the contact did damage.
    ///
    /// Appended last so the positional coding of every earlier variant (bug
    /// №60) stays where it was. The design note asks for the ram to be a
    /// DIFFERENT source of damage, not a new damage system — the same
    /// compartment graph does the work, but the client has to be able to tell
    /// a ram from a shell, so this is its own event.
    ShipRam {
        /// The ship that hit.
        rammer: EntityId,
        /// The ship that was hit.
        target: EntityId,
        position: Vec3f,
        normal: Vec3f,
        damage: f32,
    },
    /// Bug №701: the hull's loss became certain and the ship began to go
    /// under. Fires ONCE on the crossing edge (the №153 rule), not on every
    /// tick of the drift; `ShipSunk` stays the last event of the sequence and
    /// still names the wreck's position. The crew's per-player deaths ride
    /// `PlayerDied`, which the server fans out separately — the sim cannot
    /// name players, only its ships.
    ///
    /// Appended last so the positional coding of every earlier variant (bug
    /// №60) stays where it was.
    ShipSinkingStarted {
        ship: EntityId,
    },

    /// The stage-2 control port's `say` (`.DOC/new/server-interface-plan.md`,
    /// Приложение А, А.2 item 3): the operator's announcement to every player.
    /// The event names no entity — the operator's text is world news, not an
    /// event about a ship — so the interest fan-out reads it the way
    /// `TeamScoreChanged`/`MatchStateChanged` are read: no subject, everyone
    /// gets it.
    ///
    /// Appended last so the positional coding of every earlier variant (bug
    /// №60) stays where it was — the same rule `ShipSinkingStarted` rides.
    /// An append needs no PROTOCOL_VERSION bump (the MapDescription/LayerSync
    /// precedent on `PacketType`): an older sender never emits this tail, and
    /// an older client that cannot decode it reports the failure and keeps
    /// the connection — only the announcement datagram itself degrades.
    Announcement {
        text: String,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchState {
    Waiting = 0,
    Starting = 1,
    InProgress = 2,
    Ended = 3,
    Aborted = 4,
}

/// NET-12: the client's receipt for one or more `Event` ids. The packet has no
/// session field and the server does not process it: it is a report of what
/// already arrived, not a command, so there is no state to gate. Kept in the
/// protocol so the receipt shape is explicit rather than an unknown type.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventAckPacket {
    pub event_ids: Vec<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandPacket {
    pub command_id: u64,
    pub command: ServerCommand,
    /// Bug №216: the session echo, same contract as Input's — the command
    /// executes only with the session the accept carried.
    pub session: u128,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum ServerCommand {
    SetShipThrottle {
        ship: EntityId,
        throttle: f32,
    },
    SetShipRudder {
        ship: EntityId,
        rudder: f32,
    },
    FireWeapon {
        station: EntityId,
        target_pos: Option<Vec3f>,
    },
    ReloadWeapon {
        station: EntityId,
        ammo_type: u8,
    },
    SealBulkhead {
        bulkhead: EntityId,
    },
    OpenBulkhead {
        bulkhead: EntityId,
    },
    /// Seals or opens a whole compartment's hull-side seal (bug №668): the
    /// flag a breached compartment checks before taking water at all. The
    /// seat rule mirrors the bulkhead commands: damage control only.
    SetCompartmentSeal {
        compartment: EntityId,
        sealed: bool,
    },
    ActivatePump {
        pump: EntityId,
    },
    DeactivatePump {
        pump: EntityId,
    },
    RepairStation {
        station: EntityId,
    },
    ExtinguishFire {
        compartment: EntityId,
    },
    /// Turns a station's default behavior on and off (bug №669). The code is
    /// a small integer: 0 = Active, 1 = Passive, 2 = Disabled (the mapping
    /// lives on the ship side, `DefaultBehavior::from_code`). An unknown code
    /// is refused by the server, never defaulted.
    SetStationBehavior {
        station: EntityId,
        behavior: u8,
    },
    EnterStation {
        player: EntityId,
        station: EntityId,
    },
    ExitStation {
        player: EntityId,
    },
    Respawn {
        player: EntityId,
    },
    ChatMessage {
        player: EntityId,
        message: String,
        channel: ChatChannel,
    },
    VoteKick {
        initiator: EntityId,
        target: EntityId,
    },
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChatChannel {
    All = 0,
    Team = 1,
    Ship = 2,
    Whisper = 3,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommandAckPacket {
    pub command_id: u64,
    pub success: bool,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcPacket {
    pub rpc_id: u64,
    pub method: String,
    pub params: Vec<u8>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RpcResponsePacket {
    pub rpc_id: u64,
    pub success: bool,
    pub result: Option<Vec<u8>>,
    pub error: Option<String>,
}

/// Bug №267 (A): the layer this client wants resynced now. Deliberately tiny
/// — it must never fragment, and 24 bytes of payload leaves room for it under
/// any MTU.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResyncRequestPacket {
    pub layer: u8,
    /// Connection session minted by the server; required for session-gated resync.
    pub session: u128,
}

/// Bug №30 (B): the client's answer to the server's blind base advance. The
/// server used to move each layer's diff base to the last queued send; a
/// queued send is not a delivered one, so a loss left the server declaring a
/// base tick the client never applied — every following delta of that layer
/// was dropped until a resync healed it. This report carries the ticks the
/// client has actually APPLIED per layer (the same numbers its own base-mismatch
/// guard checks deltas against), so the server can diff against truth.
///
/// Deliberately tiny and absolute: four plain ticks beat any incremental
/// scheme the way the resync request does — losing a report costs one report
/// interval of freshness, never a corrupting gap; the server merges reports
/// with `max` (bug №30: duplicate or reordered datagrams cannot rewind it).
///
/// The lens `[u32; 4]` is the replication layer count. Core cannot see
/// `crate::snapshot::LAYER_COUNT`, so the net crate pins its own
/// `LAYER_COUNT == 4` at compile time next to every encode/decode site; if
/// the replication layer count ever changes, that pin fails the build
/// instead of the wire drifting from it.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerSyncPacket {
    /// One applied tick per replication layer, in `LAYER_COUNT` order. A
    /// value of 0 means that layer has never applied anything (the client's
    /// default before its first full state).
    pub applied: [u32; 4],
    /// Bug №216: the session echo, same contract as Input's — a report is
    /// accepted only with the session the accept carried, or an off-path
    /// forger could drive the server's confirmed bases wherever it likes.
    pub session: u128,
}

/// Bug №698: the world's static description, sent once per client.
///
/// The payload is a volume plus a list of solid volumes. It can be larger
/// than a datagram (a map with thousands of structures), so it goes through
/// the same fragmentation path as a full state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MapDescriptionPacket {
    pub name: String,
    pub bounds_min: Vec3f,
    pub bounds_max: Vec3f,
    pub obstacles: Vec<crate::world::MapObstacleDescription>,
}

/// Stage III / 6.4: one small state for the whole match, sent on accept and
/// on any retry of that accept. No layer, no per-client diff: every client
/// gets the same bytes, and a late joiner gets them at the same door as the
/// map description.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherPacket {
    pub weather: crate::weather::WeatherState,
}

pub fn serialize_packet<T: Serializable>(
    packet: &T,
    header: PacketHeader,
) -> Result<Vec<u8>, bincode::Error> {
    // Bug №732: payload postcard, header hand-rolled (see `encode_into`) —
    // the framing stays header-then-payload, and the payload length the
    // header declared stays the truth signed off above.
    let payload = postcard::to_allocvec(packet).map_err(encoding_error)?;
    let mut header = header;
    // Bug №9: `as u16` truncation used to let a lying header reach the wire.
    header.payload_size = u16::try_from(payload.len())
        .map_err(|_| bincode::Error::new(bincode::ErrorKind::SizeLimit))?;
    let mut buffer = Vec::with_capacity(HEADER_SIZE + payload.len());
    header.encode_into(&mut buffer);
    buffer.extend_from_slice(&payload);
    Ok(buffer)
}

pub fn deserialize_packet(data: &[u8]) -> Result<(PacketHeader, &[u8]), bincode::Error> {
    let header = PacketHeader::decode(data)?;

    if !header.is_valid() {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(
            "Invalid packet header".into(),
        )));
    }

    let payload = &data[HEADER_SIZE..];
    if payload.len() != header.payload_size as usize {
        return Err(bincode::Error::new(bincode::ErrorKind::Custom(
            "Payload size mismatch".into(),
        )));
    }

    Ok((header, payload))
}

#[cfg(test)]
mod wire_transform_tests {
    use super::*;
    use crate::math::{Quatf, Transform, Vec3f};

    /// `rot_axis >= 4` is corrupt or forged data — the encoder can only emit
    /// 0..3. Only the rotation falls back to IDENTITY: position and scale are
    /// independent fields and were being thrown away with it.
    #[test]
    fn into_transform_with_rot_axis_over_3_keeps_position_and_scale() {
        let wire = WireTransform {
            position: [1000, 2000, 3000],
            rot_axis: 7,
            rot_others: [0, 0, 0],
            non_uniform_scale: Some([2.0, 3.0, 4.0]),
        };
        let t = wire.into_transform();
        assert_eq!(t.rotation, Quatf::IDENTITY);
        assert_eq!(t.position, Vec3f::new(1.0, 2.0, 3.0));
        assert_eq!(t.scale, Vec3f::new(2.0, 3.0, 4.0));
    }

    /// `rot_axis` in range decodes normally.
    #[test]
    fn into_transform_with_valid_rot_axis_decodes() {
        let wire = WireTransform {
            position: [0, 0, 0],
            rot_axis: 3,
            rot_others: [0, 0, 0],
            non_uniform_scale: None,
        };
        let t = wire.into_transform();
        assert_eq!(t.position, Vec3f::ZERO);
        // rot_axis 3 = w component largest, all shares zero → identity quat.
        assert_eq!(t.rotation, Quatf::IDENTITY);
    }

    /// Round-trip: Transform → WireTransform → Transform preserves position.
    #[test]
    fn wire_transform_round_trip_preserves_position() {
        let t = Transform::new(
            Vec3f::new(100.0, -200.0, 300.0),
            Quatf::IDENTITY,
            Vec3f::ONE,
        );
        let wire = WireTransform::from_transform(&t);
        let back = wire.into_transform();
        assert_eq!(back.position, t.position);
        assert_eq!(back.rotation, Quatf::IDENTITY);
        assert_eq!(back.scale, Vec3f::ONE);
    }
}

/// Wire framing: the fixed header is the contract every packet and every MTU
/// argument rests on, and a lenient reader here would accept datagrams the
/// rest of the stack assumes were already checked.
#[cfg(test)]
mod framing_tests {
    use super::*;

    #[test]
    fn the_fixed_header_round_trips_through_its_wire_form() {
        let header = PacketHeader::new(
            PacketType::StateDelta,
            ChannelType::UnreliableSequenced,
            7,
            5,
            0b1010,
            1234,
        );
        let bytes = header.to_wire();
        assert_eq!(bytes.len(), HEADER_SIZE);
        assert_eq!(PacketHeader::decode(&bytes).expect("decodes"), header);
    }

    #[test]
    fn a_short_header_is_refused_not_read_past_the_buffer() {
        let bytes = vec![0u8; HEADER_SIZE - 1];
        assert!(PacketHeader::decode(&bytes).is_err());
    }

    #[test]
    fn a_packet_with_a_lying_payload_size_is_refused() {
        let header = PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 1, 0, 0, 4);
        let mut bytes = header.to_wire();
        bytes.extend_from_slice(&[1, 2, 3]); // declared 4, carried 3
        assert!(deserialize_packet(&bytes).is_err());
    }

    #[test]
    fn a_packet_from_another_version_or_magic_is_refused() {
        let header = PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 1, 0, 0, 0);

        let mut wrong_magic = header;
        wrong_magic.magic = 0;
        assert!(deserialize_packet(&wrong_magic.to_wire()).is_err());

        let mut wrong_version = header;
        wrong_version.version = PROTOCOL_VERSION.wrapping_add(1);
        assert!(deserialize_packet(&wrong_version.to_wire()).is_err());
    }

    /// Deterministic fuzz, no dependency: 32 Ki pseudo-random byte strings
    /// (every length 0..=512, 64 samples each) must be answered with Ok or
    /// Err, never a panic. The framer reads attacker-controlled bytes before
    /// any authentication, so a panic here would be a remote crash.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "32k random inputs take hours under Miri; this is a robustness sweep, not a UB check"
    )]
    fn arbitrary_bytes_never_panic_the_framer() {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for len in 0..=512usize {
            for _ in 0..64 {
                let bytes: Vec<u8> = (0..len).map(|_| (next() & 0xff) as u8).collect();
                let _ = deserialize_packet(&bytes);
                let _ = PacketHeader::decode(&bytes);
            }
        }
    }

    /// The same guarantee where a fuzzer is most likely to find a bug: start
    /// from a well-formed datagram and corrupt it byte by byte (every bit
    /// flip, every truncation, and trailing garbage). The header's
    /// payload-size field is the sharp edge here, and it must stay a refusal
    /// rather than a slice panic.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "every bit flip of a valid packet takes hours under Miri; robustness sweep, not a UB check"
    )]
    fn corrupted_valid_packets_never_panic_the_framer() {
        let header = PacketHeader::new(PacketType::Input, ChannelType::Unreliable, 3, 1, 0, 0);
        let valid = serialize_packet(&42u32, header).expect("a u32 payload encodes");

        for cut in 0..=valid.len() {
            let _ = deserialize_packet(&valid[..cut]);
        }
        for index in 0..valid.len() {
            for bit in 0..8 {
                let mut mutated = valid.clone();
                mutated[index] ^= 1 << bit;
                let _ = deserialize_packet(&mutated);
            }
        }
        let mut extended = valid;
        extended.extend_from_slice(&[0xff; 8]);
        let _ = deserialize_packet(&extended);
    }

    /// A12 stage 4: the projectile position survives the REAL payload codec
    /// (postcard) in millimetres. The f32 view is the control: at 50 km it
    /// cannot tell the exact point from its rounded neighbour.
    #[test]
    fn a_projectile_position_keeps_its_millimetres_through_the_payload_codec() {
        use crate::world_position::WorldPosition;

        let exact = WorldPosition::new(50_000.001, -12_345.678, 42.5);
        let state = ProjectileState {
            entity_id: EntityId::new(7),
            projectile_type: ProjectileType::Cannonball,
            position: WirePosition::from_world(exact),
            velocity: Vec3f::ZERO,
            spawn_tick: 0,
            lifetime: 1.0,
            owner: EntityId::new(1),
            damage: 1.0,
            penetration: 0.0,
        };
        let bytes = Serializable::serialize(&state).expect("the state encodes");
        let decoded =
            <ProjectileState as Serializable>::deserialize(&bytes).expect("the state decodes");
        assert_eq!(decoded.position.mm, [50_000_001, -12_345_678, 42_500]);
        assert!((decoded.position.to_world().x - exact.x).abs() < 1e-9);

        assert_eq!(
            exact.to_vec3().x,
            50_000.0,
            "the control: f32 collapses the millimetre at 50 km"
        );
    }
}
