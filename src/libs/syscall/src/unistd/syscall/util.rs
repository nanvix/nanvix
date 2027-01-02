// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_SIZE;
use ::core::{
    cmp,
    time::Duration,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        SG_BULK_MAX_BYTES,
        SG_BULK_MAX_SEGMENTS,
    },
    time::SystemTime,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum time a request waits for earlier offset-sensitive I/O on its open file description.
///
/// vfsd serializes HostFS reads, writes, and seeks per open file description and rejects a request
/// with [`ErrorCode::OperationAlreadyInProgress`] while an earlier one, including one abandoned by
/// cancellation or process exit, still awaits its host response. Bounding the retry keeps a host
/// that never answers from stalling later I/O on the descriptor forever.
const IO_IN_PROGRESS_TIMEOUT: Duration = Duration::from_secs(5);

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Retries `operation` while it reports earlier offset-sensitive I/O on the same open file
/// description. The clock is read only after the first busy report, so uncontended requests pay
/// no extra kernel calls.
///
/// # Parameters
///
/// - `operation`: Issues one request and returns its outcome.
/// - `now`: Reads the current time.
/// - `wait`: Relinquishes the processor before the next attempt.
///
/// # Returns
///
/// Upon successful completion, the first outcome of `operation` that is not a busy report is
/// returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::OperationTimedOut`]: The earlier I/O did not drain within
///   [`IO_IN_PROGRESS_TIMEOUT`].
/// - [`ErrorCode::ValueOutOfRange`]: The retry deadline overflows the clock.
/// - Any error reported by `now` or `wait`.
///
pub fn retry_while_in_progress_with<T>(
    mut operation: impl FnMut() -> Result<T, Error>,
    mut now: impl FnMut() -> Result<SystemTime, Error>,
    mut wait: impl FnMut() -> Result<(), Error>,
) -> Result<T, Error> {
    let mut deadline: Option<SystemTime> = None;
    loop {
        match operation() {
            Err(error) if error.code == ErrorCode::OperationAlreadyInProgress => {},
            result => return result,
        }

        let current: SystemTime = now()?;
        let expiry: SystemTime = match deadline {
            Some(expiry) => expiry,
            None => match current.checked_add_duration(&IO_IN_PROGRESS_TIMEOUT) {
                Some(expiry) => {
                    deadline = Some(expiry);
                    expiry
                },
                None => {
                    let reason: &str = "I/O retry deadline overflow";
                    #[cfg(feature = "syscall")]
                    ::syslog::warn!("retry_while_in_progress_with(): {reason} (now={current:?})");
                    return Err(Error::new(ErrorCode::ValueOutOfRange, reason));
                },
            },
        };
        if current >= expiry {
            let reason: &str = "earlier I/O on the open file description did not complete";
            #[cfg(feature = "syscall")]
            ::syslog::warn!(
                "retry_while_in_progress_with(): {reason} (timeout={IO_IN_PROGRESS_TIMEOUT:?})"
            );
            return Err(Error::new(ErrorCode::OperationTimedOut, reason));
        }
        wait()?;
    }
}

///
/// # Description
///
/// Retries a VFS request while earlier offset-sensitive I/O on the same open file description is
/// in flight, yielding the processor between attempts.
///
/// # Parameters
///
/// - `operation`: Issues one request and returns its outcome.
///
/// # Returns
///
/// Upon successful completion, the first outcome of `operation` that is not a busy report is
/// returned. Otherwise, an error is returned instead.
///
/// # Errors
///
/// See [`retry_while_in_progress_with`].
///
#[cfg(feature = "syscall")]
pub fn retry_while_in_progress<T>(operation: impl FnMut() -> Result<T, Error>) -> Result<T, Error> {
    retry_while_in_progress_with(
        operation,
        || {
            let mut now: SystemTime = SystemTime::default();
            ::sys::kcall::pm::__kcall_gettime(&mut now)?;
            Ok(now)
        },
        ::sys::kcall::sched::__kcall_sched_yield,
    )
}

///
/// # Description
///
/// Computes the number of bytes that can be represented by a single scatter/gather bulk transfer.
///
/// # Parameters
///
/// - `ptr`: Start address of the buffer.
/// - `remaining`: Total number of bytes remaining to transfer.
///
/// # Returns
///
/// The number of bytes that fit within the scatter/gather limits.
///
pub fn sg_chunk_size(ptr: usize, remaining: usize) -> usize {
    if remaining == 0 {
        return 0;
    }

    let page_offset: usize = ptr & (PAGE_SIZE - 1);
    let first_page_bytes: usize = PAGE_SIZE - page_offset;
    let max_by_segments: usize = if SG_BULK_MAX_SEGMENTS == 0 {
        0
    } else {
        first_page_bytes + (SG_BULK_MAX_SEGMENTS as usize - 1) * PAGE_SIZE
    };

    cmp::min(remaining, cmp::min(SG_BULK_MAX_BYTES, max_by_segments))
}

///
/// # Description
///
/// Outcome of one read request.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadReply {
    /// Number of bytes that the request transferred, at most the requested number.
    pub count: usize,
    /// Whether the source asked for another request: it is a regular file that filled the reply up
    /// to its own per-request limit, so it may hold more data.
    pub more: bool,
    /// Whether a caught signal interrupted the request.
    pub interrupted: bool,
}

///
/// # Description
///
/// Reads into a buffer by issuing one request per scatter/gather chunk, until the buffer is full or
/// a reply ends the read.
///
/// A reply ends the read unless it transferred some bytes and its source asked for another
/// request, as a regular file does when it stops at its own per-request limit. A stream (a pipe, a
/// terminal, or the console) never asks, so a read from it makes a single request and returns the
/// bytes that were available, instead of waiting for more or failing after it consumed them. A
/// request may cover only the start of its chunk, as one of `pread()` does, which carries at most
/// the inline payload of a message: the next request starts after the bytes transferred. A signal
/// or an error after some bytes were transferred ends the read with those bytes, so that they are
/// not lost. A persistent error is then reported by the next read.
///
/// # Parameters
///
/// - `ptr`: Start address of the buffer.
/// - `len`: Length of the buffer, in bytes.
/// - `request`: Issues one request for the chunk at the given offset in the buffer and of the given
///   length, or for the start of that chunk, and returns its outcome.
///
/// # Returns
///
/// Upon successful completion, the number of bytes read is returned. Otherwise, the error of the
/// first request is returned instead.
///
pub fn read_chunks(
    ptr: usize,
    len: usize,
    mut request: impl FnMut(usize, usize) -> Result<ReadReply, Error>,
) -> Result<usize, Error> {
    let mut total: usize = 0;
    while total < len {
        let chunk: usize = sg_chunk_size(ptr.wrapping_add(total), len - total);
        let reply: ReadReply = match request(total, chunk) {
            Ok(reply) => reply,
            Err(_error) if total > 0 => {
                #[cfg(feature = "syscall")]
                ::syslog::warn!(
                    "read_chunks(): ending a partial read (total={total}, error={_error:?})"
                );
                break;
            },
            Err(error) => return Err(error),
        };
        total += cmp::min(reply.count, chunk);
        if reply.count == 0 || !reply.more || reply.interrupted {
            break;
        }
    }

    Ok(total)
}

///
/// # Description
///
/// Outcome of one write request.
///
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WriteReply {
    /// Number of bytes that the request wrote, at most the requested number.
    pub count: usize,
    /// Whether the request ends the write: a caught signal interrupted it, or the destination
    /// failed after it wrote `count` bytes.
    pub interrupted: bool,
}

///
/// # Description
///
/// Writes a buffer by issuing one request per scatter/gather chunk, until the whole buffer is
/// written or a reply ends the write.
///
/// A short reply does not end the write: a destination may cap the bytes that one request writes,
/// as HostFS and pipes do, and a request may cover only the start of its chunk, as one of
/// `pwrite()` does, which carries at most the inline payload of a message. The next request starts
/// at the first byte that was not written. A signal, a reply that wrote nothing, or one that the
/// destination marks as the last (a pseudo-terminal whose request failed after it wrote some bytes)
/// ends the write.
/// An error after some bytes were written ends the write with their count, whatever the error,
/// because those bytes reached the destination: a caller that retried the whole buffer would write
/// them twice. A persistent error is then reported by the next write.
///
/// # Parameters
///
/// - `ptr`: Start address of the buffer.
/// - `len`: Length of the buffer, in bytes.
/// - `request`: Issues one request for the chunk at the given offset in the buffer and of the given
///   length, or for the start of that chunk, and returns its outcome.
///
/// # Returns
///
/// Upon successful completion, the number of bytes written is returned. Otherwise, the error of the
/// first request is returned instead.
///
pub fn write_chunks(
    ptr: usize,
    len: usize,
    mut request: impl FnMut(usize, usize) -> Result<WriteReply, Error>,
) -> Result<usize, Error> {
    let mut total: usize = 0;
    while total < len {
        let chunk: usize = sg_chunk_size(ptr.wrapping_add(total), len - total);
        let reply: WriteReply = match request(total, chunk) {
            Ok(reply) => reply,
            Err(_error) if total > 0 => {
                #[cfg(feature = "syscall")]
                ::syslog::warn!(
                    "write_chunks(): ending a partial write (total={total}, error={_error:?})"
                );
                break;
            },
            Err(error) => return Err(error),
        };
        total += cmp::min(reply.count, chunk);
        if reply.count == 0 || reply.interrupted {
            break;
        }
    }

    Ok(total)
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
