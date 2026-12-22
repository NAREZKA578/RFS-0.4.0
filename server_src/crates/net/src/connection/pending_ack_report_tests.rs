//! Bug №786: the once-a-second sweep must report NEW pending-ack drops,
//! not re-announce the cumulative total. The old read
//! (`pending_ack_drops_since(0)`) repeated the same total every second for
//! the rest of the session once any entry had aged out — 228 lines for one
//! acceptance client.

use super::*;

fn test_connection() -> Connection {
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    Connection::new(1, addr, ConnectionConfig::default())
}

/// `track_reliable` is the only writer of the drop counter; overflowing
/// the window cap (32) is how a drop happens in production.
fn age_out(conn: &Connection, count: u32) {
    for i in 0..count {
        conn.track_reliable(1000 + i);
    }
}

#[test]
fn each_report_carries_only_the_drops_since_the_last_one() {
    let conn = test_connection();
    assert_eq!(
        conn.pending_ack_drops_unreported(),
        0,
        "a fresh connection has nothing to report"
    );

    age_out(&conn, MAX_RELIABLE_WINDOW + 8);
    assert_eq!(
        conn.pending_ack_drops_unreported(),
        8,
        "the first report must carry exactly the aged-out entries"
    );
    assert_eq!(
        conn.pending_ack_drops_unreported(),
        0,
        "the second report must not re-announce what the first carried"
    );

    age_out(&conn, 2);
    assert_eq!(
        conn.pending_ack_drops_unreported(),
        2,
        "only the fresh drops ride the next report"
    );
    assert_eq!(
        conn.pending_ack_drops_since(0),
        10,
        "the cumulative counter keeps its own meaning for other readers"
    );
}

/// Bug №967: the summary names the sequence that overflowed the window.
/// The accessor is now read by the once-a-second warning in `server.rs`;
/// this pins the value it hands over: the FIRST aged-out sequence, stable
/// across later drops.
#[test]
fn the_first_aged_out_sequence_is_named_and_stays_first() {
    let conn = test_connection();
    assert_eq!(conn.first_pending_ack_drop(), None);

    age_out(&conn, MAX_RELIABLE_WINDOW + 2);
    assert_eq!(
        conn.first_pending_ack_drop(),
        Some(1000),
        "the first overflow names the oldest dropped sequence"
    );

    age_out(&conn, 3);
    assert_eq!(
        conn.first_pending_ack_drop(),
        Some(1000),
        "later drops must not relabel the first one"
    );
}
