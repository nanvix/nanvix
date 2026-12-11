// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Capacity of the tables under test.
const CAPACITY: usize = 4;

/// Lifetime of the tombstones under test.
const WINDOW: Duration = Duration::from_secs(30);

/// Operation whose late reply needs the given cleanup.
#[derive(Debug, PartialEq, Eq)]
struct Op(Option<LateReply>);

impl TrackedOperation for Op {
    fn late_reply(&self) -> Option<LateReply> {
        self.0
    }
}

/// Returns the instant `seconds` after the epoch.
fn at(seconds: u64) -> SystemTime {
    SystemTime::new(seconds, 0).expect("valid instant")
}

/// Admits, identifies, and tracks an operation as vfsd does when it forwards one.
fn forward(table: &mut OperationTable<Op>, late_reply: Option<LateReply>) -> OperationId {
    table.admit(|| at(0)).expect("admission");
    let id: OperationId = table.allocate();
    table.insert(id, Op(late_reply)).expect("insertion");
    id
}

#[test]
fn stalled_backend_fails_waiting_operations() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let open: OperationId = forward(&mut table, Some(LateReply::CloseOpened));
    let write: OperationId = forward(&mut table, Some(LateReply::Io(7)));
    let delivered: OperationId = forward(&mut table, None);
    assert!(table.arm_watchdog(), "a waiting caller arms the watchdog");
    assert_eq!(table.check_watchdog(), Watchdog::Stalled);

    let failed: Vec<OperationId> = table
        .fail_all(at(100))
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(failed, [open, write], "only waiting callers are failed");
    assert!(table.is_lost());
    assert_eq!(table.admit(|| at(100)), Err(Refusal::Lost));
    assert!(table.get_mut(delivered).is_some(), "a completed read still waits for its caller");
    assert!(table.has_io_tombstone(7, || at(129)), "the quarantined write keeps its descriptor");
    assert!(![open, write, delivered].contains(&table.allocate()));
}

#[test]
fn watchdog_rearms_while_the_backend_replies() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    forward(&mut table, Some(LateReply::Discard));
    assert!(table.arm_watchdog());
    assert!(!table.arm_watchdog(), "one period runs at a time");
    table.note_reply();
    assert_eq!(table.check_watchdog(), Watchdog::Rearm);
    assert_eq!(table.check_watchdog(), Watchdog::Stalled);
}

#[test]
fn watchdog_idles_without_waiting_callers() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let id: OperationId = forward(&mut table, Some(LateReply::Discard));
    assert!(table.arm_watchdog());
    table.remove(id);
    assert_eq!(table.check_watchdog(), Watchdog::Idle);
    assert!(!table.is_lost());
    forward(&mut table, None);
    assert!(!table.arm_watchdog(), "a completed read does not wait for the backend");
}

#[test]
fn new_wait_gets_a_whole_watchdog_period() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let first: OperationId = forward(&mut table, Some(LateReply::Discard));
    assert!(table.arm_watchdog());
    // An abandoned operation is not a reply, but the caller that starts to wait afterwards must
    // still wait for a whole period before the backend is declared lost.
    table.abandon(first, at(0));
    forward(&mut table, Some(LateReply::Discard));
    assert_eq!(table.check_watchdog(), Watchdog::Rearm);
    assert_eq!(table.check_watchdog(), Watchdog::Stalled);
}

#[test]
fn unguarded_waits_are_abandoned_without_losing_the_backend() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let open: OperationId = forward(&mut table, Some(LateReply::CloseOpened));
    let delivered: OperationId = forward(&mut table, None);
    assert!(table.arm_watchdog());

    let abandoned: Vec<OperationId> = table
        .abandon_waiting(at(0))
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    assert_eq!(abandoned, [open], "only waiting callers are abandoned");
    assert!(!table.is_lost(), "the backend is not declared lost");
    assert!(table.get_mut(delivered).is_some(), "a completed read still waits for its caller");
    forward(&mut table, Some(LateReply::Discard));
    assert!(table.arm_watchdog(), "the watchdog was disarmed, so the next wait arms it again");
    assert_eq!(table.take_tombstone(open), Some(LateReply::CloseOpened), "a late open is closed");
}

#[test]
fn tombstones_saturate_the_table_until_they_expire() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let ids: Vec<OperationId> = (0..CAPACITY)
        .map(|_| forward(&mut table, Some(LateReply::Discard)))
        .collect();
    for (seconds, id) in (0u64..).zip(&ids) {
        assert!(table.abandon(*id, at(seconds)).is_some());
    }

    assert_eq!(table.admit(|| at(29)), Err(Refusal::Full));
    assert_eq!(table.admit(|| at(30)), Ok(()), "the oldest tombstone expired");
    assert!(!ids.contains(&table.allocate()), "tombstones keep their identifiers reserved");
    assert_eq!(table.take_tombstone(ids[0]), None, "a reply after the window is dropped");
    assert_eq!(table.take_tombstone(ids[1]), Some(LateReply::Discard));
}

#[test]
fn revived_table_admits_operations_beside_quarantined_identifiers() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let open: OperationId = forward(&mut table, Some(LateReply::CloseOpened));
    assert!(table.arm_watchdog());
    assert_eq!(table.check_watchdog(), Watchdog::Stalled);
    assert_eq!(table.fail_all(at(0)).len(), 1);
    assert_eq!(table.admit(|| at(0)), Err(Refusal::Lost));

    assert!(table.revive());
    assert!(!table.revive(), "only the first revival reports a lost backend");
    let id: OperationId = forward(&mut table, Some(LateReply::Discard));
    assert_ne!(id, open);
    assert!(table.arm_watchdog(), "the watchdog guards the revived backend");
    assert_eq!(table.take_tombstone(open), Some(LateReply::CloseOpened), "a late open is closed");
}

#[test]
fn late_reply_consumes_its_tombstone() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let id: OperationId = forward(&mut table, Some(LateReply::CloseOpened));
    assert_eq!(table.abandon(id, at(0)), Some(Op(Some(LateReply::CloseOpened))));
    assert_eq!(table.take_tombstone(id), Some(LateReply::CloseOpened));
    assert_eq!(table.take_tombstone(id), None, "a duplicate reply is dropped");
    for _ in 0..CAPACITY {
        forward(&mut table, None);
    }
    assert_eq!(table.admit(|| at(0)), Err(Refusal::Full), "the tombstone released its slot");
}

#[test]
fn completed_operation_leaves_no_tombstone() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let id: OperationId = forward(&mut table, None);
    assert!(table.abandon(id, at(0)).is_some());
    assert_eq!(table.take_tombstone(id), None);
}

#[test]
fn io_tombstone_serializes_its_descriptor_until_it_expires() {
    let mut table: OperationTable<Op> = OperationTable::new(CAPACITY, WINDOW);
    let id: OperationId = forward(&mut table, Some(LateReply::Io(5)));
    table.abandon(id, at(0));
    assert!(table.has_io_tombstone(5, || at(29)));
    assert!(!table.has_io_tombstone(6, || panic!("no tombstone of descriptor 6 to check")));
    assert!(!table.has_io_tombstone(5, || at(30)));
}
