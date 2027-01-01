// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Handle-relative storage and filesystem access for the shared path walk.

use super::{
    Lookup,
    Sandbox,
    file_id,
    sys,
};
use crate::namespace::{
    Anchor,
    Mount,
    MountId,
    Namespace,
    NodeId,
    RuleId,
};
use ::fs_core::path::{
    Adapter,
    Component as WalkComponent,
    EntryKind,
};
use ::std::{
    collections::VecDeque,
    ffi::{
        OsStr,
        OsString,
    },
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
    },
};
#[cfg(windows)]
use ::std::{
    os::windows::ffi::{
        OsStrExt,
        OsStringExt,
    },
    path::PathBuf,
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
    /// The node of the mount tree that the name leads to, which is always a directory.
    pub(super) node: Option<NodeId>,
    /// The nodes of the tree of denied paths that the name leads to: on Windows, several spellings
    /// of a name, such as its short name, lead to the same entry.
    pub(super) rules: Vec<RuleId>,
    /// Whether the path of the name is denied, so that the walk never inspects the entry.
    pub(super) denied: bool,
}

/// A directory that a walk entered.
pub(super) struct Frame<'a> {
    /// The name of the directory in its parent; empty for the directory that the walk started from.
    pub(super) name: OsString,
    /// The node of the mount tree at the directory, if it lies on the tree.
    pub(super) node: Option<NodeId>,
    /// The host directory, or `None` for a synthetic directory of the namespace, or for a denied
    /// one, which the walk did not open.
    pub(super) host: Option<HostDir<'a>>,
    /// The nodes of the tree of denied paths at the directory, if it lies on the tree.
    pub(super) rules: Vec<RuleId>,
    /// Whether the path of the directory is denied: the walk passes through it only to its mounts.
    pub(super) denied: bool,
}

/// A host directory that a walk entered.
pub(super) struct HostDir<'a> {
    /// The sandbox that the directory belongs to.
    pub(super) sandbox: &'a Sandbox,
    /// The mount that the sandbox serves, if the walk follows a namespace.
    pub(super) mount: Option<MountId>,
    /// Whether that mount is read-only.
    pub(super) read_only: bool,
    /// The directory, or `None` for the pinned root of the sandbox.
    pub(super) file: Option<File>,
}

impl HostDir<'_> {
    /// Returns a handle to the directory.
    pub(super) fn handle(&self) -> &File {
        self.file.as_ref().unwrap_or(&self.sandbox.dir)
    }

    /// Returns whether the directory is the pinned root of its sandbox.
    pub(super) fn is_root(&self) -> bool {
        self.file.is_none()
    }
}

impl<'a> Frame<'a> {
    /// Returns a frame for the pinned root of `sandbox`, which a walk of that sandbox starts from.
    fn root(sandbox: &'a Sandbox) -> Self {
        Self {
            name: OsString::new(),
            node: None,
            host: Some(HostDir {
                sandbox,
                mount: None,
                read_only: false,
                file: None,
            }),
            rules: Vec::new(),
            denied: false,
        }
    }

    /// Returns a frame for the pinned root of `mount` of `namespace`, at `node`.
    fn mount_root(name: OsString, namespace: &'a Namespace, mount: MountId, node: NodeId) -> Self {
        let served: &'a Mount = namespace.mount(mount);
        Self {
            name,
            node: Some(node),
            host: Some(HostDir {
                sandbox: served.sandbox(),
                mount: Some(mount),
                read_only: served.access().is_read_only(),
                file: None,
            }),
            rules: Vec::new(),
            denied: false,
        }
    }

    /// Returns a frame for `file`, a directory named `name` in the sandbox of `parent`.
    fn below(name: OsString, parent: &HostDir<'a>, file: File, node: Option<NodeId>) -> Self {
        Self {
            name,
            node,
            host: Some(HostDir {
                sandbox: parent.sandbox,
                mount: parent.mount,
                read_only: parent.read_only,
                file: Some(file),
            }),
            rules: Vec::new(),
            denied: false,
        }
    }

    /// Returns a frame for a synthetic directory of the namespace, or for a denied one.
    fn synthetic(name: OsString, node: NodeId) -> Self {
        Self {
            name,
            node: Some(node),
            host: None,
            rules: Vec::new(),
            denied: false,
        }
    }

    /// Returns the frame at `rules` of the tree of denied paths, denied if `denied` is set.
    fn at_rules(self, rules: Vec<RuleId>, denied: bool) -> Self {
        Self {
            rules,
            denied,
            ..self
        }
    }

    /// Returns a copy of the frame, with a handle of its own to the directory, for a walk of its
    /// sandbox, which follows no node of the mount tree.
    #[cfg(windows)]
    fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            name: self.name.clone(),
            node: None,
            host: match &self.host {
                Some(host) => Some(HostDir {
                    sandbox: host.sandbox,
                    mount: host.mount,
                    read_only: host.read_only,
                    file: host.file.as_ref().map(File::try_clone).transpose()?,
                }),
                None => None,
            },
            rules: self.rules.clone(),
            denied: self.denied,
        })
    }
}

/// Walks a path while holding a handle to every directory that it enters.
///
/// Each name is opened relative to the handle of its directory, and the host does not follow it:
/// links are read and expanded here. `..` drops the last directory instead of asking the host for a
/// parent, and fails in the directory that the walk started from. A directory that the walk has
/// entered therefore stays the same directory even if it is renamed, or replaced with a link, while
/// the walk runs.
///
/// A walk of a namespace starts from its root and follows its mount tree: a name that leads to a
/// node enters the root of the mount of the node, the directory of the enclosing mount, or a
/// synthetic directory, whatever the entry of the enclosing mount with that name is. `..` in the
/// root of a mount therefore returns to the directory that holds its guest directory, unless it
/// comes from an absolute link target, a host path below that root. A walk of a sandbox starts from
/// its root and stays in it.
///
/// A walk of a namespace follows its tree of denied paths too. It enters a denied node of the mount
/// tree as a synthetic directory, so as to reach the mounts beneath it, and fails with a permission
/// error as soon as it would inspect or enter any other denied entry.
pub(super) struct Walker<'a> {
    /// The namespace whose mount tree the walk follows, or `None` for a walk of one sandbox. A walk
    /// of a link's sandbox may follow the tree of denied paths of its namespace, not its mounts.
    namespace: Option<&'a Namespace>,
    /// Directories that the walk entered, innermost last; the first is where the walk started.
    frames: Vec<Frame<'a>>,
    /// Components still to walk, including expanded link targets, each with the number of
    /// directories that a `..` among them leaves the walk at least.
    pending: VecDeque<(WalkComponent<OsString>, usize)>,
    /// That number for the component being walked.
    floor: usize,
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
        Self::start(None, Frame::root(sandbox), relative)
    }

    /// Prepares a walk of `relative` from the root of `namespace`, which fails with a permission
    /// error if `relative` has a root or a Windows prefix.
    pub(super) fn in_namespace(namespace: &'a Namespace, relative: &Path) -> io::Result<Self> {
        let denied: bool = namespace.denies(RuleId::ROOT);
        let root: Frame<'a> = match namespace.mount_at(NodeId::ROOT) {
            Some(mount) if !denied => {
                Frame::mount_root(OsString::new(), namespace, mount, NodeId::ROOT)
            },
            _ => Frame::synthetic(OsString::new(), NodeId::ROOT),
        };
        Self::start(Some(namespace), root.at_rules(vec![RuleId::ROOT], denied), relative)
    }

    /// Prepares a walk of `relative` from `root`.
    fn start(
        namespace: Option<&'a Namespace>,
        root: Frame<'a>,
        relative: &Path,
    ) -> io::Result<Self> {
        Ok(Self {
            namespace,
            frames: vec![root],
            pending: pending(relative)?,
            floor: 1,
            entry: None,
            #[cfg(windows)]
            lexical: false,
        })
    }

    /// Goes on with a walk of `relative` from the directory that the walk reached, as a walk of the
    /// joined path would, once it checks that this directory is the directory of `anchor`, and that
    /// it, and the directories above it that the walk holds, still lie where the walk found them
    /// (see [`Self::check_held`]): `..` then returns to these directories.
    ///
    /// # Errors
    ///
    /// Fails with a not-found error if the walk reached another directory, or if a host process
    /// moved or renamed one of these directories since the walk found it; and with a permission error
    /// if `relative` has a root or a Windows prefix.
    pub(super) fn resume(mut self, relative: &Path, anchor: &Anchor) -> io::Result<Self> {
        self.enter()?;
        let host: &HostDir<'a> = self.top().host.as_ref().ok_or(ErrorKind::NotFound)?;
        if host.mount != Some(anchor.mount) || file_id(host.handle())? != anchor.id {
            return Err(ErrorKind::NotFound.into());
        }
        self.check_held()?;
        self.pending = pending(relative)?;
        self.floor = 1;
        Ok(self)
    }

    /// Checks that each host directory that the walk holds, other than the root of a sandbox, is
    /// still the entry that its name names in the directory that the walk holds before it, so that
    /// all of them still lie where the walk found them, down from the pinned roots of their
    /// sandboxes. The walk reached them through the handles of the directories above them, which
    /// follow these wherever a host process moves them: out of the root, or to another name, such as
    /// a denied one, across the mounts below them too.
    ///
    /// # Errors
    ///
    /// Fails with a not-found error if one of these directories no longer is the entry that its name
    /// names, and as opening that entry does otherwise.
    fn check_held(&self) -> io::Result<()> {
        for pair in self.frames.windows(2) {
            let (Some(parent), Some(host)) = (&pair[0].host, &pair[1].host) else {
                continue;
            };
            if host.is_root() {
                continue;
            }
            let entry: File = sys::open_entry(parent.handle(), &pair[1].name)?;
            if file_id(&entry)? != file_id(host.handle())? {
                return Err(ErrorKind::NotFound.into());
            }
        }
        Ok(())
    }

    /// Ends the walk, keeping the directories that it holds for operations on its final entry.
    ///
    /// A final name that leads to the root of a mount, or to a synthetic directory, names that
    /// directory itself.
    pub(super) fn finish(mut self) -> io::Result<Lookup<'a>> {
        if self
            .entry
            .as_ref()
            .is_some_and(|entry| entry.node.is_some())
        {
            self.inspect()?;
            // Only a directory of the enclosing mount at a node stays a final entry.
            if self
                .entry
                .as_ref()
                .is_some_and(|entry| entry.file.is_none())
            {
                self.enter()?;
            }
        }
        Ok(Lookup {
            frames: self.frames,
            entry: self.entry,
            #[cfg(windows)]
            namespace: self.namespace,
        })
    }

    /// Prepares a walk of `target`, as the target of a link in the innermost directory of
    /// `lookup`, which follows links as Windows does.
    ///
    /// Windows follows the link on the host, so the walk stays in the sandbox of the link, where it
    /// still inspects no denied entry.
    #[cfg(windows)]
    pub(super) fn at(lookup: &Lookup<'a>, target: &Path) -> io::Result<Self> {
        let root: usize = lookup
            .frames
            .iter()
            .rposition(|frame| frame.host.as_ref().is_some_and(HostDir::is_root))
            .ok_or(ErrorKind::InvalidInput)?;
        let mut walker: Self = Self {
            namespace: lookup.namespace,
            frames: lookup.frames[root..]
                .iter()
                .map(Frame::try_clone)
                .collect::<io::Result<_>>()?,
            pending: VecDeque::new(),
            floor: 1,
            entry: None,
            lexical: true,
        };
        walker.expand(target)?;
        Ok(walker)
    }

    /// Returns the innermost directory.
    fn top(&self) -> &Frame<'a> {
        // The directory that the walk started from is never dropped.
        &self.frames[self.frames.len() - 1]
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
        // A link lies in a host directory, whose sandbox anchors an absolute target.
        let sandbox: &'a Sandbox = self
            .top()
            .host
            .as_ref()
            .ok_or(ErrorKind::InvalidInput)?
            .sandbox;
        // A relative target walks on from the link's directory, with the bounds of the link: as a
        // guest path does, so its `..` may leave the mount, unless the link lies in an absolute
        // target.
        let mut floor: usize = self.floor;
        let mut expanded: Vec<WalkComponent<OsString>> = match sandbox.below_root(target)? {
            None => components(target).collect(),
            Some(suffix) => {
                // An absolute target restarts from the pinned root, not from the host's root. The
                // directories of the sandbox are the innermost ones of the walk, down to its root,
                // which the `..` of the target, a host path below that root, never leaves.
                while self.top().host.as_ref().is_some_and(|host| !host.is_root()) {
                    self.frames.pop();
                }
                floor = self.frames.len();
                components(&suffix).collect()
            },
        };
        expanded.extend(final_dot(target));
        if directory {
            // A trailing separator requires the target to be a directory, as on the host.
            expanded.push(WalkComponent::Current);
        }
        for component in expanded.into_iter().rev() {
            self.pending.push_front((component, floor));
        }
        Ok(())
    }

    /// Makes the last inspected entry, which the walk requires to be a directory, current.
    ///
    /// A denied entry may be entered only if it is a node of the mount tree, as a synthetic
    /// directory that holds the nodes beneath it and nothing else.
    fn enter(&mut self) -> io::Result<()> {
        if self
            .entry
            .as_ref()
            .is_some_and(|entry| entry.node.is_some() && entry.kind.is_none())
        {
            self.inspect()?;
        }
        let Some(entry) = self.entry.take() else {
            return Ok(());
        };
        let (rules, denied): (Vec<RuleId>, bool) = (entry.rules, entry.denied);
        let mounted: Option<(&'a Namespace, MountId)> = entry
            .node
            .zip(self.namespace)
            .and_then(|(node, namespace)| namespace.mount_at(node).map(|mount| (namespace, mount)));
        let frame: Frame<'a> = match (mounted, entry.node, entry.file, &self.top().host) {
            (_, Some(node), ..) if denied => Frame::synthetic(entry.name, node),
            _ if denied => return Err(ErrorKind::PermissionDenied.into()),
            (Some((namespace, mount)), Some(node), ..) => {
                Frame::mount_root(entry.name, namespace, mount, node)
            },
            // The enclosing mount has the directory of the node.
            (None, Some(node), Some(file), Some(host)) => {
                Frame::below(entry.name, host, file, Some(node))
            },
            (None, Some(node), ..) => Frame::synthetic(entry.name, node),
            (None, None, Some(file), Some(host)) if entry.kind == Some(EntryKind::Directory) => {
                Frame::below(entry.name, host, file, None)
            },
            _ => return Err(ErrorKind::NotADirectory.into()),
        };
        self.frames.push(frame.at_rules(rules, denied));
        Ok(())
    }

    /// Returns the node below the innermost directory that one of `names` spells, the names of the
    /// entry that a name reaches in that directory.
    ///
    /// Windows reaches an entry through several names: its short name, and the names of its streams
    /// (`name:stream`, `name::$INDEX_ALLOCATION`), whether the stream exists or not. A node hides
    /// the entry that its own name reaches from the same directory, however either name is spelled,
    /// so the names under which the directory lists these entries decide, as they do for listings.
    /// Another hard link to a file that a node hides is listed under a name of its own, which no
    /// node hides.
    #[cfg(windows)]
    fn alias(&self, names: &[&OsStr]) -> Option<NodeId> {
        let (namespace, node): (&Namespace, NodeId) = self.namespace.zip(self.top().node)?;
        let hidden: &OsStr = namespace
            .children(node)
            .find(|hidden| names.iter().any(|name| sys::same_name(hidden, name)))?;
        namespace.child(node, hidden)
    }

    /// Returns the long and short names under which the host directory of the innermost directory
    /// lists the entry that `name` reaches, if that directory holds nodes or denied paths that may
    /// spell either name: nodes, unless `node`, the node that the name of the entry spells, settles
    /// it, and denied paths other than `rules`, those that the name of the entry spells.
    #[cfg(windows)]
    fn listed(
        &self,
        name: &OsStr,
        node: Option<NodeId>,
        rules: &[RuleId],
    ) -> io::Result<Option<(OsString, OsString)>> {
        let frame: &Frame<'a> = self.top();
        let (Some(namespace), Some(host)) = (self.namespace, &frame.host) else {
            return Ok(None);
        };
        let nodes: bool = node.is_none()
            && frame
                .node
                .is_some_and(|node| namespace.children(node).next().is_some());
        let others: bool = frame
            .rules
            .iter()
            .flat_map(|&rule| namespace.rule_children(rule))
            .any(|rule| !rules.contains(&rule));
        if !nodes && !others {
            return Ok(None);
        }
        sys::listed_names(host.handle(), name)
    }

    /// Returns the nodes of the tree of denied paths below those of the innermost directory that
    /// one of `names` spells, the names of the entry that a name reaches in that directory, as for
    /// the nodes of the mount tree, so that all the denied paths that spell one apply to the entry.
    /// On Windows, in a denied directory, which the walk does not read to tell the names of its
    /// entries apart, they all apply, as any may spell another name of the entry that a node hides.
    fn rules(&self, names: &[&OsStr]) -> Vec<RuleId> {
        let Some(namespace) = self.namespace else {
            return Vec::new();
        };
        let frame: &Frame<'a> = self.top();
        let unread: bool = cfg!(windows) && frame.denied;
        frame
            .rules
            .iter()
            .flat_map(|&rule| namespace.rule_children(rule))
            .filter(|&child| {
                unread
                    || names
                        .iter()
                        .any(|name| sys::same_name(namespace.rule_name(child), name))
            })
            .collect()
    }

    /// Returns whether the last entry, which the walk could not enter, unless a link, leads to a
    /// denied path through the components left to walk, which is denied whatever the host says.
    pub(super) fn denies_rest(&self) -> bool {
        (self.entry.as_ref()).is_some_and(|entry| {
            entry.kind != Some(EntryKind::Symlink) && self.denied_by(&entry.rules)
        })
    }

    /// Returns whether `rules`, or the components left to walk from them, lead to a denied path.
    fn denied_by(&self, rules: &[RuleId]) -> bool {
        let Some(namespace) = self.namespace else {
            return false;
        };
        let mut rules: Vec<RuleId> = rules.to_vec();
        let mut rest = self.pending.iter();
        while !rules.iter().any(|&rule| namespace.denies(rule)) {
            let Some((WalkComponent::Name(name), _)) = rest.next() else {
                return false;
            };
            #[cfg(windows)]
            let name: &OsStr = &stream_base(name);
            rules = (rules.iter())
                .filter_map(|&rule| namespace.rule_child(rule, name))
                .collect();
        }
        true
    }
}

impl Adapter for Walker<'_> {
    type Name = OsString;
    // The innermost directory handle stays the link's directory until the link is expanded.
    type Parent = ();
    type Error = io::Error;

    fn next_component(&mut self) -> Option<WalkComponent<OsString>> {
        let (component, floor): (WalkComponent<OsString>, usize) = self.pending.pop_front()?;
        self.floor = floor;
        Some(component)
    }

    fn requires_directory(&self) -> bool {
        !self.pending.is_empty()
    }

    fn push(&mut self, name: OsString) -> io::Result<()> {
        if name == "." {
            // A final `.` is looked up as `..` is, and leaves the walk in the directory it reached.
            self.enter()?;
            #[cfg(target_os = "linux")]
            if let Some(host) = &self.top().host {
                sys::search(host.handle())?;
            }
            return Ok(());
        }
        // A name that parses as more than itself, such as the drive-relative `C:x` on Windows,
        // would replace the path that it is joined to.
        if !Path::new(&name).components().eq([Component::Normal(&name)]) {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.enter()?;
        let namespace: Option<&Namespace> = self.namespace;
        let node: Option<NodeId> = namespace
            .zip(self.top().node)
            .and_then(|(namespace, node)| namespace.child(node, &name));
        let denies = |rules: &[RuleId]| {
            namespace.is_some_and(|namespace| rules.iter().any(|&rule| namespace.denies(rule)))
        };
        #[cfg(not(windows))]
        let rules: Vec<RuleId> = self.rules(&[name.as_os_str()]);
        // On Windows, nodes and denied paths may spell the entry that a name, or the name of one of
        // its streams, reaches under any name that the directory records for it, which the records
        // tell without opening the entry. The nodes and denied paths that the name of the entry
        // spells need no records, unless others may spell another name of the entry.
        #[cfg(windows)]
        let (node, rules): (Option<NodeId>, Vec<RuleId>) = {
            let base: OsString = stream_base(&name);
            let node: Option<NodeId> = node.or_else(|| self.alias(&[base.as_os_str()]));
            let rules: Vec<RuleId> = self.rules(&[base.as_os_str()]);
            match self.listed(&base, node, &rules) {
                Ok(Some((long, short))) => {
                    let names: [&OsStr; 3] = [&base, &long, &short];
                    (node.or_else(|| self.alias(&names)), self.rules(&names))
                },
                Ok(None) => (node, rules),
                // A path that the name, or the rest of the walk, denies as spelled stays denied.
                Err(_) if self.denied_by(&rules) => return Err(ErrorKind::PermissionDenied.into()),
                Err(error) => return Err(error),
            }
        };
        // A mount beneath a denied directory carves an allowed subtree out of it.
        let mounted: bool = namespace
            .zip(node)
            .is_some_and(|(namespace, node)| namespace.mount_at(node).is_some());
        let denied: bool = denies(&rules) || (self.top().denied && !mounted);
        // A name that leads to a node names the entry that the node hides as the node does, so that
        // the walk reaches that entry, and not, say, a stream of it.
        let name: OsString = match namespace.zip(node) {
            Some((namespace, node)) => namespace.name(node).to_os_string(),
            None => name,
        };
        self.entry = Some(Entry {
            name,
            file: None,
            kind: None,
            // A synthetic directory holds nothing but the nodes below it.
            missing: node.is_none() && self.top().host.is_none(),
            node,
            rules,
            denied,
        });
        Ok(())
    }

    fn parent(&mut self) -> io::Result<()> {
        self.enter()?;
        // As on the host, `..` is looked up in the directory, which must be searchable; that
        // check never asks for its parent.
        #[cfg(target_os = "linux")]
        if let Some(host) = &self.top().host {
            sys::search(host.handle())?;
        }
        // Return to a directory that this walk already holds; the first one has none above it, and
        // an absolute link target keeps the root of its mount.
        if self.frames.len() <= self.floor {
            return Err(ErrorKind::PermissionDenied.into());
        }
        self.frames.pop();
        Ok(())
    }

    fn inspect(&mut self) -> io::Result<EntryKind> {
        let Some(entry) = self.entry.as_mut() else {
            return Ok(EntryKind::Directory);
        };
        let host: Option<&HostDir<'_>> = self.frames[self.frames.len() - 1].host.as_ref();
        if let Some(node) = entry.node {
            // A node is a directory: the root of its mount, or else the directory of the enclosing
            // mount if it has one, never followed, or else a synthetic one, as a denied node is.
            let mounted: bool = self
                .namespace
                .is_some_and(|namespace| namespace.mount_at(node).is_some());
            if !mounted
                && !entry.denied
                && entry.kind.is_none()
                && let Some(host) = host
            {
                match sys::open_entry(host.handle(), &entry.name) {
                    Ok(file) if kind(&file.metadata()?) == EntryKind::Directory => {
                        entry.file = Some(file);
                    },
                    Ok(_) => {},
                    Err(error) if error.kind() == ErrorKind::NotFound => {},
                    Err(error) => return Err(error),
                }
            }
            // As on the host, a mount point is looked up in the directory that holds it, which
            // must be searchable, although the walk does not open the entry there.
            #[cfg(target_os = "linux")]
            if mounted && let Some(host) = host {
                sys::search(host.handle())?;
            }
            entry.kind = Some(EntryKind::Directory);
            return Ok(EntryKind::Directory);
        }
        if entry.denied {
            return Err(ErrorKind::PermissionDenied.into());
        }
        let Some(host) = host else {
            return Err(ErrorKind::NotFound.into());
        };
        // An entry that the walk inspected already stays the entry that it inspected.
        if let (Some(_), Some(kind)) = (&entry.file, entry.kind) {
            return Ok(kind);
        }
        let file: File = sys::open_entry(host.handle(), &entry.name).inspect_err(|error| {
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

/// Returns the components of `relative` that a walk from a directory takes, each with the number of
/// directories that a `..` among them leaves the walk at least, or fails with a permission error if
/// `relative` has a root or a Windows prefix.
fn pending(relative: &Path) -> io::Result<VecDeque<(WalkComponent<OsString>, usize)>> {
    if relative
        .components()
        .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir))
    {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(components(relative)
        .chain(final_dot(relative))
        .map(|component| (component, 1))
        .collect())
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

/// Returns the name of the entry that a name reaches, which may be the name of a stream of that
/// entry (`name:stream`, `name::$INDEX_ALLOCATION`): no name of an entry holds a colon.
#[cfg(windows)]
fn stream_base(name: &OsStr) -> OsString {
    let wide: Vec<u16> = name.encode_wide().collect();
    let stream: Option<usize> = wide.iter().position(|&unit| unit == u16::from(b':'));
    OsString::from_wide(&wide[..stream.unwrap_or(wide.len())])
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
