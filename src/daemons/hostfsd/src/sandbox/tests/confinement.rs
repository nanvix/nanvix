// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Confinement of lookups to the pinned root.

use super::*;

#[test]
fn lookups_keep_the_directories_that_they_reached() {
    if !symlinks_supported() {
        return;
    }
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("file"), b"outside").expect("create outside file");
    let (_tmp, sandbox) = make_sandbox();
    let dir: PathBuf = sandbox.root().join("dir");
    fs::create_dir(&dir).expect("create directory");
    fs::write(dir.join("file"), b"in").expect("create file");
    let mut lookup: Lookup<'_> = sandbox
        .lookup(&wire_path("dir/file"), Final::NoFollow)
        .expect("look up file");
    // Move the directory that the lookup holds, and put an outward link in its place.
    fs::rename(&dir, sandbox.root().join("moved")).expect("move directory");
    symlink_dir(outside.path(), &dir).expect("create outward link");
    let metadata: fs::Metadata = lookup.metadata().expect("inspect file");
    assert_eq!(metadata.len(), 2, "the entry is the one in the moved directory");
}

/// As on the host, `..` and a final `.` of a path or a link target are looked up in the directory
/// before them, which needs search permission there; a trailing separator alone does not.
#[cfg(target_os = "linux")]
#[test]
fn linux_dots_need_search_permission() {
    use ::std::os::unix::fs::PermissionsExt;

    let (_tmp, sandbox) = make_sandbox();
    let blocked: PathBuf = sandbox.root().join("blocked");
    fs::create_dir(&blocked).expect("create directory");
    fs::write(sandbox.root().join("file"), b"inside").expect("create file");
    for (name, target) in [
        ("dot", "blocked/."),
        ("slash", "blocked/"),
        ("plain", "blocked"),
    ] {
        symlink_dir(Path::new(target), &sandbox.root().join(name)).expect("create link");
    }
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o000)).expect("block directory");
    let mut results: Vec<(&str, [Option<ErrorKind>; 4])> = Vec::new();
    for path in [
        "blocked/.",
        "blocked/./",
        "blocked/",
        "blocked/../file",
        "dot",
        "slash",
        "plain/.",
    ] {
        let host: PathBuf = sandbox.root().join(path);
        let errors: [Option<io::Error>; 4] = [
            fs::metadata(&host).err(),
            sandbox.resolve(&wire_path(path)).err(),
            fs::symlink_metadata(&host).err(),
            sandbox.resolve_nofollow(&wire_path(path)).err(),
        ];
        results.push((path, errors.map(|error| error.map(|error| error.kind()))));
    }
    fs::set_permissions(&blocked, fs::Permissions::from_mode(0o755)).expect("unblock directory");
    // Unless it runs as root, the host fails to look `.` or `..` up in `blocked`, and so must the
    // sandbox.
    for (path, [native, resolved, native_link, resolved_link]) in results {
        assert_eq!((resolved, resolved_link), (native, native_link), "{path}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn linux_roots_need_search_permission_only() {
    use ::std::os::unix::fs::PermissionsExt;

    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let root: PathBuf = tmp.path().join("root");
    fs::create_dir(&root).expect("create root");
    fs::write(root.join("file"), b"inside").expect("create file");
    fs::set_permissions(&root, fs::Permissions::from_mode(0o111)).expect("make root unreadable");
    let resolved: io::Result<PathBuf> =
        Sandbox::new(root.clone()).and_then(|sandbox| sandbox.resolve(&wire_path("file")));
    fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).expect("restore permissions");
    let expected: PathBuf = root.canonicalize().expect("canonical root").join("file");
    assert_eq!(resolved.expect("resolve through a searchable root"), expected);
}

/// An absolute link may spell the configured root as given, `..` included: the walk consumes that
/// spelling whole, as the pinned root, instead of following `out` out of the root again.
#[cfg(target_os = "linux")]
#[test]
fn linux_configured_roots_are_matched_as_spelled() {
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let base: PathBuf = tmp.path().canonicalize().expect("canonical tempdir");
    let root: PathBuf = base.join("root");
    fs::create_dir_all(root.join("root/dir")).expect("create lexical decoy");
    fs::create_dir_all(root.join("dir")).expect("create directory");
    fs::create_dir(base.join("sub")).expect("create outside directory");
    symlink_dir(Path::new("../sub"), &root.join("out")).expect("create outward link");
    // The configured path extends the canonical one, and reads as `root/root` lexically.
    let configured: PathBuf = root.join("out/../root");
    let sandbox: Sandbox = Sandbox::new(configured.clone()).expect("create sandbox");
    for (name, target) in [("configured", configured), ("lexical", root.join("root"))] {
        symlink_dir(&target.join("dir"), &root.join(name)).expect("create absolute link");
    }
    for (name, expected) in [("configured", "dir"), ("lexical", "root/dir")] {
        let resolved: PathBuf = sandbox.resolve(&wire_path(name)).expect("root spelling");
        assert_eq!(resolved, root.join(expected), "{name}");
    }
}

#[test]
fn following_lookups_keep_a_missing_entry_missing() {
    if !symlinks_supported() {
        return;
    }
    let (_tmp, sandbox) = make_sandbox();
    fs::write(sandbox.root().join("target"), b"target").expect("create target");
    let mut lookup: Lookup<'_> = sandbox
        .lookup(&wire_path("new"), Final::Follow)
        .expect("look up missing entry");
    // A link created after the lookup is not inspected instead of the missing entry.
    symlink_file(Path::new("target"), &sandbox.root().join("new")).expect("create link");
    let error: io::Error = lookup.metadata().expect_err("the entry was missing");
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

#[cfg(windows)]
#[test]
fn windows_link_targets_are_spelled_as_by_std() {
    if !symlinks_supported() {
        return;
    }
    let (_tmp, sandbox) = make_sandbox();
    // Verbatim targets around the legacy path limit, which `std::fs::read_link()` applies.
    for length in [258, 259, 260, 261] {
        let target: String = format!(r"C:\{}", "a".repeat(length - r"\\?\C:\".len()));
        let name: String = format!("link{length}");
        symlink_file(Path::new(&target), &sandbox.root().join(&name)).expect("create link");
        let mut lookup: Lookup<'_> = sandbox
            .lookup(&wire_path(&name), Final::NoFollow)
            .expect("look up link");
        let expected: PathBuf = fs::read_link(sandbox.root().join(&name)).expect("read link");
        assert_eq!(lookup.read_link().expect("read link"), expected, "{length}");
    }
}
