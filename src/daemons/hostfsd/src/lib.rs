// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Host filesystem daemon (`hostfsd`).
//!
//! This daemon runs on the host side and serves filesystem operations requested by the guest-side
//! VFS daemon (`vfsd`). It receives IKC messages encoded with the `hostfs-api` wire format,
//! performs the corresponding operations on the real host filesystem, and sends responses back.
//!
//! # Security
//!
//! All guest paths are resolved relative to a configured root directory, which is opened once and
//! pinned for the lifetime of the handler. Each path component is opened relative to the handle of
//! its directory, without the host following a symbolic link, junction, or other name-surrogate
//! reparse point: the sandbox expands links itself, and rejects a link or a `..` that leaves the
//! root without inspecting anything outside it. Operations then act on the entry that the lookup
//! reached, relative to the handles that it holds, so a component that a host process replaces in
//! the meantime cannot redirect them outside the root.
//!
//! # Host Mounts
//!
//! The handler serves one or more host mounts ([`HostMount`]), each of which maps a host directory
//! to a guest directory at or beneath the hostfs mount point. Each mount has a root of its own, and
//! the guest directories form a namespace whose walks select the mount that serves a path.
//!
//! # Denied Paths
//!
//! The handler may also deny guest paths in or above its mounts ([`DeniedPath`]). The listing of the
//! directory that holds a denied path shows its name and type, but every operation on it, or on a
//! path beneath it, fails with `EACCES`, except on the mounts beneath it. The walks apply the
//! denied paths to the paths that they reach, after links, so that no alias of a denied entry, nor
//! a rename, gives access to it.

mod fd_table;
mod handler;
mod mount;
mod namespace;
mod sandbox;
mod statvfs;

pub use handler::HostFsHandler;
pub use mount::{
    DeniedPath,
    HostMount,
    InvalidHostMount,
    MountAccess,
};
pub use sandbox::Sandbox;
