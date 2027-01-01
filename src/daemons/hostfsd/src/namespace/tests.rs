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
        Vec::new(),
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

/// Returns whether the host lets this process create symbolic links, which Windows reserves to
/// Developer Mode and administrators.
fn symlinks_supported(dir: &Path) -> bool {
    let probe: PathBuf = dir.join("probe");
    #[cfg(unix)]
    let result: io::Result<()> = ::std::os::unix::fs::symlink("target", &probe);
    #[cfg(windows)]
    let result: io::Result<()> = ::std::os::windows::fs::symlink_file("target", &probe);
    result.is_ok() && fs::remove_file(&probe).is_ok()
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

/// Links resolve in the namespace: a relative target may lead into another mount, which then serves
/// the path, while an absolute target stays within the host directory of its own mount.
#[test]
fn links_resolve_in_the_namespace() {
    let [a, b]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    if !symlinks_supported(a.path()) {
        println!("skipping: host cannot create symlinks");
        return;
    }
    fs::write(b.path().join("target"), b"b").expect("target");
    let relative: PathBuf = Path::new("..").join("b").join("target");
    let absolute: PathBuf = b.path().canonicalize().expect("canonical b").join("target");
    for (link, target) in [("up", &relative), ("absolute", &absolute)] {
        #[cfg(unix)]
        ::std::os::unix::fs::symlink(target, a.path().join(link)).expect("link");
        #[cfg(windows)]
        ::std::os::windows::fs::symlink_file(target, a.path().join(link)).expect("link");
    }
    let namespace: Namespace =
        namespace(&[("ro", a.path(), "/mnt/a"), ("rw", b.path(), "/mnt/b")]).expect("namespace");

    let resolved: PathBuf = resolve(&namespace, "a/up", Final::Follow).expect("relative link");
    assert_eq!(resolved, host(&b, "target"));
    let resolved: PathBuf = resolve(&namespace, "a/up", Final::NoFollow).expect("link itself");
    assert_eq!(resolved, host(&a, "up"));
    let error: io::Error =
        resolve(&namespace, "a/absolute", Final::Follow).expect_err("absolute link to b");
    assert_eq!(error.kind(), ErrorKind::PermissionDenied);
}

/// The `..` of an absolute link target, a host path below the root of the mount of the link, never
/// leaves that root, not even for another mount that the host path names, nor through a relative
/// link within that target, unlike a `..` of the guest path after the link.
#[test]
fn absolute_links_stay_in_their_mount() {
    let tmp: TempDir = TempDir::new().expect("tempdir");
    if !symlinks_supported(tmp.path()) {
        println!("skipping: host cannot create symlinks");
        return;
    }
    let root: PathBuf = tmp.path().canonicalize().expect("canonical tempdir");
    let a: PathBuf = root.join("a");
    fs::create_dir_all(a.join("sub")).expect("host directory a");
    fs::create_dir(root.join("b")).expect("host directory b");
    fs::write(root.join("b").join("target"), b"b").expect("target");
    // Windows stores the target without its `..`, which then leads out of the root of a.
    let escape: PathBuf = a.join("..").join("b").join("target");
    let relative: PathBuf = Path::new("..").join("b").join("target");
    #[cfg(unix)]
    for (link, target) in [
        ("escape", &escape),
        ("inner", &a.join("sub")),
        ("chained", &a.join("relative")),
        ("relative", &relative),
    ] {
        ::std::os::unix::fs::symlink(target, a.join(link)).expect("link");
    }
    #[cfg(windows)]
    {
        use ::std::os::windows::fs::{
            symlink_dir,
            symlink_file,
        };
        symlink_file(&escape, a.join("escape")).expect("link");
        symlink_dir(a.join("sub"), a.join("inner")).expect("link");
        symlink_file(a.join("relative"), a.join("chained")).expect("link");
        symlink_file(&relative, a.join("relative")).expect("link");
    }
    let namespace: Namespace =
        namespace(&[("rw", &a, "/mnt/a"), ("rw", &root.join("b"), "/mnt/b")]).expect("namespace");

    for path in ["a/escape", "a/chained"] {
        let error: io::Error = resolve(&namespace, path, Final::Follow).expect_err(path);
        assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{path}");
    }
    let resolved: PathBuf =
        resolve(&namespace, "a/inner/../../b/target", Final::Follow).expect("guest `..`");
    assert_eq!(resolved, root.join("b").join("target"));
    let resolved: PathBuf = resolve(&namespace, "a/relative", Final::Follow).expect("relative");
    assert_eq!(resolved, root.join("b").join("target"));
}

/// Names compare as the host compares them. On Windows, which ignores case, every spelling of the
/// name of a node therefore leads to the node, never to the entry that it hides, and two guest
/// directories that differ only in case are the same one.
#[test]
fn names_compare_as_on_the_host() {
    let [a, b]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    fs::create_dir(a.path().join("b")).expect("directory that b hides");
    let shared: io::Result<Namespace> =
        namespace(&[("rw", a.path(), "/mnt/x/b"), ("ro", b.path(), "/mnt/X/B")]);
    assert_eq!(shared.is_err(), cfg!(windows));
    let namespace: Namespace =
        namespace(&[("rw", a.path(), "/mnt"), ("ro", b.path(), "/mnt/b")]).expect("namespace");

    let resolved: Option<PathBuf> = resolve(&namespace, "B/name", Final::Follow).ok();
    assert_eq!(resolved == Some(host(&b, "name")), cfg!(windows), "{resolved:?}");
}

/// On Windows, every other name that reaches an entry that a node hides leads to the node, never to
/// that entry: its short name, and the names of its streams, whether they exist or not, and also
/// its long name, if the node has the short one.
#[cfg(windows)]
#[test]
fn windows_aliases_lead_to_nodes() {
    let [a, b]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    for directory in ["LongDirectoryName", "OtherLongName"] {
        fs::create_dir(a.path().join(directory)).expect("directory that a node hides");
        fs::write(a.path().join(directory).join("secret"), b"hidden").expect("hidden file");
    }
    fs::write(a.path().join("notes:stream"), b"hidden").expect("stream that a node hides");
    // A volume that creates no short names has none to check.
    let short: bool = a.path().join("OTHERL~1").exists();
    let mut mounts: Vec<(&str, &Path, &str)> = vec![
        ("rw", a.path(), "/mnt"),
        ("ro", b.path(), "/mnt/LongDirectoryName"),
        ("ro", b.path(), "/mnt/notes"),
    ];
    let mut aliases: Vec<&str> = vec![
        "LongDirectoryName::$INDEX_ALLOCATION",
        "notes:stream",
        "notes:missing",
    ];
    if short {
        mounts.push(("ro", b.path(), "/mnt/OTHERL~1"));
        aliases.extend(["LONGDI~1", "OtherLongName"]);
    }
    let namespace: Namespace = namespace(&mounts).expect("namespace");

    for alias in aliases {
        let lookup: Lookup<'_> = namespace
            .lookup(&wire(alias), Final::NoFollow)
            .expect(alias);
        assert_eq!(lookup.path().expect(alias), host(&b, ""), "{alias}");
        let resolved: PathBuf =
            resolve(&namespace, &format!("{alias}/secret"), Final::Follow).expect(alias);
        assert_eq!(resolved, host(&b, "secret"), "{alias}");
    }
    // Another hard link to a file that a node hides has a name of its own, which no node hides.
    fs::hard_link(a.path().join("notes"), a.path().join("copy")).expect("hard link");
    let resolved: PathBuf = resolve(&namespace, "copy", Final::Follow).expect("hard link");
    assert_eq!(resolved, host(&a, "copy"));
}

/// On Windows, an alias of a directory of the namespace that a mount holds, such as a stream name
/// of it, leads to that directory of the mount, not to a stream of it or to a synthetic directory.
#[cfg(windows)]
#[test]
fn windows_aliases_of_namespace_directories() {
    let [a, b]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    fs::create_dir(a.path().join("data")).expect("directory of the namespace");
    fs::write(a.path().join("data").join("file.txt"), b"a").expect("file");
    let namespace: Namespace = namespace(&[
        ("rw", a.path(), "/mnt"),
        ("ro", b.path(), "/mnt/data/locked"),
    ])
    .expect("namespace");

    for alias in ["data:missing", "data::$INDEX_ALLOCATION", "DATA"] {
        let resolved: PathBuf =
            resolve(&namespace, &format!("{alias}/file.txt"), Final::Follow).expect(alias);
        assert_eq!(resolved, host(&a, "data/file.txt"), "{alias}");
    }
}

/// As on the host, a walk enters a mount point only if the directory that holds it is searchable,
/// which a directory of mode 0 is not, unless the walk runs as root.
#[cfg(target_os = "linux")]
#[test]
fn linux_mount_points_need_search_permission() {
    use ::std::os::unix::fs::PermissionsExt;

    let [a, m]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    let blocked: PathBuf = a.path().join("blocked");
    fs::create_dir_all(blocked.join("m")).expect("directory that m hides");
    let namespace: Namespace =
        namespace(&[("rw", a.path(), "/mnt"), ("rw", m.path(), "/mnt/blocked/m")])
            .expect("namespace");
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).expect("block directory");
    let native: Option<ErrorKind> = fs::metadata(blocked.join("m")).err().map(|e| e.kind());
    let walked: Option<ErrorKind> = resolve(&namespace, "blocked/m", Final::Follow)
        .err()
        .map(|e| e.kind());
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o755)).expect("unblock directory");
    assert_eq!(walked, native);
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

/// A directory of the namespace inside a mount is the directory of that mount if it has one, and
/// otherwise a synthetic one.
#[test]
fn namespace_directories_inside_mounts() {
    let [a, n, m]: [TempDir; 3] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    fs::create_dir(a.path().join("real")).expect("real directory");
    let namespace: Namespace = namespace(&[
        ("rw", a.path(), "/mnt"),
        ("rw", n.path(), "/mnt/real/n"),
        ("rw", m.path(), "/mnt/missing/m"),
    ])
    .expect("namespace");

    for (path, dir, relative) in [
        ("real", &a, "real"),
        ("real/other", &a, "real/other"),
        ("real/n", &n, ""),
        ("missing/m", &m, ""),
    ] {
        let resolved: PathBuf = resolve(&namespace, path, Final::Follow).expect(path);
        assert_eq!(resolved, host(dir, relative), "{path}");
    }
    let mut missing: Lookup<'_> = namespace
        .lookup(&wire("missing"), Final::NoFollow)
        .expect("missing");
    assert_eq!(missing.inspect().expect("inspect"), Some(EntryKind::Directory));
    assert_eq!(missing.create_dir(0o755).map_err(|e| e.kind()), Err(ErrorKind::AlreadyExists));
    assert!(!a.path().join("missing").exists(), "a synthetic directory changes no host directory");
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

/// Returns a handle of the directory at `path`.
fn directory(namespace: &Namespace, path: &str) -> File {
    let mut lookup: Lookup<'_> = namespace.lookup(&wire(path), Final::Follow).expect(path);
    let handle: &File = lookup.handle().expect(path).expect(path);
    handle.try_clone().expect("clone handle")
}

/// A lookup of a path that `anchor` returned starts from its directory itself, `..` included: once
/// another directory takes the path of that directory, as a host process may do between the two,
/// the lookup fails instead of reaching into the other directory, whatever other directory, or
/// plain path, spells the same path. The spelling of the whole path decides as for other paths, so
/// `.` names the directory itself, below the root of the mount too.
#[test]
fn anchored_paths_start_from_their_directory() {
    let a: TempDir = TempDir::new().expect("tempdir");
    fs::create_dir_all(a.path().join("dir/sub")).expect("directory");
    let namespace: Namespace = namespace(&[("rw", a.path(), "/mnt")]).expect("namespace");
    let [root, dir, sub]: [File; 3] =
        ["", "dir", "dir/sub"].map(|path| directory(&namespace, path));
    let anchor =
        |dir: &File, path: &str| namespace.anchor(MountId(0), dir, wire(path)).expect(path);
    let reach = |path: &AnchoredPath| namespace.lookup(path, Final::Follow)?.path();
    // Three paths that spell `dir/sub/..`.
    let paths: [AnchoredPath; 3] = [
        anchor(&dir, "sub/.."),
        anchor(&sub, ".."),
        anchor(&root, "dir/sub/.."),
    ];
    for path in &paths {
        assert_eq!(path.as_str(), "dir/sub/..");
        assert_eq!(reach(path).expect("anchored path"), host(&a, "dir"));
    }
    for dir in [&root, &dir] {
        let itself: AnchoredPath = anchor(dir, ".");
        assert!(namespace.lookup(&itself, Final::NoFollow).is_ok(), "{}", itself.as_str());
    }
    let [up, below, from_root]: [AnchoredPath; 3] = paths;

    fs::rename(a.path().join("dir/sub"), a.path().join("dir/moved")).expect("host rename");
    fs::create_dir(a.path().join("dir/sub")).expect("replacement");
    assert_eq!(reach(&below).expect_err("moved").kind(), ErrorKind::NotFound);
    assert_eq!(reach(&up).expect("still there"), host(&a, "dir"));

    // Windows renames no directory that holds an open entry.
    drop(sub);
    fs::rename(a.path().join("dir"), a.path().join("gone")).expect("host rename");
    fs::create_dir_all(a.path().join("dir/sub")).expect("replacement");
    assert_eq!(reach(&up).expect_err("moved").kind(), ErrorKind::NotFound);
    assert_eq!(reach(&from_root).expect("below the root"), host(&a, "dir"));
    assert_eq!(resolve(&namespace, up.as_str(), Final::Follow).expect("plain"), host(&a, "dir"));
}

/// Once a host process puts a file, or a symbolic link that loops, in place of an open directory or
/// of one above it, the path of the directory leads to no directory: checking the path that
/// `path_of` read, and looking up a path that `anchor` returned, fail as missing, as they do once
/// another directory takes the path, while a file in the way of the relative path of an anchored
/// path is still no directory.
#[test]
fn directory_paths_that_lead_to_no_directory_fail_as_missing() {
    let a: TempDir = TempDir::new().expect("tempdir");
    for tree in ["one", "two", "three"] {
        fs::create_dir_all(a.path().join(tree).join("dir")).expect("directory");
        fs::write(a.path().join(tree).join("dir/file"), b"").expect("file");
    }
    let namespace: Namespace = namespace(&[("rw", a.path(), "/mnt")]).expect("namespace");
    let [one, two, three]: [File; 3] =
        ["one/dir", "two/dir", "three/dir"].map(|path| directory(&namespace, path));
    let anchor = |dir: &File| {
        namespace
            .anchor(MountId(0), dir, wire("file/name"))
            .expect("anchor")
    };
    let error = |path: &AnchoredPath| {
        let lookup: io::Result<Lookup<'_>> = namespace.lookup(path, Final::Follow);
        lookup.map(|_| ()).expect_err(path.as_str()).kind()
    };
    let paths: [AnchoredPath; 3] = [&one, &two, &three].map(anchor);
    assert_eq!(error(&paths[0]), ErrorKind::NotADirectory);

    fs::rename(a.path().join("one/dir"), a.path().join("one/moved")).expect("host rename");
    fs::write(a.path().join("one/dir"), b"").expect("file in place of the directory");
    let stale: io::Error = namespace
        .check_path("one/dir", MountId(0), &one)
        .expect_err("file");
    assert_eq!(stale.kind(), ErrorKind::NotFound);
    assert_eq!(error(&paths[0]), ErrorKind::NotFound);

    // Windows renames no directory that holds an open entry.
    drop((two, three));
    fs::rename(a.path().join("two"), a.path().join("moved")).expect("host rename");
    fs::write(a.path().join("two"), b"").expect("file in place of the directory above");
    assert_eq!(error(&paths[1]), ErrorKind::NotFound);

    if !symlinks_supported(a.path()) {
        println!("skipping links: host cannot create symlinks");
        return;
    }
    fs::rename(a.path().join("three"), a.path().join("gone")).expect("host rename");
    #[cfg(unix)]
    ::std::os::unix::fs::symlink("three", a.path().join("three")).expect("link");
    #[cfg(windows)]
    ::std::os::windows::fs::symlink_dir("three", a.path().join("three")).expect("link");
    assert_eq!(error(&paths[2]), ErrorKind::NotFound);
}

/// Once a host process moves a directory that a node of the mount tree names, its path leads to the
/// synthetic directory of the node, which no mount serves: checking the path that `path_of` read
/// fails as missing.
#[test]
fn directory_paths_that_lead_to_a_synthetic_directory_fail_as_missing() {
    let [a, b]: [TempDir; 2] = ::std::array::from_fn(|_| TempDir::new().expect("tempdir"));
    fs::create_dir(a.path().join("x")).expect("directory at a node");
    let namespace: Namespace =
        namespace(&[("rw", a.path(), "/mnt"), ("ro", b.path(), "/mnt/x/y")]).expect("namespace");
    let dir: File = directory(&namespace, "x");
    namespace
        .check_path("x", MountId(0), &dir)
        .expect("path of the directory");

    fs::rename(a.path().join("x"), a.path().join("moved")).expect("host rename");
    let stale: io::Error = namespace
        .check_path("x", MountId(0), &dir)
        .expect_err("synthetic directory");
    assert_eq!(stale.kind(), ErrorKind::NotFound);
}
