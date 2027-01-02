// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Tests that a response ends the write only if it is built as the last one, whatever its count.
#[test]
fn only_last_responses_end_the_write() {
    let tid: ThreadIdentifier = ThreadIdentifier::from(7);
    for (last, count) in [(false, 5), (true, 3)] {
        let build: fn(ThreadIdentifier, c_ssize_t, ProcessIdentifier, MessageType) -> Message =
            if last {
                WriteResponse::build_last
            } else {
                WriteResponse::build
            };
        let message: Message = build(tid, count, ProcessIdentifier::VFSD, MessageType::Ipc);
        let message: SystemCallMessage =
            SystemCallMessage::try_from_bytes(message.payload).expect("a system call message");
        assert!(matches!(message.kind(), SystemCallMessageKind::WriteResponse));
        let response: WriteResponse = WriteResponse::from_bytes(message.payload);
        assert_eq!(({ response.count }, response.ends_write()), (count, last));
    }
}
