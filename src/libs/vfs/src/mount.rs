// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mount table and path resolution.

//==================================================================================================
// Modules
//==================================================================================================

mod metadata_cache;
mod mount_id;
mod mount_point;
mod path_cache;
mod vfs;

//==================================================================================================
// Re-Exports
//==================================================================================================

pub(crate) use self::{
    mount_id::MountId,
    vfs::normalize_anchored,
};
pub use self::{
    mount_point::Mount,
    vfs::Vfs,
};
