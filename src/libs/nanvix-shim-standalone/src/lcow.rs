// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Configuration
//==================================================================================================

//! Rootfs of a task that containerd describes with an `lcow-layer` mount.
//!
//! On Windows, the `windows-lcow` snapshotter of containerd unpacks each layer of a Linux image as
//! an ext4 file system (see [`crate::ext4`]), and gives a container an `lcow-layer` mount: its
//! scratch layer as the source, and the directories of the image layers, top-most first, in its
//! `parentLayerPaths` option. Nothing on the host mounts these layers, so the shim extracts files
//! from them as overlayfs would stack them: an upper layer hides the entries of the same path in
//! the lower ones, a whiteout (a character device 0/0) deletes them, and an opaque directory hides
//! the entries of the lower directories of its path.

//==================================================================================================
// Imports
//==================================================================================================

use std::{
    collections::BTreeMap,
    fs::File,
    path::{
        Path,
        PathBuf,
    },
};

use anyhow::{
    anyhow,
    bail,
    ensure,
    Context,
};

use crate::ext4::{
    DirEntry,
    Ext4,
    FileType,
    Inode,
    ROOT_INODE,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Type of the rootfs mount of the `windows-lcow` snapshotter.
pub(crate) const MOUNT_TYPE: &str = "lcow-layer";

/// Prefix of the option of an `lcow-layer` mount that names the directories of the image layers,
/// top-most first, as a JSON array.
const PARENT_LAYER_PATHS: &str = "parentLayerPaths=";

/// File that holds the ext4 file system of a layer, in the directory of the layer.
const LAYER_FILE: &str = "layer.vhd";

/// Deepest directory that extraction descends to, which bounds it on a corrupt file system whose
/// directories loop.
const MAX_DEPTH: usize = 256;

/// Characters that Windows reserves in file names.
const RESERVED_CHARACTERS: &str = "<>:\"/\\|?*";

//==================================================================================================
// Types
//==================================================================================================

/// Layer of an image: its ext4 file system, and the file that holds it.
struct Layer {
    path: PathBuf,
    fs: Ext4<File>,
}

/// Layers of an image, top-most first, as the `windows-lcow` snapshotter stores them.
pub(crate) struct Layers {
    layers: Vec<Layer>,
}

/// Entry of the merged view of the layers.
#[derive(Debug)]
enum Node {
    /// Regular file: its inode, in the layer of the index.
    File(usize, Inode),
    /// Directory: its inodes in the layers whose entries it merges, top-most first.
    Directory(Vec<(usize, Inode)>),
    /// Symbolic link or special file, which extraction rejects.
    Other,
}

/// Entry of the merged view while the layers apply, top-most first.
enum Merge {
    /// The layers applied so far hold directories, or nothing, which the directories of the same
    /// path in the lower layers join.
    Open(Vec<(usize, Inode)>),
    /// Entry that the lower layers cannot change, or `None` if a whiteout deleted it.
    Closed(Option<Node>),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Layers {
    /// Opens the layers of the `lcow-layer` mount of `source` with `options`, as containerd passes
    /// it: the `parentLayerPaths` option names the directories of the image layers, top-most first
    /// (`null` for none), and the source is the scratch layer of the container, which the shim does
    /// not use, unless it holds a layer, as for a read-only view: it is then the top-most layer.
    ///
    /// # Errors
    ///
    /// Fails if the mount has no valid `parentLayerPaths` option, or if a layer cannot be opened.
    pub(crate) fn from_mount(source: &str, options: &[String]) -> anyhow::Result<Self> {
        let parents: &str = options
            .iter()
            .find_map(|option: &String| option.strip_prefix(PARENT_LAYER_PATHS))
            .ok_or_else(|| anyhow!("{MOUNT_TYPE} mount without {PARENT_LAYER_PATHS:?} option"))?;
        let parents: Option<Vec<String>> = serde_json::from_str(parents)
            .with_context(|| format!("invalid {PARENT_LAYER_PATHS:?} option: {parents}"))?;

        let mut directories: Vec<PathBuf> = Vec::new();
        if Path::new(source).join(LAYER_FILE).is_file() {
            directories.push(PathBuf::from(source));
        }
        directories.extend(parents.into_iter().flatten().map(PathBuf::from));

        let mut layers: Vec<Layer> = Vec::with_capacity(directories.len());
        for directory in directories {
            let path: PathBuf = directory.join(LAYER_FILE);
            let file: File =
                File::open(&path).with_context(|| format!("failed to open {}", path.display()))?;
            let fs: Ext4<File> =
                Ext4::new(file).with_context(|| format!("failed to read {}", path.display()))?;
            layers.push(Layer { path, fs });
        }
        Ok(Self { layers })
    }

    /// Extracts the file or directory `path` of the image, such as `/initrd/app.elf`, to the same
    /// path under `destination`, as overlayfs would show it: a directory with its regular files and
    /// subdirectories, which must hold nothing else.
    ///
    /// # Errors
    ///
    /// Fails if the image has no regular file or directory at `path`, which must not go through a
    /// symbolic link, if the directory holds a symbolic link or a special file, if a name to
    /// extract cannot name a file on Windows (see [`host_name()`]), if a file to extract already
    /// exists, or if a layer cannot be read or a file written.
    pub(crate) fn extract(&mut self, path: &str, destination: &Path) -> anyhow::Result<()> {
        let mut target: PathBuf = destination.to_path_buf();
        let mut node: Option<Node> = self.root()?;
        for name in path
            .split('/')
            .filter(|name: &&str| !name.is_empty() && *name != ".")
        {
            target.push(host_name(name.as_bytes())?);
            node = match node {
                Some(Node::Directory(directories)) => self.child(&directories, name.as_bytes())?,
                Some(Node::File(..) | Node::Other) => bail!(
                    "{path} not found in the image: a component of the path is not a directory \
                     (the shim does not follow symbolic links)"
                ),
                None => None,
            };
        }

        match node {
            Some(Node::File(layer, inode)) => {
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("failed to create {}", parent.display()))?;
                }
                self.copy_file(layer, &inode, &target)
            },
            Some(Node::Directory(directories)) => {
                std::fs::create_dir_all(&target)
                    .with_context(|| format!("failed to create {}", target.display()))?;
                self.extract_directory(&directories, &target, 0)
            },
            Some(Node::Other) => {
                bail!("{path} is neither a regular file nor a directory in the image")
            },
            None => bail!("{path} not found in the image"),
        }
    }

    /// Extracts the regular files and the subdirectories of the merged directory whose inodes
    /// `directories` holds to the directory `target`, which exists, `depth` levels below the
    /// extracted path.
    fn extract_directory(
        &mut self,
        directories: &[(usize, Inode)],
        target: &Path,
        depth: usize,
    ) -> anyhow::Result<()> {
        ensure!(depth < MAX_DEPTH, "directory tree too deep at {}", target.display());

        // The names of the entries of the directories, which merge from the top-most layer down.
        let mut entries: BTreeMap<Vec<u8>, Merge> = BTreeMap::new();
        for (index, directory) in directories {
            for entry in self.read_dir(*index, directory)? {
                let merge: Merge = entries
                    .remove(&entry.name)
                    .unwrap_or(Merge::Open(Vec::new()));
                let merge: Merge = self.apply(merge, *index, entry.inode)?;
                entries.insert(entry.name, merge);
            }
        }

        for (name, merge) in entries {
            match merge.finish() {
                Some(Node::File(layer, inode)) => {
                    let path: PathBuf = target.join(host_name(&name)?);
                    self.copy_file(layer, &inode, &path)?;
                },
                Some(Node::Directory(children)) => {
                    let path: PathBuf = target.join(host_name(&name)?);
                    std::fs::create_dir(&path)
                        .with_context(|| format!("failed to create {}", path.display()))?;
                    self.extract_directory(&children, &path, depth + 1)?;
                },
                // mkramfs follows symbolic links on Linux, and skips special files: fail rather
                // than build a ramfs that differs silently.
                Some(Node::Other) => bail!(
                    "{} is a symbolic link or a special file, which the shim does not extract",
                    target
                        .join(String::from_utf8_lossy(&name).as_ref())
                        .display()
                ),
                None => {},
            }
        }
        Ok(())
    }

    /// Returns the root directory of the merged view, or `None` if there are no layers.
    fn root(&mut self) -> anyhow::Result<Option<Node>> {
        let mut merge: Merge = Merge::Open(Vec::new());
        for index in 0..self.layers.len() {
            merge = self.apply(merge, index, ROOT_INODE)?;
        }
        Ok(merge.finish())
    }

    /// Returns the entry `name` of the merged directory whose inodes `directories` holds, or `None`
    /// if no layer has it or a whiteout deletes it.
    fn child(
        &mut self,
        directories: &[(usize, Inode)],
        name: &[u8],
    ) -> anyhow::Result<Option<Node>> {
        let mut merge: Merge = Merge::Open(Vec::new());
        for (index, directory) in directories {
            if let Merge::Closed(_) = merge {
                break;
            }
            let entry: Option<DirEntry> = self
                .read_dir(*index, directory)?
                .into_iter()
                .find(|entry: &DirEntry| entry.name == name);
            if let Some(entry) = entry {
                merge = self.apply(merge, *index, entry.inode)?;
            }
        }
        Ok(merge.finish())
    }

    /// Reads the entries of the directory of `inode` in the layer `index`.
    fn read_dir(&mut self, index: usize, inode: &Inode) -> anyhow::Result<Vec<DirEntry>> {
        let Layer { path, fs } = &mut self.layers[index];
        fs.read_dir(inode)
            .with_context(|| format!("failed to read {}", path.display()))
    }

    /// Applies the inode `number` of the layer `index` to `merge`, below the layers that it holds
    /// (see [`Merge::apply()`]).
    fn apply(&mut self, merge: Merge, index: usize, number: u32) -> anyhow::Result<Merge> {
        if let Merge::Closed(_) = merge {
            return Ok(merge);
        }
        let Layer { path, fs } = &mut self.layers[index];
        let inode: Inode = fs
            .inode(number)
            .with_context(|| format!("failed to read {}", path.display()))?;
        let opaque: bool = inode.file_type() == FileType::Directory
            && fs
                .is_opaque(&inode)
                .with_context(|| format!("failed to read {}", path.display()))?;
        Ok(merge.apply(index, inode, opaque))
    }

    /// Copies the regular file of `inode`, in the layer `index`, to a new file at `path`.
    fn copy_file(&mut self, index: usize, inode: &Inode, path: &Path) -> anyhow::Result<()> {
        let Layer { path: layer, fs } = &mut self.layers[index];
        let mut file: File = File::create_new(path)
            .with_context(|| format!("failed to create {}", path.display()))?;
        fs.copy_file(inode, &mut file).with_context(|| {
            format!("failed to extract {} from {}", path.display(), layer.display())
        })
    }
}

impl Merge {
    /// Applies `inode`, the entry of the layer `layer` that lies below the layers applied so far.
    /// `opaque` tells whether the entry is an opaque directory.
    fn apply(self, layer: usize, inode: Inode, opaque: bool) -> Self {
        let Merge::Open(mut directories) = self else {
            return self;
        };
        if inode.is_whiteout() {
            return Merge::Closed(Node::directory(directories));
        }
        match inode.file_type() {
            FileType::Directory => {
                directories.push((layer, inode));
                if opaque {
                    Merge::Closed(Node::directory(directories))
                } else {
                    Merge::Open(directories)
                }
            },
            // Any other entry hides the entries of the lower layers, and a directory of an upper
            // layer hides it.
            FileType::Regular if directories.is_empty() => {
                Merge::Closed(Some(Node::File(layer, inode)))
            },
            _ if directories.is_empty() => Merge::Closed(Some(Node::Other)),
            _ => Merge::Closed(Node::directory(directories)),
        }
    }

    /// Returns the entry once the layers apply, or `None` if no layer has it or a whiteout deletes
    /// it.
    fn finish(self) -> Option<Node> {
        match self {
            Merge::Open(directories) => Node::directory(directories),
            Merge::Closed(node) => node,
        }
    }
}

impl Node {
    /// Returns the directory that merges `directories`, or `None` if there are none.
    fn directory(directories: Vec<(usize, Inode)>) -> Option<Self> {
        (!directories.is_empty()).then_some(Node::Directory(directories))
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Returns `name`, the name of an entry of the image, as the name of a file on the host.
///
/// # Errors
///
/// Fails if `name` is not valid UTF-8, or if it cannot name a file of its own on Windows, checked
/// on every host alike: it is empty, holds a reserved or control character (such as `\` and `:`),
/// ends with a dot or a space (which Windows drops, as `.` and `..` do), or names a device (such
/// as `NUL` or `com1.txt`).
fn host_name(name: &[u8]) -> anyhow::Result<&str> {
    let name: &str = std::str::from_utf8(name)
        .map_err(|_| anyhow!("{:?} is not a valid file name", String::from_utf8_lossy(name)))?;
    let stem: &str = name.split('.').next().unwrap_or_default();
    let valid: bool = !name.is_empty()
        && !name
            .chars()
            .any(|c: char| c.is_control() || RESERVED_CHARACTERS.contains(c))
        && !name.ends_with(['.', ' '])
        && !is_device_name(stem.trim_end_matches(' '));
    ensure!(valid, "{name:?} cannot be the name of a file on Windows");
    Ok(name)
}

/// Returns whether `stem`, the part of a file name before its first dot, names a device on Windows.
fn is_device_name(stem: &str) -> bool {
    let stem: String = stem.to_ascii_uppercase();
    match stem.get(..3) {
        Some("CON" | "PRN" | "AUX" | "NUL") => stem.len() == 3,
        Some("COM" | "LPT") => {
            let mut suffix: std::str::Chars<'_> = stem[3..].chars();
            matches!(
                (suffix.next(), suffix.next()),
                (Some('0'..='9' | '\u{b9}' | '\u{b2}' | '\u{b3}'), None)
            )
        },
        _ => false,
    }
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
pub(crate) mod tests;
