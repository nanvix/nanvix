// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Returns the process that the tests use by default.
fn pid() -> ProcessIdentifier {
    ProcessIdentifier::from(10)
}

/// Returns another process.
fn other_pid() -> ProcessIdentifier {
    ProcessIdentifier::from(11)
}

/// Returns a waiter of `pid`.
fn waiter(pid: ProcessIdentifier, tid: i32, request_id: u32) -> SemaphoreWaiter {
    SemaphoreWaiter {
        pid,
        tid: ThreadIdentifier::from(tid),
        request_id: RequestIdentifier::from_raw(request_id),
    }
}

/// Returns a namespace in which the default process created `sem` at `0x1000` with `value`.
fn table_with(value: u32) -> SemaphoreTable {
    let mut table: SemaphoreTable = SemaphoreTable::new();
    let opened: Result<u64, ErrorCode> = table.open(pid(), "sem", O_CREAT | O_EXCL, value, 0x1000);
    assert_eq!(opened, Ok(0x1000), "create");
    table
}

#[test]
fn open_checks_existence_value_and_address() {
    let mut table: SemaphoreTable = SemaphoreTable::new();
    assert_eq!(table.open(pid(), "sem", 0, 0, 0x1000), Err(ErrorCode::NoSuchEntry));
    let too_large: u32 = SEM_VALUE_MAX as u32 + 1;
    let opened: Result<u64, ErrorCode> = table.open(pid(), "sem", O_CREAT, too_large, 0x1000);
    assert_eq!(opened, Err(ErrorCode::InvalidArgument));
    table = table_with(3);
    let opened: Result<u64, ErrorCode> = table.open(pid(), "sem", O_CREAT | O_EXCL, 0, 0x2000);
    assert_eq!(opened, Err(ErrorCode::EntryExists));
    let opened: Result<u64, ErrorCode> = table.open(pid(), "other", O_CREAT, 0, 0x1000);
    assert_eq!(opened, Err(ErrorCode::InvalidArgument), "address of another semaphore");
}

#[test]
fn reopening_returns_the_same_address_until_the_last_close() {
    let mut table: SemaphoreTable = table_with(3);
    assert_eq!(table.open(pid(), "sem", 0, 0, 0x2000), Ok(0x1000));
    assert_eq!(table.open(pid(), "sem", O_CREAT, 9, 0x3000), Ok(0x1000), "value is ignored");
    assert_eq!(table.open(other_pid(), "sem", 0, 0, 0x2000), Ok(0x2000), "other process");
    assert_eq!(table.close(pid(), 0x1000), Ok((false, Vec::new())));
    assert_eq!(table.close(pid(), 0x1000), Ok((false, Vec::new())));
    assert_eq!(table.close(pid(), 0x1000), Ok((true, Vec::new())), "last reference");
    assert_eq!(table.close(pid(), 0x1000), Err(ErrorCode::InvalidArgument), "already closed");
    assert_eq!(table.value(other_pid(), 0x2000), Ok(3), "the semaphore persists");
}

#[test]
fn unlinked_semaphore_lives_while_open() {
    let mut table: SemaphoreTable = table_with(0);
    assert_eq!(table.unlink("sem"), Ok(Vec::new()));
    assert_eq!(table.unlink("sem"), Err(ErrorCode::NoSuchEntry));
    assert_eq!(table.open(pid(), "sem", 0, 0, 0x2000), Err(ErrorCode::NoSuchEntry));
    assert_eq!(table.post(pid(), 0x1000), Ok(None), "still usable");

    // The name now denotes a new semaphore.
    assert_eq!(table.open(pid(), "sem", O_CREAT, 5, 0x2000), Ok(0x2000));
    assert_eq!(table.value(pid(), 0x2000), Ok(5));
    assert_eq!(table.value(pid(), 0x1000), Ok(1));
    assert_eq!(table.close(pid(), 0x1000), Ok((true, Vec::new())));
    assert_eq!(table.semaphores.len(), 1, "the unlinked semaphore is destroyed");
}

#[test]
fn post_hands_the_semaphore_to_waiters_in_order() {
    let mut table: SemaphoreTable = table_with(1);
    let first: SemaphoreWaiter = waiter(pid(), 20, 1);
    let second: SemaphoreWaiter = waiter(pid(), 21, 1);
    assert_eq!(table.wait(pid(), 0x1000, Some(first)), Ok(true));
    assert_eq!(table.wait(pid(), 0x1000, None), Err(ErrorCode::TryAgain));
    assert_eq!(table.wait(pid(), 0x1000, Some(first)), Ok(false));
    assert_eq!(table.wait(pid(), 0x1000, Some(second)), Ok(false));
    assert_eq!(table.post(pid(), 0x1000), Ok(Some(first)));
    assert_eq!(table.post(pid(), 0x1000), Ok(Some(second)));
    assert_eq!(table.post(pid(), 0x1000), Ok(None));
    assert_eq!(table.wait(pid(), 0x1000, None), Ok(true));
    assert_eq!(table.wait(other_pid(), 0x1000, None), Err(ErrorCode::InvalidArgument));
}

#[test]
fn post_refuses_to_overflow() {
    let mut table: SemaphoreTable = table_with(SEM_VALUE_MAX as u32);
    assert_eq!(table.post(pid(), 0x1000), Err(ErrorCode::ValueOverflow));
    assert_eq!(table.value(pid(), 0x1000), Ok(SEM_VALUE_MAX as u32));
}

#[test]
fn cancel_removes_the_exact_waiter() {
    let mut table: SemaphoreTable = table_with(0);
    let parked: SemaphoreWaiter = waiter(pid(), 20, 7);
    assert_eq!(table.wait(pid(), 0x1000, Some(parked)), Ok(false));
    assert!(!table.cancel(waiter(pid(), 20, 8)), "another request");
    assert!(table.cancel(parked), "parked request");
    assert!(!table.cancel(parked), "already cancelled");
    assert_eq!(table.post(pid(), 0x1000), Ok(None), "no waiter left");
}

#[test]
fn fork_and_release_process_share_and_drop_semaphores() {
    let mut table: SemaphoreTable = table_with(0);
    table.fork(pid(), other_pid());
    assert_eq!(table.wait(pid(), 0x1000, Some(waiter(pid(), 20, 1))), Ok(false));
    let survivor: SemaphoreWaiter = waiter(other_pid(), 30, 1);
    assert_eq!(table.wait(other_pid(), 0x1000, Some(survivor)), Ok(false));
    assert_eq!(table.unlink("sem"), Ok(Vec::new()));
    assert_eq!(table.release_process(pid()), Vec::new());
    assert_eq!(table.post(other_pid(), 0x1000), Ok(Some(survivor)), "dead waiter dropped");
    assert_eq!(table.release_process(other_pid()), Vec::new());
    assert!(table.semaphores.is_empty(), "unlinked and unreferenced");
    assert!(table.processes.is_empty(), "no process has a semaphore open");
}

#[test]
fn purge_tid_drops_only_the_waits_of_the_thread() {
    let mut table: SemaphoreTable = table_with(0);
    table.fork(pid(), other_pid());
    let dead: SemaphoreWaiter = waiter(pid(), 20, 1);
    let sibling: SemaphoreWaiter = waiter(pid(), 21, 1);
    let other: SemaphoreWaiter = waiter(other_pid(), 30, 1);
    assert_eq!(table.wait(pid(), 0x1000, Some(dead)), Ok(false));
    assert_eq!(table.wait(pid(), 0x1000, Some(sibling)), Ok(false));
    assert_eq!(table.wait(other_pid(), 0x1000, Some(other)), Ok(false));
    table.purge_tid(pid(), dead.tid);
    assert_eq!(table.post(pid(), 0x1000), Ok(Some(sibling)), "dead waiter dropped");
    assert_eq!(table.post(pid(), 0x1000), Ok(Some(other)));
    assert_eq!(table.post(pid(), 0x1000), Ok(None), "no waiter left, and the semaphore is open");
}

#[test]
fn destroying_a_semaphore_returns_its_waiters() {
    let mut table: SemaphoreTable = table_with(0);
    let orphan: SemaphoreWaiter = waiter(pid(), 20, 1);
    assert_eq!(table.wait(pid(), 0x1000, Some(orphan)), Ok(false));
    assert_eq!(table.close(pid(), 0x1000), Ok((true, Vec::new())), "still linked");
    assert_eq!(table.unlink("sem"), Ok(::alloc::vec![orphan]));
}

#[test]
fn waits_of_a_thread_are_bounded_and_distinct() {
    let mut table: SemaphoreTable = table_with(0);
    assert_eq!(table.open(pid(), "other", O_CREAT, 0, 0x2000), Ok(0x2000));
    let refused: Result<bool, ErrorCode> = Err(ErrorCode::ResourceBusy);

    // The waits of a thread for every semaphore count alike.
    let bound: u32 = parking::PARKED_PER_THREAD_MAX as u32;
    for request_id in 1..bound {
        let parked: SemaphoreWaiter = waiter(pid(), 20, request_id);
        assert_eq!(table.wait(pid(), 0x1000, Some(parked)), Ok(false), "wait {request_id}");
    }
    assert_eq!(table.wait(pid(), 0x2000, Some(waiter(pid(), 20, bound))), Ok(false));
    let extra: SemaphoreWaiter = waiter(pid(), 20, bound + 1);
    assert_eq!(table.wait(pid(), 0x1000, Some(extra)), refused, "wait past bound");
    let other: SemaphoreWaiter = waiter(pid(), 21, 1);
    assert_eq!(table.wait(pid(), 0x1000, Some(other)), Ok(false), "another thread");

    // A wait that ends makes room for another.
    assert_eq!(table.post(pid(), 0x2000), Ok(Some(waiter(pid(), 20, bound))));
    assert_eq!(table.wait(pid(), 0x1000, Some(extra)), Ok(false), "room was made");

    // A wait with the identity of a queued one is refused.
    assert_eq!(table.wait(pid(), 0x1000, Some(other)), refused, "duplicate wait");
    let mut queued: Vec<SemaphoreWaiter> = (1..bound).map(|id| waiter(pid(), 20, id)).collect();
    queued.extend([other, extra]);
    for expected in queued {
        assert_eq!(table.post(pid(), 0x1000), Ok(Some(expected)));
    }
    assert_eq!(table.post(pid(), 0x1000), Ok(None), "refused waits are not queued");
}

#[test]
fn open_fails_once_the_namespace_is_full() {
    let mut table: SemaphoreTable = SemaphoreTable::new();
    for address in 0..SEMAPHORES_MAX as u64 {
        let name: String = ::alloc::format!("sem{address}");
        assert_eq!(table.open(pid(), &name, O_CREAT, 0, address), Ok(address));
    }
    let max: u64 = SEMAPHORES_MAX as u64;
    assert_eq!(table.open(pid(), "last", O_CREAT, 0, max), Err(ErrorCode::NoSpaceOnDevice));
    assert_eq!(table.unlink("sem0"), Ok(Vec::new()));
    assert_eq!(table.open(pid(), "last", O_CREAT, 0, max), Err(ErrorCode::NoSpaceOnDevice));
    assert_eq!(table.close(pid(), 0), Ok((true, Vec::new())));
    assert_eq!(table.open(pid(), "last", O_CREAT, 0, max), Ok(max), "space was reclaimed");
}
