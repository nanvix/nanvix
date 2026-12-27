// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

//==================================================================================================
// Helpers
//==================================================================================================

/// Thread that sends the calls of the tests.
const TID: i32 = 7;

/// Names the call `request_id` of the thread of the tests.
fn key(request_id: u32) -> CallKey {
    let source: MessageSender =
        MessageSender::new(ProcessIdentifier::from(TID), ThreadIdentifier::from(TID));
    CallKey::new(source, RequestIdentifier::from_raw(request_id))
}

//==================================================================================================
// Unit Tests
//==================================================================================================

/// Tests that a cancellation that comes after a call was admitted, but before the call runs,
/// cancels it, so that it is not answered.
#[test]
fn admitted_call_is_cancelled_before_it_runs() {
    let table: Arc<CallTable> = Arc::new(CallTable::default());
    table.admit(key(1), None);
    assert!(table.cancel(key(1)), "the admitted call should be cancelled");
    let call: Call = table.claim(key(1), || None);
    assert!(!call.finish(), "a cancelled call should not be answered");
}

/// Tests that a cancellation does not cancel a call that finished, left the table, or never was in
/// it, so that the caller drains the answer of the call.
#[test]
fn finished_or_unknown_call_is_not_cancelled() {
    let table: Arc<CallTable> = Arc::new(CallTable::default());
    let call: Call = table.claim(key(1), || None);
    assert!(call.finish(), "the call should be answered");
    assert!(!table.cancel(key(1)), "a finished call should not be cancelled");
    drop(call);
    assert!(!table.cancel(key(1)), "a call that left the table should not be cancelled");
    assert!(!table.cancel(key(2)), "an unknown call should not be cancelled");
}
