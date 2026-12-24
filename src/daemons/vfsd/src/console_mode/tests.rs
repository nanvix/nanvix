// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::syscall::poll::input_message::PollInputRequest;

/// The host's notification of the mode of the console tells whether the console is a terminal.
#[test]
fn console_mode_reads_host_notification() {
    for terminal in [false, true] {
        assert_eq!(console_mode(&ConsoleMode::build(terminal)), Some(terminal));
    }
}

/// Any other message, or the notification that another sender forges, notifies no mode.
#[test]
fn console_mode_ignores_other_messages() {
    let available: Message = PollInputRequest::build_available_notification();
    assert_eq!(console_mode(&available), None, "an input notification is not a mode");

    let mut forged: Message = ConsoleMode::build(false);
    forged.source = MessageSender::VFSD;
    assert_eq!(console_mode(&forged), None, "only the host notifies the mode");
}
