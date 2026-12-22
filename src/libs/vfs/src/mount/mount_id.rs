// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mount identifiers.

//==================================================================================================
// Structures
//==================================================================================================

/// Identifier of a mount of a [`Vfs`](super::Vfs).
///
/// [`Vfs::add_mount()`](super::Vfs::add_mount) assigns a new identifier to each mount that it adds,
/// and never assigns it again, even once the mount is removed. Unlike the position of a mount in
/// the mount table, which changes as mounts are added and removed, an identifier therefore never
/// names another mount: a path resolution that names its mount by identifier either still reaches
/// that mount, or finds it gone.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) struct MountId(u64);

//==================================================================================================
// Implementations
//==================================================================================================

impl MountId {
    /// Creates the identifier that has the given value.
    ///
    /// Only the mount table creates identifiers, see [`Vfs::add_mount()`](super::Vfs::add_mount).
    ///
    /// # Parameters
    ///
    /// - `value`: The value of the identifier.
    pub(super) const fn new(value: u64) -> Self {
        Self(value)
    }
}
