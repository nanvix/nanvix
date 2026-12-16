// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host sockets in use by concurrent calls.
//!
//! A server that runs socket calls for its clients on threads of its own, such as the network
//! daemon, names host sockets by their descriptors. A [`SocketTable`] records the sockets that the
//! server opened, with information of its own on each, from their creation until their final
//! close. A call on a descriptor that is not in the table fails with `EBADF`, which keeps the
//! clients away from the descriptors that the server did not open, and from a descriptor that the
//! host reuses after the server closed it.
//!
//! Every call pins its socket with [`SocketTable::pin`] until it returns, so the host cannot hand
//! the descriptor out to another socket while the call is in flight, and waits with the
//! [`Cancellation`] of the socket (see [`PinnedSocket::cancellation`]). Closing a pinned socket
//! removes it from the table at once and cancels the calls in flight on it, for good: the waits in
//! progress end at once, and the calls that were about to wait do not. These calls then fail with
//! `EBADF`, whatever the host reported for them, and the last of them closes the descriptor.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    cancel::Cancellation,
    error::NetError,
    NetBackend,
};
use ::log::{
    error,
    warn,
};
use ::std::{
    collections::HashMap,
    sync::{
        Arc,
        Mutex,
        MutexGuard,
        PoisonError,
    },
};
use ::sys::error::ErrorCode;
use ::syscall::sys::socket::SocketAddress;

//==================================================================================================
// SocketTable
//==================================================================================================

/// A socket in the table.
struct Entry<T> {
    /// Information that the server recorded with the socket.
    info: T,
    /// Number of calls in flight that pinned the socket.
    pins: usize,
    /// Whether the server closed the socket while it was pinned.
    closed: bool,
    /// Cancellation of the waits of the calls on the socket.
    cancellation: Arc<Cancellation>,
}

/// Host sockets that a server opened, by descriptor, with information of type `T` on each.
pub struct SocketTable<T> {
    /// Sockets by descriptor.
    entries: Mutex<HashMap<i32, Entry<T>>>,
}

impl<T> Default for SocketTable<T> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
        }
    }
}

impl<T: Copy> SocketTable<T> {
    ///
    /// # Description
    ///
    /// Records the socket of the descriptor `fd`, which the host has just created, with the
    /// information `info`.
    ///
    pub fn insert(&self, fd: i32, info: T) {
        let entry: Entry<T> = Entry {
            info,
            pins: 0,
            closed: false,
            cancellation: Arc::new(Cancellation::new()),
        };
        // Sockets leave the table before their descriptor is closed, and the host does not hand out
        // a descriptor that is still open, so a new socket never replaces another one.
        if self.entries().insert(fd, entry).is_some() {
            warn!("insert(): replaced a stale socket (fd={fd})");
        }
    }

    ///
    /// # Description
    ///
    /// Pins the open socket of the descriptor `fd` for a call on that descriptor. Until the
    /// returned guard is dropped, the descriptor stays open, even if the server closes the socket;
    /// `backend` closes it then.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadFile`]: `fd` does not name an open socket of the table.
    ///
    pub fn pin<'a>(
        &'a self,
        backend: &'a NetBackend,
        fd: i32,
    ) -> Result<PinnedSocket<'a, T>, ErrorCode> {
        match self.entries().get_mut(&fd) {
            Some(entry) if !entry.closed => {
                entry.pins += 1;
                Ok(PinnedSocket {
                    table: self,
                    backend,
                    fd,
                    info: entry.info,
                    cancellation: Arc::clone(&entry.cancellation),
                })
            },
            _ => Err(ErrorCode::BadFile),
        }
    }

    ///
    /// # Description
    ///
    /// Closes the socket of the descriptor `fd`, which leaves the table at once. If no call is in
    /// flight on the socket, `backend` closes the descriptor now. Otherwise, it cancels the calls
    /// in flight, so that they return promptly, and the last of them closes the descriptor when it
    /// releases the socket.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::BadFile`]: `fd` does not name an open socket of the table.
    /// - Any error of [`NetBackend::close`].
    ///
    pub fn close(&self, backend: &NetBackend, fd: i32) -> Result<(), NetError> {
        let mut entries: MutexGuard<'_, HashMap<i32, Entry<T>>> = self.entries();
        match entries.get_mut(&fd) {
            Some(entry) if !entry.closed && entry.pins > 0 => {
                entry.closed = true;
                // If the waits cannot be woken up now, they still end within a second, when they
                // check the cancellation again, so the close succeeds all the same.
                if let Err(error) = entry.cancellation.cancel() {
                    error!("close(): failed to wake up calls (fd={fd}, error={error:?})");
                }
                Ok(())
            },
            Some(entry) if !entry.closed => {
                entries.remove(&fd);
                drop(entries);
                backend.close(fd)
            },
            _ => Err(NetError::Errno(ErrorCode::BadFile)),
        }
    }
}

impl<T> SocketTable<T> {
    /// Releases a pin of a socket once its call returned. If the server closed the socket, the
    /// last pin closes its descriptor.
    fn unpin(&self, backend: &NetBackend, fd: i32) {
        let mut entries: MutexGuard<'_, HashMap<i32, Entry<T>>> = self.entries();
        let Some(entry) = entries.get_mut(&fd) else {
            error!("unpin(): socket is not in the table (fd={fd})");
            return;
        };
        entry.pins = entry.pins.saturating_sub(1);
        if !entry.closed || entry.pins > 0 {
            return;
        }
        entries.remove(&fd);
        drop(entries);
        if let Err(error) = backend.close(fd) {
            error!("unpin(): failed to close socket (fd={fd}, error={error:?})");
        }
    }

    /// Locks the sockets.
    fn entries(&self) -> MutexGuard<'_, HashMap<i32, Entry<T>>> {
        // Every update leaves the table consistent before it can panic, so the sockets that a
        // panicking thread left behind are still valid.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

//==================================================================================================
// PinnedSocket
//==================================================================================================

/// A socket that a call pinned with [`SocketTable::pin`]. Its descriptor stays open until the
/// guard is dropped, which must happen only once the call returned: if the server closed the
/// socket meanwhile, dropping the guard closes the descriptor if no other call is in flight.
pub struct PinnedSocket<'a, T> {
    /// Table that holds the socket.
    table: &'a SocketTable<T>,
    /// Backend that closes the descriptor when the server closed the socket.
    backend: &'a NetBackend,
    /// Descriptor of the socket.
    fd: i32,
    /// Information that the server recorded with the socket.
    info: T,
    /// Cancellation of the waits of the calls on the socket.
    cancellation: Arc<Cancellation>,
}

impl<T: Copy> PinnedSocket<'_, T> {
    /// Returns the descriptor of the socket.
    pub fn fd(&self) -> i32 {
        self.fd
    }

    /// Returns the information that the server recorded with the socket.
    pub fn info(&self) -> T {
        self.info
    }

    /// Returns the cancellation with which the call waits, which closing the socket cancels.
    pub fn cancellation(&self) -> &Cancellation {
        &self.cancellation
    }

    /// Returns whether the server closed the socket since it was pinned.
    pub fn is_closed(&self) -> bool {
        self.table
            .entries()
            .get(&self.fd)
            .is_none_or(|entry| entry.closed)
    }

    ///
    /// # Description
    ///
    /// Completes a call on the socket with the `result` that the host reported for it, unless the
    /// server closed the socket while the call was in flight: then the call fails with `EBADF`,
    /// whether it was cancelled (`ECANCELED`) or completed meanwhile. For an `accept()`, whose
    /// result owns a descriptor, use [`PinnedSocket::complete_accept`] instead.
    ///
    pub fn complete<R>(&self, result: Result<R, NetError>) -> Result<R, NetError> {
        if self.is_closed() {
            return Err(NetError::Errno(ErrorCode::BadFile));
        }
        result
    }

    ///
    /// # Description
    ///
    /// Completes an `accept()` on the socket with the `result` that the host reported for it, as
    /// [`PinnedSocket::complete`] does. If the server closed the socket while the call was in
    /// flight, the call fails with `EBADF`, and the connection that it accepted meanwhile, if any,
    /// is closed, since no one takes it.
    ///
    pub fn complete_accept(
        &self,
        result: Result<(i32, SocketAddress), NetError>,
    ) -> Result<(i32, SocketAddress), NetError> {
        if !self.is_closed() {
            return result;
        }
        if let Ok((fd, _)) = result {
            if let Err(error) = self.backend.close(fd) {
                error!("complete_accept(): failed to close socket (fd={fd}, error={error:?})");
            }
        }
        Err(NetError::Errno(ErrorCode::BadFile))
    }
}

impl<T> Drop for PinnedSocket<'_, T> {
    fn drop(&mut self) {
        self.table.unpin(self.backend, self.fd);
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod test;
