// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::cmp;
use ::sys::error::Error;
#[cfg(feature = "syscall")]
use ::sysapi::ffi::c_int;
use ::sysapi::sys_uio;

//==================================================================================================
// Re-exports
//==================================================================================================

#[cfg(target_pointer_width = "32")]
pub use ::sysapi::sys_uio::iovec;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Transfers the buffers of an I/O vector in order, with one call of `transfer` per buffer, as
/// `readv()`, `writev()`, `preadv()`, and `pwritev()` do.
///
/// A buffer is transferred completely before the next one, so a transfer that moves fewer bytes
/// than its buffer holds ends the vector: a write of the next buffer would follow a gap in the data,
/// and a read into it would wait on a stream for data that is not there. An error after some bytes
/// were transferred ends the vector with their count, because those bytes already reached the file
/// or the buffers. An error that persists is then reported by the next call.
///
/// # Parameters
///
/// - `vector`: Buffers to transfer, in order.
/// - `transfer`: Transfers the given buffer, which starts at the given number of bytes from the
///   start of the vector, and returns the number of bytes transferred.
///
/// # Returns
///
/// Upon successful completion, the number of bytes transferred is returned. Otherwise, the error of
/// the first transfer is returned instead.
///
pub fn transfer_vector(
    vector: &[sys_uio::iovec],
    mut transfer: impl FnMut(&sys_uio::iovec, usize) -> Result<usize, Error>,
) -> Result<usize, Error> {
    let mut total: usize = 0;
    for buffer in vector {
        // Read the length before the transfer, which may write into the memory of the vector.
        let length: usize = buffer.iov_len;
        let count: usize = match transfer(buffer, total) {
            Ok(count) => cmp::min(count, length),
            Err(_error) if total > 0 => {
                #[cfg(feature = "syscall")]
                ::syslog::warn!(
                    "transfer_vector(): partial transfer (total={total}, error={_error:?})"
                );
                break;
            },
            Err(error) => return Err(error),
        };
        total += count;
        if count < length {
            break;
        }
    }

    Ok(total)
}

///
/// # Description
///
/// Returns whether `fd` is a socket, whose vectored I/O moves a single message, as `recvmsg()` and
/// `sendmsg()` do, rather than a message per buffer, as [`transfer_vector()`] would, which would
/// split a datagram, or cut it short. A descriptor that is not open, or that cannot be resolved,
/// counts as no socket, so that the transfers report its error.
///
#[cfg(feature = "syscall")]
pub fn is_socket(fd: c_int) -> bool {
    matches!(
        crate::fdtable::resolve_result(fd),
        Ok(Some(resolution)) if resolution.route == crate::fdtable::Route::Socket
    )
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
