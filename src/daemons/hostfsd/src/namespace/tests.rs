// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::fs_core::path::EntryKind;
use ::std::{
    fs,
    path::{
        Path,
        PathBuf,
    },
};
use ::tempfile::TempDir;

/// Creates the namespace of `mounts`, given as access, host directory, and guest directory.
fn namespace(mounts: &[(&str, &Path, &str)]) -> io::Result<Namespace> {
    Namespace::new(
        mounts
            .iter()
            .map(|(access, host, guest)| {
                HostMount::parse(access, &host.to_string_lossy(), guest).expect("valid mount")
            })
            .collect(),
    )
}

/// Builds the same checked host-relative value produced by request decoding.
fn wire(path: &str) -> HostResolvedPath {
    HostResolvedPath::from_wire(path.to_owned()).expect("valid test path")
}

/// Returns the host path of the entry that a lookup of `path` reaches.
fn resolve(namespace: &Namespace, path: &str, last: Final) -> io::Result<PathBuf> {
    namespace.lookup(&wire(path), last)?.path()
}

/// Returns the host path of `relative`, whose components are separated by `/`, below `dir`.
fn host(dir: &TempDir, relative: &str) -> PathBuf {
    let root: PathBuf = dir.path().canonicalize().expect("canonical root");
    relative
        .split('/')
        .filter(|component| !component.is_empty())
        .fold(root, |path, component| path.join(component))
}

/// The deepest mount whose guest directory a path reaches serves it, after the `.` and `..` that
/// the walk met: the entries that the nodes hide are never reached, even with the same names.
#[test]
fn deepest_mount_serves_each_path() {
    let [a, b, c]: [TempDir; 3] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    fs::create_dir(a.path().join("b")).expect("directory that b hides");
    fs::create_dir(b.path().join("c")).expect("directory that c hides");
    let namespace: Namespace = namespace(&[
        ("rw", a.path(), "/mnt"),
        ("ro", b.path(), "/mnt/b"),
        ("rw", c.path(), "/mnt/b/c"),
    ])
    .expect("namespace");

    for (path, dir, relative) in [
        ("name", &a, "name"),
        ("b/name", &b, "name"),
        ("b/c/name", &c, "name"),
        ("/b/c", &c, ""),
        ("b/./c/../name", &b, "name"),
        ("b/c/../../name", &a, "name"),
    ] {
        let resolved: PathBuf = resolve(&namespace, path, Final::Follow).expect(path);
        assert_eq!(resolved, host(dir, relative), "{path}");
    }
    let error: io::Error = resolve(&namespace, "b/c/../../..", Final::Follow).expect_err("escape");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied, "above the mount point");
}

/// Directories of the namespace that no mount serves are synthetic: they hold the nodes below them
/// and nothing else, so other names are missing, and creating one fails as on a read-only volume.
#[test]
fn synthetic_directories_hold_only_nodes() {
    let [a, b]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    let namespace: Namespace =
        namespace(&[("rw", a.path(), "/mnt/x/a"), ("rw", b.path(), "/mnt/x/b")])
            .expect("namespace");

    for path in ["x/a", "x/b/../a", "x/./a/"] {
        assert_eq!(resolve(&namespace, path, Final::Follow).expect(path), host(&a, ""), "{path}");
    }
    let mut x: Lookup<'_> = namespace.lookup(&wire("x"), Final::NoFollow).expect("x");
    assert_eq!(x.inspect().expect("inspect x"), Some(EntryKind::Directory));
    assert_eq!(x.create_dir(0o755).map_err(|e| e.kind()), Err(ErrorKind::AlreadyExists));

    let error: io::Error = namespace
        .lookup(&wire("x/missing/deeper"), Final::Follow)
        .err()
        .expect("missing directory");
    assert_eq!(error.kind(), ErrorKind::NotFound);
    let mut missing: Lookup<'_> = namespace
        .lookup(&wire("x/missing"), Final::Follow)
        .expect("missing name");
    assert_eq!(missing.inspect().expect("inspect"), None);
    assert_eq!(missing.create_dir(0o755).map_err(|e| e.kind()), Err(ErrorKind::ReadOnlyFilesystem));
    assert_eq!(missing.unlink().map_err(|e| e.kind()), Err(ErrorKind::NotFound));
}

/// Two mounts cannot share a guest directory, and a missing host directory names its mount.
#[test]
fn invalid_namespaces_are_rejected() {
    let a: TempDir = TempDir::new().expect("tempdir");
    let error: io::Error = namespace(&[("rw", a.path(), "/mnt/a"), ("ro", a.path(), "/mnt/a/")])
        .err()
        .expect("duplicate guest directory");
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    let missing: PathBuf = a.path().join("missing");
    let error: io::Error = namespace(&[("rw", &missing, "/mnt/b")])
        .err()
        .expect("missing host directory");
    assert!(error.to_string().contains("/mnt/b"), "{error}");
}
