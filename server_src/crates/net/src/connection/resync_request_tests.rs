//! Bug №267 (A): the per-connection resync request bits.
//!
//! A request must survive until the snapshot pass consumes it, must be
//! consumed exactly once (a request that re-arms itself would resync the
//! layer forever), and must not be settable for a layer that does not
//! exist — the index arrives from the wire.

use super::*;

fn test_connection() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

#[test]
fn a_request_is_taken_once_and_only_for_its_layer() {
    let conn = test_connection();
    conn.request_resync(1);
    assert!(conn.take_resync_request(1), "the request must be visible");
    assert!(
        !conn.take_resync_request(1),
        "one request must drive exactly one resync pass"
    );
    assert!(
        !conn.take_resync_request(0),
        "another layer must not inherit the request"
    );
}

#[test]
fn a_request_for_a_layer_outside_the_range_is_ignored() {
    let conn = test_connection();
    conn.request_resync(LAYER_COUNT as u8);
    conn.request_resync(200);
    for layer in 0..LAYER_COUNT {
        assert!(
            !conn.take_resync_request(layer),
            "a request from the wire must not reach a real layer"
        );
    }
}

#[test]
fn a_request_out_of_range_in_the_take_path_is_refused() {
    let conn = test_connection();
    assert!(!conn.take_resync_request(LAYER_COUNT));
    assert!(!conn.take_resync_request(usize::MAX));
}
