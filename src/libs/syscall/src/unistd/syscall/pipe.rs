// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    unistd::message::{
        PipeRequest,
        PipeResponse,
    },
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    ipc::{
        Message,
        RequestToken,
    },
    pm::ThreadIdentifier,
};
use ::sysapi::{
    fcntl::{
        file_creation_flags::{
            O_CLOEXEC,
            O_CLOFORK,
        },
        file_status_flags::O_NONBLOCK,
    },
    ffi::c_int,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Flags that `pipe2()` accepts.
const PIPE2_FLAGS: c_int = O_CLOEXEC | O_CLOFORK | O_NONBLOCK;

//==================================================================================================
// Standalone Functions
//==================================================================================================

pub fn pipe() -> Result<[i32; 2], Error> {
    ::syslog::trace!("pipe()");

    pipe_vfsd(0, 0)
}

///
/// # Description
///
/// Creates a pipe with the flags that `flags` requests: `O_CLOEXEC` sets `FD_CLOEXEC` and
/// `O_CLOFORK` sets `FD_CLOFORK` on both descriptors, and `O_NONBLOCK` sets `O_NONBLOCK` on both
/// open file descriptions. vfsd creates the descriptors with these flags in place, so no `fork` or
/// `exec` can observe either descriptor without them.
///
/// # Parameters
///
/// - `flags`: Bitwise OR of zero or more of `O_CLOEXEC`, `O_CLOFORK`, and `O_NONBLOCK`.
///
/// # Returns
///
/// On success, the read and write descriptors of the pipe are returned, in this order. On failure,
/// an error is returned instead, and no descriptor is allocated.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `flags` has a bit set other than `O_CLOEXEC`, `O_CLOFORK`, and
///   `O_NONBLOCK`.
///
pub fn pipe2(flags: c_int) -> Result<[i32; 2], Error> {
    ::syslog::trace!("pipe2(): flags={flags:#x}");

    if flags & !PIPE2_FLAGS != 0 {
        let reason: &str = "unsupported pipe flags";
        ::syslog::warn!("pipe2(): {reason} (flags={flags:#x})");
        return Err(Error::new(ErrorCode::InvalidArgument, reason));
    }

    pipe_vfsd(super::descriptor_flags(flags), flags & O_NONBLOCK)
}

/// Sends a `pipe` request to vfsd via IPC and parses the response.
///
/// Mirrors the short-syscall convention used by `close`: send the request, then receive the reply.
/// vfsd allocates the shared pipe buffer and the two descriptors, with the per-descriptor flags
/// `fd_flags` and the status flags `status_flags`, and returns them.
fn pipe_vfsd(fd_flags: c_int, status_flags: c_int) -> Result<[i32; 2], Error> {
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Build request and send it to vfsd over local IPC.
    let mut request: Message = PipeRequest::build(
        tid,
        fd_flags,
        status_flags,
        crate::VFS_DESTINATION,
        crate::VFS_MESSAGE_TYPE,
    );
    let token: RequestToken = crate::rpc::send_request(&mut request)?;

    // Receive response.
    let response: Message = crate::rpc::recv_response(&token)?;
    parse_pipe_response(response)
}

/// Parses a `pipe` response, mapping a non-zero status onto an error code and otherwise extracting
/// the read/write descriptors from the [`PipeResponse`].
fn parse_pipe_response(response: Message) -> Result<[i32; 2], Error> {
    // Check whether system call succeeded or not.
    if response.status != 0 {
        // System call failed, parse error code and return it.
        let error_code: ErrorCode = ErrorCode::try_from(response.status)?;
        ::syslog::warn!("pipe(): failed (error={})", error_code);
        Err(Error::new(error_code, "pipe() failed"))
    } else {
        // System call succeeded, parse response.
        match SystemCallMessage::try_from_bytes(response.payload) {
            // Response was successfully parsed.
            Ok(message) => match message.kind() {
                // Response was successfully parsed.
                SystemCallMessageKind::PipeResponse => {
                    // Parse response.
                    let response: PipeResponse = PipeResponse::from_bytes(message.payload);

                    let read_fd: i32 = response.read_fd;
                    let write_fd: i32 = response.write_fd;
                    ::syslog::trace!("pipe(): read_fd={read_fd:?}, write_fd={write_fd:?}");

                    // Seed the resolution cache so both pipe ends resolve from the cache rather than
                    // by number. They are vfsd-served descriptors carrying the table generation they
                    // were allocated at.
                    // `PipeResponse` is `#[repr(C, packed)]`, so read `epoch` through a raw
                    // pointer to avoid forming an unaligned reference.
                    let epoch: u64 =
                        unsafe { ::core::ptr::addr_of!(response.epoch).read_unaligned() };
                    if read_fd >= 0 {
                        crate::fdtable::record(read_fd, crate::fdtable::Route::Vfs, read_fd, epoch);
                    }
                    if write_fd >= 0 {
                        crate::fdtable::record(
                            write_fd,
                            crate::fdtable::Route::Vfs,
                            write_fd,
                            epoch,
                        );
                    }

                    Ok([read_fd, write_fd])
                },
                // Response was not successfully parsed.
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            // Response was not successfully parsed.
            _ => Err(Error::new(ErrorCode::InvalidMessage, "invalid message")),
        }
    }
}

pub mod bindings {
    use crate::errno::__errno_location;
    use ::sys::error::Error;
    use ::sysapi::ffi::c_int;
    use ::syslog::trace_syscall;

    ///
    /// # Description
    ///
    /// Creates a pipe.
    ///
    /// # Parameters
    ///
    /// - `fds`: Array to store the file descriptors of the pipe.
    ///
    /// # Returns
    ///
    /// Upon successful completion, `0` is returned. Otherwise, it returns -1 and sets `errno` to
    /// indicate the error.
    ///
    #[unsafe(no_mangle)]
    #[trace_syscall]
    pub unsafe extern "C" fn pipe(fds: *mut c_int) -> c_int {
        unsafe { store_pipe(fds, super::pipe()) }
    }

    ///
    /// # Description
    ///
    /// Creates a pipe with the flags that `flags` requests, which are set atomically: `O_CLOEXEC`
    /// sets `FD_CLOEXEC` and `O_CLOFORK` sets `FD_CLOFORK` on both descriptors, and `O_NONBLOCK`
    /// sets `O_NONBLOCK` on both open file descriptions.
    ///
    /// # Parameters
    ///
    /// - `fds`: Array to store the file descriptors of the pipe.
    /// - `flags`: Bitwise OR of zero or more of `O_CLOEXEC`, `O_CLOFORK`, and `O_NONBLOCK`.
    ///
    /// # Returns
    ///
    /// Upon successful completion, `0` is returned. Otherwise, it returns -1, sets `errno` to
    /// indicate the error, and leaves `fds` unmodified: `EINVAL` if `flags` has another bit set.
    ///
    /// # Safety
    ///
    /// This function is unsafe because it dereferences a raw pointer. The caller must ensure that
    /// `fds` points to an array of two `int`.
    ///
    #[unsafe(no_mangle)]
    #[trace_syscall]
    pub unsafe extern "C" fn pipe2(fds: *mut c_int, flags: c_int) -> c_int {
        unsafe { store_pipe(fds, super::pipe2(flags)) }
    }

    /// Stores the descriptors of a new pipe in `fds` and returns `0`, or sets `errno` to the error
    /// that the creation of the pipe failed with and returns `-1`.
    ///
    /// # Safety
    ///
    /// `fds` must point to an array of two `int`.
    unsafe fn store_pipe(fds: *mut c_int, pipe: Result<[i32; 2], Error>) -> c_int {
        match pipe {
            Ok([read_fd, write_fd]) => {
                ::syslog::trace!("pipe(): read_fd={read_fd:?}, write_fd={write_fd:?}");
                unsafe {
                    *fds.offset(0) = read_fd;
                    *fds.offset(1) = write_fd;
                }
                0
            },
            Err(error) => {
                ::syslog::warn!("pipe(): failed (error={error:?})");
                unsafe {
                    *__errno_location() = error.code.get();
                }
                -1
            },
        }
    }
}
