// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    host_name,
    Layers,
};
use crate::ext4::tests::{
    layer_file,
    pattern,
};
use std::{
    collections::BTreeMap,
    path::{
        Path,
        PathBuf,
    },
};

/// Contents of the regular files and directories (`None`) of a tree, by path.
type Tree = BTreeMap<String, Option<Vec<u8>>>;

/// Returns the directory of the layer `name` of the test image, as the `windows-lcow` snapshotter
/// names it in an `lcow-layer` mount.
pub(crate) fn layer_directory(name: &str) -> String {
    let file: PathBuf = layer_file(name);
    file.parent().expect("no directory").display().to_string()
}

/// Returns the options of the `lcow-layer` mount of `layers`, top-most first, as the `windows-lcow`
/// snapshotter writes them.
pub(crate) fn options(layers: &[&str]) -> Vec<String> {
    let paths: Vec<String> = layers
        .iter()
        .map(|layer: &&str| layer_directory(layer))
        .collect();
    let paths: String = serde_json::to_string(&paths).expect("failed to encode the paths");
    vec!["rw".to_string(), format!("parentLayerPaths={paths}")]
}

/// Opens the layers of the test image, as the mount of a container.
fn image() -> Layers {
    let options: Vec<String> = options(&["layer2", "layer1", "layer0"]);
    Layers::from_mount(&layer_directory("scratch"), &options).expect("failed to open the layers")
}

/// Returns the regular files and directories under `root`.
fn tree(root: &Path) -> Tree {
    let mut tree: Tree = Tree::new();
    let mut directories: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(&directory).expect("failed to read a directory") {
            let path: PathBuf = entry.expect("failed to read a directory").path();
            let name: Vec<String> = path
                .strip_prefix(root)
                .expect("path outside of the tree")
                .iter()
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            if path.is_dir() {
                tree.insert(name.join("/"), None);
                directories.push(path);
            } else {
                let contents: Vec<u8> = std::fs::read(&path).expect("failed to read a file");
                tree.insert(name.join("/"), Some(contents));
            }
        }
    }
    tree
}

/// Extracts `path` of `layers` to a new directory, and returns the tree of the directory, or the
/// error of the extraction.
fn extract(layers: &mut Layers, path: &str) -> anyhow::Result<Tree> {
    let destination: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    layers.extract(path, destination.path())?;
    Ok(tree(destination.path()))
}

/// Extracting the initrd and the ramfs directory of the test image yields the files that overlayfs
/// shows: the layers apply top-most first, and directories merge across them, but whiteouts delete
/// files and directories of the lower layers, and opaque directories (marked in their inode, or in
/// a block) hide their entries in the lower layers. Hard links are copied.
#[test]
fn extracts_files_as_overlayfs_shows_them() {
    let mut layers: Layers = image();
    let destination: tempfile::TempDir = tempfile::tempdir().expect("failed to create a directory");
    // Besides these directories, /ramfs holds a symbolic link, and a directory that holds a device.
    for path in "initrd/app.elf ramfs/cache ramfs/data ramfs/lib ramfs/many ramfs/opt".split(' ') {
        layers
            .extract(path, destination.path())
            .expect("failed to extract");
    }

    let mut expected: Tree = Tree::new();
    for directory in "initrd ramfs ramfs/cache ramfs/data ramfs/lib ramfs/many ramfs/opt".split(' ')
    {
        expected.insert(directory.to_string(), None);
    }
    for (file, contents) in [
        ("initrd/app.elf", b"app v1".to_vec()),
        ("ramfs/cache/c.bin", b"c".to_vec()),
        ("ramfs/data/config.txt", b"config v2".to_vec()),
        ("ramfs/data/hard.txt", b"config v2".to_vec()),
        ("ramfs/data/new.txt", b"new".to_vec()),
        ("ramfs/lib/libc.so", pattern(3 * 4096 + 100)),
        ("ramfs/lib/libm.so", b"libm".to_vec()),
        ("ramfs/opt/new.txt", b"new opt".to_vec()),
    ] {
        expected.insert(file.to_string(), Some(contents));
    }
    for i in 0..100 {
        let file: String = format!("ramfs/many/entry-with-a-reasonably-long-name-{i:03}");
        expected.insert(file, Some(Vec::new()));
    }
    assert_eq!(tree(destination.path()), expected);
}

/// Paths that whiteouts delete or that opaque directories hide are not found, and paths that name
/// or go through a symbolic link or a device, or that name a parent directory, are not extracted,
/// nor are the directories that hold a symbolic link or a device.
#[test]
fn deleted_paths_are_not_found() {
    let mut layers: Layers = image();
    for (path, message) in [
        ("/initrd/tool.elf", "not found"),
        ("/ramfs/data/stale.txt", "not found"),
        ("/ramfs/gone/x.txt", "not found"),
        ("/ramfs/cache/a.bin", "not found"),
        ("/ramfs/cache/sub", "not found"),
        ("/ramfs/opt/old.txt", "not found"),
        ("/ramfs/link", "neither a regular file nor a directory"),
        ("/ramfs/dev/null", "neither a regular file nor a directory"),
        ("/ramfs/link/libc.so", "not a directory"),
        ("/ramfs/dev", "symbolic link or a special file"),
        ("/ramfs", "symbolic link or a special file"),
        ("/initrd/../etc/hosts", "cannot be the name of a file"),
    ] {
        let error: anyhow::Error = extract(&mut layers, path).expect_err(path);
        assert!(error.to_string().contains(message), "{path}: unexpected error: {error:#}");
    }
}

/// The `parentLayerPaths` option names the layers top-most first: in the reverse order, the bottom
/// layer of the test image hides the others. The source of the mount of a read-only view of an
/// image is its top-most layer, which applies above the others: its whiteout deletes
/// `/initrd/tool.elf`. The view of a single layer names no other one (`null`).
#[test]
fn applies_layers_in_order_of_mount() {
    let single: Vec<String> = vec!["ro".to_string(), "parentLayerPaths=null".to_string()];
    let reversed: Vec<String> = options(&["layer0", "layer1", "layer2"]);
    for (source, mount_options, app, tool) in [
        (layer_directory("scratch"), reversed, "app v0", Some("tool v0")),
        (layer_directory("layer2"), options(&["layer1", "layer0"]), "app v1", None),
        (layer_directory("layer0"), single, "app v0", Some("tool v0")),
    ] {
        let mut layers: Layers =
            Layers::from_mount(&source, &mount_options).expect("failed to open the layers");
        let tree: Tree = extract(&mut layers, "/initrd").expect("failed to extract /initrd");
        assert_eq!(tree.get("initrd/app.elf"), Some(&Some(app.as_bytes().to_vec())));
        let tool: Option<Option<Vec<u8>>> = tool.map(|tool: &str| Some(tool.as_bytes().to_vec()));
        assert_eq!(tree.get("initrd/tool.elf"), tool.as_ref(), "{source}");
    }
}

/// A mount without a valid `parentLayerPaths` option, or that names a directory without a layer,
/// is rejected.
#[test]
fn rejects_invalid_mounts() {
    let source: String = layer_directory("missing");
    for (mount_options, message) in [
        (vec!["rw".to_string()], "without \"parentLayerPaths=\" option"),
        (vec!["parentLayerPaths=[1]".to_string()], "invalid \"parentLayerPaths=\" option"),
        (options(&["missing"]), "failed to open"),
    ] {
        let error: anyhow::Error = Layers::from_mount(&source, &mount_options)
            .err()
            .expect("opened an invalid mount");
        assert!(error.to_string().contains(message), "unexpected error: {error:#}");
    }
}

/// Names that Windows reserves, or that would make a path, are not valid file names on the host.
#[test]
fn host_names_are_file_names_on_windows() {
    for name in [
        "app.elf",
        "libc.so.6",
        "Zoë.txt",
        "CONSOLE",
        "com10",
        "nul_",
        ".hidden",
    ] {
        assert_eq!(host_name(name.as_bytes()).ok(), Some(name), "{name:?} rejected");
    }
    for name in [
        "",
        ".",
        "..",
        "a\\b",
        "a/b",
        "C:",
        "a*b",
        "tab\t",
        "x.",
        "x ",
        "CON",
        "nul.txt",
        "Com1",
        "lpt\u{b9}.log",
        "aux .c",
    ] {
        assert!(host_name(name.as_bytes()).is_err(), "{name:?} accepted");
    }
    assert!(host_name(b"\xff").is_err(), "invalid UTF-8 accepted");
}
