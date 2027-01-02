// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! File descriptor range definitions for Nanvix subsystems.

//==================================================================================================
// File Descriptor Ranges
//==================================================================================================

/// Upper bound (exclusive) of the flat per-process descriptor namespace.
///
/// `vfsd` hands out the lowest free descriptor in `[0, MAX_OPEN_FDS)`. Every object — sockets,
/// regular files, pipes, and console streams — draws from this single range, so there is no
/// carved-out sub-range. Once a process exhausts it, allocating a descriptor fails with `EMFILE`.
pub const MAX_OPEN_FDS: i32 = 2048;

/// Number of internal descriptors, which follow the flat namespace, from [`MAX_OPEN_FDS`] up.
///
/// `vfsd` hands them out only to the C library, which holds them for its own use, such as the
/// duplicates of the descriptors of asynchronous I/O requests and of shared mappings of files.
/// Programs cannot allocate them, nor target them with `dup2()` or `dup3()`, and the soft limit on
/// open files does not bound them.
pub const MAX_INTERNAL_FDS: i32 = 2048;

/// Base value of `networkd`'s internal socket descriptor space.
///
/// `networkd` numbers the endpoints it owns by offsetting its host-side descriptors by this base.
/// These numbers are an implementation detail of `networkd` and are never seen by applications:
/// under the flat descriptor namespace, `vfsd` owns each socket's application-visible slot and a
/// socket is allocated the lowest free flat descriptor like any other object. This base only keeps
/// `networkd`'s own descriptor space from clashing with the standard streams it inherits.
pub const SOCKET_FD_BASE: i32 = 2048;
