// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Re-exports
//==================================================================================================

// Re-export constants that socket2 expects to find directly in sys module.
pub use crate::{
    netinet::in_::bindings::{
        ipproto::IPPROTO_IPV6,
        IPV6_RECVHOPLIMIT,
        IP_HDRINCL,
    },
    sys::socket::{
        SOCK_RAW,
        SOCK_SEQPACKET,
    },
};

//==================================================================================================
// Modules
//==================================================================================================

/// Advisory file locks of `flock()`, which the VFS daemon keeps.
pub mod file;

/// Device control operations.
pub mod ioctl;

/// Memory management operations.
pub mod mman;

/// Mount/umount operations.
pub mod mount;

/// Resource limits.
pub mod resource;

/// Synchronous I/O multiplexing.
pub mod select;

/// Sockets.
pub mod socket;

/// File status.
pub mod stat;

/// File-system information.
pub mod statvfs;

/// Time types.
pub mod time;

/// File access and modification times structure.
pub mod times;

/// Vector I/O operations.
pub mod uio;

/// Definitions for UNIX domain sockets.
pub mod un;

/// System name structure.
pub mod utsname;
