use super::*;

/// Bug №1057: the world description may overtake the Accept on the wire.
/// It is sealed with the handshake key, which exists before the accept is
/// parsed, and trial unsealing still finds it after the session key is
/// installed. Ordinary traffic is bound to the session key.
#[test]
fn the_world_description_opens_before_and_after_the_accept() {
    let psk = b"wire-key-selection".to_vec();
    let session = 0x55aa_u128;
    let challenge_nonce = 0x1234_u128;
    let mut keys = WireKeys::new(Some(psk.clone()));
    // The server answers this client's ephemeral public key.
    let (server_secret, server_public) = crate::auth::ephemeral_pair();
    let client_nonce = keys.client_nonce;
    let client_public = keys.public;
    keys.set_challenge(server_public, challenge_nonce);
    let root = keys.root.expect("the exchange produced a root");
    assert_eq!(
        root,
        crate::auth::shared_root(&server_secret, client_public, client_nonce, challenge_nonce)
            .expect("the honest exchange agrees"),
        "both sides must derive the same root"
    );

    let mut behind_accept = Vec::new();
    let server_handshake = crate::auth::WireKey::derived(crate::auth::handshake_key(
        &root,
        crate::auth::Direction::ServerToClient,
    ));
    crate::auth::seal_key(
        Some(&server_handshake),
        crate::auth::Direction::ServerToClient,
        7,
        b"map",
        &mut behind_accept,
    );
    let opened = keys
        .unseal(&behind_accept)
        .expect("the map must open before the accept is parsed");
    assert!(opened.2, "a handshake key is a per-connection key");

    keys.set_session(session);
    assert!(
        keys.unseal(&behind_accept).is_some(),
        "a late copy of the map must still open after the accept"
    );

    let server_session = crate::auth::WireKey::derived(crate::auth::session_key(
        &root,
        crate::auth::Direction::ServerToClient,
        session,
    ));
    let mut ordinary = Vec::new();
    crate::auth::seal_key(
        Some(&server_session),
        crate::auth::Direction::ServerToClient,
        8,
        b"state",
        &mut ordinary,
    );
    assert!(keys.unseal(&ordinary).is_some());

    let foreign = crate::auth::WireKey::derived(crate::auth::session_key(
        &root,
        crate::auth::Direction::ServerToClient,
        session.wrapping_add(1),
    ));
    let mut foreign_wire = Vec::new();
    crate::auth::seal_key(
        Some(&foreign),
        crate::auth::Direction::ServerToClient,
        8,
        b"state",
        &mut foreign_wire,
    );
    assert!(
        keys.unseal(&foreign_wire).is_none(),
        "another connection's session key must not open this one"
    );

    // The PSK bootstrap authenticates but is shared, so it must never
    // authorise a replay-window re-base.
    let mut bootstrap = Vec::new();
    crate::auth::seal_key(
        Some(&crate::auth::WireKey::from_secret(&psk)),
        crate::auth::Direction::ServerToClient,
        9,
        b"reject",
        &mut bootstrap,
    );
    assert_eq!(
        keys.unseal(&bootstrap).map(|(_, _, connection)| connection),
        Some(false)
    );
}

/// Bug №1057: after ConnectAccept the session root is frozen. A late or
/// replayed Challenge must not re-derive the session key from another
/// exchange (which would leave the client answering with a key the server
/// never installed for it).
#[test]
fn a_challenge_after_accept_does_not_replace_the_session_root() {
    let mut keys = WireKeys::new(Some(b"wire-key-selection".to_vec()));
    let (_, server_public) = crate::auth::ephemeral_pair();
    assert!(keys.set_challenge(server_public, 1));
    let root = keys.root;
    keys.set_session(0x55aa);
    assert!(
        !keys.set_challenge(server_public, 2),
        "a Challenge after the accept must be refused"
    );
    assert_eq!(keys.root, root, "the accepted root stays");
}

/// Bug №1057 (reconnect): only a handshake answer to this attempt may drive
/// the controlled replay-window resync.
#[test]
fn only_a_handshake_answer_for_this_attempt_is_fresh() {
    let keys = WireKeys::new(Some(b"wire-key-selection".to_vec()));
    let header = PacketHeader::new(
        PacketType::ConnectChallenge,
        ChannelType::ReliableOrdered,
        1,
        0,
        0,
        0,
    );
    let fresh = serialize_packet(
        &ConnectChallengePacket {
            nonce: 9,
            server_pubkey: [3u8; 32],
            client_nonce: keys.client_nonce,
        },
        header,
    )
    .expect("challenge serializes");
    assert!(keys.is_fresh_handshake_answer(&fresh, false));
    let stale = serialize_packet(
        &ConnectChallengePacket {
            nonce: 9,
            server_pubkey: [3u8; 32],
            client_nonce: keys.client_nonce.wrapping_add(1),
        },
        header,
    )
    .expect("challenge serializes");
    assert!(
        !keys.is_fresh_handshake_answer(&stale, false),
        "a Challenge for another attempt must not re-base the window"
    );

    // A Reject carries no nonce: it is only fresh while the attempt it
    // answers is live. After a long session the server's per-address
    // sequence is far past the reset window, so without this the reject is
    // dropped and the connect waits out its timeout instead of failing.
    let reject_header = PacketHeader::new(
        PacketType::ConnectReject,
        ChannelType::ReliableOrdered,
        1,
        0,
        0,
        0,
    );
    let reject = serialize_packet(
        &ConnectRejectPacket {
            reason: ConnectRejectReason::ServerFull,
        },
        reject_header,
    )
    .expect("reject serializes");
    assert!(!keys.is_fresh_handshake_answer(&reject, false));
    assert!(keys.is_fresh_handshake_answer(&reject, true));

    // After the session is established nothing handshake-shaped re-bases.
    let mut accepted = keys;
    accepted.set_session(0x55aa);
    assert!(!accepted.is_fresh_handshake_answer(&reject, true));
    assert!(!accepted.is_fresh_handshake_answer(&fresh, false));
}

/// Bug №1057: a farewell before the Challenge has no derived key, but it
/// must not silently drop to the zero block while a PSK is configured.
#[test]
fn a_farewell_before_the_accept_still_carries_the_psk_mac() {
    let keys = WireKeys::new(Some(b"wire-key-selection".to_vec()));
    assert!(keys.send.is_none(), "no Challenge was seen yet");
    assert!(
        keys.send_key(PacketType::Disconnect as u8).is_some(),
        "the PSK bootstrap must authenticate it instead of the zero block"
    );
}

/// Bug №1057: the layer clock comes from the wire, so an absurd lead must
/// be refused before it becomes a permanent high-water mark.
#[test]
fn an_absurd_server_tick_is_not_plausible() {
    assert!(tick_is_plausible(100, 0), "bootstrap has no clock yet");
    assert!(tick_is_plausible(164, 100), "a resync span of lead is fine");
    assert!(
        !tick_is_plausible(u32::MAX as u64, 100),
        "u32::MAX must not raise the layer clock forever"
    );
    assert!(
        tick_is_plausible(50, 100),
        "stale low ticks are the other guards' job"
    );
}
