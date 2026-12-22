//! Bug №740: `wait_idle` returned after a bare `Flush`, i.e. after the
//! driver *accepted* the batch — the GPU could still run it. The wait
//! now polls an event query through the raw `HRESULT`: `S_OK` is idle,
//! `S_FALSE` is pending, a device failure surfaces as an error. The
//! shim's `GetData` reports both `S_OK` and `S_FALSE` as `Ok(())`, which
//! is exactly why the raw vtable call exists; the classifier is what
//! makes "pending" impossible to read as "idle".

use windows::core::HRESULT;

use super::commands::{event_query_state, EventQueryState};

#[test]
fn pending_is_never_read_as_idle() {
    assert!(
        matches!(
            event_query_state(windows::Win32::Foundation::S_FALSE),
            EventQueryState::Pending
        ),
        "S_FALSE means the queue is still working; reading it as idle is \
         the bare-Flush bug again"
    );
}

#[test]
fn completion_reads_as_idle() {
    // S_OK (0): the event query fired, so everything queued before it
    // has finished — the one state allowed to read as "idle".
    assert!(matches!(
        event_query_state(HRESULT(0)),
        EventQueryState::Ready
    ));
}

#[test]
fn device_failure_is_an_error_not_idle() {
    assert!(
        matches!(
            event_query_state(windows::Win32::Foundation::E_FAIL),
            EventQueryState::Failed
        ),
        "a broken device must surface as an error, not as a claim that \
         the GPU went idle"
    );
}
