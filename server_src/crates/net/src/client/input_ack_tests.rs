//! Bug №71: the client frees a pending input only when the server answers.
//! A REJECTED input (unknown player, missing ship) must free it too —
//! otherwise the pending map grows for every input the server refused.

use super::*;
use crate::connection::SESSION_UNSET;

fn input_packet(tick: u32) -> InputPacket {
    InputPacket {
        tick,
        delta_time: 0.033,
        move_forward: 0.0,
        move_right: 0.0,
        move_up: 0.0,
        yaw: 0.0,
        pitch: 0.0,
        roll: 0.0,
        actions: InputActions::NONE,
        station_interaction: None,
        // The session attach happens at the send sites; the field itself
        // is the session the server minted (bug №216).
        session: SESSION_UNSET,
    }
}

fn sink() -> (EventSink, mpsc::Receiver<ClientEvent>) {
    let (tx, rx) = mpsc::channel(16);
    (EventSink::new(tx, Arc::new(AtomicU64::new(0))), rx)
}

#[test]
fn a_rejected_input_ack_clears_the_pending_entry() {
    let pending: Arc<Mutex<HashMap<u32, InputPacket>>> = Arc::new(Mutex::new(HashMap::new()));
    let last_ack: Arc<Mutex<u32>> = Arc::new(Mutex::new(0));
    let (sink, _rx) = sink();
    pending.lock().insert(5, input_packet(5));

    NetClient::apply_input_ack(
        &InputAckPacket {
            tick: 5,
            accepted: false,
        },
        &pending,
        &last_ack,
        &sink,
    );

    assert!(
        pending.lock().is_empty(),
        "a rejected input must not stay pending — the map grows without bound"
    );
}

#[test]
fn a_rejected_ack_does_not_move_the_high_water_mark() {
    let pending: Arc<Mutex<HashMap<u32, InputPacket>>> = Arc::new(Mutex::new(HashMap::new()));
    let last_ack: Arc<Mutex<u32>> = Arc::new(Mutex::new(100));
    let (sink, _rx) = sink();
    pending.lock().insert(7, input_packet(7));

    NetClient::apply_input_ack(
        &InputAckPacket {
            tick: 7,
            accepted: false,
        },
        &pending,
        &last_ack,
        &sink,
    );

    assert_eq!(
        *last_ack.lock(),
        100,
        "a rejection must not move the acknowledged high-water mark"
    );
}
