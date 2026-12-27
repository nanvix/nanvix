// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Path sandboxing for the host filesystem daemon.
//!
//! Ensures all guest-requested paths resolve within the configured root directory.
//! Rejects path traversal attacks and symlinks that escape the sandbox.
//!
//! The root is opened once and pinned. Each path component is opened relative to the handle of its
//! directory, without the host following a symbolic link, junction, or other name-surrogate
//! reparse point. Links are expanded here, `..` returns to a handle that the walk already holds,
//! and no path outside the root is inspected, so an escape fails whether or not its target exists.

#[cfg(target_os = "linux")]
mod linux;
mod lookup;
mod open;
mod walk;
#[cfg(windows)]
mod windows;

#[cfg(not(any(target_os = "linux", windows)))]
compile_error!("hostfsd confines paths with Linux or Windows handle-relative lookups");

#[cfg(target_os = "linux")]
use self::linux as sys;
use self::walk::Walker;
#[cfg(windows)]
use self::windows as sys;
pub(crate) use self::{
    lookup::Lookup,
    open::OpenOptions,
    sys::same_name,
};
use crate::namespace::{
    Anchor,
    Namespace,
};
use ::fs_core::path::{
    EntryKind,
    FinalComponent,
    WalkError,
    walk,
};
use ::hostfs_api::{
    HostFileId,
    HostResolvedPath,
};
use std::{
    ffi::OsString,
    fs::File,
    io::{
        self,
        ErrorKind,
    },
    path::{
        Component,
        Path,
        PathBuf,
    },
};

/// Maximum symlink expansions during one path walk, as for Linux path resolution.
const MAX_SYMLINK_EXPANSIONS: usize = 40;

/// Windows reports cyclic symlink traversal with this error; the hostfs error mapper preserves it.
#[cfg(windows)]
const ERROR_CANT_RESOLVE_FILENAME: i32 = 1921;

/// How a lookup treats the final component of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Final {
    /// Follow a final link, which must lead to an existing entry. A missing entry may be created.
    Follow,
    /// As [`Final::Follow`], but on Linux a final link to a missing entry names the link itself.
    FollowOrLink,
    /// Name the final entry itself, without inspecting or following it.
    NoFollow,
}

/// A sandbox that constrains all filesystem operations to a root directory.
pub struct Sandbox {
    /// The pinned root directory, which every lookup starts from.
    dir: File,
    /// The absolute path of the root directory on the host.
    root: PathBuf,
    /// The absolute path through which the root was configured, which may be an alias of `root`.
    configured: PathBuf,
}

impl Sandbox {
    /// Creates a new sandbox rooted at the given directory.
    ///
    /// Returns an error if the root directory does not exist, is not a directory,
    /// or cannot be canonicalized and opened.
    pub fn new(root: PathBuf) -> io::Result<Self> {
        if !root.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::NotADirectory,
                format!("sandbox root is not an existing directory: {:?}", root),
            ));
        }
        let configured: PathBuf = std::path::absolute(&root)?;
        let root: PathBuf = root.canonicalize()?;
        let dir: File = sys::open_root(&root)?;
        Ok(Self {
            dir,
            root,
            configured,
        })
    }

    /// Resolves a checked host-relative path to an absolute host path within the sandbox.
    ///
    /// The value checks syntax only, not containment. Components and symlinks are interpreted
    /// here against the pinned root; a leading `mnt/` is an ordinary directory name.
    ///
    /// Returns a permission error for sandbox rejection and preserves filesystem errors such as
    /// missing ancestors and symlink loops.
    ///
    /// A final link is followed, and its target must exist: a missing target fails with
    /// `NotFound`, as the host would follow the link again from the returned path, and its target
    /// might then lead elsewhere than the walk did.
    ///
    /// # Symlink TOCTOU Limitation
    ///
    /// The returned path names the location that the walk reached, from the current path of the
    /// pinned root. A later operation on that path races with a component being replaced in the
    /// meantime, unlike an operation on a [`Lookup`].
    pub fn resolve(&self, relative_path: &HostResolvedPath) -> io::Result<PathBuf> {
        self.lookup(relative_path, Final::Follow)
            .and_then(|lookup| lookup.path())
    }

    /// Looks up a checked host-relative path from the pinned root.
    ///
    /// # Parameters
    ///
    /// - `relative_path`: A decoded path relative to the sandbox root. Leading `/` characters are
    ///   removed; the guest mount prefix is not stripped again.
    /// - `last`: How the final component is treated.
    ///
    /// # Returns
    ///
    /// The directories that the walk holds and its final entry, which operations act on.
    ///
    /// # Errors
    ///
    /// Returns a permission error for sandbox rejection, including a `.` or `..` final component
    /// under [`Final::NoFollow`], and preserves filesystem errors such as missing ancestors and
    /// symlink loops.
    pub(crate) fn lookup(
        &self,
        relative_path: &HostResolvedPath,
        last: Final,
    ) -> io::Result<Lookup<'_>> {
        look_up(relative_path, last, |relative| Walker::new(self, relative))
    }

    /// Anchors a stored Windows target without consulting process-global per-drive cwd state.
    #[cfg(windows)]
    fn windows_target_base(base: &Path, target: &Path) -> io::Result<PathBuf> {
        if target.is_absolute() {
            return Ok(target
                .components()
                .take_while(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
                .collect());
        }
        if matches!(target.components().next(), Some(Component::Prefix(_))) {
            // `C:foo` is drive-relative, unlike `C:\\foo` or `\\foo`. Do not guess its cwd.
            return Err(ErrorKind::InvalidInput.into());
        }
        if target.has_root() {
            // `\\assets\\file` inherits the link's drive, or its server/share on a UNC volume.
            // Preserve the prefix rather than using the daemon's current drive.
            if !base.is_absolute() {
                return Err(ErrorKind::InvalidInput.into());
            }
            return Ok(base.components().take(2).collect());
        }
        Ok(base.to_path_buf())
    }

    /// Returns the sandbox root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Lists the entries of an open directory of the sandbox: name, whether it is a directory, and
    /// size, without the entries that the nodes named `nodes` hide: those that the names of the
    /// nodes reach, however the host lists them, such as an entry whose Windows short name names a
    /// node.
    ///
    /// The listing reads the directory that `dir` refers to, so renaming it or one of its ancestors
    /// cannot redirect the listing to another directory. The records of the entries tell their
    /// other names, so the listing needs no other query, which the host may deny once the directory
    /// is open. It reports a size of zero for the entries listed under one of the `denied` names,
    /// and reads nothing more of them than their type wherever the directory itself records their
    /// type.
    ///
    /// # Errors
    ///
    /// Fails with a not-found error if the directory no longer lies in the root once listed, as
    /// its current path tells: a host process moved it out of the root, or removed it. The listing
    /// would then show entries outside the root. The check comes after the listing, so a directory
    /// that a host process moves out of the root and back while it is listed goes unnoticed. Fails
    /// as the host fails to list the directory otherwise.
    pub(crate) fn read_dir(
        &self,
        dir: &File,
        nodes: &[OsString],
        denied: &[OsString],
    ) -> io::Result<Vec<(OsString, bool, u64)>> {
        let entries: io::Result<Vec<(OsString, bool, u64)>> = sys::read_dir(
            dir,
            |name| nodes.iter().any(|node| same_name(node, name)),
            |name| denied.iter().any(|denied| same_name(denied, name)),
        );
        // A directory that left the root fails as missing, even if the host failed to list it.
        self.path_below_root(dir)?;
        entries
    }

    /// Returns the names of the directories from the root down to `dir`, an open directory of the
    /// sandbox, as its current path tells: the path follows the directory wherever a rename takes
    /// it.
    ///
    /// # Errors
    ///
    /// Fails with a not-found error if the directory no longer lies in the root: a host process
    /// moved it out of the root, or removed it.
    pub(crate) fn path_below_root(&self, dir: &File) -> io::Result<Vec<OsString>> {
        let root: PathBuf = sys::current_path(&self.dir)?;
        let path: PathBuf = sys::current_path(dir)?;
        let below: &Path = path
            .strip_prefix(&root)
            .map_err(|_| io::Error::from(ErrorKind::NotFound))?;
        Ok(below
            .components()
            .map(|component| component.as_os_str().to_os_string())
            .collect())
    }

    ///
    /// # Description
    ///
    /// Resolves a checked host-relative path to an absolute host path *without* following the
    /// final path component.
    ///
    /// Behaves like [`Self::resolve`] for every component except the last: the parent
    /// directory is resolved (and must exist and lie within the sandbox), and the
    /// unmodified final component is appended. This is the correct resolution mode for
    /// operations that must act on a symbolic link itself rather than on its target —
    /// `lstat`, `readlink`, `unlink` on a link, and `symlink` (creating a link must not
    /// follow any pre-existing link at the destination path).
    ///
    /// Bare names (no parent separator) resolve against the sandbox root.
    ///
    /// # Parameters
    ///
    /// - `relative_path`: A decoded path relative to the sandbox root. Leading `/` characters
    ///   are removed as for [`Self::resolve`]; the guest mount prefix is not stripped again.
    ///
    /// # Symlink TOCTOU
    ///
    /// The same TOCTOU caveat as [`Self::resolve`] applies.
    ///
    pub fn resolve_nofollow(&self, relative_path: &HostResolvedPath) -> io::Result<PathBuf> {
        self.lookup(relative_path, Final::NoFollow)
            .and_then(|lookup| lookup.path())
    }

    /// Locates the target of a link that a walk expands.
    ///
    /// Returns `None` for a relative target, which continues from the link's directory, or the
    /// remainder of an absolute target after the configured or else the canonical root path: the
    /// former may extend the latter, never the reverse, and is consumed whole. Any other absolute
    /// target is rejected without being inspected, even if another alias of the root leads there.
    fn below_root(&self, target: &Path) -> io::Result<Option<PathBuf>> {
        let Some(anchor) = self.anchor(target)? else {
            return Ok(None);
        };
        // Match the stored spelling, `..` included, without interpreting any of the root path.
        let suffix = || {
            target
                .components()
                .filter(|component| !matches!(component, Component::Prefix(_) | Component::RootDir))
        };
        [&self.configured, &self.root]
            .into_iter()
            .find_map(|root| {
                let mut target = anchor.components().chain(suffix());
                root.components()
                    .all(|expected| {
                        target
                            .next()
                            .is_some_and(|actual| sys::same_component(expected, actual))
                    })
                    .then(|| target.collect())
            })
            .map(Some)
            .ok_or_else(|| ErrorKind::PermissionDenied.into())
    }

    /// Returns the root directory of an absolute target, or `None` for a relative one.
    #[cfg(target_os = "linux")]
    fn anchor(&self, target: &Path) -> io::Result<Option<PathBuf>> {
        Ok(target.has_root().then(|| PathBuf::from("/")))
    }

    /// Returns the volume root of a rooted or absolute target, or `None` for a relative one.
    #[cfg(windows)]
    fn anchor(&self, target: &Path) -> io::Result<Option<PathBuf>> {
        if !target.has_root() && !matches!(target.components().next(), Some(Component::Prefix(_))) {
            return Ok(None);
        }
        // Every directory of a walk lies on the root's volume, so a rooted target inherits it.
        Self::windows_target_base(&self.root, target).map(Some)
    }
}

/// Returns the error that the host reports for too many levels of symbolic links.
fn too_many_links() -> io::Error {
    #[cfg(target_os = "linux")]
    {
        io::Error::from_raw_os_error(::libc::ELOOP)
    }
    #[cfg(windows)]
    {
        io::Error::from_raw_os_error(ERROR_CANT_RESOLVE_FILENAME)
    }
}

/// Looks up a checked host-relative path from the root of `namespace`, following its mount tree.
///
/// See [`Sandbox::lookup`], whose rules apply in each mount.
pub(crate) fn look_up_in<'a>(
    namespace: &'a Namespace,
    relative_path: &HostResolvedPath,
    last: Final,
) -> io::Result<Lookup<'a>> {
    look_up(relative_path, last, |relative| Walker::in_namespace(namespace, relative))
}

/// Looks up `path`, a path from the root of `namespace` that is relative to the directory of
/// `anchor`, as [`look_up_in`] does, but from that directory itself: the walk of the path of the
/// directory must reach it, through directories that still lie where the walk found them (see
/// [`Walker::resume`]), so that no directory that took its path since serves the lookup, nor one
/// that a host process moved or renamed meanwhile. The checks of the spelling of a path apply to
/// `path`, so that a relative path of `.` names the directory itself, as the path of a directory
/// followed by `.` does.
///
/// # Errors
///
/// Fails as [`look_up_in`] does, and with a not-found error if the path of the directory leads
/// elsewhere, to another directory or to no directory (see [`stale_path_error`]), or if one of the
/// directories that the walk holds moved during the walk.
pub(crate) fn look_up_below<'a>(
    namespace: &'a Namespace,
    path: &HostResolvedPath,
    anchor: &Anchor,
    last: Final,
) -> io::Result<Lookup<'a>> {
    let relative: &Path = Path::new(anchor.relative.as_str().trim_start_matches('/'));
    // Below the root of the hostfs mount point, `path` is the relative path itself.
    let spelling: &HostResolvedPath = match anchor.base.as_str() {
        "" if names_itself(&anchor.relative) => &anchor.base,
        _ => path,
    };
    look_up(spelling, last, |_| {
        let base: &Path = Path::new(anchor.base.as_str());
        let mut walker: Walker<'a> = Walker::in_namespace(namespace, base)?;
        walk(&mut walker, FinalComponent::FollowExisting, MAX_SYMLINK_EXPANSIONS)
            .map_err(|error| stale_path_error(walk_error(&walker, error)))?;
        walker.resume(relative, anchor).map_err(stale_path_error)
    })
}

/// Returns the error of a lookup of the path of an open directory, which its handle told, that
/// failed with `error`: once a host process puts a file, or a symbolic link that loops, in place of
/// the directory or of one above it, the path leads to no directory, so the lookup fails as missing,
/// as it does once another directory takes the path. Other errors stand, such as a permission error
/// under a denied path.
pub(crate) fn stale_path_error(error: io::Error) -> io::Error {
    let looped: bool = error
        .raw_os_error()
        .is_some_and(|code| Some(code) == too_many_links().raw_os_error());
    if looped || error.kind() == ErrorKind::NotADirectory {
        return ErrorKind::NotFound.into();
    }
    error
}

/// Returns whether `relative`, a path relative to a directory, names that directory itself, as a
/// path made of `.` components does: below the root of the hostfs mount point, the checks of the
/// spelling of a path then apply to the empty path, as they apply to `dir/.` for another directory.
pub(crate) fn names_itself(relative: &HostResolvedPath) -> bool {
    let relative: &Path = Path::new(relative.as_str().trim_start_matches('/'));
    relative
        .components()
        .all(|component| component == Component::CurDir)
}

/// Returns the error of a walk that failed with `error`.
fn walk_error(walker: &Walker<'_>, error: WalkError<io::Error>) -> io::Error {
    match error {
        // A denied path stays denied whatever the host reports about the entries above it.
        _ if walker.denies_rest() => ErrorKind::PermissionDenied.into(),
        WalkError::Backend(error) => error,
        WalkError::TooManySymlinks => too_many_links(),
        WalkError::NotDirectory => ErrorKind::NotADirectory.into(),
    }
}

/// Looks up a checked host-relative path with the walks that `start` prepares.
fn look_up<'a>(
    relative_path: &HostResolvedPath,
    last: Final,
    start: impl Fn(&Path) -> io::Result<Walker<'a>>,
) -> io::Result<Lookup<'a>> {
    // Strip leading '/' — wire paths are relative to the mount point.
    let cleaned: &str = relative_path.as_str().trim_start_matches('/');
    let walk_with = |policy: FinalComponent| -> io::Result<Lookup<'a>> {
        let mut walker: Walker<'a> = start(Path::new(cleaned))?;
        walk(&mut walker, policy, MAX_SYMLINK_EXPANSIONS)
            .map_err(|error| walk_error(&walker, error))?;
        let lookup: Lookup<'a> = walker.finish()?;
        // No operation may access a denied path, nor create one.
        if lookup.denied() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(lookup)
    };
    if last == Final::NoFollow {
        // Check the raw final component before the walk consumes any parent components.
        if let Some(last_component) = Path::new(cleaned).components().next_back()
            && !matches!(last_component, Component::Normal(_))
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        return walk_with(FinalComponent::LeaveUninspected);
    }
    match walk_with(FinalComponent::FollowOrMissing) {
        Ok(lookup) => {
            if sys::names_directory(Path::new(cleaned))
                && lookup
                    .kind()
                    .is_some_and(|kind| kind != EntryKind::Directory)
            {
                return Err(ErrorKind::NotADirectory.into());
            }
            Ok(lookup)
        },
        #[cfg(target_os = "linux")]
        Err(error) if last == Final::FollowOrLink && error.kind() == ErrorKind::NotFound => {
            walk_with(FinalComponent::LeaveUninspected)
        },
        Err(error) => Err(error),
    }
}

/// Returns the identifier of the host file that `file` refers to, which every handle of that file
/// has, whatever name opened it, for as long as the file exists.
pub(crate) fn file_id(file: &File) -> io::Result<HostFileId> {
    let (volume, file): (u64, u128) = sys::file_id(file)?;
    Ok(HostFileId::File { volume, file })
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
