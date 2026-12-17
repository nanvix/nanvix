// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Handle-relative storage and filesystem access for the shared path walk.

use super::{
    Lookup,
    Sandbox,
    sys,
};
use ::fs_core::path::{
    Adapter,
    Component as WalkComponent,
    EntryKind,
};
use ::std::{
    collections::VecDeque,
    ffi::OsString,
    fs::{
        File,
        Metadata,
    },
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

/// The last name that a walk reached.
pub(super) struct Entry {
    /// The name in the current directory.
    pub(super) name: OsString,
    /// A handle to the entry itself, which is never its link target, once inspected.
    pub(super) file: Option<File>,
    /// The kind of the entry, once inspected.
    pub(super) kind: Option<EntryKind>,
    /// Whether the walk found no entry with the name, which no later inspection replaces with an
    /// entry, such as a link, that was created since.
    pub(super) missing: bool,
}

/// Walks a path from the pinned root while holding a handle to every directory that it enters.
///
/// Each name is opened relative to the handle of its directory, and the host does not follow it:
/// links are read and expanded here. `..` drops the last directory handle instead of asking the
/// host for a parent, and fails at the root. A directory that the walk has entered therefore stays
/// the same directory even if it is renamed, or replaced with a link, while the walk runs.
pub(super) struct Walker<'a> {
    /// The sandbox whose root the walk starts from.
    sandbox: &'a Sandbox,
    /// Directories entered below the root, innermost last.
    dirs: Vec<File>,
    /// The path of the innermost directory, relative to the root.
    path: PathBuf,
    /// Components still to walk, including expanded link targets.
    pending: VecDeque<WalkComponent<OsString>>,
    /// The last name pushed in the innermost directory.
    entry: Option<Entry>,
    /// Whether the walk follows links as Windows does, rather than as a guest path does: Windows
    /// applies the `..` components of a relative or rooted target lexically.
    #[cfg(windows)]
    lexical: bool,
}

impl<'a> Walker<'a> {
    /// Prepares a walk of `relative` from the root of `sandbox`, which fails with a permission error
    /// if `relative` has a root or a Windows prefix.
    pub(super) fn new(sandbox: &'a Sandbox, relative: &Path) -> io::Result<Self> {
        if relative
            .components()
            .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
        {
            return Err(ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            sandbox,
            dirs: Vec::new(),
            path: PathBuf::new(),
            pending: components(relative).chain(final_dot(relative)).collect(),
            entry: None,
            #[cfg(windows)]
            lexical: false,
        })
    }

    /// Ends the walk, keeping the directories that it holds for operations on its final entry.
    pub(super) fn finish(self) -> Lookup<'a> {
        Lookup {
            sandbox: self.sandbox,
            dirs: self.dirs,
            path: self.path,
            entry: self.entry,
        }
    }

    /// Prepares a walk of `target`, as the target of a link in the innermost directory of
    /// `lookup`, which follows links as Windows does.
    #[cfg(windows)]
    pub(super) fn at(lookup: &Lookup<'a>, target: &Path) -> io::Result<Self> {
        let mut walker: Self = Self {
            sandbox: lookup.sandbox,
            dirs: lookup
                .dirs
                .iter()
                .map(File::try_clone)
                .collect::<io::Result<_>>()?,
            path: lookup.path.clone(),
            pending: VecDeque::new(),
            entry: None,
            lexical: true,
        };
        walker.expand(target)?;
        Ok(walker)
    }

    /// Continues the walk with the target of a link, from the directory of the link.
    fn expand(&mut self, target: &Path) -> io::Result<()> {
        #[cfg(windows)]
        let lexical_target: PathBuf;
        // Windows applies the `..` components of a relative or rooted target lexically.
        #[cfg(windows)]
        let target: &Path =
            if self.lexical && !matches!(target.components().next(), Some(Component::Prefix(_))) {
                lexical_target = lexical(target);
                &lexical_target
            } else {
                target
            };
        let directory: bool = sys::names_directory(target);
        let mut expanded: Vec<WalkComponent<OsString>> = match self.sandbox.below_root(target)? {
            None => components(target).collect(),
            Some(suffix) => {
                // An absolute target restarts from the pinned root, not from the host's root.
                self.dirs.clear();
                self.path.clear();
                components(&suffix).collect()
            },
        };
        expanded.extend(final_dot(target));
        if directory {
            // A trailing separator requires the target to be a directory, as on the host.
            expanded.push(WalkComponent::Current);
        }
        for component in expanded.into_iter().rev() {
            self.pending.push_front(component);
        }
        Ok(())
    }

    /// Makes the last inspected entry, which the walk requires to be a directory, current.
    fn enter(&mut self) -> io::Result<()> {
        let Some(entry) = self.entry.take() else {
            return Ok(());
        };
        match (entry.kind, entry.file) {
            (Some(EntryKind::Directory), Some(file)) => {
                self.path.push(entry.name);
                self.dirs.push(file);
                Ok(())
            },
            _ => Err(ErrorKind::NotADirectory.into()),
        }
    }
}

impl Adapter for Walker<'_> {
    type Name = OsString;
    // The innermost directory handle stays the link's directory until the link is expanded.
    type Parent = ();
    type Error = io::Error;

    fn next_component(&mut self) -> Option<WalkComponent<OsString>> {
        self.pending.pop_front()
    }

    fn requires_directory(&self) -> bool {
        !self.pending.is_empty()
    }

    fn push(&mut self, name: OsString) -> io::Result<()> {
        if name == "." {
            // A final `.` is looked up as `..` is, and leaves the walk in the directory it reached.
            self.enter()?;
            #[cfg(target_os = "linux")]
            sys::search(self.dirs.last().unwrap_or(&self.sandbox.dir))?;
            return Ok(());
        }
        // A name that parses as more than itself, such as the drive-relative `C:x` on Windows,
        // would replace the path that it is joined to.
        if !Path::new(&name).components().eq([Component::Normal(&name)]) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.enter()?;
        self.entry = Some(Entry {
            name,
            file: None,
            kind: None,
            missing: false,
        });
        Ok(())
    }

    fn parent(&mut self) -> io::Result<()> {
        self.enter()?;
        // As on the host, `..` is looked up in the directory, which must be searchable; that
        // check never asks for its parent.
        #[cfg(target_os = "linux")]
        sys::search(self.dirs.last().unwrap_or(&self.sandbox.dir))?;
        // Return to a directory that this walk already holds; the root has none above it.
        if self.dirs.pop().is_none() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.path.pop();
        Ok(())
    }

    fn inspect(&mut self) -> io::Result<EntryKind> {
        let directory: &File = self.dirs.last().unwrap_or(&self.sandbox.dir);
        let Some(entry) = self.entry.as_mut() else {
            return Ok(EntryKind::Directory);
        };
        let file: File = sys::open_entry(directory, &entry.name).inspect_err(|error| {
            entry.missing = error.kind() == ErrorKind::NotFound;
        })?;
        let kind: EntryKind = kind(&file.metadata()?);
        entry.file = Some(file);
        entry.kind = Some(kind);
        Ok(kind)
    }

    fn expand_link(&mut self, (): ()) -> io::Result<()> {
        let entry: Entry = self.entry.take().ok_or(ErrorKind::InvalidInput)?;
        let link: File = entry.file.ok_or(ErrorKind::InvalidInput)?;
        self.expand(&sys::read_link(&link)?)
    }

    fn is_not_found(error: &io::Error) -> bool {
        error.kind() == ErrorKind::NotFound
    }
}

/// Classifies an entry from metadata that describes the entry itself, not a link target.
pub(super) fn kind(metadata: &Metadata) -> EntryKind {
    if metadata.file_type().is_symlink() {
        EntryKind::Symlink
    } else if metadata.is_dir() {
        EntryKind::Directory
    } else {
        EntryKind::Other
    }
}

/// Parses a path with native separator and dot rules; roots and prefixes select an anchor instead.
fn components(path: &Path) -> impl DoubleEndedIterator<Item = WalkComponent<OsString>> + '_ {
    path.components().filter_map(|component| match component {
        Component::Normal(name) => Some(WalkComponent::Name(name.to_os_string())),
        Component::CurDir => Some(WalkComponent::Current),
        Component::ParentDir => Some(WalkComponent::Parent),
        Component::Prefix(_) | Component::RootDir => None,
    })
}

/// Keeps a final `.`, which the parser drops, as a name: Linux looks it up, and Windows drops it.
fn final_dot(path: &Path) -> Option<WalkComponent<OsString>> {
    let mut path: &[u8] = path.as_os_str().as_encoded_bytes();
    while let [rest @ .., b'/'] = path {
        path = rest;
    }
    (cfg!(target_os = "linux") && matches!(path, b"." | [.., b'/', b'.']))
        .then(|| WalkComponent::Name(OsString::from(".")))
}

/// Applies `..` components lexically, as Windows does in a relative or rooted link target: each one
/// cancels the name before it, so `a\..\b` leads to `b`, whatever `a` is, and the root is its own
/// parent.
#[cfg(windows)]
fn lexical(target: &Path) -> PathBuf {
    let mut lexical: Vec<Component<'_>> = Vec::new();
    for component in target.components() {
        match (component, lexical.last()) {
            (Component::ParentDir, Some(Component::Normal(_))) => {
                lexical.pop();
            },
            (Component::ParentDir, Some(Component::RootDir)) => {},
            (component, _) => lexical.push(component),
        }
    }
    lexical.iter().collect()
}
