//! Bug №267 (A): the client's resync ask must reach the layer, and it must
//! bypass the cadence — the whole point of the packet is that a stalled
//! layer is healed now, not in 15 ticks.

use super::*;

fn conn() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

#[test]
fn an_explicit_request_resyncs_immediately_regardless_of_the_cadence() {
    // The cadence has not elapsed at all: without the request the layer
    // would sit and wait.
    assert!(
        !layer_needs_resync(0, 0, false, false, false),
        "without a request the cadence decides"
    );
    assert!(
        layer_needs_resync(0, 0, false, false, true),
        "an explicit request must resync the layer at once"
    );
}

#[test]
fn the_cadence_still_heals_an_emptied_layer_that_holds_a_base() {
    // Bug №173's path: the content is gone, the client still holds a base.
    assert!(layer_needs_resync(
        0,
        LAYER_RESYNC_TICKS[0],
        true,
        false,
        false
    ));
    // Nothing to heal: both sides are empty.
    assert!(!layer_needs_resync(
        0,
        LAYER_RESYNC_TICKS[0],
        true,
        true,
        false
    ));
    // Not due yet.
    assert!(!layer_needs_resync(0, 0, false, false, false));
}

#[test]
fn an_incoming_request_arms_the_asked_layer() {
    let conn = conn();
    let payload = rfs_core::packet::encode(&ResyncRequestPacket {
        layer: 2,
        session: conn.session(),
    })
    .unwrap();
    assert!(apply_resync_request(&conn, &payload));
    assert!(conn.take_resync_request(2), "layer 2 must be armed");
    assert!(!conn.take_resync_request(0), "no other layer may be armed");
}

#[test]
fn a_forged_session_cannot_arm_resync() {
    let conn = conn();
    conn.set_session(1);
    let payload = rfs_core::packet::encode(&ResyncRequestPacket {
        layer: 2,
        session: 2,
    })
    .unwrap();
    assert!(!apply_resync_request(&conn, &payload));
    for layer in 0..LAYER_COUNT {
        assert!(!conn.take_resync_request(layer));
    }
}

#[test]
fn spoofed_disconnect_and_resync_without_matching_session_are_refused() {
    let conn = conn();
    conn.set_session(1);
    let disconnect = rfs_core::packet::encode(&DisconnectPacket {
        reason: DisconnectReason::ClientQuit,
        session: 999,
    })
    .unwrap();
    assert!(!NetServer::session_gate(
        &conn,
        PacketType::Disconnect as u8,
        &disconnect
    ));
    let resync = rfs_core::packet::encode(&ResyncRequestPacket {
        layer: 0,
        session: 999,
    })
    .unwrap();
    assert!(!NetServer::session_gate(
        &conn,
        PacketType::ResyncRequest as u8,
        &resync
    ));
}

#[test]
fn a_request_for_a_layer_outside_the_range_is_refused() {
    let conn = conn();
    let payload = rfs_core::packet::encode(&ResyncRequestPacket {
        layer: LAYER_COUNT as u8,
        session: conn.session(),
    })
    .unwrap();
    assert!(
        !apply_resync_request(&conn, &payload),
        "a layer index from the wire must be bounds-checked"
    );
    for layer in 0..LAYER_COUNT {
        assert!(!conn.take_resync_request(layer));
    }
}

#[test]
fn a_malformed_request_arms_nothing() {
    let conn = conn();
    assert!(!apply_resync_request(&conn, &[0xff, 0xff, 0xff, 0xff]));
    for layer in 0..LAYER_COUNT {
        assert!(!conn.take_resync_request(layer));
    }
}
