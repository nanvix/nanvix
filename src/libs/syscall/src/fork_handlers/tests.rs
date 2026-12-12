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

/// Defines `pthread_atfork()` handlers that record letters.
macro_rules! recorders {
    ($($name:ident => $letter:literal),* $(,)?) => {
        $(extern "C" fn $name() {
            record($letter);
        })*
    };
}

recorders! {
    prepare_a => b'a', parent_a => b'A', child_a => b'1',
    prepare_b => b'b', parent_b => b'B', child_b => b'2',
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

/// Tests that the handlers that `pthread_atfork()` registers run in the order that POSIX specifies,
/// and that missing handlers are skipped.
#[test]
fn atfork_handlers_run_in_posix_order() {
    let _guard: MutexGuard<'_, ()> = TEST_GUARD.lock();
    take_log();
    let table: AtforkTable<4> = AtforkTable::new();

    table
        .register(Some(prepare_a), Some(parent_a), Some(child_a))
        .expect("registering the first handlers should succeed");
    table
        .register(None, None, None)
        .expect("registering no handlers should succeed");
    table
        .register(Some(prepare_b), Some(parent_b), Some(child_b))
        .expect("registering the last handlers should succeed");

    let length: usize = table.prepare();
    table.parent(length);
    assert_eq!(length, 3, "every registration takes an entry");
    assert_eq!(take_log(), b"baAB", "parent: prepare in reverse, then parent in order");

    let length: usize = table.prepare();
    table.child(length);
    assert_eq!(take_log(), b"ba12", "child: prepare in reverse, then child in order");
}

/// Tests that a fork runs the `parent` and `child` handlers of the entries whose `prepare` handlers
/// ran, even if handlers are registered meanwhile.
#[test]
fn atfork_handlers_registered_during_fork_do_not_run() {
    let _guard: MutexGuard<'_, ()> = TEST_GUARD.lock();
    take_log();
    let table: AtforkTable<4> = AtforkTable::new();
    table
        .register(Some(prepare_a), Some(parent_a), Some(child_a))
        .expect("registering the first handlers should succeed");

    let length: usize = table.prepare();
    table
        .register(Some(prepare_b), Some(parent_b), Some(child_b))
        .expect("registering handlers during a fork should succeed");
    table.child(length);
    assert_eq!(take_log(), b"a1", "handlers registered during a fork must not run in it");
}

/// Tests that registering more handlers than the table holds fails with `ENOMEM`, as POSIX
/// specifies, and leaves the registered handlers in place.
#[test]
fn atfork_registration_fails_when_table_is_full() {
    let _guard: MutexGuard<'_, ()> = TEST_GUARD.lock();
    take_log();
    let table: AtforkTable<1> = AtforkTable::new();
    table
        .register(Some(prepare_a), Some(parent_a), Some(child_a))
        .expect("registering handlers in a free entry should succeed");

    let error: Error = table
        .register(Some(prepare_b), Some(parent_b), Some(child_b))
        .expect_err("registering handlers in a full table should fail");
    assert_eq!(error.code, ErrorCode::OutOfMemory, "a full table must fail with ENOMEM");

    let length: usize = table.prepare();
    table.parent(length);
    assert_eq!(take_log(), b"aA", "a failed registration must leave the table unchanged");
}

/// Tests that a child can register handlers even if another thread of the parent was registering
/// handlers when the process was duplicated.
#[test]
fn atfork_child_releases_registration_lock() {
    let _guard: MutexGuard<'_, ()> = TEST_GUARD.lock();
    take_log();
    let table: AtforkTable<2> = AtforkTable::new();

    // Model a thread of the parent that holds the lock of registrations when the process is
    // duplicated, and does not exist in the child.
    ::core::mem::forget(table.lock.lock());
    let length: usize = table.prepare();
    table.child(length);

    table
        .register(Some(prepare_a), Some(parent_a), Some(child_a))
        .expect("the child should register handlers");
    let length: usize = table.prepare();
    table.child(length);
    assert_eq!(take_log(), b"a1", "the handlers that the child registered must run");
}
