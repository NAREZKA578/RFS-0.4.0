//! BUGS №1067: the tracker snapshot and its commit are one submit-locked
//! session. Two sessions that snapshot outside the lock both start from
//! the same map and the second commit erases the first one's update.

use super::tracker_session;
use super::D3D12_RESOURCE_STATE_COPY_DEST;
use crate::backend::d3d12::record::StateTracker;
use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

#[test]
fn a_second_session_starts_from_the_first_ones_committed_belief() {
    let submit = Mutex::new(());
    let states = Mutex::new(StateTracker::default());
    let (inside_tx, inside_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        let submit_ref = &submit;
        let states_ref = &states;
        scope.spawn(move || {
            tracker_session(submit_ref, states_ref, |tracker| {
                tracker.set_uniform(1, D3D12_RESOURCE_STATE_COPY_DEST);
                inside_tx.send(()).unwrap();
                release_rx.recv().unwrap();
                Ok::<(), crate::RhiError>(())
            })
            .unwrap();
        });
        // The first session owns the lock and its tracker.
        inside_rx.recv().unwrap();
        let second = scope.spawn(|| {
            tracker_session(&submit, &states, |tracker| {
                assert_eq!(
                    tracker.uniform(1),
                    Some(D3D12_RESOURCE_STATE_COPY_DEST),
                    "the second session must start from the first one's committed \
                     belief; a snapshot taken outside the submit lock is stale"
                );
                Ok::<(), crate::RhiError>(())
            })
            .unwrap();
        });
        // Let the second session reach the lock (with the defect it
        // snapshots the map before blocking), then let the first finish.
        std::thread::sleep(Duration::from_millis(100));
        release_tx.send(()).unwrap();
        second.join().unwrap();
    });
}
