// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Returns `count` bytes of text.
fn text(count: usize) -> String {
    "a".repeat(count)
}

/// Returns the system call message that `message` carries.
fn system_call_message(message: Message) -> SystemCallMessage {
    SystemCallMessage::try_from_bytes(message.payload).expect("session message should decode")
}

/// Returns the system call messages of the parts of `request`.
fn parts_of(request: &SessionExecRequest) -> Vec<SystemCallMessage> {
    let receiver: MessageReceiver = MessageReceiver::VFSD;
    let messages: Vec<Message> = request
        .into_messages(receiver)
        .expect("request should split");
    let parts = messages.into_iter().map(|message| {
        let (source, destination): (MessageSender, MessageReceiver) =
            (message.source, message.destination);
        assert_eq!((source, destination), (MessageSender::KERNEL, receiver), "host to receiver");
        system_call_message(message)
    });
    parts.collect()
}

/// Returns the parts of request 9 with the given fields, which may break the limits.
fn raw_parts_of(argv: &[&str], envp: &[&str]) -> Vec<SystemCallMessage> {
    let strings = |tokens: &[&str]| tokens.iter().map(|token| String::from(*token)).collect();
    parts_of(&SessionExecRequest {
        op: 9,
        path: String::from("/a"),
        argv: strings(argv),
        envp: strings(envp),
    })
}

/// Pushes `parts` into a new assembler, and returns what the last one yields.
fn assemble(parts: &[SystemCallMessage]) -> Result<Option<SessionExecRequest>, SessionExecError> {
    let mut assembler: SessionExecAssembler = SessionExecAssembler::default();
    let (last, firsts) = parts.split_last().expect("there should be parts");
    for part in firsts {
        assert_eq!(assembler.push(part), Ok(None), "only the last part completes a request");
    }
    assembler.push(last)
}

#[test]
fn session_messages_round_trip() {
    for event in [
        SessionEvent::Ready,
        SessionEvent::Started { op: 1, pid: 12 },
        SessionEvent::Exited { op: 2, status: 137 },
        SessionEvent::Failed {
            op: u32::MAX,
            errno: 2,
        },
        SessionEvent::Busy { op: 4 },
    ] {
        let message: Message = event.into_message();
        let destination: MessageReceiver = message.destination;
        assert_eq!(destination, MessageReceiver::KERNEL, "events go to the host");
        let message: SystemCallMessage = system_call_message(message);
        assert_eq!(SessionEvent::decode(&message).expect("event"), Some(event));
        assert!(SessionCommand::decode(&message).is_ok_and(|command| command.is_none()));
    }
    let receiver: MessageReceiver = MessageReceiver::VFSD;
    for command in [
        SessionCommand::Cancel { op: 3, signal: 15 },
        SessionCommand::Shutdown,
    ] {
        let message: Message = command.into_message(receiver);
        let destination: MessageReceiver = message.destination;
        assert_eq!(destination, receiver, "commands go to the thread that reported READY");
        let message: SystemCallMessage = system_call_message(message);
        assert_eq!(SessionCommand::decode(&message).expect("command"), Some(command));
        assert!(SessionEvent::decode(&message).is_ok_and(|event| event.is_none()));
    }

    let mut message: Message = SessionEvent::Ready.into_message();
    // The version follows the kind and the request identifier of the system call message.
    message.payload[::sys::ipc::REQUEST_IDENTIFIER_PREFIX_SIZE] = 2;
    let error: Error = SessionEvent::decode(&system_call_message(message)).expect_err("version");
    assert_eq!(error.code, ErrorCode::ProtocolNotSupported);
}

#[test]
fn exec_requests_round_trip_through_their_parts() {
    let (half, path): (usize, String) = (SESSION_MAX_ARGS_LEN / 2, String::from("/bin/hello"));
    let small: Result<SessionExecRequest, Error> =
        SessionExecRequest::new(1, path, vec![text(1), String::from("a b")], vec![text(2)]);
    let largest: Result<SessionExecRequest, Error> = SessionExecRequest::new(
        u32::MAX,
        text(SESSION_MAX_PATH_LEN),
        vec![text(half), text(SESSION_MAX_ARGS_LEN - half - 1)],
        vec![text(half), text(SESSION_MAX_ENV_LEN - half - 1)],
    );
    for request in [small, largest] {
        let request: SessionExecRequest = request.expect("request should be valid");
        let parts: Vec<SystemCallMessage> = parts_of(&request);
        assert!(parts.len() <= SESSION_MAX_EXEC_PARTS, "requests should fit the part limit");
        assert_eq!(assemble(&parts), Ok(Some(request)));
    }
}

#[test]
fn exec_requests_beyond_the_limits_are_rejected() {
    let (path, half): (String, usize) = (String::from("/a"), SESSION_MAX_ARGS_LEN / 2);
    let separated: Vec<String> = vec![text(half), text(SESSION_MAX_ARGS_LEN - half)];
    for (path, argv, envp, code) in [
        (text(SESSION_MAX_PATH_LEN + 1), vec![text(1)], vec![], ErrorCode::NameTooLong),
        (path.clone(), vec![text(SESSION_MAX_ARGS_LEN + 1)], vec![], ErrorCode::TooBig),
        (path.clone(), separated, vec![], ErrorCode::TooBig),
        (path.clone(), vec![text(1)], vec![text(SESSION_MAX_ENV_LEN + 1)], ErrorCode::TooBig),
        (String::new(), vec![text(1)], vec![], ErrorCode::InvalidArgument),
        (path.clone(), vec![], vec![], ErrorCode::InvalidArgument),
        (path.clone(), vec![String::new()], vec![], ErrorCode::InvalidArgument),
        (path.clone(), vec![String::from("a\0b")], vec![], ErrorCode::InvalidArgument),
        (path.clone(), vec![text(1)], vec![String::new()], ErrorCode::InvalidArgument),
    ] {
        let error: Error = SessionExecRequest::new(0, path, argv, envp).expect_err("rejected");
        assert_eq!(error.code, code);
    }

    // The supervisor checks the requests again.
    let reject =
        |op: Option<SessionOperationId>, code: ErrorCode| Err(SessionExecError { op, code });
    let (args, env): (String, String) = (text(SESSION_MAX_ARGS_LEN + 1), text(SESSION_MAX_ENV_LEN));
    for (argv, envp, expected) in [
        (vec![args.as_str()], vec![], reject(Some(9), ErrorCode::TooBig)),
        (vec!["a"], vec![env.as_str(), "b"], reject(Some(9), ErrorCode::TooBig)),
        (vec!["a", "", "b"], vec![], reject(Some(9), ErrorCode::InvalidArgument)),
    ] {
        assert_eq!(assemble(&raw_parts_of(&argv, &envp)), expected);
    }
    let mut parts: Vec<SystemCallMessage> = raw_parts_of(&["a"], &[]);
    // The version follows the header of the first part.
    parts[0].payload[5] = 2;
    assert_eq!(assemble(&parts), reject(None, ErrorCode::ProtocolNotSupported));
}

#[test]
fn exec_assembler_rejects_parts_out_of_order_and_recovers() {
    let parts: Vec<SystemCallMessage> = raw_parts_of(&[text(64).as_str()], &[]);
    let mut assembler: SessionExecAssembler = SessionExecAssembler::default();
    let error = |op: Option<SessionOperationId>| {
        Err(SessionExecError {
            op,
            code: ErrorCode::InvalidMessage,
        })
    };

    // A part that follows no first part names no request, and a missing part abandons its request.
    assert_eq!(assembler.push(&parts[1]), error(None));
    assert_eq!(assembler.push(&parts[0]), Ok(None));
    assert_eq!(assembler.push(&parts[2]), error(Some(9)));

    // A malformed first part names its request: here, the number of parts starts its header.
    let mut malformed: Vec<SystemCallMessage> = raw_parts_of(&[text(64).as_str()], &[]);
    malformed[0].payload[..2].copy_from_slice(&0u16.to_ne_bytes());
    assert_eq!(assembler.push(&malformed[0]), error(Some(9)));

    // The assembler then takes the next request.
    let (last, firsts) = parts.split_last().expect("there should be parts");
    assert!(firsts.iter().all(|part| assembler.push(part) == Ok(None)));
    let request: Option<SessionExecRequest> = assembler.push(last).expect("last part");
    assert_eq!(request.map(|request| request.op), Some(9));
}
