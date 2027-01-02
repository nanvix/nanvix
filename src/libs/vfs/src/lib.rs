// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Virtual file system for Nanvix guest applications.
//!
//! This crate provides the unified VFS layer that manages mount points,
//! path resolution, file descriptors, and routes operations to concrete
//! filesystem backends (currently FAT32, extensible to ext4, NTFS, etc.).
//!
//! # Usage
//!
//! ## Initialization
//!
//! ```ignore
//! // Initialize the VFS.
//! vfs::init()?;
//!
//! // Create a 1MB FAT mount at /data.
//! vfs::create_mount("/data", 1024 * 1024)?;
//! ```
//!
//! ## File Operations
//!
//! ```ignore
//! use vfs::OpenOptions;
//!
//! // Create and write a file.
//! let mut file = OpenOptions::new()
//!     .write(true)
//!     .create(true)
//!     .open("/data/hello.txt")?;
//! file.write(b"Hello, nanvix!")?;
//! file.flush()?;
//! drop(file);
//!
//! // Read the file back.
//! let mut file = vfs::open("/data/hello.txt")?;
//! let content = file.read_to_vec()?;
//! ```
//!
//! ## POSIX FD Operations (for system call interposition)
//!
//! ```ignore
//! let fd = vfs::fd::vfs_open("/data/hello.txt", 0)?;
//! let mut buf = [0u8; 256];
//! let n = vfs::fd::vfs_read(fd, &mut buf)?;
//! vfs::fd::vfs_close(fd)?;
//! ```

#![cfg_attr(not(feature = "std"), no_std)]

//==================================================================================================
// External Crate Imports
//==================================================================================================

extern crate alloc;

//==================================================================================================
// Modules
//==================================================================================================

/// Backend-neutral descriptor handle types.
mod descriptor;

/// Synthetic device namespace.
mod devfs;

/// Process-independent filesystem operations.
mod filesystem;

/// Statically allocated identifiers for synthetic filesystem metadata.
pub mod identifiers;

/// Identities of the named files that are open.
mod identity;

/// Process-aware file opening options.
mod open_options;

/// Per-process descriptor and working-directory state.
mod process;

/// File descriptor table and POSIX-compatible FD operations.
pub mod fd;

/// High-level file handle and OpenOptions builder.
pub mod file;

/// Files, owners, and table of the `flock()` locks.
pub mod flock;

/// Terminal line discipline backing the vfsd console device and the pseudo-terminal slaves.
pub mod line_discipline;

/// Mount table and path resolution.
pub mod mount;

/// Namespace of POSIX message queues.
pub mod mqueue;

/// Bound on the requests that the VFS daemon parks.
pub mod parking;

/// Resolved VFS paths.
pub mod path;

/// In-memory pipe buffers for POSIX unnamed pipes.
pub mod pipe;

/// Pseudo-terminal pairs.
pub mod pty;

/// Record locks of `fcntl()`.
pub mod record_lock;

/// Namespace of POSIX named semaphores.
pub mod semaphore;

/// Namespace of POSIX shared-memory objects.
pub mod shm;

/// Global VFS state management.
pub mod state;

/// Wall-clock helper shared across backends.
mod time;

//==================================================================================================
// Public Re-exports
//==================================================================================================

pub use crate::{
    file::{
        chdir,
        cwd,
        file_raw_region,
        mkdir,
        normalize,
        open,
        read_dir,
        rename,
        rmdir,
        stat,
        unlink,
        DirEntry,
        File,
        OpenOptions,
        Stat,
    },
    state::{
        create_mount,
        init,
        is_initialized,
        mount_image,
        unmount,
        MAX_FAT_SIZE,
        MIN_FAT_SIZE,
    },
};

pub use ::fat32::Fat32Error;

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
