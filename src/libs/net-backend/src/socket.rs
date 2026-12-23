// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    cancel::{
        block,
        Cancellation,
    },
    error::NetError,
    platform::{
        close_socket,
        i32_to_raw,
        is_interrupted,
        last_socket_error,
        poll_fd,
        raw_accept,
        raw_poll,
        raw_shutdown,
        raw_socket,
        raw_socketpair,
        raw_to_i32,
        socket_failed,
        RawPollFd,
        PLATFORM_POLLERR,
        PLATFORM_POLLHUP,
        PLATFORM_POLLIN,
        PLATFORM_POLLMARK,
        PLATFORM_POLLNVAL,
        PLATFORM_POLLOUT,
        PLATFORM_POLLPRI,
        PLATFORM_POLLRDBAND,
        PLATFORM_POLLRDNORM,
        PLATFORM_POLLWRBAND,
        PLATFORM_POLLWRNORM,
        SOCKETPAIR_SUPPORTED,
        SOL_SOCKET,
        SO_ERROR,
    },
    types::{
        LibcShutdownReason,
        LibcSocketAddress,
        LibcSocketDomain,
        LibcSocketProtocol,
        LibcSocketType,
    },
    NetBackend,
};
use ::core::time::Duration;
use ::log::{
    debug,
    error,
};
use ::sys::error::{
    connect_errno_to_error_code,
    errno_to_error_code,
    ErrorCode,
};
use ::sysapi::{
    ffi::c_short,
    poll::{
        poll_errors::{
            POLLERR,
            POLLHUP,
            POLLNVAL,
        },
        poll_flags::{
            POLLIN,
            POLLOUT,
            POLLPRI,
            POLLRDBAND,
            POLLRDNORM,
            POLLWRBAND,
            POLLWRNORM,
        },
    },
};
use ::syscall::{
    netinet::in_::Protocol,
    sys::socket::{
        AddressFamily,
        Shutdown,
        SocketAddress,
        SocketType,
    },
};

//==================================================================================================
// Socket Operations
//==================================================================================================

impl NetBackend {
    /// Returns the events that can complete on `sockfd`: at once if `wait` is `None`, and otherwise
    /// once at least one of them can, unless `wait` is cancelled, before or during the call, which
    /// fails it with `ECANCELED`, or its timeout expires, which fails it with `EAGAIN` (see
    /// [`crate::cancel`]). A poll that waits for urgent data waits for the urgent mark, as receives
    /// do (see [`NetBackend::recv`]): on Windows, receives cross the mark, and urgent data stays
    /// signaled until it is read, so waiting for it would spin.
    pub fn poll_socket(
        &self,
        sockfd: i32,
        events: c_short,
        wait: Option<&Cancellation>,
    ) -> Result<c_short, NetError> {
        let mut platform_events: c_short = 0;
        if events & POLLIN != 0 {
            platform_events |= PLATFORM_POLLIN;
        }
        if events & POLLRDNORM != 0 {
            platform_events |= PLATFORM_POLLRDNORM;
        }
        if events & POLLRDBAND != 0 {
            platform_events |= PLATFORM_POLLRDBAND;
        }
        if events & POLLPRI != 0 {
            platform_events |= match wait {
                Some(_) => PLATFORM_POLLMARK,
                None => PLATFORM_POLLPRI,
            };
        }
        if events & POLLOUT != 0 {
            platform_events |= PLATFORM_POLLOUT;
        }
        if events & POLLWRNORM != 0 {
            platform_events |= PLATFORM_POLLWRNORM;
        }
        if let Some(platform_pollwrband) = PLATFORM_POLLWRBAND {
            if events & POLLWRBAND != 0 {
                platform_events |= platform_pollwrband;
            }
        }

        let mut fds: [RawPollFd; 1] = [poll_fd(i32_to_raw(sockfd), platform_events)];
        loop {
            if let Some(cancellation) = wait {
                cancellation.check()?;
            }
            let result: libc::c_int = raw_poll(&mut fds, 0);
            if result < 0 && is_interrupted(last_socket_error()) {
                continue;
            }
            if result < 0 {
                let errno: i32 = last_socket_error();
                return Err(NetError::Errno(errno_to_error_code(errno)));
            }
            match wait {
                Some(cancellation) if result == 0 => {
                    cancellation.wait(sockfd, platform_events, Duration::ZERO)?;
                },
                _ => break,
            }
        }

        let platform_revents: c_short = fds[0].revents;
        let mut revents: c_short = 0;
        if platform_revents & (PLATFORM_POLLIN | PLATFORM_POLLRDNORM) != 0 {
            revents |= events & (POLLIN | POLLRDNORM);
        }
        if platform_revents & PLATFORM_POLLRDBAND != 0 {
            revents |= events & POLLRDBAND;
        }
        if platform_revents & PLATFORM_POLLPRI != 0 {
            revents |= events & POLLPRI;
        }
        if platform_revents & (PLATFORM_POLLOUT | PLATFORM_POLLWRNORM) != 0 {
            revents |= events & (POLLOUT | POLLWRNORM);
        }
        if let Some(platform_pollwrband) = PLATFORM_POLLWRBAND {
            if platform_revents & platform_pollwrband != 0 {
                revents |= events & POLLWRBAND;
            }
        }
        if platform_revents & PLATFORM_POLLERR != 0 {
            revents |= POLLERR;
        }
        if platform_revents & PLATFORM_POLLHUP != 0 {
            revents |= POLLHUP;
            revents &= !(POLLOUT | POLLWRNORM);
        }
        if platform_revents & PLATFORM_POLLNVAL != 0 {
            revents |= POLLNVAL;
        }
        Ok(revents)
    }

    /// Creates a new socket, in non-blocking mode, so that no call on it blocks the host (see
    /// [`crate::cancel`]).
    pub fn socket(
        &self,
        domain: AddressFamily,
        typ: SocketType,
        protocol: Protocol,
    ) -> Result<i32, NetError> {
        let domain: LibcSocketDomain =
            LibcSocketDomain::try_from_nanvix(domain).map_err(|e| NetError::Errno(e.code))?;
        let typ: LibcSocketType = LibcSocketType::from_nanvix(typ);
        let protocol: LibcSocketProtocol = LibcSocketProtocol::from_nanvix(protocol);

        debug!(
            "libc::socket(): domain={:?}, type={:?}, protocol={protocol:?}",
            domain.inner(),
            typ.inner(),
        );

        let result = raw_socket(domain.inner() as i32, typ.inner(), protocol.inner());

        if socket_failed(result) {
            let errno: i32 = last_socket_error();
            if is_interrupted(errno) {
                return Err(NetError::Interrupted);
            }
            error!("libc::socket(): failed with errno={errno:?}");
            let error: ErrorCode = errno_to_error_code(errno);
            Err(NetError::Errno(error))
        } else {
            let sockfd = raw_to_i32(result);
            debug!("libc::socket(): fd={sockfd:?}");
            Ok(sockfd)
        }
    }

    /// Creates a pair of connected sockets, in non-blocking mode.
    ///
    /// Not supported on Windows — returns `OperationNotSupported`.
    pub fn socketpair(
        &self,
        domain: AddressFamily,
        typ: SocketType,
        protocol: Protocol,
    ) -> Result<(i32, i32), NetError> {
        if !SOCKETPAIR_SUPPORTED {
            error!("socketpair(): not supported on this platform");
            return Err(NetError::Errno(ErrorCode::OperationNotSupported));
        }

        let domain: LibcSocketDomain =
            LibcSocketDomain::try_from_nanvix(domain).map_err(|e| NetError::Errno(e.code))?;
        let typ: LibcSocketType = LibcSocketType::from_nanvix(typ);
        let protocol: LibcSocketProtocol = LibcSocketProtocol::from_nanvix(protocol);

        let mut sv: [libc::c_int; 2] = [0; 2];

        debug!(
            "libc::socketpair(): domain={:?}, type={:?}, protocol={protocol:?}",
            domain.inner(),
            typ.inner(),
        );

        match unsafe {
            raw_socketpair(domain.inner() as i32, typ.inner(), protocol.inner(), &mut sv)
        } {
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::socketpair(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            _ => {
                debug!("libc::socketpair(): fds={sv:?}");
                Ok((sv[0], sv[1]))
            },
        }
    }

    /// Binds a socket to an address.
    pub fn bind(&self, sockfd: i32, addr: &SocketAddress) -> Result<(), NetError> {
        let address: LibcSocketAddress =
            LibcSocketAddress::try_from(addr).map_err(|e| NetError::Errno(e.code))?;

        debug!("libc::bind(): sockfd={sockfd:?}, address={addr:?}");

        let raw = i32_to_raw(sockfd);
        match unsafe { libc::bind(raw, address.as_ptr(), address.length()) } {
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::bind(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            _ => Ok(()),
        }
    }

    /// Connects a socket to an address.
    ///
    /// If the connection cannot complete at once, waits until it completes, or until `wait` is
    /// cancelled, which fails it with `ECANCELED` (see [`crate::cancel`]). If `wait` is `None`, the
    /// call fails instead, with an error for which [`NetError::is_in_progress`] returns `true`
    /// while the connection goes on in the background, as it does if the timeout of `wait`
    /// expires, as on Linux. A Unix socket whose listener has a full backlog is the exception: it
    /// starts no connection and fails with an error for which [`NetError::is_would_block`] returns
    /// `true`, so the caller must call `connect()` again. A call while another one connects the
    /// socket fails with `EALREADY`.
    pub fn connect(
        &self,
        sockfd: i32,
        addr: &SocketAddress,
        wait: Option<&Cancellation>,
    ) -> Result<(), NetError> {
        let address: LibcSocketAddress =
            LibcSocketAddress::try_from(addr).map_err(|e| NetError::Errno(e.code))?;

        debug!("libc::connect(): sockfd={sockfd:?}, address={addr:?}");

        let raw = i32_to_raw(sockfd);
        // A Unix socket fails with a would-block error, instead of an in-progress one, while the
        // backlog of the listener is full: it must try again.
        let result: Result<(), NetError> = block(sockfd, PLATFORM_POLLOUT, wait, || {
            match unsafe { libc::connect(raw, address.as_ptr(), address.length()) } {
                -1 => {
                    let errno: i32 = last_socket_error();
                    if is_interrupted(errno) {
                        return Err(NetError::Interrupted);
                    }
                    let error: NetError = NetError::Errno(connect_errno_to_error_code(errno));
                    if !error.is_would_block() && !error.is_in_progress() {
                        error!("libc::connect(): failed with errno={errno:?}");
                    }
                    Err(error)
                },
                _ => Ok(()),
            }
        });
        match (result, wait) {
            // The connection goes on in the background, and the socket polls as writable once it
            // completes or fails. Only the call that started it reads its result, which commits
            // the call, unless the call times out first.
            (Err(NetError::Errno(ErrorCode::OperationInProgress)), Some(cancellation)) => {
                match cancellation.wait(sockfd, PLATFORM_POLLOUT, Duration::ZERO) {
                    Err(error) if error.is_would_block() => {
                        Err(NetError::Errno(ErrorCode::OperationInProgress))
                    },
                    waited => {
                        waited?;
                        cancellation.attempt(|| self.connection_result(sockfd))
                    },
                }
            },
            (result, _) => result,
        }
    }

    /// Returns the result of the connection that the socket `sockfd` completed in the background:
    /// the error that the socket reports, if any. A socket without one is connected, unless another
    /// call consumed the error meanwhile, such as a `recv()` that got `ECONNREFUSED`: the
    /// connection fails with `ECONNABORTED` then, as on Linux.
    fn connection_result(&self, sockfd: i32) -> Result<(), NetError> {
        let error: ErrorCode = match self.socket_option(sockfd, SO_ERROR)? {
            0 if self.getpeername(sockfd).is_ok() => return Ok(()),
            0 => ErrorCode::ConnectionAborted,
            errno => connect_errno_to_error_code(errno),
        };
        error!("libc::connect(): failed with {error:?}");
        Err(NetError::Errno(error))
    }

    /// Listens for connections on a socket.
    pub fn listen(&self, sockfd: i32, backlog: i32) -> Result<(), NetError> {
        debug!("libc::listen(): sockfd={sockfd:?}, backlog={backlog:?}");

        let raw = i32_to_raw(sockfd);
        match unsafe { libc::listen(raw, backlog) } {
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::listen(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            _ => Ok(()),
        }
    }

    /// Accepts a connection on a socket.
    ///
    /// Returns the new socket file descriptor, in non-blocking mode, and the peer address. If no
    /// connection is pending, waits for one, unless `wait` is `None`, which fails the call with an
    /// error for which [`NetError::is_would_block`] returns `true`, or until `wait` is cancelled,
    /// which fails it with `ECANCELED`, or its timeout expires, which fails it with `EAGAIN` (see
    /// [`crate::cancel`]).
    pub fn accept(
        &self,
        sockfd: i32,
        wait: Option<&Cancellation>,
    ) -> Result<(i32, SocketAddress), NetError> {
        let mut address: LibcSocketAddress = LibcSocketAddress::empty();

        debug!("libc::accept(): sockfd={sockfd:?}");

        let raw = i32_to_raw(sockfd);
        let new_sockfd: i32 = block(sockfd, PLATFORM_POLLIN, wait, || {
            let result = unsafe { raw_accept(raw, address.as_mut_ptr(), address.length_mut()) };
            if socket_failed(result) {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                let error: NetError = NetError::Errno(errno_to_error_code(errno));
                if !error.is_would_block() {
                    error!("libc::accept(): failed with errno={errno:?}");
                }
                return Err(error);
            }
            Ok(raw_to_i32(result))
        })?;
        match SocketAddress::try_from(&address) {
            Ok(addr) => Ok((new_sockfd, addr)),
            Err(e) => {
                // The guest cannot get the accepted socket, so close it instead of leaking it.
                error!("libc::accept(): {e:?} (sockfd={sockfd:?})");
                let _ = self.close(new_sockfd);
                Err(NetError::Errno(e.code))
            },
        }
    }

    /// Shuts down part of a full-duplex connection.
    pub fn shutdown(&self, sockfd: i32, how: Shutdown) -> Result<(), NetError> {
        let how: LibcShutdownReason = LibcShutdownReason::from(how);

        debug!("libc::shutdown(): sockfd={sockfd:?}, how={:?}", how.inner());

        let raw = i32_to_raw(sockfd);
        let result = unsafe { raw_shutdown(raw, how.inner()) };

        match result {
            0 => Ok(()),
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::shutdown(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            ret => unreachable!("libc::shutdown() returned invalid value {ret:?}"),
        }
    }

    /// Closes a socket file descriptor.
    pub fn close(&self, sockfd: i32) -> Result<(), NetError> {
        debug!("libc::close(): sockfd={sockfd:?}");

        let raw = i32_to_raw(sockfd);
        match unsafe { close_socket(raw) } {
            0 => Ok(()),
            -1 => {
                let errno: i32 = last_socket_error();
                if is_interrupted(errno) {
                    return Err(NetError::Interrupted);
                }
                error!("libc::close(): failed with errno={errno:?}");
                let error: ErrorCode = errno_to_error_code(errno);
                Err(NetError::Errno(error))
            },
            ret => unreachable!("libc::close() returned invalid value {ret:?}"),
        }
    }

    /// Reads the integer option `name` of the socket level of a socket.
    pub(crate) fn socket_option(&self, sockfd: i32, name: libc::c_int) -> Result<i32, NetError> {
        self.int_option(sockfd, (SOL_SOCKET, name))
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
