// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::ipc::MessageSender;

#[test]
fn assembler_key_separates_request_identifiers() {
    let pid: ProcessIdentifier = ProcessIdentifier::from(6);
    let source: ThreadIdentifier = ThreadIdentifier::from(7);
    let header: SystemCallMessageKind = SystemCallMessageKind::OpenAtRequestPart;

    let first: AssemblerKey = assembler_key(pid, source, header, RequestIdentifier::from_raw(11));
    let second: AssemblerKey = assembler_key(pid, source, header, RequestIdentifier::from_raw(12));

    assert_ne!(first, second, "request identifiers should select separate streams");
}

#[test]
fn assembler_key_separates_processes() {
    let source: ThreadIdentifier = ThreadIdentifier::from(7);
    let header: SystemCallMessageKind = SystemCallMessageKind::OpenAtRequestPart;
    let request_id: RequestIdentifier = RequestIdentifier::from_raw(11);

    let first: AssemblerKey = assembler_key(ProcessIdentifier::from(6), source, header, request_id);
    let second: AssemblerKey =
        assembler_key(ProcessIdentifier::from(8), source, header, request_id);

    assert_ne!(first, second, "process identifiers should select separate streams");
}

#[test]
fn purge_thread_keeps_streams_of_other_threads() {
    let pid: ProcessIdentifier = ProcessIdentifier::from(6);
    let other_pid: ProcessIdentifier = ProcessIdentifier::from(8);
    let terminated: ThreadIdentifier = ThreadIdentifier::from(7);
    let sibling: ThreadIdentifier = ThreadIdentifier::from(9);
    let header: SystemCallMessageKind = SystemCallMessageKind::OpenAtRequestPart;
    let mut assemblers: BTreeMap<AssemblerKey, AssemblerEntry> = BTreeMap::new();
    for (source_pid, source_tid, raw_request_id) in [
        (pid, terminated, 11),
        (pid, terminated, 12),
        (pid, sibling, 11),
        (other_pid, terminated, 11),
    ] {
        let request_id: RequestIdentifier = RequestIdentifier::from_raw(raw_request_id);
        assemblers.insert(
            assembler_key(source_pid, source_tid, header, request_id),
            AssemblerEntry {
                header,
                assembler: SystemCallLongMessage::new(2).expect("capacity should be valid"),
                response_context: ResponseContext::new(
                    MessageSender::new(source_pid, source_tid),
                    request_id,
                ),
            },
        );
    }

    purge_thread(&mut assemblers, pid, terminated);

    let remaining: Vec<AssemblerKey> = assemblers.keys().copied().collect();
    assert_eq!(
        remaining,
        vec![
            assembler_key(pid, sibling, header, RequestIdentifier::from_raw(11)),
            assembler_key(other_pid, terminated, header, RequestIdentifier::from_raw(11)),
        ],
        "only the streams of the terminated thread should be purged"
    );
}
