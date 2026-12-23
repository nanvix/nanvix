// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

#![allow(non_camel_case_types)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    ffi::{
        c_int,
        c_void,
    },
    signal::sigevent,
    sys_types::{
        c_ssize_t,
        off_t,
        size_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// `aio_cancel()` canceled the operations.
pub const AIO_CANCELED: c_int = 0;

/// `aio_cancel()` could not cancel an operation in progress.
pub const AIO_NOTCANCELED: c_int = 1;

/// `aio_cancel()` found no operation in progress.
pub const AIO_ALLDONE: c_int = 2;

/// `lio_listio()` queues a read.
pub const LIO_READ: c_int = 0;

/// `lio_listio()` queues a write.
pub const LIO_WRITE: c_int = 1;

/// `lio_listio()` skips the control block.
pub const LIO_NOP: c_int = 2;

/// `lio_listio()` waits until the operations completed.
pub const LIO_WAIT: c_int = 0;

/// `lio_listio()` returns once the operations are queued.
pub const LIO_NOWAIT: c_int = 1;

//==================================================================================================
// Structures
//==================================================================================================

/// Control block of an asynchronous I/O operation.
///
/// The C library keeps the status of the operation in the members whose names start with two
/// underscores, which are private to it.
#[repr(C)]
pub struct aiocb {
    /// File descriptor.
    pub aio_fildes: c_int,
    /// Operation for `lio_listio()`.
    pub aio_lio_opcode: c_int,
    /// File offset.
    pub aio_offset: off_t,
    /// Location of the buffer.
    pub aio_buf: *mut c_void,
    /// Length of the transfer, in bytes.
    pub aio_nbytes: size_t,
    /// Request priority offset.
    pub aio_reqprio: c_int,
    /// Notification of the completion.
    pub aio_sigevent: sigevent,
    /// Progress of the operation.
    pub __state: c_int,
    /// Error status of the operation.
    pub __error_code: c_int,
    /// Return status of the operation.
    pub __return_value: c_ssize_t,
}
