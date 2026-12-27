// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! The namespace of the host mounts that hostfsd serves at the hostfs mount point.
//!
//! The guest directories of the mounts form a tree whose root is the mount point. Each node of the
//! tree is a guest directory: that of a mount, or an ancestor of one. A walk follows the tree as it
//! enters directories, so a path is served by the mount whose guest directory is the longest one
//! that the path reaches, component by component, after the `.`, `..`, and links met so far. Names
//! compare as the host compares them: without case on Windows. `..` in the root directory of a
//! mount returns to the directory that holds its guest directory.
//!
//! A node that no mount serves is a namespace directory. Inside a mount, it is the directory of the
//! mount at that place if there is one, and otherwise a synthetic directory, which holds the nodes
//! below it and nothing else, and which the guest cannot change. A node hides the entry of the
//! enclosing mount that has its name, and listings of the directory that holds it show it instead.
//!
//! The denied paths form a tree of their own, whose nodes are the denied paths and their ancestors,
//! and which a walk follows too, with names compared alike. A path is denied if the most specific
//! of the denied paths and of the guest directories of the mounts that it reaches is a denied path:
//! a mount beneath a denied path carves an allowed subtree out of it, and a denied path prevails
//! over a mount at the same place, whatever their order.

use crate::{
    mount::{
        DeniedPath,
        HostMount,
        MountAccess,
    },
    sandbox::{
        self,
        Final,
        Lookup,
        Sandbox,
    },
};
use ::hostfs_api::{
    HostFileId,
    HostResolvedPath,
};
use ::std::{
    ffi::{
        OsStr,
        OsString,
    },
    fs::File,
    io::{
        self,
        ErrorKind,
    },
};

//==================================================================================================
// Identifiers
//==================================================================================================

/// Identifier of a mount: its position in the configuration, stable for the life of the namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MountId(usize);

/// Identifier of a node of the mount tree.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct NodeId(usize);

impl NodeId {
    /// The root of the mount tree: the hostfs mount point.
    pub(crate) const ROOT: Self = Self(0);
}

impl From<NodeId> for u64 {
    fn from(node: NodeId) -> Self {
        node.0 as u64
    }
}

/// Identifier of a node of the tree of denied paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RuleId(usize);

impl RuleId {
    /// The root of the tree of denied paths: the hostfs mount point.
    pub(crate) const ROOT: Self = Self(0);
}

//==================================================================================================
// Structures
//==================================================================================================

/// A mount of the namespace.
pub(crate) struct Mount {
    /// Access that the mount grants the guest.
    access: MountAccess,
    /// Sandbox of the host directory of the mount.
    sandbox: Sandbox,
    /// The node of the mount tree at the guest directory of the mount.
    node: NodeId,
}

/// A node of the mount tree.
struct Node {
    /// Name of the node in its parent; empty for the root.
    name: OsString,
    /// The parent of the node, or `None` for the root.
    parent: Option<NodeId>,
    /// Nodes below this one, in the order in which the mounts were configured.
    children: Vec<NodeId>,
    /// The mount whose guest directory this node is, if any.
    mount: Option<MountId>,
}

/// A node of the tree of denied paths: a denied path, or an ancestor of one.
struct Rule {
    /// Name of the node in its parent; empty for the root.
    name: OsString,
    /// Nodes below this one.
    children: Vec<RuleId>,
    /// Whether the path of the node is denied.
    denied: bool,
}

/// The open directory of a descriptor that a path is relative to.
pub(crate) struct Anchor {
    /// The path of the directory from the hostfs mount point.
    pub(crate) base: HostResolvedPath,
    /// The path below the directory.
    pub(crate) relative: HostResolvedPath,
    /// The mount of the directory.
    pub(crate) mount: MountId,
    /// The identifier of the directory.
    pub(crate) id: HostFileId,
}

/// A path from the hostfs mount point that a request looks up, from the open directory of a
/// descriptor if the path is relative to it (see [`Namespace::anchor`]).
pub(crate) struct AnchoredPath {
    /// The path from the hostfs mount point: the path of the directory joined to its relative path.
    path: HostResolvedPath,
    /// The directory, or `None` for a path that a lookup walks from the hostfs mount point.
    anchor: Option<Anchor>,
}

/// A path that [`Namespace::lookup`] looks up.
pub(crate) trait LookupPath {
    /// Returns the path from the hostfs mount point.
    fn host_path(&self) -> &HostResolvedPath;

    /// Returns the directory that a lookup of the path starts from, if any.
    fn anchor(&self) -> Option<&Anchor> {
        None
    }

    /// Returns the path from the hostfs mount point as a string.
    fn as_str(&self) -> &str {
        self.host_path().as_str()
    }
}

/// The namespace of the host mounts.
pub(crate) struct Namespace {
    /// Nodes of the mount tree; the first one is the root.
    nodes: Vec<Node>,
    /// Mounts, in the order in which they were configured.
    mounts: Vec<Mount>,
    /// Nodes of the tree of denied paths; the first one is the root.
    rules: Vec<Rule>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Mount {
    /// Returns the access that the mount grants the guest.
    pub(crate) fn access(&self) -> MountAccess {
        self.access
    }

    /// Returns the sandbox of the host directory of the mount.
    pub(crate) fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }
}

impl AnchoredPath {
    /// Returns `path`, a path from the hostfs mount point that a lookup walks from there.
    pub(crate) fn plain(path: HostResolvedPath) -> Self {
        Self { path, anchor: None }
    }
}

impl LookupPath for HostResolvedPath {
    fn host_path(&self) -> &HostResolvedPath {
        self
    }
}

impl LookupPath for AnchoredPath {
    fn host_path(&self) -> &HostResolvedPath {
        &self.path
    }

    fn anchor(&self) -> Option<&Anchor> {
        self.anchor.as_ref()
    }
}

impl Namespace {
    /// Creates the namespace of `mounts`, whose positions become their identifiers, and of the
    /// `denied` paths, and pins the host directory of each mount.
    ///
    /// # Errors
    ///
    /// Fails with an invalid-input error if two mounts have the same guest directory, or if a
    /// denied path is neither in nor above a mount (see [`DeniedPath::check`]), or with the error
    /// that pinning the host directory of a mount reports, such as a missing directory.
    pub(crate) fn new(mounts: Vec<HostMount>, denied: Vec<DeniedPath>) -> io::Result<Self> {
        for path in &denied {
            path.check(&mounts)
                .map_err(|error| io::Error::new(ErrorKind::InvalidInput, error))?;
        }
        let mut namespace: Self = Self {
            nodes: vec![Node {
                name: OsString::new(),
                parent: None,
                children: Vec::new(),
                mount: None,
            }],
            mounts: Vec::with_capacity(mounts.len()),
            rules: vec![Rule {
                name: OsString::new(),
                children: Vec::new(),
                denied: false,
            }],
        };
        for mount in mounts {
            let mut node: NodeId = NodeId::ROOT;
            for name in mount.target() {
                node = match namespace.child(node, OsStr::new(name)) {
                    Some(child) => child,
                    None => namespace.add_node(node, name),
                };
            }
            if namespace.nodes[node.0].mount.is_some() {
                return Err(io::Error::new(
                    ErrorKind::InvalidInput,
                    format!("duplicate guest directory: {}", mount.guest_directory()),
                ));
            }
            let sandbox: Sandbox =
                Sandbox::new(mount.host_directory().to_path_buf()).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!(
                            "cannot mount {} at {}: {error}",
                            mount.host_directory().display(),
                            mount.guest_directory()
                        ),
                    )
                })?;
            namespace.nodes[node.0].mount = Some(MountId(namespace.mounts.len()));
            namespace.mounts.push(Mount {
                access: mount.access(),
                sandbox,
                node,
            });
        }
        for path in denied {
            let mut rule: RuleId = RuleId::ROOT;
            for name in path.target() {
                rule = match namespace.rule_child(rule, OsStr::new(name)) {
                    Some(child) => child,
                    None => {
                        let child: RuleId = RuleId(namespace.rules.len());
                        namespace.rules.push(Rule {
                            name: OsString::from(name),
                            children: Vec::new(),
                            denied: false,
                        });
                        namespace.rules[rule.0].children.push(child);
                        child
                    },
                };
            }
            namespace.rules[rule.0].denied = true;
        }
        Ok(namespace)
    }

    /// Adds a node named `name` below `parent`.
    fn add_node(&mut self, parent: NodeId, name: &str) -> NodeId {
        let node: NodeId = NodeId(self.nodes.len());
        self.nodes.push(Node {
            name: OsString::from(name),
            parent: Some(parent),
            children: Vec::new(),
            mount: None,
        });
        self.nodes[parent.0].children.push(node);
        node
    }

    /// Looks up a checked host-relative path, relative to the hostfs mount point, from the root of
    /// the namespace, treating the final component as `last` says. A path that [`Self::anchor`]
    /// returned is looked up from its directory itself.
    ///
    /// # Errors
    ///
    /// Fails as [`Sandbox::lookup`] does in each mount, and with a not-found error for a name that
    /// a synthetic directory does not hold.
    pub(crate) fn lookup(&self, path: &impl LookupPath, last: Final) -> io::Result<Lookup<'_>> {
        match path.anchor() {
            Some(anchor) => sandbox::look_up_below(self, path.host_path(), anchor, last),
            None => sandbox::look_up_in(self, path.host_path(), last),
        }
    }

    /// Returns `relative`, a path below `dir`, an open directory of `mount`, as a path from the
    /// hostfs mount point, the path of `dir` (see [`Self::path_of`]) joined to `relative`, which
    /// [`Self::lookup`] looks up from `dir` itself, once the walk of the path of `dir` reaches
    /// `dir`, so that no directory that took that path serves it.
    ///
    /// # Errors
    ///
    /// Fails as [`Self::path_of`] does.
    pub(crate) fn anchor(
        &self,
        mount: MountId,
        dir: &File,
        relative: HostResolvedPath,
    ) -> io::Result<AnchoredPath> {
        let base: String = self.path_of(mount, dir)?;
        let path: String = match base.as_str() {
            "" => relative.as_str().to_owned(),
            base => format!("{base}/{}", relative.as_str()),
        };
        let checked =
            |path: String| HostResolvedPath::from_wire(path).map_err(|_| ErrorKind::NotFound);
        let (path, base): (HostResolvedPath, HostResolvedPath) = (checked(path)?, checked(base)?);
        let id: HostFileId = sandbox::file_id(dir)?;
        let anchor: Anchor = Anchor {
            base,
            relative,
            mount,
            id,
        };
        Ok(AnchoredPath {
            path,
            anchor: Some(anchor),
        })
    }

    /// Returns the mount with identifier `id`.
    pub(crate) fn mount(&self, id: MountId) -> &Mount {
        &self.mounts[id.0]
    }

    /// Returns the mount whose guest directory `node` is, if any.
    pub(crate) fn mount_at(&self, node: NodeId) -> Option<MountId> {
        self.nodes[node.0].mount
    }

    /// Returns the name of `node` in its parent, as the guest directories of the mounts spell it.
    pub(crate) fn name(&self, node: NodeId) -> &OsStr {
        &self.nodes[node.0].name
    }

    /// Returns the node named `name` below `node`, if any. Names compare as the host compares the
    /// names of entries, so that no spelling of a name reaches the entry that the node hides.
    pub(crate) fn child(&self, node: NodeId, name: &OsStr) -> Option<NodeId> {
        self.nodes[node.0]
            .children
            .iter()
            .copied()
            .find(|child| sandbox::same_name(&self.nodes[child.0].name, name))
    }

    /// Returns the names of the nodes below `node`, which listings of its directory show.
    pub(crate) fn children(&self, node: NodeId) -> impl Iterator<Item = &OsStr> {
        self.nodes[node.0]
            .children
            .iter()
            .map(|child| self.nodes[child.0].name.as_os_str())
    }

    /// Returns the path of `node` from the hostfs mount point, as the guest directories of the
    /// mounts spell it: the names of the nodes from the root down to it, separated by `/`.
    pub(crate) fn node_path(&self, node: NodeId) -> String {
        let mut names: Vec<&OsStr> = Vec::new();
        let mut current: NodeId = node;
        while let Some(parent) = self.nodes[current.0].parent {
            names.push(&self.nodes[current.0].name);
            current = parent;
        }
        // The guest directories of the mounts, which name the nodes, are UTF-8 strings.
        let names: Vec<String> = names
            .iter()
            .rev()
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.join("/")
    }

    /// Returns the path from the hostfs mount point of `dir`, an open directory of `mount`, from
    /// its current host path below the root of the mount, which follows it wherever a rename takes
    /// it, once a lookup of that path leads back to the directory, in that mount.
    ///
    /// # Errors
    ///
    /// Fails with a not-found error if the directory no longer lies in the root of the mount (see
    /// [`Sandbox::path_below_root`]), if a guest path cannot spell one of its names, or if the path
    /// leads elsewhere (see [`Self::check_path`]). Fails as the lookup does otherwise, for example
    /// with a permission error under a denied path.
    pub(crate) fn path_of(&self, mount: MountId, dir: &File) -> io::Result<String> {
        let served: &Mount = self.mount(mount);
        let mut path: String = self.node_path(served.node);
        for name in served.sandbox.path_below_root(dir)? {
            let name: &str = name.to_str().ok_or(ErrorKind::NotFound)?;
            if !path.is_empty() {
                path.push('/');
            }
            path.push_str(name);
        }
        self.check_path(&path, mount, dir)?;
        Ok(path)
    }

    /// Checks that `path`, the path from the hostfs mount point that [`Self::path_of`] read for
    /// `dir`, an open directory of `mount`, still leads to that directory, in that mount.
    ///
    /// # Errors
    ///
    /// Fails with a not-found error if the path leads elsewhere: into a mount that hides the
    /// directory under one of its names, such as its short name on Windows, or, once a host process
    /// changed the path since it was read, to another directory, to a synthetic one, or to no
    /// directory (see [`sandbox::stale_path_error`]). Fails as the lookup does otherwise.
    fn check_path(&self, path: &str, mount: MountId, dir: &File) -> io::Result<()> {
        // A final `.` enters the directory that the path reaches, the root of a mount included.
        let reached: HostResolvedPath =
            HostResolvedPath::from_wire(format!("{path}/.")).map_err(|_| ErrorKind::NotFound)?;
        let mut lookup: Lookup<'_> = self
            .lookup(&reached, Final::Follow)
            .map_err(sandbox::stale_path_error)?;
        // A synthetic directory, which no mount serves, has no handle to compare.
        if lookup.mount() != Some(mount) {
            return Err(ErrorKind::NotFound.into());
        }
        let found: &File = lookup.handle()?.ok_or(ErrorKind::NotFound)?;
        if sandbox::file_id(found)? != sandbox::file_id(dir)? {
            return Err(ErrorKind::NotFound.into());
        }
        Ok(())
    }

    /// Returns the node of the tree of denied paths named `name` below `rule`, if any. Names compare
    /// as for [`Self::child`].
    pub(crate) fn rule_child(&self, rule: RuleId, name: &OsStr) -> Option<RuleId> {
        self.rule_children(rule)
            .find(|child| sandbox::same_name(&self.rules[child.0].name, name))
    }

    /// Returns the nodes of the tree of denied paths below `rule`.
    pub(crate) fn rule_children(&self, rule: RuleId) -> impl Iterator<Item = RuleId> {
        self.rules[rule.0].children.iter().copied()
    }

    /// Returns the name of `rule` in its parent, as the denied paths spell it.
    pub(crate) fn rule_name(&self, rule: RuleId) -> &OsStr {
        &self.rules[rule.0].name
    }

    /// Returns whether the path of `rule` is denied, rather than only an ancestor of a denied path.
    pub(crate) fn denies(&self, rule: RuleId) -> bool {
        self.rules[rule.0].denied
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
