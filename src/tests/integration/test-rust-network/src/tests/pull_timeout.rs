// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Tests for bulk pulls from the host that end before the host replies.
//!
//! The host writes the reply to a bulk pull straight into the frames of the buffer of the pull.
//! Once a pull has timed out, or a caught signal interrupted it, its buffer belongs to the caller
//! again, so a reply that arrives later must not reach it. The tests run the `recvfrom()` exchange
//! by hand, so that they control the wait of the pull, and send the datagram that the host waits
//! for only after the pull ended.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::{
    ptr,
    slice,
    sync::atomic::{
        AtomicBool,
        Ordering,
    },
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        MessageType,
        RequestToken,
    },
    kcall::{
        ipc,
        pm::{
            self,
            __kcall_gettid,
        },
    },
    pm::{
        ProcessIdentifier,
        SIGALRM,
        SigAction,
        ThreadIdentifier,
    },
};
use ::syscall::{
    SystemCallMessage,
    netinet::in_::{
        Ipv4Addr,
        Protocol,
        SocketAddrV4,
    },
    sys::socket::{
        AddressFamily,
        SocketAddr,
        SocketAddress,
        SocketType,
        message::{
            BindSocketRequest,
            CreateSocketRequest,
            CreateSocketResponse,
            GetSockNameRequest,
            GetSockNameResponse,
            ReceiveFromSocketRequest,
        },
        syscall::{
            sendto,
            socket,
        },
    },
    unistd::{
        close,
        message::CloseRequest,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Timeout of the pulls, which expires because no datagram is sent before it does.
const PULL_TIMEOUT: Duration = Duration::from_millis(50);

/// Seconds after which `SIGALRM` interrupts a pull that has no timeout.
const INTERRUPT_SECONDS: u32 = 1;

/// Datagram that the host receives after the pull for it ended.
const LATE_DATAGRAM: &[u8] = b"late reply";

/// Value that the caller writes to the buffer of a pull that ended, to reuse it.
const REUSED_BYTE: u8 = 0xa5;

/// A page of its own, so that nothing else writes it.
#[repr(C, align(4096))]
struct Page([u8; 4096]);

/// Buffer of the pulls.
static mut PULL_PAGE: Page = Page([0; 4096]);

/// Whether the handler of `SIGALRM` ran.
static ALARM_HANDLED: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Helper Functions
//==================================================================================================

/// Records the delivery of `SIGALRM`.
extern "C" fn alarm_handler(_signum: i32) {
    ALARM_HANDLED.store(true, Ordering::SeqCst);
}

/// Pulls the reply to the request of `token` into the buffer of the pulls, which holds
/// [`LATE_DATAGRAM`], waiting at most `timeout`, or for the reply if it is [`None`].
fn pull_reply(token: &RequestToken, timeout: Option<Duration>) -> Result<usize, Error> {
    // SAFETY: the page is a live static, longer than the datagram, and only the tests of this
    // module use it, from a single thread, through no other reference.
    let buffer: &mut [u8] = unsafe {
        slice::from_raw_parts_mut(ptr::addr_of_mut!(PULL_PAGE.0).cast::<u8>(), LATE_DATAGRAM.len())
    };
    ipc::__kcall_pull_tagged_timed(
        ProcessIdentifier::KERNEL,
        ThreadIdentifier::KERNEL,
        buffer,
        token.identifier(),
        timeout,
    )
}

/// Fills the buffer of the pulls with [`REUSED_BYTE`], as a caller that reuses it would.
fn reuse_pull_buffer() {
    for offset in 0..LATE_DATAGRAM.len() {
        // SAFETY: the byte lies in the page, which is a live static. The write is volatile, like the
        // reads of `pull_buffer_is_reused()`, because the host writes the buffer behind the back of
        // the compiler.
        unsafe {
            ptr::addr_of_mut!(PULL_PAGE.0)
                .cast::<u8>()
                .add(offset)
                .write_volatile(REUSED_BYTE)
        };
    }
}

/// Tests whether the buffer of the pulls still holds what [`reuse_pull_buffer()`] wrote.
fn pull_buffer_is_reused() -> bool {
    (0..LATE_DATAGRAM.len()).all(|offset| {
        // SAFETY: the byte lies in the page, which is a live static. The read is volatile because
        // the host writes the buffer behind the back of the compiler.
        unsafe {
            ptr::addr_of!(PULL_PAGE.0)
                .cast::<u8>()
                .add(offset)
                .read_volatile()
                == REUSED_BYTE
        }
    })
}

/// Sends `request` to `networkd` as a new request of `tid`.
fn send_networkd_request(
    tid: ThreadIdentifier,
    request: &mut Message,
) -> Result<RequestToken, Error> {
    let token: RequestToken = RequestToken::allocate(tid, ProcessIdentifier::NETWORKD)?;
    token.identifier().write_to(request);
    ipc::__kcall_send(request)?;
    Ok(token)
}

/// Receives the response of `networkd` to the request of `token`, and fails with the error that it
/// reports.
fn receive_networkd_response(token: &RequestToken) -> Result<SystemCallMessage, Error> {
    let response: Message = token.receive_response_with(
        |guard| ipc::__kcall_recv_guarded(guard, None),
        |_| {},
        |_, _, _| {},
    )?;
    if response.status != 0 {
        let code: ErrorCode = ErrorCode::try_from(response.status)?;
        return Err(Error::new(code, "networkd failed the request"));
    }
    SystemCallMessage::try_from_bytes(response.payload)
}

/// Sends `request` to `networkd` and returns its response.
fn call_networkd(tid: ThreadIdentifier, mut request: Message) -> Result<SystemCallMessage, Error> {
    let token: RequestToken = send_networkd_request(tid, &mut request)?;
    receive_networkd_response(&token)
}

/// Creates a datagram socket of `networkd` bound to an ephemeral loopback port. The socket gets no
/// descriptor of the process, so that the tests can name it in requests of their own. Returns the
/// descriptor of `networkd` for the socket, and its address.
fn new_networkd_datagram_socket(tid: ThreadIdentifier) -> Result<(i32, SocketAddr), Error> {
    let request: Message =
        CreateSocketRequest::build(tid, AddressFamily::Inet, SocketType::Datagram, Protocol::Udp);
    let sockfd: i32 = CreateSocketResponse::from_bytes(call_networkd(tid, request)?.payload).sockfd;

    let loopback: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new([127, 0, 0, 1]), 0));
    let address: Result<SocketAddr, Error> = SocketAddress::try_from(&loopback)
        .and_then(|local| call_networkd(tid, BindSocketRequest::build(tid, sockfd, &local)))
        .and_then(|_| call_networkd(tid, GetSockNameRequest::build(tid, sockfd)))
        .and_then(|response| GetSockNameResponse::from_bytes(response.payload).address())
        .and_then(|bound| SocketAddr::try_from(&bound));
    match address {
        Ok(address) => Ok((sockfd, address)),
        Err(error) => {
            let _ = close_networkd_socket(tid, sockfd);
            Err(error)
        },
    }
}

/// Closes a socket created by [`new_networkd_datagram_socket()`].
fn close_networkd_socket(tid: ThreadIdentifier, sockfd: i32) -> Result<(), Error> {
    let request: Message =
        CloseRequest::build(tid, sockfd, ProcessIdentifier::NETWORKD, MessageType::Ikc);
    call_networkd(tid, request).map(|_| ())
}

/// Asks `networkd` to receive a datagram on `sockfd`, and returns the token of the request. The
/// host pulls the datagram into the buffer of the pull of the request, then sends its response.
fn send_recvfrom_request(tid: ThreadIdentifier, sockfd: i32) -> Result<RequestToken, Error> {
    let len: u32 = u32::try_from(LATE_DATAGRAM.len())
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "datagram length exceeds u32"))?;
    let mut request: Message = ReceiveFromSocketRequest::build(tid, sockfd, len, 0, false);
    send_networkd_request(tid, &mut request)
}

/// Asks `networkd` to receive a datagram on `sockfd`, and pulls the reply of the host into the
/// buffer of the pulls with a timeout, which expires as no datagram is sent before. Returns the
/// token of the request: its response arrives once the host receives a datagram.
fn time_out_recvfrom_pull(tid: ThreadIdentifier, sockfd: i32) -> Result<RequestToken, Error> {
    let token: RequestToken = send_recvfrom_request(tid, sockfd)?;
    let result: Result<usize, Error> = pull_reply(&token, Some(PULL_TIMEOUT));
    assert!(
        matches!(&result, Err(error) if error.code == ErrorCode::OperationTimedOut),
        "the pull must time out, as no datagram was sent (result={result:?})"
    );
    Ok(token)
}

/// Pulls the reply to the request of `token` without a timeout, until `SIGALRM`, caught by a
/// handler that does not restart the pull, interrupts it.
fn interrupt_pull(token: &RequestToken) -> Result<Result<usize, Error>, Error> {
    // A handler is registered by its address, which only a cast yields.
    #[allow(clippy::as_conversions)]
    let action: SigAction = SigAction {
        sa_handler: alarm_handler as *const () as usize,
        ..SigAction::default()
    };
    let signum: i32 = i32::try_from(SIGALRM)
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "signal number exceeds i32"))?;
    let mut previous: SigAction = SigAction::default();
    // SAFETY: both action buffers are valid for the duration of the kernel call.
    unsafe { pm::__kcall_sigaction(signum, &action, &mut previous)? };

    let result: Result<usize, Error> =
        pm::__kcall_alarm(INTERRUPT_SECONDS).and_then(|_| pull_reply(token, None));

    pm::__kcall_alarm(0)?;
    // SAFETY: the saved action remains valid and no output buffer is requested.
    unsafe { pm::__kcall_sigaction(signum, &previous, ptr::null_mut())? };
    Ok(result)
}

/// Sends [`LATE_DATAGRAM`] to `address`, and waits for the response to the request of `token`. The
/// host replies to the pull of the request before it sends the response, so the reply has reached
/// the guest when this function returns.
fn send_late_datagram(address: &SocketAddr, token: &RequestToken) -> Result<(), Error> {
    let sender: i32 = socket(AddressFamily::Inet, SocketType::Datagram, Protocol::Udp)?;
    let sent: Result<usize, Error> = sendto(sender, LATE_DATAGRAM, 0, address);
    let closed: Result<(), Error> = close(sender);
    assert_eq!(sent?, LATE_DATAGRAM.len(), "sendto() must send the whole datagram");
    closed?;

    receive_networkd_response(token)?;
    Ok(())
}

//==================================================================================================
// Tests
//==================================================================================================

/// Tests that a reply that the host sends after a bulk pull timed out does not write the buffer of
/// the pull, which its caller reused.
fn test_late_reply_does_not_write_buffer() -> Result<(), Error> {
    let tid: ThreadIdentifier = __kcall_gettid()?;
    let (sockfd, address): (i32, SocketAddr) = new_networkd_datagram_socket(tid)?;

    let token: RequestToken = time_out_recvfrom_pull(tid, sockfd)?;
    reuse_pull_buffer();
    send_late_datagram(&address, &token)?;

    assert!(
        pull_buffer_is_reused(),
        "a reply that arrives after its pull timed out must not write the buffer of the pull"
    );

    close_networkd_socket(tid, sockfd)
}

/// Tests that a thread can pull again with the same tag at once after a bulk pull timed out, while
/// the host still holds the request of the pull that timed out.
fn test_pull_again_after_timeout() -> Result<(), Error> {
    let tid: ThreadIdentifier = __kcall_gettid()?;
    let (sockfd, address): (i32, SocketAddr) = new_networkd_datagram_socket(tid)?;

    let token: RequestToken = time_out_recvfrom_pull(tid, sockfd)?;

    // The host matched the request with the first pull, so it completes this one with an empty
    // transfer, unless the timeout expires first.
    let result: Result<usize, Error> = pull_reply(&token, Some(PULL_TIMEOUT));
    assert!(
        matches!(&result, Ok(0))
            || matches!(&result, Err(error) if error.code == ErrorCode::OperationTimedOut),
        "a pull after a pull that timed out must not be refused (result={result:?})"
    );

    send_late_datagram(&address, &token)?;
    close_networkd_socket(tid, sockfd)
}

/// Tests that a reply that the host sends after a caught signal interrupted a bulk pull does not
/// write the buffer of the pull, which its caller reused.
fn test_late_reply_after_signal_does_not_write_buffer() -> Result<(), Error> {
    let tid: ThreadIdentifier = __kcall_gettid()?;
    let (sockfd, address): (i32, SocketAddr) = new_networkd_datagram_socket(tid)?;

    let token: RequestToken = send_recvfrom_request(tid, sockfd)?;
    let result: Result<usize, Error> = interrupt_pull(&token)?;
    assert!(
        matches!(&result, Err(error) if error.code == ErrorCode::Interrupted),
        "the alarm must interrupt the pull, as no datagram was sent (result={result:?})"
    );
    assert!(ALARM_HANDLED.load(Ordering::SeqCst), "the alarm must be delivered");

    reuse_pull_buffer();
    send_late_datagram(&address, &token)?;
    assert!(
        pull_buffer_is_reused(),
        "a reply that arrives after a signal interrupted its pull must not write the buffer"
    );

    close_networkd_socket(tid, sockfd)
}

//==================================================================================================
// Entry Point
//==================================================================================================

/// Runs the tests of bulk pulls that end before the host replies.
pub fn run() -> Result<(), Error> {
    test_late_reply_does_not_write_buffer()?;
    test_pull_again_after_timeout()?;
    test_late_reply_after_signal_does_not_write_buffer()?;
    Ok(())
}
