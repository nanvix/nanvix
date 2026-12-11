// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::vec::Vec;
use ::spin::{
    Mutex,
    MutexGuard,
};

/// Calls of the handlers of the tests, in order, each recorded as one letter.
static LOG: Mutex<Vec<u8>> = Mutex::new(Vec::new());

/// Serializes the tests, which share [`LOG`].
static TEST_GUARD: Mutex<()> = Mutex::new(());

/// Records a call of a handler.
fn record(letter: u8) {
    LOG.lock().push(letter);
}

/// Returns the recorded calls, and clears them.
fn take_log() -> Vec<u8> {
    ::core::mem::take(&mut *LOG.lock())
}

/// Fork handlers of three locks, registered in alphabetical order. The parent and the child release
/// the last one alike.
static HANDLERS: [ForkHandlers; 3] = [
    ForkHandlers {
        prepare: || record(b'a'),
        parent: || record(b'A'),
        child: || record(b'1'),
    },
    ForkHandlers {
        prepare: || record(b'b'),
        parent: || record(b'B'),
        child: || record(b'2'),
    },
    ForkHandlers::releasing_alike(|| record(b'c'), || record(b'C')),
];

/// Tests that the `prepare` handlers of the library run in the reverse order of registration, so in
/// the lock order, and that the `parent` and `child` handlers run in the order of registration.
#[test]
fn library_handlers_run_in_posix_order() {
    let _guard: MutexGuard<'_, ()> = TEST_GUARD.lock();
    take_log();

    // SAFETY: the handlers of the test only record their calls.
    unsafe {
        run_prepare(&HANDLERS);
        run_parent(&HANDLERS);
    }
    assert_eq!(take_log(), b"cbaABC", "parent: prepare in reverse, then parent in order");

    // SAFETY: the handlers of the test only record their calls.
    unsafe {
        run_prepare(&HANDLERS);
        run_child(&HANDLERS);
    }
    assert_eq!(take_log(), b"cba12C", "child: prepare in reverse, then child in order");
}
