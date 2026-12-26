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
        i32_to_raw,
        is_interrupted,
        last_socket_error,
        raw_at_mark,
        raw_recv,
        raw_recvfrom,
        raw_send,
        raw_sendto,
        MAX_IO_LEN,
        PLATFORM_POLLIN,
        PLATFORM_POLLMARK,
        PLATFORM_POLLOUT,
        SOCK_STREAM,
        SO_TYPE,
    },
    types::{
        LibcMessageFlags,
        LibcSocketAddress,
    },
    NetBackend,
};
use ::log::{
    debug,
    error,
};
use ::sys::error::{
    errno_to_error_code,
    ErrorCode,
};
use ::sysapi::netinet_in::message_flags::{
    MSG_DONTWAIT,
    MSG_OOB,
    MSG_PEEK,
    MSG_WAITALL,
};
use ::syscall::sys::socket::SocketAddress;

//==================================================================================================
// I/O Operations
//==================================================================================================

impl NetBackend {
    /// Sends data on a connected socket.
    ///
    /// Returns the number of bytes sent. As a blocking send does, waits until all of them are
    /// sent, unless `wait` is `None`, which sends what fits at once and fails with a would-block
    /// error if nothing does, or until `wait` is cancelled, which fails the call with `ECANCELED`,
    /// or its timeout expires, which fails it with `EAGAIN` (see [`crate::cancel`]). An error after
    /// some bytes were sent returns the count sent so far.
    pub fn send(
        &self,
        sockfd: i32,
        buf: &[u8],
        count: usize,
        flags: i32,
        wait: Option<&Cancellation>,
    ) -> Result<isize, NetError> {
        // Validate that count does not exceed buffer length to prevent out-of-bounds reads.
        if count > buf.len() {
            error!("send(): count ({count}) exceeds buffer length ({})", buf.len());
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        // On Windows, Winsock send() takes a c_int length; reject oversized counts.
        // On Unix MAX_IO_LEN is usize::MAX so the comparison is trivially false;
        // allow the lint so the check stays for Windows.
        #[allow(clippy::absurd_extreme_comparisons)]
        if count > MAX_IO_LEN {
            error!("send(): count ({count}) exceeds platform maximum ({MAX_IO_LEN})");
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        let flags: LibcMessageFlags =
            LibcMessageFlags::try_from_nanvix(flags).map_err(|e| NetError::Errno(e.code))?;

        debug!("libc::send(): sockfd={sockfd:?}, count={count:?}, flags={:?}", flags.inner());

        let raw = i32_to_raw(sockfd);
        let result: Result<isize, NetError> = send_all(sockfd, count, wait, |sent| {
            let data: &[u8] = &buf[sent..count];
            match unsafe { raw_send(raw, data.as_ptr(), data.len(), flags.inner()) } {
                result if result >= 0 => Ok(result as usize),
                _ => Err(last_error("libc::send()")),
            }
        });
        debug!("libc::send(): result={result:?}");
        result
    }

    /// Receives data from a connected socket.
    ///
    /// Returns the number of bytes received. As a blocking receive does, waits until data arrives,
    /// unless `wait` is `None`, which fails the call with a would-block error, or until `wait` is
    /// cancelled, which fails it with `ECANCELED`, or its timeout expires, which fails it with
    /// `EAGAIN` (see [`crate::cancel`]). The message flags behave as on Linux, but `MSG_PEEK` with
    /// `MSG_WAITALL` fails, as on Windows.
    pub fn recv(
        &self,
        sockfd: i32,
        buf: &mut [u8],
        count: usize,
        flags: i32,
        wait: Option<&Cancellation>,
    ) -> Result<isize, NetError> {
        self.recv_part(sockfd, buf, count, flags, false, wait)
            .map(|(received, _)| received)
    }

    /// Receives as [`NetBackend::recv`] does, and also tells whether the guest, which waits for the
    /// rest of a receive with `MSG_WAITALL` itself, may receive more with a call that continues
    /// this one (`continues`). See [`NetBackend::receive`].
    pub fn recv_part(
        &self,
        sockfd: i32,
        buf: &mut [u8],
        count: usize,
        flags: i32,
        continues: bool,
        wait: Option<&Cancellation>,
    ) -> Result<(isize, bool), NetError> {
        // Validate that count does not exceed buffer length to prevent out-of-bounds writes.
        if count > buf.len() {
            error!("recv(): count ({count}) exceeds buffer length ({})", buf.len());
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        // On Windows, Winsock recv() takes a c_int length; reject oversized counts.
        // On Unix MAX_IO_LEN is usize::MAX so the comparison is trivially false;
        // allow the lint so the check stays for Windows.
        #[allow(clippy::absurd_extreme_comparisons)]
        if count > MAX_IO_LEN {
            error!("recv(): count ({count}) exceeds platform maximum ({MAX_IO_LEN})");
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        debug!("libc::recv(): sockfd={sockfd:?}, len={count:?}, flags={flags:?}");

        let raw = i32_to_raw(sockfd);
        let result: Result<(isize, bool), NetError> = self
            .receive(sockfd, count, flags, continues.then_some(()), wait, |received, flags| {
                let data: &mut [u8] = &mut buf[received..count];
                let mut ancillary: bool = false;
                match unsafe {
                    raw_recv(raw, data.as_mut_ptr(), data.len(), flags.inner(), &mut ancillary)
                } {
                    result if result >= 0 => Ok((result as usize, ancillary, ())),
                    _ => Err(last_error("libc::recv()")),
                }
            })
            .map(|(received, more, ())| (received as isize, more));
        debug!("libc::recv(): result={result:?}");
        result
    }

    /// Sends a datagram on a socket to an explicit destination address.
    ///
    /// Returns the number of bytes sent, and waits as [`NetBackend::send`] does. An IPv6-only
    /// datagram socket fails with `ENETUNREACH` on an IPv4-mapped address, as on Linux, while a
    /// stream socket sends to its peer, whatever the destination, which it ignores.
    pub fn sendto(
        &self,
        sockfd: i32,
        buf: &[u8],
        count: usize,
        flags: i32,
        addr: &SocketAddress,
        wait: Option<&Cancellation>,
    ) -> Result<isize, NetError> {
        // Validate that count does not exceed buffer length to prevent out-of-bounds reads.
        if count > buf.len() {
            error!("sendto(): count ({count}) exceeds buffer length ({})", buf.len());
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        // On Windows, Winsock sendto() takes a c_int length; reject oversized counts.
        // On Unix MAX_IO_LEN is usize::MAX so the comparison is trivially false;
        // allow the lint so the check stays for Windows.
        #[allow(clippy::absurd_extreme_comparisons)]
        if count > MAX_IO_LEN {
            error!("sendto(): count ({count}) exceeds platform maximum ({MAX_IO_LEN})");
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        let flags: LibcMessageFlags =
            LibcMessageFlags::try_from_nanvix(flags).map_err(|e| NetError::Errno(e.code))?;

        let address: LibcSocketAddress =
            LibcSocketAddress::try_from(addr).map_err(|e| NetError::Errno(e.code))?;

        debug!(
            "libc::sendto(): sockfd={sockfd:?}, count={count:?}, flags={:?}, address={addr:?}",
            flags.inner(),
        );

        let raw = i32_to_raw(sockfd);
        let result: Result<isize, NetError> = send_all(sockfd, count, wait, |sent| {
            let data: &[u8] = &buf[sent..count];
            match unsafe {
                raw_sendto(
                    raw,
                    data.as_ptr(),
                    data.len(),
                    flags.inner(),
                    address.as_ptr(),
                    address.length(),
                )
            } {
                result if result >= 0 => Ok(result as usize),
                _ => Err(last_error("libc::sendto()")),
            }
        });
        debug!("libc::sendto(): result={result:?}");
        self.normalize_ipv4_mapped_error(sockfd, addr, ErrorCode::NetworkUnreachable, result)
    }

    /// Receives a datagram on a socket and reports the source address.
    ///
    /// Returns the number of bytes received and the source address, and waits as
    /// [`NetBackend::recv`] does.
    pub fn recvfrom(
        &self,
        sockfd: i32,
        buf: &mut [u8],
        count: usize,
        flags: i32,
        wait: Option<&Cancellation>,
    ) -> Result<(isize, SocketAddress), NetError> {
        self.recvfrom_part(sockfd, buf, count, flags, false, wait)
            .map(|(received, addr, _)| (received, addr))
    }

    /// Receives as [`NetBackend::recvfrom`] does, and tells whether the guest may receive more, as
    /// [`NetBackend::recv_part`] does; a call that continues another one reports no source address
    /// if it receives nothing.
    pub fn recvfrom_part(
        &self,
        sockfd: i32,
        buf: &mut [u8],
        count: usize,
        flags: i32,
        continues: bool,
        wait: Option<&Cancellation>,
    ) -> Result<(isize, SocketAddress, bool), NetError> {
        // Validate that count does not exceed buffer length to prevent out-of-bounds writes.
        if count > buf.len() {
            error!("recvfrom(): count ({count}) exceeds buffer length ({})", buf.len());
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        // On Windows, Winsock recvfrom() takes a c_int length; reject oversized counts.
        // On Unix MAX_IO_LEN is usize::MAX so the comparison is trivially false;
        // allow the lint so the check stays for Windows.
        #[allow(clippy::absurd_extreme_comparisons)]
        if count > MAX_IO_LEN {
            error!("recvfrom(): count ({count}) exceeds platform maximum ({MAX_IO_LEN})");
            return Err(NetError::Errno(ErrorCode::InvalidArgument));
        }

        debug!("libc::recvfrom(): sockfd={sockfd:?}, len={count:?}, flags={flags:?}");

        let raw = i32_to_raw(sockfd);
        let nowhere: Option<SocketAddress> = continues.then_some(SocketAddress::UNSPECIFIED);
        let result: Result<(isize, SocketAddress, bool), NetError> = self
            .receive(sockfd, count, flags, nowhere, wait, |received, flags| {
                let data: &mut [u8] = &mut buf[received..count];
                let mut address: LibcSocketAddress = LibcSocketAddress::empty();
                let mut ancillary: bool = false;
                match unsafe {
                    raw_recvfrom(
                        raw,
                        data.as_mut_ptr(),
                        data.len(),
                        flags.inner(),
                        address.as_mut_ptr(),
                        address.length_mut(),
                        &mut ancillary,
                    )
                } {
                    result if result >= 0 => {
                        let addr: SocketAddress = SocketAddress::try_from(&address)
                            .map_err(|e| NetError::Errno(e.code))?;
                        Ok((result as usize, ancillary, addr))
                    },
                    _ => Err(last_error("libc::recvfrom()")),
                }
            })
            .map(|(received, more, addr)| (received as isize, addr, more));
        debug!("libc::recvfrom(): result={result:?}");
        result
    }

    ///
    /// # Description
    ///
    /// Receives into the first `count` bytes of a buffer from the socket `sockfd` with `receive`,
    /// which receives at the given offset with the given host flags, and also tells whether
    /// ancillary data came with the data, and returns how many bytes arrived, whether the guest
    /// may receive more (see below), and where they came from, for a call with the guest `flags`
    /// and `wait` (see [`crate::cancel`]).
    ///
    /// As on Linux, a call with `MSG_OOB` does not wait, though it still fails at once, without
    /// receiving, if `wait` is cancelled, and one with `MSG_WAITALL` on a stream socket receives
    /// until the buffer is full or the stream ends, or until the urgent mark or the end of data that
    /// came with ancillary data, once some data arrived (receives cross the mark on Windows, so
    /// these do there, and Windows stream sockets carry no ancillary data): the host does not get
    /// `MSG_WAITALL`, which Windows rejects on non-blocking sockets. As on Windows, `MSG_PEEK` with
    /// `MSG_WAITALL` fails with `EOPNOTSUPP`, since a peek leaves its data queued. An error after
    /// some bytes arrived returns the count received so far, with the source of the first bytes.
    ///
    /// A call with `MSG_DONTWAIT` does not wait either, and one with `MSG_WAITALL` that does not
    /// wait leaves the rest to the guest, whose buffer may span several calls: it tells that the
    /// guest may receive more if a call that waits with a larger buffer would go on. The guest then
    /// waits until the socket is readable, and receives more with a call that continues this one,
    /// which stops at the urgent mark before receiving, as a call that waits does once some data
    /// arrived: `continues` then holds the source to report.
    ///
    fn receive<A>(
        &self,
        sockfd: i32,
        count: usize,
        flags: i32,
        continues: Option<A>,
        wait: Option<&Cancellation>,
        mut receive: impl FnMut(usize, &LibcMessageFlags) -> Result<(usize, bool, A), NetError>,
    ) -> Result<(usize, bool, A), NetError> {
        if flags & (MSG_PEEK | MSG_WAITALL) == MSG_PEEK | MSG_WAITALL {
            error!("receive(): MSG_PEEK with MSG_WAITALL is not supported");
            return Err(NetError::Errno(ErrorCode::OperationNotSupportedOnSocket));
        }
        // Windows has no `MSG_DONTWAIT`, nor needs it: every host socket is non-blocking, so a
        // call that does not wait receives once, which fails at once if nothing is queued.
        let host: LibcMessageFlags =
            LibcMessageFlags::try_from_nanvix(flags & !(MSG_WAITALL | MSG_DONTWAIT))
                .map_err(|e| NetError::Errno(e.code))?;
        let wait: Option<&Cancellation> = match wait {
            Some(cancellation) if flags & (MSG_OOB | MSG_DONTWAIT) != 0 => {
                cancellation.check()?;
                None
            },
            wait => wait,
        };
        if let Some(nowhere) = continues {
            if raw_at_mark(i32_to_raw(sockfd)) {
                return Ok((0, false, nowhere));
            }
        }
        let (mut received, ancillary, source): (usize, bool, A) =
            block(sockfd, PLATFORM_POLLIN, wait, || receive(0, &host))?;
        if flags & (MSG_WAITALL | MSG_OOB) != MSG_WAITALL
            || received == 0
            || ancillary
            || self.socket_option(sockfd, SO_TYPE).ok() != Some(SOCK_STREAM)
        {
            return Ok((received, false, source));
        }
        if wait.is_none() {
            return Ok((received, !raw_at_mark(i32_to_raw(sockfd)), source));
        }
        // Urgent data also ends the waits, since it may bring the urgent mark.
        while received < count {
            let more: Result<(usize, bool), NetError> =
                block(sockfd, PLATFORM_POLLIN | PLATFORM_POLLMARK, wait, || {
                    if raw_at_mark(i32_to_raw(sockfd)) {
                        return Ok((0, true));
                    }
                    receive(received, &host).map(|(more, ancillary, _)| (more, ancillary))
                });
            match more {
                Ok((more, end)) => {
                    received += more;
                    if more == 0 || end {
                        break;
                    }
                },
                Err(error) => {
                    debug!("receive(): stopped after {received} bytes ({error:?})");
                    break;
                },
            }
        }
        Ok((received, false, source))
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Sends the first `count` bytes of a buffer on the socket `sockfd` with `send`, which sends from
/// the offset that it gets and returns how many bytes it sent, until all of them are sent, unless
/// `wait` is `None` (see [`crate::cancel`]). An error after some bytes were sent returns the count
/// sent so far: the next call reports it, as on the host. A datagram is sent whole at once.
fn send_all(
    sockfd: i32,
    count: usize,
    wait: Option<&Cancellation>,
    mut send: impl FnMut(usize) -> Result<usize, NetError>,
) -> Result<isize, NetError> {
    let mut sent: usize = 0;
    loop {
        match block(sockfd, PLATFORM_POLLOUT, wait, || send(sent)) {
            Ok(more) if more > 0 && sent + more < count && wait.is_some() => sent += more,
            Ok(more) => return Ok((sent + more) as isize),
            Err(error) if sent > 0 => {
                debug!("send_all(): stopped after {sent} bytes ({error:?})");
                return Ok(sent as isize);
            },
            Err(error) => return Err(error),
        }
    }
}

/// Returns the error of the host call `call` that just failed, which it logs, unless the call would
/// block.
fn last_error(call: &str) -> NetError {
    let errno: i32 = last_socket_error();
    if is_interrupted(errno) {
        return NetError::Interrupted;
    }
    let error: NetError = NetError::Errno(errno_to_error_code(errno));
    if !error.is_would_block() {
        error!("{call}: failed with errno={errno:?}");
    }
    error
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
