// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Submodules
//==================================================================================================

pub(crate) mod flock;
mod hostfs_handlers;
mod long;
mod mount_handler;
pub(crate) mod mqueue;
pub(crate) mod pipe;
mod poll;
mod readwrite;
pub(crate) mod record_lock;
pub(crate) mod semaphore;
pub(crate) mod shm;
mod short;

//==================================================================================================
// Re-exports
//==================================================================================================

pub(crate) use hostfs_handlers::*;
pub(crate) use long::*;
pub(crate) use mount_handler::*;
pub(crate) use poll::*;
pub(crate) use readwrite::*;
pub(crate) use short::*;
