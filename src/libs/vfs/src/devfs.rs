// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Synthetic `/dev` namespace.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    filesystem::{
        DirEntry,
        Stat,
    },
    identifiers::{
        pts_inode,
        DevFsCharacterDeviceId,
        DevFsInodeId,
        FilesystemDeviceId,
    },
    mount::normalize_anchored,
    path::AnchoredPath,
    pty,
};
use ::alloc::{
    string::{
        String,
        ToString,
    },
    vec::Vec,
};
use ::fat32::{
    Fat32Error,
    FAT_EPOCH_SECS,
};
use ::sys::pm::{
    GroupIdentifier,
    UserIdentifier,
};
use ::sysapi::{
    ffi::c_int,
    pty::{
        pts_device,
        PTMX_DEVICE,
        PTMX_PATH,
        PTS_DEVICES,
        PTS_PATH,
    },
    sys_stat::{
        file_mode,
        file_type,
        stat as PosixStat,
    },
    sys_types::{
        dev_t,
        gid_t,
        ino_t,
        uid_t,
    },
    time::timespec,
    unistd::{
        STDERR_FILENO,
        STDIN_FILENO,
        STDOUT_FILENO,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Name of the devfs root directory.
const DIRECTORY_NAME: &str = "dev";
/// Absolute path of the devfs root directory.
const DIRECTORY_PATH: &str = "/dev";
/// Absolute prefix for devfs entries.
const DIRECTORY_PREFIX: &str = "/dev/";

/// Preferred I/O block size reported for devfs entries.
const STAT_BLOCK_SIZE: i64 = ::arch::mem::PAGE_SIZE as i64;

/// Stable timestamp used until VFS defines backend-neutral synthetic timestamps.
const STAT_TIMESTAMP_SECS: i64 = FAT_EPOCH_SECS;

/// Name of the null device.
const NULL_NAME: &str = "null";
/// Absolute path of the null device.
const NULL_PATH: &str = "/dev/null";

/// Name of the controlling-terminal device.
const TTY_NAME: &str = "tty";
/// Absolute path of the controlling-terminal device.
const TTY_PATH: &str = "/dev/tty";

/// Name of the console device.
const CONSOLE_NAME: &str = "console";
/// Absolute path of the console device.
const CONSOLE_PATH: &str = "/dev/console";

/// Name of the pseudo-terminal multiplexer.
const PTMX_NAME: &str = "ptmx";

/// Name of the directory of the pseudo-terminal slaves.
const PTS_NAME: &str = "pts";

/// Absolute prefix for the pseudo-terminal slaves.
const PTS_PREFIX: &str = "/dev/pts/";

// The index of every pseudo-terminal pair fits in the minor number of the device of its slave.
const _: () = assert!(pty::PTY_MAX <= PTS_DEVICES);

/// Name of the standard-input alias.
const STDIN_NAME: &str = "stdin";
/// Absolute path of the standard-input alias.
const STDIN_PATH: &str = "/dev/stdin";

/// Name of the standard-output alias.
const STDOUT_NAME: &str = "stdout";
/// Absolute path of the standard-output alias.
const STDOUT_PATH: &str = "/dev/stdout";

/// Name of the standard-error alias.
const STDERR_NAME: &str = "stderr";
/// Absolute path of the standard-error alias.
const STDERR_PATH: &str = "/dev/stderr";

//==================================================================================================
// Structures
//==================================================================================================

/// Metadata for a synthetic device-namespace entry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct DeviceMetadata {
    /// Stable inode identifier.
    inode: ino_t,
    /// Device identifier for a character-special entry.
    special_device: Option<dev_t>,
    /// Whether this entry is a directory.
    is_directory: bool,
}

//==================================================================================================
// Enumerations
//==================================================================================================

/// A path resolved within the synthetic device namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DevicePath {
    /// The synthetic `/dev` directory.
    Directory,
    /// The null device.
    Null,
    /// The calling process's controlling terminal.
    Tty,
    /// The system console.
    Console,
    /// The pseudo-terminal multiplexer, whose every open allocates a pair.
    Ptmx,
    /// The directory of the pseudo-terminal slaves.
    PtsDirectory,
    /// The slave of the pseudo-terminal pair whose index it holds.
    Pts(u32),
    /// An alias for one of the calling process's standard descriptors.
    Alias(DescriptorAlias),
    /// An unknown entry below `/dev`.
    Missing,
}

/// A device-namespace alias for a standard descriptor of the calling process.
///
/// Opening an alias duplicates the descriptor it names, so the result refers to whatever that
/// descriptor currently refers to, including after redirection with `dup2`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DescriptorAlias {
    /// `/dev/stdin`, which names descriptor `0`.
    Stdin,
    /// `/dev/stdout`, which names descriptor `1`.
    Stdout,
    /// `/dev/stderr`, which names descriptor `2`.
    Stderr,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl DescriptorAlias {
    /// Returns the descriptor named by this alias.
    pub(crate) fn fd(self) -> c_int {
        match self {
            DescriptorAlias::Stdin => STDIN_FILENO,
            DescriptorAlias::Stdout => STDOUT_FILENO,
            DescriptorAlias::Stderr => STDERR_FILENO,
        }
    }

    /// Returns the stable inode identifier of this alias.
    fn inode(self) -> DevFsInodeId {
        match self {
            DescriptorAlias::Stdin => DevFsInodeId::Stdin,
            DescriptorAlias::Stdout => DevFsInodeId::Stdout,
            DescriptorAlias::Stderr => DevFsInodeId::Stderr,
        }
    }
}

impl DevicePath {
    /// Returns metadata for an existing namespace entry.
    fn metadata(self) -> Option<DeviceMetadata> {
        match self {
            DevicePath::Directory => Some(DeviceMetadata {
                inode: DevFsInodeId::Directory.into(),
                special_device: None,
                is_directory: true,
            }),
            DevicePath::Null => Some(DeviceMetadata {
                inode: DevFsInodeId::Null.into(),
                special_device: Some(DevFsCharacterDeviceId::Null.into()),
                is_directory: false,
            }),
            DevicePath::Tty => Some(DeviceMetadata {
                inode: DevFsInodeId::Tty.into(),
                special_device: Some(DevFsCharacterDeviceId::Tty.into()),
                is_directory: false,
            }),
            DevicePath::Console => Some(DeviceMetadata {
                inode: DevFsInodeId::Console.into(),
                special_device: Some(DevFsCharacterDeviceId::Console.into()),
                is_directory: false,
            }),
            DevicePath::Ptmx => Some(DeviceMetadata {
                inode: DevFsInodeId::Ptmx.into(),
                special_device: Some(PTMX_DEVICE),
                is_directory: false,
            }),
            DevicePath::PtsDirectory => Some(DeviceMetadata {
                inode: DevFsInodeId::PtsDirectory.into(),
                special_device: None,
                is_directory: true,
            }),
            DevicePath::Pts(index) => Some(DeviceMetadata {
                inode: pts_inode(index),
                special_device: Some(pts_device(index)),
                is_directory: false,
            }),
            // Callers that know the calling process report the named descriptor's metadata
            // instead; this neutral fallback only lets path-based checks treat the alias as an
            // existing non-directory entry.
            DevicePath::Alias(alias) => Some(DeviceMetadata {
                inode: alias.inode().into(),
                special_device: None,
                is_directory: false,
            }),
            DevicePath::Missing => None,
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Resolves raw path provenance in the synthetic device namespace.
pub(crate) fn resolve_anchored(path: AnchoredPath) -> Result<Option<DevicePath>, Fat32Error> {
    let absolute: String = path.into_absolute()?;
    resolve_absolute(&absolute)
}

/// Returns whether an anchored path is owned by the synthetic device namespace.
pub(crate) fn owns(path: AnchoredPath) -> Result<bool, Fat32Error> {
    let absolute: String = path.into_absolute()?;
    match resolve_absolute(&absolute) {
        Ok(path) => Ok(path.is_some()),
        Err(Fat32Error::NotFound | Fat32Error::NotADirectory) => Ok(true),
        Err(error) => Err(error),
    }
}

/// Validates a joined path and classifies its normalized namespace path.
pub(crate) fn resolve_joined(
    joined: &str,
    normalized: &str,
) -> Result<Option<DevicePath>, Fat32Error> {
    validate_components(joined)?;
    Ok(resolve_normalized(normalized))
}

/// Synthesizes backend-neutral metadata for an existing devfs path.
pub(crate) fn stat(path: DevicePath) -> Result<Stat, Fat32Error> {
    let metadata: DeviceMetadata = path.metadata().ok_or(Fat32Error::NotFound)?;
    Ok(Stat::new(
        0,
        metadata.is_directory,
        STAT_TIMESTAMP_SECS,
        STAT_TIMESTAMP_SECS,
        STAT_TIMESTAMP_SECS,
    ))
}

/// Synthesizes POSIX metadata for an existing devfs path.
pub(crate) fn posix_stat(path: DevicePath) -> Result<PosixStat, Fat32Error> {
    let metadata: DeviceMetadata = path.metadata().ok_or(Fat32Error::NotFound)?;
    Ok(build_posix_stat(metadata))
}

/// Synthesizes POSIX metadata for `/dev/null`.
pub(crate) fn null_posix_stat() -> PosixStat {
    build_posix_stat(
        DevicePath::Null
            .metadata()
            .expect("null device has metadata"),
    )
}

/// Synthesizes POSIX metadata for `/dev/tty`.
pub(crate) fn tty_posix_stat() -> PosixStat {
    build_posix_stat(DevicePath::Tty.metadata().expect("tty device has metadata"))
}

/// Synthesizes POSIX metadata for `/dev/console`.
pub(crate) fn console_posix_stat() -> PosixStat {
    build_posix_stat(
        DevicePath::Console
            .metadata()
            .expect("console device has metadata"),
    )
}

/// Builds POSIX metadata for a devfs entry.
fn build_posix_stat(metadata: DeviceMetadata) -> PosixStat {
    let timestamp: timespec = timespec {
        tv_sec: STAT_TIMESTAMP_SECS,
        tv_nsec: 0,
    };
    PosixStat {
        st_dev: FilesystemDeviceId::DevFs.into(),
        st_ino: metadata.inode,
        st_mode: if metadata.is_directory {
            file_type::S_IFDIR | file_mode::S_IRWXU
        } else {
            file_type::S_IFCHR | file_mode::S_IRUSR | file_mode::S_IWUSR
        },
        st_nlink: if metadata.is_directory { 2 } else { 1 },
        st_uid: UserIdentifier::ROOT.as_usize() as uid_t,
        st_gid: GroupIdentifier::ROOT.as_usize() as gid_t,
        st_rdev: metadata.special_device.unwrap_or(0),
        st_size: 0,
        st_blksize: STAT_BLOCK_SIZE,
        st_blocks: 0,
        st_atim: timestamp,
        st_mtim: timestamp,
        st_ctim: timestamp,
    }
}

/// Returns the `/dev` entry injected into the VFS root directory.
pub(crate) fn directory_entry() -> DirEntry {
    DirEntry::new(String::from(DIRECTORY_NAME), DevFsInodeId::Directory.into(), true, 0)
}

/// Reads a directory owned by devfs.
pub(crate) fn read_dir(path: DevicePath) -> Result<Vec<DirEntry>, Fat32Error> {
    match path {
        DevicePath::Directory => Ok(alloc::vec![
            DirEntry::new_character_device(String::from(NULL_NAME), DevFsInodeId::Null.into()),
            DirEntry::new_character_device(String::from(TTY_NAME), DevFsInodeId::Tty.into()),
            DirEntry::new_character_device(
                String::from(CONSOLE_NAME),
                DevFsInodeId::Console.into(),
            ),
            DirEntry::new_character_device(String::from(PTMX_NAME), DevFsInodeId::Ptmx.into()),
            DirEntry::new(String::from(PTS_NAME), DevFsInodeId::PtsDirectory.into(), true, 0),
            DirEntry::new_descriptor_alias(String::from(STDIN_NAME), DevFsInodeId::Stdin.into()),
            DirEntry::new_descriptor_alias(String::from(STDOUT_NAME), DevFsInodeId::Stdout.into()),
            DirEntry::new_descriptor_alias(String::from(STDERR_NAME), DevFsInodeId::Stderr.into()),
        ]),
        DevicePath::PtsDirectory => Ok(pty::slave_indices()
            .into_iter()
            .map(|index| DirEntry::new_character_device(index.to_string(), pts_inode(index)))
            .collect()),
        DevicePath::Null
        | DevicePath::Tty
        | DevicePath::Console
        | DevicePath::Ptmx
        | DevicePath::Pts(_)
        | DevicePath::Alias(_) => Err(Fat32Error::NotADirectory),
        DevicePath::Missing => Err(Fat32Error::NotFound),
    }
}

/// Validates and classifies an absolute namespace path.
fn resolve_absolute(path: &str) -> Result<Option<DevicePath>, Fat32Error> {
    let normalized: String = normalize_anchored(path);
    resolve_joined(path, &normalized)
}

/// Rejects traversal through an unknown namespace entry.
fn validate_components(path: &str) -> Result<(), Fat32Error> {
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/').filter(|component| !component.is_empty()) {
        if let Some(error) = traversal_error(&components) {
            return Err(error);
        }
        match component {
            "." => {},
            ".." => {
                components.pop();
            },
            component => components.push(component),
        }
    }
    Ok(())
}

/// Returns the error of a traversal through the namespace entry that `components` name, or `None`
/// if the traversal is valid: the entry is a directory, or lies outside the namespace.
fn traversal_error(components: &[&str]) -> Option<Fat32Error> {
    match components {
        [DIRECTORY_NAME, PTS_NAME] => None,
        [DIRECTORY_NAME, PTS_NAME, name] => match pts_index(name) {
            Some(index) if pty::slave_exists(index) => Some(Fat32Error::NotADirectory),
            _ => Some(Fat32Error::NotFound),
        },
        [DIRECTORY_NAME, name] => Some(match *name {
            NULL_NAME | TTY_NAME | CONSOLE_NAME | PTMX_NAME | STDIN_NAME | STDOUT_NAME
            | STDERR_NAME => Fat32Error::NotADirectory,
            _ => Fat32Error::NotFound,
        }),
        _ => None,
    }
}

/// Returns the index that the name of an entry of `/dev/pts` spells, or `None` if the name is not
/// the decimal spelling of an index, without leading zeros.
fn pts_index(name: &str) -> Option<u32> {
    if name.is_empty() || (name.len() > 1 && name.starts_with('0')) {
        return None;
    }
    if !name.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    name.parse().ok()
}

/// Classifies a normalized, absolute path.
fn resolve_normalized(path: &str) -> Option<DevicePath> {
    match path {
        DIRECTORY_PATH => Some(DevicePath::Directory),
        NULL_PATH => Some(DevicePath::Null),
        TTY_PATH => Some(DevicePath::Tty),
        CONSOLE_PATH => Some(DevicePath::Console),
        PTMX_PATH => Some(DevicePath::Ptmx),
        PTS_PATH => Some(DevicePath::PtsDirectory),
        STDIN_PATH => Some(DevicePath::Alias(DescriptorAlias::Stdin)),
        STDOUT_PATH => Some(DevicePath::Alias(DescriptorAlias::Stdout)),
        STDERR_PATH => Some(DevicePath::Alias(DescriptorAlias::Stderr)),
        path if path.starts_with(PTS_PREFIX) => match pts_index(&path[PTS_PREFIX.len()..]) {
            Some(index) if pty::slave_exists(index) => Some(DevicePath::Pts(index)),
            _ => Some(DevicePath::Missing),
        },
        path if path.starts_with(DIRECTORY_PREFIX) => Some(DevicePath::Missing),
        _ => None,
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
