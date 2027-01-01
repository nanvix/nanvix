// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
//  Imports
//==================================================================================================

use crate::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        PullArgs,
        PushArgs,
        RecvArgs,
        RequestGuard,
        RequestIdentifier,
        SignalMaskRestore,
        Timeout,
    },
    kcall::address_argument,
    kcall1,
    kcall3,
    number::KcallNumber,
    pm::{
        ProcessIdentifier,
        SigSet,
        ThreadIdentifier,
    },
};
use ::core::{
    mem::MaybeUninit,
    time::Duration,
};

//==================================================================================================
// Send Message
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_send(message: &Message) -> Result<(), Error> {
    send(message)
}

///
/// # Description
///
/// Sends a message, as [`__kcall_send`] does, without reading it as a [`Message`] value. The kernel
/// copies the payload of the message without interpreting it, so the payload may hold
/// uninitialized bytes, such as the padding of a C structure.
///
/// # Parameters
///
/// - `message`: Message to send.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
/// # Safety
///
/// The header of `message` (its type, source, destination and status) must be initialized with
/// valid values, as in a [`Message`]: the kernel copies the message into a [`Message`] value and
/// routes it by its header. Only the payload may hold uninitialized bytes.
///
pub unsafe fn __kcall_send_uninit(message: &MaybeUninit<Message>) -> Result<(), Error> {
    send(message.as_ptr())
}

/// Issues the kernel call that sends the message at `message`, whose bytes the kernel copies.
fn send(message: *const Message) -> Result<(), Error> {
    let result: i64 = kcall1!(KcallNumber::Send.into(), address_argument(message as usize)?);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to send()"))
    }
}

//==================================================================================================
// Receive Message
//==================================================================================================

#[unsafe(no_mangle)]
pub fn __kcall_recv() -> Result<Message, Error> {
    let mut message: Message = Default::default();

    let message_raw: u32 = address_argument(&mut message as *mut Message as usize)?;
    let result: i64 = kcall1!(KcallNumber::Recv.into(), message_raw);

    if result == 0 {
        Ok(message)
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to recv()"))
    }
}

///
/// # Description
///
/// Receives a message while atomically restoring the calling thread's signal mask. Callers can
/// block signals and check a delivery epoch before this call without losing a pending signal
/// between mask restoration and the receive wait. Ordinary kernel-call restart semantics apply.
///
/// # Parameters
///
/// - `mask`: Signal mask to restore before receiving.
///
/// # Returns
///
/// The received message, or an error (including interruption by a newly unblocked signal).
///
pub fn __kcall_recv_restoring_signals(mask: SigSet) -> Result<Message, Error> {
    let mut message: Message = Message::default();
    let message_raw: u32 = address_argument(&mut message as *mut Message as usize)?;
    // The mask is split into its lower and upper halves, so the truncations are intended.
    let result: i64 = kcall3!(
        KcallNumber::RecvRestoringSignals.into(),
        message_raw,
        mask as u32,
        (mask >> 32) as u32
    );
    if result == 0 {
        Ok(message)
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to receive with signal restoration"))
    }
}

///
/// # Description
///
/// Receives a message, unless the guard word of a request is nonzero, and restores the signal mask
/// of the calling thread before waiting, if a mask is given, as [`__kcall_recv_restoring_signals`]
/// does. The kernel reads the guard word before it waits, also when it restarts the receive after a
/// handler installed with `SA_RESTART` interrupted it.
///
/// # Parameters
///
/// - `guard`: Guard of the request whose response the caller waits for.
/// - `mask`: Signal mask to restore before waiting, if any.
///
/// # Returns
///
/// The received message, or an error.
///
/// # Errors
///
/// - [`ErrorCode::TryAgain`]: the guard word is nonzero, so the stash of the thread holds a response
///   for the request. The kernel neither waits nor restores the signal mask then.
/// - [`ErrorCode::Interrupted`]: a caught signal interrupted the wait.
/// - [`ErrorCode::BadAddress`]: the guard word does not lie in mapped memory.
///
pub fn __kcall_recv_guarded(guard: RequestGuard, mask: Option<SigSet>) -> Result<Message, Error> {
    recv_guarded(guard, mask, 0)
}

///
/// # Description
///
/// Does what [`__kcall_recv_guarded`] does, but does not let a handler installed with `SA_RESTART`
/// restart the receive that it interrupts: the receive fails with
/// [`ErrorCode::RestartRequested`] once the handler returned instead, so that the caller decides
/// whether to wait again (see [`RecvArgs::FLAG_REPORT_RESTART`]). A handler installed without
/// `SA_RESTART` makes it fail with [`ErrorCode::Interrupted`], as it does the other receives.
///
/// # Parameters
///
/// - `guard`: Guard of the request whose response the caller waits for.
/// - `mask`: Signal mask to restore before waiting, if any.
///
/// # Returns
///
/// The received message, or an error.
///
pub fn __kcall_recv_guarded_reporting_restart(
    guard: RequestGuard,
    mask: Option<SigSet>,
) -> Result<Message, Error> {
    recv_guarded(guard, mask, RecvArgs::FLAG_REPORT_RESTART)
}

/// Receives a message with a guarded receive, as [`__kcall_recv_guarded`] does, with `flags`.
fn recv_guarded(guard: RequestGuard, mask: Option<SigSet>, flags: u32) -> Result<Message, Error> {
    let mut message: Message = Message::default();
    let args: RecvArgs = RecvArgs {
        message: address_argument(&mut message as *mut Message as usize)?,
        guard: address_argument(guard.address())?,
        signal_mask_restore: match mask {
            Some(mask) => SignalMaskRestore::new(mask),
            None => SignalMaskRestore::none(),
        },
        flags,
    };
    let args_raw: u32 = address_argument(&args as *const RecvArgs as usize)?;
    let result: i64 = kcall1!(KcallNumber::RecvGuarded.into(), args_raw);
    if result == 0 {
        Ok(message)
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to receive with a guard"))
    }
}

//==================================================================================================
// Rendezvous Push
//==================================================================================================

///
/// # Description
///
/// Pushes data to a destination thread using rendezvous synchronization, blocking until the
/// destination pulls.
///
/// # Parameters
///
/// - `destination_pid`: Process identifier of the destination.
/// - `destination_tid`: Thread identifier of the destination.
/// - `buffer`: Byte slice containing the data to send.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: Invalid destination identifiers, self-push, or transfer
///   length exceeds `u32::MAX`.
/// - [`ErrorCode::BadAddress`]: `buffer` does not lie in mapped memory, or the buffer of the
///   destination does not lie in mapped and writable memory. The transfer then fails on both sides
///   when it is matched, before anything is written.
///
#[unsafe(no_mangle)]
pub fn __kcall_push(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        buffer,
        RequestIdentifier::NONE,
        SignalMaskRestore::none(),
        Timeout::infinite(),
        0,
    )
}

/// Pushes data using a request identifier as the rendezvous correlation tag.
pub fn __kcall_push_tagged(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
    tag: RequestIdentifier,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        buffer,
        tag,
        SignalMaskRestore::none(),
        Timeout::infinite(),
        0,
    )
}

///
/// # Description
///
/// Pushes the `len` bytes at `buffer`, as [`__kcall_push_tagged`] does. The kernel copies the bytes
/// without interpreting them, so they may be uninitialized, such as the padding of a C structure.
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
pub unsafe fn __kcall_push_tagged_raw(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: *const u8,
    len: usize,
    tag: RequestIdentifier,
) -> Result<(), Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
    unsafe {
        push_raw_with_timeout(
            destination_pid,
            destination_tid,
            buffer,
            len,
            tag,
            SignalMaskRestore::none(),
            Timeout::infinite(),
            0,
        )
    }
}

/// Pushes tagged data and atomically restores a signal mask after rendezvous registration.
pub fn __kcall_push_tagged_restoring_signals(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
    tag: RequestIdentifier,
    restore_mask: SigSet,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        buffer,
        tag,
        SignalMaskRestore::new(restore_mask),
        Timeout::infinite(),
        0,
    )
}

/// Pushes tagged data, atomically restores a signal mask, and bounds the rendezvous wait.
pub fn __kcall_push_tagged_restoring_signals_timed(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
    tag: RequestIdentifier,
    restore_mask: SigSet,
    timeout: Duration,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        buffer,
        tag,
        SignalMaskRestore::new(restore_mask),
        Timeout::from_duration(Some(timeout)),
        0,
    )
}

///
/// # Description
///
/// Pushes the `len` bytes at `buffer`, as [`__kcall_push_tagged_restoring_signals_timed`] does. The
/// kernel copies the bytes without interpreting them, so they may be uninitialized, such as the
/// padding of a C structure.
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
pub unsafe fn __kcall_push_tagged_restoring_signals_timed_raw(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: *const u8,
    len: usize,
    tag: RequestIdentifier,
    restore_mask: SigSet,
    timeout: Duration,
) -> Result<(), Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
    unsafe {
        push_raw_with_timeout(
            destination_pid,
            destination_tid,
            buffer,
            len,
            tag,
            SignalMaskRestore::new(restore_mask),
            Timeout::from_duration(Some(timeout)),
            0,
        )
    }
}

/// Registers a tagged zero-length push without waiting for the destination to pull it.
pub fn __kcall_push_tagged_deferred(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    tag: RequestIdentifier,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        &[],
        tag,
        SignalMaskRestore::none(),
        Timeout::infinite(),
        PushArgs::FLAG_DEFERRED,
    )
}

/// Cancels an exact tagged deferred push previously registered by the caller.
pub fn __kcall_cancel_tagged_deferred_push(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    tag: RequestIdentifier,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        &[],
        tag,
        SignalMaskRestore::none(),
        Timeout::infinite(),
        PushArgs::FLAG_CANCEL_DEFERRED,
    )
}

///
/// # Description
///
/// Pushes data to a destination thread using rendezvous synchronization, bounding the blocking wait
/// with a timeout.
///
/// # Parameters
///
/// - `destination_pid`: Process identifier of the destination.
/// - `destination_tid`: Thread identifier of the destination.
/// - `buffer`: Byte slice containing the data to send.
/// - `timeout`: Optional deadline. [`None`] blocks until the destination pulls; a finite duration
///   bounds the wait; a zero duration is a non-blocking probe.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: Invalid destination identifiers, self-push, or transfer
///   length exceeds `u32::MAX`.
/// - [`ErrorCode::BadAddress`]: `buffer` does not lie in mapped memory, or the buffer of the
///   destination does not lie in mapped and writable memory. The transfer then fails on both sides
///   when it is matched, before anything is written.
/// - [`ErrorCode::OperationTimedOut`]: The destination did not pull before the timeout elapsed
///   (or, for a zero timeout, was not already waiting).
///
#[unsafe(no_mangle)]
pub fn __kcall_push_timed(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
    timeout: Option<Duration>,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        buffer,
        RequestIdentifier::NONE,
        SignalMaskRestore::none(),
        Timeout::from_duration(timeout),
        0,
    )
}

/// Pushes tagged data while bounding the rendezvous wait.
pub fn __kcall_push_tagged_timed(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
    tag: RequestIdentifier,
    timeout: Option<Duration>,
) -> Result<(), Error> {
    push_with_timeout(
        destination_pid,
        destination_tid,
        buffer,
        tag,
        SignalMaskRestore::none(),
        Timeout::from_duration(timeout),
        0,
    )
}

///
/// # Description
///
/// Pushes the `len` bytes at `buffer`, as [`__kcall_push_tagged_timed`] does. The kernel copies the
/// bytes without interpreting them, so they may be uninitialized, such as the padding of a C
/// structure.
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
pub unsafe fn __kcall_push_tagged_timed_raw(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: *const u8,
    len: usize,
    tag: RequestIdentifier,
    timeout: Option<Duration>,
) -> Result<(), Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `len` bytes.
    unsafe {
        push_raw_with_timeout(
            destination_pid,
            destination_tid,
            buffer,
            len,
            tag,
            SignalMaskRestore::none(),
            Timeout::from_duration(timeout),
            0,
        )
    }
}

///
/// # Description
///
/// Builds the push descriptor and issues the kernel call. Shared by [`__kcall_push`] and
/// [`__kcall_push_timed`].
///
fn push_with_timeout(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: &[u8],
    tag: RequestIdentifier,
    signal_mask_restore: SignalMaskRestore,
    timeout: Timeout,
    flags: u32,
) -> Result<(), Error> {
    // SAFETY: `buffer` is valid for reads of `buffer.len()` bytes.
    unsafe {
        push_raw_with_timeout(
            destination_pid,
            destination_tid,
            buffer.as_ptr(),
            buffer.len(),
            tag,
            signal_mask_restore,
            timeout,
            flags,
        )
    }
}

///
/// # Description
///
/// Builds the push descriptor for the `len` bytes at `buffer` and issues the kernel call. Shared by
/// [`push_with_timeout`] and the raw push variants. The kernel copies the bytes without
/// interpreting them, so they may be uninitialized.
///
/// # Safety
///
/// `buffer` must be valid for reads of `len` bytes until the call returns.
///
#[allow(clippy::too_many_arguments)]
unsafe fn push_raw_with_timeout(
    destination_pid: ProcessIdentifier,
    destination_tid: ThreadIdentifier,
    buffer: *const u8,
    len: usize,
    tag: RequestIdentifier,
    signal_mask_restore: SignalMaskRestore,
    timeout: Timeout,
    flags: u32,
) -> Result<(), Error> {
    let transfer_len: u32 = len
        .try_into()
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "transfer length exceeds u32::MAX"))?;

    let args: PushArgs = PushArgs {
        dst_pid: destination_pid,
        dst_tid: destination_tid,
        buffer: address_argument(buffer as usize)?,
        len: transfer_len,
        tag: tag.raw(),
        signal_mask_restore,
        timeout,
        flags,
    };

    let args_raw: u32 = address_argument(&args as *const PushArgs as usize)?;
    let result: i64 = kcall1!(KcallNumber::Push.into(), args_raw);

    if result == 0 {
        Ok(())
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to push()"))
    }
}

//==================================================================================================
// Rendezvous Pull
//==================================================================================================

///
/// # Description
///
/// Pulls data from a source thread using rendezvous synchronization, blocking until the source
/// pushes.
///
/// # Parameters
///
/// - `sender_pid`: Process identifier of the expected sender.
/// - `sender_tid`: Thread identifier of the expected sender.
/// - `buffer`: Mutable byte slice where received data will be stored.
///
/// # Returns
///
/// Upon successful completion, the number of bytes actually transferred is returned. Upon failure,
/// an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: Invalid sender identifiers, self-pull, or transfer length
///   exceeds `u32::MAX`.
/// - [`ErrorCode::BadAddress`]: `buffer` does not lie in mapped and writable memory, or the buffer
///   of the sender does not lie in mapped memory. The transfer then fails on both sides when it is
///   matched, before anything is written, or at once when the sender is the host I/O backend.
///
#[unsafe(no_mangle)]
pub fn __kcall_pull(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
) -> Result<usize, Error> {
    pull_with_timeout(
        sender_pid,
        sender_tid,
        buffer,
        RequestIdentifier::NONE,
        SignalMaskRestore::none(),
        Timeout::infinite(),
    )
}

/// Pulls data using a request identifier as the rendezvous correlation tag.
pub fn __kcall_pull_tagged(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
    tag: RequestIdentifier,
) -> Result<usize, Error> {
    pull_with_timeout(
        sender_pid,
        sender_tid,
        buffer,
        tag,
        SignalMaskRestore::none(),
        Timeout::infinite(),
    )
}

///
/// # Description
///
/// Pulls data into the `len` bytes at `buffer`, as [`__kcall_pull_tagged`] does. The kernel only
/// writes to the buffer, so it may be uninitialized.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn __kcall_pull_tagged_raw(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: *mut u8,
    len: usize,
    tag: RequestIdentifier,
) -> Result<usize, Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
    unsafe {
        pull_raw_with_timeout(
            sender_pid,
            sender_tid,
            buffer,
            len,
            tag,
            SignalMaskRestore::none(),
            Timeout::infinite(),
        )
    }
}

/// Pulls tagged data and atomically restores a signal mask after rendezvous registration.
pub fn __kcall_pull_tagged_restoring_signals(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
    tag: RequestIdentifier,
    restore_mask: SigSet,
) -> Result<usize, Error> {
    pull_with_timeout(
        sender_pid,
        sender_tid,
        buffer,
        tag,
        SignalMaskRestore::new(restore_mask),
        Timeout::infinite(),
    )
}

///
/// # Description
///
/// Pulls data into the `len` bytes at `buffer`, as [`__kcall_pull_tagged_restoring_signals`] does.
/// The kernel only writes to the buffer, so it may be uninitialized.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn __kcall_pull_tagged_restoring_signals_raw(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: *mut u8,
    len: usize,
    tag: RequestIdentifier,
    restore_mask: SigSet,
) -> Result<usize, Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
    unsafe {
        pull_raw_with_timeout(
            sender_pid,
            sender_tid,
            buffer,
            len,
            tag,
            SignalMaskRestore::new(restore_mask),
            Timeout::infinite(),
        )
    }
}

///
/// # Description
///
/// Pulls data from a source thread using rendezvous synchronization, bounding the blocking wait
/// with a timeout.
///
/// # Parameters
///
/// - `sender_pid`: Process identifier of the expected sender.
/// - `sender_tid`: Thread identifier of the expected sender.
/// - `buffer`: Mutable byte slice where received data will be stored.
/// - `timeout`: Optional deadline. [`None`] blocks until the source pushes; a finite duration
///   bounds the wait; a zero duration is a non-blocking probe.
///
/// # Returns
///
/// Upon successful completion, the number of bytes actually transferred is returned. Upon failure,
/// an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: Invalid sender identifiers, self-pull, or transfer length
///   exceeds `u32::MAX`.
/// - [`ErrorCode::BadAddress`]: `buffer` does not lie in mapped and writable memory, or the buffer
///   of the sender does not lie in mapped memory. The transfer then fails on both sides when it is
///   matched, before anything is written, or at once when the sender is the host I/O backend.
/// - [`ErrorCode::OperationTimedOut`]: The source did not push before the timeout elapsed (or, for
///   a zero timeout, was not already waiting). When the source is the host I/O backend, the kernel
///   cancels the transfer before it returns, so the host does not write `buffer` afterwards, and
///   the data that the host sends later is discarded.
///
#[unsafe(no_mangle)]
pub fn __kcall_pull_timed(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
    timeout: Option<Duration>,
) -> Result<usize, Error> {
    pull_with_timeout(
        sender_pid,
        sender_tid,
        buffer,
        RequestIdentifier::NONE,
        SignalMaskRestore::none(),
        Timeout::from_duration(timeout),
    )
}

/// Pulls tagged data while bounding the rendezvous wait.
pub fn __kcall_pull_tagged_timed(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
    tag: RequestIdentifier,
    timeout: Option<Duration>,
) -> Result<usize, Error> {
    pull_with_timeout(
        sender_pid,
        sender_tid,
        buffer,
        tag,
        SignalMaskRestore::none(),
        Timeout::from_duration(timeout),
    )
}

/// Pulls tagged data, atomically restores a signal mask, and bounds the rendezvous wait.
pub fn __kcall_pull_tagged_restoring_signals_timed(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
    tag: RequestIdentifier,
    restore_mask: SigSet,
    timeout: Option<Duration>,
) -> Result<usize, Error> {
    pull_with_timeout(
        sender_pid,
        sender_tid,
        buffer,
        tag,
        SignalMaskRestore::new(restore_mask),
        Timeout::from_duration(timeout),
    )
}

///
/// # Description
///
/// Pulls data into the `len` bytes at `buffer`, as [`__kcall_pull_tagged_restoring_signals_timed`]
/// does. The kernel only writes to the buffer, so it may be uninitialized.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
pub unsafe fn __kcall_pull_tagged_restoring_signals_timed_raw(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: *mut u8,
    len: usize,
    tag: RequestIdentifier,
    restore_mask: SigSet,
    timeout: Option<Duration>,
) -> Result<usize, Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for writes of `len` bytes.
    unsafe {
        pull_raw_with_timeout(
            sender_pid,
            sender_tid,
            buffer,
            len,
            tag,
            SignalMaskRestore::new(restore_mask),
            Timeout::from_duration(timeout),
        )
    }
}

///
/// # Description
///
/// Builds the pull descriptor and issues the kernel call. Shared by [`__kcall_pull`] and
/// [`__kcall_pull_timed`].
///
fn pull_with_timeout(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: &mut [u8],
    tag: RequestIdentifier,
    signal_mask_restore: SignalMaskRestore,
    timeout: Timeout,
) -> Result<usize, Error> {
    // SAFETY: `buffer` is valid for writes of `buffer.len()` bytes.
    unsafe {
        pull_raw_with_timeout(
            sender_pid,
            sender_tid,
            buffer.as_mut_ptr(),
            buffer.len(),
            tag,
            signal_mask_restore,
            timeout,
        )
    }
}

///
/// # Description
///
/// Builds the pull descriptor for the `len` bytes at `buffer` and issues the kernel call. Shared by
/// [`pull_with_timeout`] and the raw pull variants. The kernel only writes to the buffer, so it may
/// be uninitialized.
///
/// # Safety
///
/// `buffer` must be valid for writes of `len` bytes until the call returns.
///
unsafe fn pull_raw_with_timeout(
    sender_pid: ProcessIdentifier,
    sender_tid: ThreadIdentifier,
    buffer: *mut u8,
    len: usize,
    tag: RequestIdentifier,
    signal_mask_restore: SignalMaskRestore,
    timeout: Timeout,
) -> Result<usize, Error> {
    let transfer_len: u32 = len
        .try_into()
        .map_err(|_| Error::new(ErrorCode::InvalidArgument, "transfer length exceeds u32::MAX"))?;

    let args: PullArgs = PullArgs {
        src_pid: sender_pid,
        src_tid: sender_tid,
        buffer: address_argument(buffer as usize)?,
        len: transfer_len,
        tag: tag.raw(),
        signal_mask_restore,
        timeout,
    };

    let args_raw: u32 = address_argument(&args as *const PullArgs as usize)?;
    let result: i64 = kcall1!(KcallNumber::Pull.into(), args_raw);

    if result >= 0 {
        usize::try_from(result).map_err(|_| {
            Error::new(ErrorCode::InvalidArgument, "kernel returned invalid pull() length")
        })
    } else {
        Err(Error::new(ErrorCode::try_from(result)?, "failed to pull()"))
    }
}
