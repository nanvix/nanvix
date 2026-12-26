// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host directories that the guest sees at directories of the hostfs mount point, and guest paths
//! that it may not access there.

use crate::sandbox::same_name;
use ::hostfs_api::HOSTFS_MOUNT_PATH;
use ::std::{
    ffi::OsStr,
    fmt,
    path::{
        Path,
        PathBuf,
    },
    str::FromStr,
};

//==================================================================================================
// MountAccess
//==================================================================================================

/// Access that a host mount grants the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MountAccess {
    /// The guest may read the mount but not change it.
    ReadOnly,
    /// The guest may read and change the mount, within the permissions of the daemon.
    ReadWrite,
}

impl MountAccess {
    /// Returns whether the access is read-only.
    pub fn is_read_only(self) -> bool {
        self == Self::ReadOnly
    }
}

impl FromStr for MountAccess {
    type Err = InvalidHostMount;

    /// Parses `ro` or `rw`.
    fn from_str(access: &str) -> Result<Self, Self::Err> {
        match access {
            "ro" => Ok(Self::ReadOnly),
            "rw" => Ok(Self::ReadWrite),
            other => Err(InvalidHostMount::Access(other.to_string())),
        }
    }
}

impl fmt::Display for MountAccess {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ReadOnly => "ro",
            Self::ReadWrite => "rw",
        })
    }
}

//==================================================================================================
// HostMount
//==================================================================================================

///
/// # Description
///
/// A host directory that the guest sees at a directory of the hostfs mount point: the mount point
/// itself, or a directory beneath it.
///
/// The guest directory is kept normalized: repeated and trailing separators are dropped, so
/// `/mnt//data/` becomes `/mnt/data`. It has no `.` or `..` component, and no component holds a
/// backslash or a colon, which Windows hosts would take for a separator, or for a drive or a stream.
/// The host directory is kept as given; hostfsd pins it when it starts.
///
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostMount {
    /// Access that the mount grants the guest.
    access: MountAccess,
    /// Host directory that the guest sees.
    host_directory: PathBuf,
    /// Normalized guest directory at which the guest sees it.
    guest_directory: String,
}

impl HostMount {
    /// Textual form of a host mount: its access, its host directory, and its guest directory.
    pub const SYNTAX: &'static str = "<rw|ro> <host-directory> <guest-directory>";

    ///
    /// # Description
    ///
    /// Creates a host mount.
    ///
    /// # Parameters
    ///
    /// - `access`: Access that the mount grants the guest.
    /// - `host_directory`: Host directory that the guest sees.
    /// - `guest_directory`: Absolute guest directory at which the guest sees it.
    ///
    /// # Returns
    ///
    /// The host mount, with its guest directory normalized.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidHostMount::GuestDirectory`] if `guest_directory` is not the hostfs mount
    /// point or a directory beneath it, or if it has a `.` or `..` component, a backslash, or a
    /// colon.
    ///
    pub fn new(
        access: MountAccess,
        host_directory: PathBuf,
        guest_directory: &str,
    ) -> Result<Self, InvalidHostMount> {
        Ok(Self {
            access,
            host_directory,
            guest_directory: normalize_guest_directory(guest_directory)?,
        })
    }

    ///
    /// # Description
    ///
    /// Creates a host mount at the hostfs mount point itself.
    ///
    /// # Parameters
    ///
    /// - `access`: Access that the mount grants the guest.
    /// - `host_directory`: Host directory that the guest sees.
    ///
    /// # Returns
    ///
    /// The host mount.
    ///
    pub fn at_mount_point(access: MountAccess, host_directory: PathBuf) -> Self {
        Self {
            access,
            host_directory,
            guest_directory: HOSTFS_MOUNT_PATH.to_string(),
        }
    }

    ///
    /// # Description
    ///
    /// Parses a host mount of the form [`HostMount::SYNTAX`].
    ///
    /// # Parameters
    ///
    /// - `access`: `ro` or `rw`.
    /// - `host_directory`: Host directory that the guest sees.
    /// - `guest_directory`: Absolute guest directory at which the guest sees it.
    ///
    /// # Returns
    ///
    /// The host mount.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidHostMount::Access`] if `access` is neither `ro` nor `rw`, or the errors of
    /// [`HostMount::new`].
    ///
    pub fn parse(
        access: &str,
        host_directory: &str,
        guest_directory: &str,
    ) -> Result<Self, InvalidHostMount> {
        Self::new(access.parse()?, PathBuf::from(host_directory), guest_directory)
    }

    /// Returns the access that the mount grants the guest.
    pub fn access(&self) -> MountAccess {
        self.access
    }

    /// Returns the host directory that the guest sees.
    pub fn host_directory(&self) -> &Path {
        &self.host_directory
    }

    /// Returns the normalized guest directory at which the guest sees the host directory.
    pub fn guest_directory(&self) -> &str {
        &self.guest_directory
    }

    ///
    /// # Description
    ///
    /// Returns whether two host mounts have the same guest directory, whose names compare as
    /// hostfsd compares the names of entries: byte for byte on Linux, and without case on Windows.
    ///
    /// # Parameters
    ///
    /// - `other`: The other host mount.
    ///
    /// # Returns
    ///
    /// Whether the guest directories of both host mounts are the same directory.
    ///
    pub fn shares_guest_directory(&self, other: &Self) -> bool {
        self.target().count() == other.target().count()
            && self
                .target()
                .zip(other.target())
                .all(|(name, other)| same_name(OsStr::new(name), OsStr::new(other)))
    }

    /// Returns the components of the guest directory below the hostfs mount point, outermost first.
    pub(crate) fn target(&self) -> impl Iterator<Item = &str> {
        components(&self.guest_directory)
    }
}

//==================================================================================================
// DeniedPath
//==================================================================================================

///
/// # Description
///
/// A guest path that hostfsd denies: the hostfs mount point, or a path beneath it. The listing of
/// the directory that holds it shows its name and its type, but every access to it, or to a path
/// beneath it, fails with `EACCES`, except to the host mounts beneath it, which carve allowed
/// subtrees out of it.
///
/// The path is kept normalized as the guest directory of a [`HostMount`] is.
///
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeniedPath {
    /// Normalized guest path.
    guest_path: String,
}

impl DeniedPath {
    ///
    /// # Description
    ///
    /// Parses a denied path.
    ///
    /// # Parameters
    ///
    /// - `guest_path`: Absolute guest path to deny.
    ///
    /// # Returns
    ///
    /// The denied path, normalized.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidHostMount::DeniedPath`] if `guest_path` is not the hostfs mount point or a
    /// path beneath it, or if it has a `.` or `..` component, a backslash, or a colon.
    ///
    pub fn new(guest_path: &str) -> Result<Self, InvalidHostMount> {
        let normalized: String = normalize_guest_directory(guest_path)
            .map_err(|_| InvalidHostMount::DeniedPath(guest_path.to_string()))?;
        Ok(Self {
            guest_path: normalized,
        })
    }

    /// Returns the normalized guest path.
    pub fn guest_path(&self) -> &str {
        &self.guest_path
    }

    ///
    /// # Description
    ///
    /// Checks that one of `mounts` serves the path or a path beneath it: that the guest directory of
    /// one of them is the path, one of its ancestors, or one of its descendants. Names compare as
    /// hostfsd compares the names of entries.
    ///
    /// # Parameters
    ///
    /// - `mounts`: The host mounts of the namespace that the path belongs to.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidHostMount::UnmappedDeniedPath`] otherwise: no host entry would give the
    /// path a type, and no listing would show it.
    ///
    pub fn check(&self, mounts: &[HostMount]) -> Result<(), InvalidHostMount> {
        let nested = |mount: &HostMount| {
            self.target()
                .zip(mount.target())
                .all(|(name, other)| same_name(OsStr::new(name), OsStr::new(other)))
        };
        if !mounts.iter().any(nested) {
            return Err(InvalidHostMount::UnmappedDeniedPath(self.guest_path.clone()));
        }
        Ok(())
    }

    /// Returns the components of the path below the hostfs mount point, outermost first.
    pub(crate) fn target(&self) -> impl Iterator<Item = &str> {
        components(&self.guest_path)
    }
}

//==================================================================================================
// InvalidHostMount
//==================================================================================================

/// Error returned when a host mount is not of the form [`HostMount::SYNTAX`], or when a denied path
/// is invalid.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidHostMount {
    /// The access, verbatim, is neither `ro` nor `rw`.
    Access(String),
    /// The guest directory, verbatim, is not a valid guest directory of a host mount.
    GuestDirectory(String),
    /// The denied path, verbatim, is not a valid guest path.
    DeniedPath(String),
    /// The denied path, normalized, is neither in nor above a host mount.
    UnmappedDeniedPath(String),
}

impl fmt::Display for InvalidHostMount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Access(access) => {
                write!(f, "invalid host mount access (expected ro or rw): {access}")
            },
            Self::GuestDirectory(directory) => write!(
                f,
                "invalid guest directory (expected {HOSTFS_MOUNT_PATH} or an absolute directory \
                 beneath it, without . or .. components, backslashes, or colons): {directory}"
            ),
            Self::DeniedPath(path) => write!(
                f,
                "invalid denied path (expected {HOSTFS_MOUNT_PATH} or an absolute path beneath \
                 it, without . or .. components, backslashes, or colons): {path}"
            ),
            Self::UnmappedDeniedPath(path) => {
                write!(f, "denied path neither in nor above a host mount: {path}")
            },
        }
    }
}

impl ::std::error::Error for InvalidHostMount {}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Normalizes the guest directory of a host mount, or rejects it.
fn normalize_guest_directory(directory: &str) -> Result<String, InvalidHostMount> {
    let invalid = || InvalidHostMount::GuestDirectory(directory.to_string());
    let suffix: &str = directory
        .strip_prefix(HOSTFS_MOUNT_PATH)
        .ok_or_else(invalid)?;
    if !suffix.is_empty() && !suffix.starts_with('/') {
        return Err(invalid());
    }
    let mut normalized: String = String::from(HOSTFS_MOUNT_PATH);
    for component in suffix.split('/').filter(|component| !component.is_empty()) {
        if matches!(component, "." | "..") || component.contains(['\\', ':', '\0']) {
            return Err(invalid());
        }
        normalized.push('/');
        normalized.push_str(component);
    }
    Ok(normalized)
}

/// Returns the components of a normalized guest path below the hostfs mount point, outermost first.
fn components(path: &str) -> impl Iterator<Item = &str> {
    path[HOSTFS_MOUNT_PATH.len()..]
        .split('/')
        .filter(|component| !component.is_empty())
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
