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

use crate::{
    mount::{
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
use ::hostfs_api::HostResolvedPath;
use ::std::{
    ffi::{
        OsStr,
        OsString,
    },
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

//==================================================================================================
// Structures
//==================================================================================================

/// A mount of the namespace.
pub(crate) struct Mount {
    /// Access that the mount grants the guest.
    access: MountAccess,
    /// Sandbox of the host directory of the mount.
    sandbox: Sandbox,
}

/// A node of the mount tree.
struct Node {
    /// Name of the node in its parent; empty for the root.
    name: OsString,
    /// Nodes below this one, in the order in which the mounts were configured.
    children: Vec<NodeId>,
    /// The mount whose guest directory this node is, if any.
    mount: Option<MountId>,
}

/// The namespace of the host mounts.
pub(crate) struct Namespace {
    /// Nodes of the mount tree; the first one is the root.
    nodes: Vec<Node>,
    /// Mounts, in the order in which they were configured.
    mounts: Vec<Mount>,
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

impl Namespace {
    /// Creates the namespace of `mounts`, whose positions become their identifiers, and pins the
    /// host directory of each one.
    ///
    /// # Errors
    ///
    /// Fails with an invalid-input error if two mounts have the same guest directory, or with the
    /// error that pinning the host directory of a mount reports, such as a missing directory.
    pub(crate) fn new(mounts: Vec<HostMount>) -> io::Result<Self> {
        let mut namespace: Self = Self {
            nodes: vec![Node {
                name: OsString::new(),
                children: Vec::new(),
                mount: None,
            }],
            mounts: Vec::with_capacity(mounts.len()),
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
            });
        }
        Ok(namespace)
    }

    /// Adds a node named `name` below `parent`.
    fn add_node(&mut self, parent: NodeId, name: &str) -> NodeId {
        let node: NodeId = NodeId(self.nodes.len());
        self.nodes.push(Node {
            name: OsString::from(name),
            children: Vec::new(),
            mount: None,
        });
        self.nodes[parent.0].children.push(node);
        node
    }

    /// Looks up a checked host-relative path, relative to the hostfs mount point, from the root of
    /// the namespace, treating the final component as `last` says.
    ///
    /// # Errors
    ///
    /// Fails as [`Sandbox::lookup`] does in each mount, and with a not-found error for a name that
    /// a synthetic directory does not hold.
    pub(crate) fn lookup(
        &self,
        relative_path: &HostResolvedPath,
        last: Final,
    ) -> io::Result<Lookup<'_>> {
        sandbox::look_up_in(self, relative_path, last)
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
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
