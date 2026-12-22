//! The two Highs from the independent scan: the COM references carried
//! by texture-copy locations must be released, and a release batch must
//! be exclusive with recording/submitting.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

/// A stand-in for a COM object: being dropped is the observable.
struct DropProbe(Arc<AtomicUsize>);

impl Drop for DropProbe {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn a_copy_location_releases_its_reference() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut location = std::mem::ManuallyDrop::new(Some(DropProbe(drops.clone())));
    release_copy_location(&mut location);
    assert_eq!(
        drops.load(Ordering::SeqCst),
        1,
        "the reference must be dropped: ManuallyDrop never runs its destructor"
    );
    assert!(location.is_none(), "the taken slot must be left empty");
    // A second release is a no-op, not a double free.
    release_copy_location(&mut location);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn a_release_batch_holds_the_submit_lock_for_its_whole_body() {
    let submit = Mutex::new(());
    {
        let _guard = release_batch_guard(&submit);
        assert!(
            submit.try_lock().is_err(),
            "the batch must hold the submit lock, or a concurrent submit \
             can destroy what it records against"
        );
    }
    assert!(
        submit.try_lock().is_ok(),
        "the batch must give the lock back when it is done"
    );
}
