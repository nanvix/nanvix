// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

mod creat;
mod fadvise;
mod fallocate;
mod fcntl;
mod open;
mod openat;
mod record_lock;
mod rename;
mod renameat;
mod unlinkat;

//==================================================================================================
// Exports
//==================================================================================================

pub use self::{
    creat::creat,
    fadvise::posix_fadvise,
    fallocate::posix_fallocate,
    fcntl::fcntl,
    open::open,
    openat::openat,
    record_lock::{
        lockf,
        record_lock,
    },
    rename::rename,
    renameat::renameat,
    unlinkat::unlinkat,
};
