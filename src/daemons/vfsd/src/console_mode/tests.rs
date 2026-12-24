// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::{
    vec,
    vec::Vec,
};
use ::syscall::poll::input_message::{
    PollInputRequest,
    PollInputResponse,
};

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

/// The wait for the mode ends on the reply of the host to the poll of vfsd, with the mode that came
/// before it, or none from an older host, which keeps a terminal, and with the input that the host
/// notified meanwhile; a shutdown request of procd ends it too. Forged messages change nothing.
#[test]
fn wait_ends_on_poll_reply_or_shutdown() {
    let forge = |mut message: Message| {
        message.source = MessageSender::VFSD;
        message
    };
    let status: u8 = PollInputRequest::STATUS_EMPTY;
    let reply: Message = PollInputResponse::build(::sys::pm::ThreadIdentifier::NONE, status);
    let available: Message = PollInputRequest::build_available_notification();
    let shutdown: Message =
        ::proc::shutdown_request(ProcessIdentifier::VFSD, 0).expect("failed to build a shutdown");
    let older: Vec<Message> = vec![forge(available.clone()), reply.clone()];
    assert_eq!(run_wait(older), ((None, false), 0), "an older host leaves a terminal");
    let newer: Vec<Message> = vec![
        ConsoleMode::build(false),
        forge(reply.clone()),
        available,
        reply,
    ];
    assert_eq!(run_wait(newer), ((Some(false), true), 0), "the mode and the input count");
    let stopped: Vec<Message> = vec![forge(shutdown.clone()), shutdown];
    assert_eq!(run_wait(stopped), ((None, false), 2), "the requests of the guest are buffered");
}

/// Waits for the mode on `messages`, and returns the outcome of the wait and the number of messages
/// that it buffered.
fn run_wait(messages: Vec<Message>) -> ((Option<bool>, bool), usize) {
    let mut messages: VecDeque<Message> = messages.into();
    let mut buffered: VecDeque<Message> = VecDeque::new();
    let next = || messages.pop_front().expect("the wait should have ended");
    (wait(next, &mut buffered), buffered.len())
}
