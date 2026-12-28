// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    fcntl::message::{
        OpenAtRequest,
        OpenAtResponse,
    },
    message::MessagePartitioner,
    SystemCallMessage,
    SystemCallMessageKind,
};
use ::alloc::vec::Vec;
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
    ffi::c_int,
    sys_types::mode_t,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

pub fn openat(dirfd: i32, pathname: &str, flags: c_int, mode: mode_t) -> Result<c_int, Error> {
    ::syslog::trace!(
        "openat(): dirfd={dirfd:?}, pathname={pathname:?}, flags={flags:?}, mode={mode:?}"
    );

    let pathname: alloc::borrow::Cow<'_, str> = crate::path::expand_path(pathname);
    let tid: ThreadIdentifier = ::sys::kcall::pm::__kcall_gettid()?;

    // Build request and send it.
    let request: OpenAtRequest = OpenAtRequest::new(dirfd, &pathname, flags, mode)?;
    let mut requests: Vec<Message> =
        request.into_parts(tid, crate::VFS_DESTINATION, crate::VFS_MESSAGE_TYPE)?;
    let token: RequestToken = crate::rpc::send_requests(&mut requests)?;

    // Receive response.
    let response: Message = crate::rpc::recv_response(&token)?;

    // Check whether system call succeeded or not.
    if response.status != 0 {
        // System call failed, parse error code and return it.
        match ErrorCode::try_from(response.status) {
            // Succeeded to parse error code.
            Ok(error_code) => {
                ::syslog::warn!(
                    "openat(): failed (dirfd={:?}, pathname={:?}, flags={:?}, mode={:?}, \
                     error={:?})",
                    dirfd,
                    pathname,
                    flags,
                    mode,
                    error_code
                );
                // Return error.
                Err(Error::new(error_code, "openat() failed"))
            },
            // Failed to parse error code, return generic error.
            Err(error) => {
                ::syslog::warn!(
                    "openat(): failed to parse error code (dirfd={:?}, pathname={:?}, flags={:?}, \
                     mode={:?}, error={:?})",
                    dirfd,
                    pathname,
                    flags,
                    mode,
                    error
                );
                Err(Error::new(ErrorCode::TryAgain, "openat(): failed"))
            },
        }
    } else {
        // System call succeeded, parse response.
        match SystemCallMessage::try_from_bytes(response.payload) {
            // Response was successfully parsed.
            Ok(message) => match message.kind() {
                SystemCallMessageKind::OpenAtResponse => {
                    // Parse response.
                    let response: OpenAtResponse = OpenAtResponse::from_bytes(message.payload);
                    let fd: c_int = response.ret;

                    // Seed the resolution cache with the descriptor vfsd just handed back, stamped
                    // with the table generation vfsd reported, so later descriptor syscalls resolve
                    // it from the cache instead of re-deriving it from the number.
                    if fd >= 0 {
                        // `OpenAtResponse` is `#[repr(C, packed)]`, so its fields are not
                        // guaranteed to be aligned. Read them through raw pointers to avoid forming
                        // an unaligned reference, which is undefined behavior on targets that fault
                        // on misaligned loads.
                        let route: u32 =
                            unsafe { ::core::ptr::addr_of!(response.route).read_unaligned() };
                        let epoch: u64 =
                            unsafe { ::core::ptr::addr_of!(response.epoch).read_unaligned() };
                        let backend_fd: i32 =
                            unsafe { ::core::ptr::addr_of!(response.backend_fd).read_unaligned() };
                        let route: crate::fdtable::Route = match route {
                            OpenAtResponse::ROUTE_VFS => crate::fdtable::Route::Vfs,
                            OpenAtResponse::ROUTE_TERMINAL => crate::fdtable::Route::Terminal,
                            OpenAtResponse::ROUTE_CONSOLE => crate::fdtable::Route::Console,
                            OpenAtResponse::ROUTE_SOCKET => crate::fdtable::Route::Socket,
                            OpenAtResponse::ROUTE_PTY => crate::fdtable::Route::Pty,
                            _ => {
                                return Err(Error::new(
                                    ErrorCode::InvalidMessage,
                                    "openat(): invalid descriptor route",
                                ));
                            },
                        };
                        crate::fdtable::record(fd, route, backend_fd, epoch);
                    }

                    // Return file descriptor.
                    Ok(fd)
                },
                // Response was not successfully parsed.
                _ => Err(Error::new(ErrorCode::InvalidMessage, "unexpected message header")),
            },
            // Response was not successfully parsed.
            _ => Err(Error::new(ErrorCode::InvalidMessage, "invalid message")),
        }
    }
}
