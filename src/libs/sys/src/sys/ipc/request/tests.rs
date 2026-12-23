// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::{
    identifier_allocator::RequestIdentifierAllocator,
    state::RequestState,
    *,
};
use crate::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageReceiver,
        MessageSender,
        MessageType,
    },
    pm::{
        ProcessIdentifier,
        ThreadIdentifier,
    },
};
use ::alloc::{
    collections::VecDeque,
    vec::Vec,
};
use ::core::mem::MaybeUninit;

//==================================================================================================
// Standalone Functions
//==================================================================================================

fn message(identifier: RequestIdentifier) -> Message {
    let mut message: Message = Message::new(
        MessageSender::KERNEL,
        MessageReceiver::KERNEL,
        MessageType::Ipc,
        None,
        [0; Message::PAYLOAD_SIZE],
    );
    identifier.write_to(&mut message);
    message
}

/// Reads the word of `guard`, as the kernel does before a guarded receive waits.
///
/// # Safety
///
/// The request state that holds the word must be alive, and must not change during the read.
unsafe fn guard_word(guard: RequestGuard) -> u32 {
    // SAFETY: the caller guarantees that the word is valid and unchanged during the read.
    unsafe { ::core::ptr::read(guard.address() as *const u32) }
}

//==================================================================================================
// Tests
//==================================================================================================

#[test]
fn request_identifier_generation_wraps_and_skips_zero() {
    let mut allocator: RequestIdentifierAllocator = RequestIdentifierAllocator::with_next(u32::MAX);
    assert_eq!(allocator.allocate(), RequestIdentifier::from_raw(u32::MAX));
    assert_eq!(allocator.allocate(), RequestIdentifier::from_raw(1));
}

#[test]
fn request_identifier_generation_skips_active_id_after_wraparound() {
    let mut state: RequestState = RequestState::new();
    let active: RequestIdentifier = RequestIdentifier::from_raw(u32::MAX);
    state
        .activate(active, ProcessIdentifier::KERNEL)
        .expect("identifier should become active");
    state.set_next_identifier(u32::MAX);

    assert_eq!(
        state
            .allocate(ProcessIdentifier::KERNEL)
            .expect("another identifier should be available"),
        RequestIdentifier::from_raw(1)
    );
}

#[test]
fn request_identifier_write_to_uninit_matches_write_to() {
    let identifier: RequestIdentifier = RequestIdentifier::from_raw(0x1234_5678);
    let mut uninit: MaybeUninit<Message> = MaybeUninit::new(message(RequestIdentifier::NONE));
    identifier.write_to_uninit(&mut uninit);
    // SAFETY: the message was initialized, and only initialized bytes were written to it.
    let written: Message = unsafe { uninit.assume_init() };

    assert_eq!(written.to_bytes(), message(identifier).to_bytes());
}

#[test]
fn request_state_stashes_active_responses_and_rejects_stale_responses() {
    let mut state: RequestState = RequestState::with_stash_capacity(1);
    let active: RequestIdentifier = RequestIdentifier::from_raw(7);
    state
        .activate(active, ProcessIdentifier::KERNEL)
        .expect("identifier should become active");
    assert!(state
        .stash(message(active))
        .expect("active response should be stashed"));
    assert!(!state
        .stash(message(RequestIdentifier::from_raw(8)))
        .expect("stale response should be rejected"));
    assert!(state
        .take(active)
        .expect("stash lookup should succeed")
        .is_some());
}

#[test]
fn request_state_stashes_multipart_response_beyond_active_request_count() {
    let mut state: RequestState = RequestState::with_stash_capacity(MAX_ACTIVE_REQUESTS + 1);
    let active: RequestIdentifier = RequestIdentifier::from_raw(7);
    state
        .activate(active, ProcessIdentifier::KERNEL)
        .expect("identifier should become active");

    for part_number in 0..=MAX_ACTIVE_REQUESTS {
        let mut response: Message = message(active);
        response.status = part_number as i32;
        state
            .stash(response)
            .expect("multipart response should fit in the stash");
    }

    for part_number in 0..=MAX_ACTIVE_REQUESTS {
        let response: Message = state
            .take(active)
            .expect("stash lookup should succeed")
            .expect("multipart response part should be retained");
        let status: i32 = response.status;
        assert_eq!(status, part_number as i32);
    }
}

#[test]
fn nested_request_token_stashes_multipart_response_beyond_active_request_count() {
    let owner: ThreadIdentifier = ThreadIdentifier::from(0x4000_0000);
    let outer: RequestToken = RequestToken::allocate(owner, ProcessIdentifier::KERNEL)
        .expect("outer request token should be allocated");
    let nested: RequestToken = RequestToken::allocate(owner, ProcessIdentifier::KERNEL)
        .expect("nested request token should reserve the response stash");

    for part_number in 0..=MAX_ACTIVE_REQUESTS {
        let mut response: Message = message(outer.identifier());
        response.status = part_number as i32;
        assert!(matches!(
            nested
                .classify_response(response)
                .expect("multipart response should fit in the stash"),
            ResponseDisposition::Stashed
        ));
    }

    for part_number in 0..=MAX_ACTIVE_REQUESTS {
        let response: Message = outer
            .take_stashed()
            .expect("stash lookup should succeed")
            .expect("multipart response part should be retained");
        let status: i32 = response.status;
        assert_eq!(status, part_number as i32);
    }
}

#[test]
fn stale_response_is_classified_for_logging_and_drop() {
    let mut state: RequestState = RequestState::new();
    let expected: RequestIdentifier = RequestIdentifier::from_raw(7);
    let stale: RequestIdentifier = RequestIdentifier::from_raw(8);
    state
        .activate(expected, ProcessIdentifier::KERNEL)
        .expect("identifier should become active");

    match state
        .classify(expected, message(stale))
        .expect("response classification should succeed")
    {
        ResponseDisposition::Stale(identifier) => assert_eq!(identifier, stale),
        _ => panic!("stale response should be classified for logging and drop"),
    }
}

#[test]
fn stale_response_is_logged_and_skipped() {
    let owner: ThreadIdentifier = ThreadIdentifier::from(0x4000_1000);
    let expected: RequestIdentifier = RequestIdentifier::from_raw(7);
    let stale: RequestIdentifier = RequestIdentifier::from_raw(8);
    let token: RequestToken = RequestToken::activate(owner, expected, ProcessIdentifier::KERNEL)
        .expect("request token should become active");
    let mut responses: VecDeque<Message> = VecDeque::from([message(stale), message(expected)]);
    let mut stale_logs: Vec<RequestIdentifier> = Vec::new();

    let matched: Message = token
        .receive_response_with(
            |_| {
                responses.pop_front().ok_or_else(|| {
                    Error::new(ErrorCode::InvalidArgument, "response queue is empty")
                })
            },
            |identifier| stale_logs.push(identifier),
            |_, _, _| panic!("response source should match"),
        )
        .expect("matching response should be returned");

    assert_eq!(RequestIdentifier::read_from(&matched), expected);
    assert_eq!(stale_logs, Vec::from([stale]));
    assert!(responses.is_empty());
}

#[test]
fn uncorrelated_response_is_never_stashed() {
    let mut state: RequestState = RequestState::new();
    let expected: RequestIdentifier = RequestIdentifier::from_raw(7);
    state
        .activate(expected, ProcessIdentifier::KERNEL)
        .expect("identifier should become active");

    assert!(!state
        .stash(message(RequestIdentifier::NONE))
        .expect("uncorrelated response should be rejected"));
    match state
        .classify(expected, message(RequestIdentifier::NONE))
        .expect("response classification should succeed")
    {
        ResponseDisposition::Stale(identifier) => {
            assert_eq!(identifier, RequestIdentifier::NONE)
        },
        _ => panic!("uncorrelated response should be classified for logging and drop"),
    }
}

#[test]
fn request_state_reports_stash_overflow() {
    const TEST_STASH_CAPACITY: usize = 4;

    let mut state: RequestState = RequestState::with_stash_capacity(TEST_STASH_CAPACITY);
    let identifier: RequestIdentifier = RequestIdentifier::from_raw(7);
    state
        .activate(identifier, ProcessIdentifier::KERNEL)
        .expect("identifier should become active");
    for _ in 0..TEST_STASH_CAPACITY {
        state
            .stash(message(identifier))
            .expect("response should fit in stash");
    }
    let error: Error = state
        .stash(message(identifier))
        .expect_err("one response beyond capacity should overflow");
    assert_eq!(error.code, ErrorCode::NoBufferSpace);
    let error: Error = state
        .take(identifier)
        .expect_err("overflow should poison active requests");
    assert_eq!(error.code, ErrorCode::NoBufferSpace);
}

#[test]
fn response_from_unexpected_source_is_rejected() {
    let mut state: RequestState = RequestState::new();
    let expected: RequestIdentifier = RequestIdentifier::from_raw(7);
    state
        .activate(expected, ProcessIdentifier::VFSD)
        .expect("identifier should become active");

    match state
        .classify(expected, message(expected))
        .expect("response classification should succeed")
    {
        ResponseDisposition::UnexpectedSource {
            identifier,
            expected: expected_source,
            actual,
        } => {
            assert_eq!(identifier, expected);
            assert_eq!(expected_source, ProcessIdentifier::VFSD);
            assert_eq!(actual, ProcessIdentifier::KERNEL);
        },
        _ => panic!("response from an unexpected source should be rejected"),
    }
}

#[test]
fn request_states_generate_identifiers_independently() {
    let mut first: RequestState = RequestState::new();
    let mut second: RequestState = RequestState::new();

    assert_eq!(
        first
            .allocate(ProcessIdentifier::KERNEL)
            .expect("first state should allocate an identifier"),
        RequestIdentifier::from_raw(1)
    );
    assert_eq!(
        second
            .allocate(ProcessIdentifier::KERNEL)
            .expect("second state should allocate an identifier"),
        RequestIdentifier::from_raw(1)
    );
    assert_eq!(
        first
            .allocate(ProcessIdentifier::KERNEL)
            .expect("first state should advance independently"),
        RequestIdentifier::from_raw(2)
    );
}

#[test]
fn active_request_query_tracks_token_lifetime() {
    let owner: ThreadIdentifier = ThreadIdentifier::from(0x4000_2000);
    assert!(!has_active_requests(owner));

    let token: RequestToken = RequestToken::allocate(owner, ProcessIdentifier::KERNEL)
        .expect("request token should be allocated");
    assert!(has_active_requests(owner));

    drop(token);
    assert!(!has_active_requests(owner));
}

#[test]
fn request_guard_counts_responses_stashed_for_its_request() {
    let mut state: RequestState = RequestState::with_stash_capacity(MAX_ACTIVE_REQUESTS);
    let first: RequestIdentifier = RequestIdentifier::from_raw(7);
    let second: RequestIdentifier = RequestIdentifier::from_raw(8);
    for identifier in [first, second] {
        state
            .activate(identifier, ProcessIdentifier::KERNEL)
            .expect("identifier should become active");
    }
    let first_guard: RequestGuard = state.guard(first).expect("first request should be active");
    let second_guard: RequestGuard = state
        .guard(second)
        .expect("second request should be active");
    for identifier in [first, first, second] {
        state
            .stash(message(identifier))
            .expect("response should fit in the stash");
    }

    // SAFETY: `state` holds the words and does not change during the reads.
    assert_eq!(unsafe { guard_word(first_guard) }, 2);
    // SAFETY: as above.
    assert_eq!(unsafe { guard_word(second_guard) }, 1);

    state.take(first).expect("stash lookup should succeed");
    // SAFETY: as above.
    assert_eq!(unsafe { guard_word(first_guard) }, 1);

    // A later request in the slot of a released one must not find its count.
    state.release(second);
    // SAFETY: as above.
    assert_eq!(unsafe { guard_word(second_guard) }, 0);
}

#[test]
fn stash_overflow_sets_the_guards_of_active_requests() {
    const TEST_STASH_CAPACITY: usize = 1;

    let mut state: RequestState = RequestState::with_stash_capacity(TEST_STASH_CAPACITY);
    let waiting: RequestIdentifier = RequestIdentifier::from_raw(7);
    let nested: RequestIdentifier = RequestIdentifier::from_raw(8);
    for identifier in [waiting, nested] {
        state
            .activate(identifier, ProcessIdentifier::KERNEL)
            .expect("identifier should become active");
    }
    let guard: RequestGuard = state.guard(waiting).expect("request should be active");
    for _ in 0..TEST_STASH_CAPACITY {
        state
            .stash(message(nested))
            .expect("response should fit in the stash");
    }
    state
        .stash(message(nested))
        .expect_err("one response beyond capacity should overflow");

    // The receive of the waiting request returns, and taking its response fails.
    // SAFETY: `state` holds the word and does not change during the read.
    assert_ne!(unsafe { guard_word(guard) }, 0);
    let error: Error = state
        .take(waiting)
        .expect_err("overflow should poison the waiting request");
    assert_eq!(error.code, ErrorCode::NoBufferSpace);
}

#[test]
fn receive_takes_response_stashed_while_it_waits() {
    let owner: ThreadIdentifier = ThreadIdentifier::from(0x4000_3000);
    let outer: RequestToken = RequestToken::allocate(owner, ProcessIdentifier::KERNEL)
        .expect("outer request token should be allocated");
    let outer_guard: RequestGuard = outer.guard().expect("outer request should be active");
    let mut receives: usize = 0;

    let response: Message = outer
        .receive_response_with(
            |guard| {
                receives += 1;
                assert_eq!(guard, outer_guard);
                // A signal handler interrupts the wait, and its request stashes the response.
                let nested: RequestToken = RequestToken::allocate(owner, ProcessIdentifier::KERNEL)
                    .expect("nested request token should be allocated");
                assert!(matches!(
                    nested
                        .classify_response(message(outer.identifier()))
                        .expect("response classification should succeed"),
                    ResponseDisposition::Stashed
                ));
                drop(nested);
                // SAFETY: the outer request is active, and nothing changes its state meanwhile.
                assert_eq!(unsafe { guard_word(guard) }, 1);
                // The restarted guarded receive then fails instead of waiting.
                Err(Error::new(ErrorCode::TryAgain, "guard is set"))
            },
            |_| panic!("no response should be stale"),
            |_, _, _| panic!("response source should match"),
        )
        .expect("stashed response should be returned");

    assert_eq!(RequestIdentifier::read_from(&response), outer.identifier());
    assert_eq!(receives, 1);
    // SAFETY: the outer request is active, and nothing changes its state meanwhile.
    assert_eq!(unsafe { guard_word(outer_guard) }, 0);
}
