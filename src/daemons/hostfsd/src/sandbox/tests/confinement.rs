// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Confinement of lookups to the pinned root.

use super::*;

/// Asserts that following and, through an ancestor, no-following lookups of `path` escape.
#[allow(clippy::expect_used)]
fn assert_escape(sandbox: &Sandbox, path: &str) {
    let mut results: Vec<io::Result<PathBuf>> = vec![sandbox.resolve(&wire_path(path))];
    if path.contains('/') {
        results.push(sandbox.resolve_nofollow(&wire_path(path)));
    }
    for result in results {
        assert_eq!(result.expect_err("escape").kind(), ErrorKind::PermissionDenied, "{path}");
    }
}

#[test]
fn lookups_start_from_the_pinned_root() {
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let root: PathBuf = tmp.path().join("root");
    fs::create_dir_all(root.join("kept")).expect("create pinned directory");
    let sandbox: Sandbox = Sandbox::new(root.clone()).expect("create sandbox");
    // Move the root away and put another directory at its path.
    let moved: PathBuf = tmp.path().join("moved");
    fs::rename(&root, &moved).expect("move root");
    fs::create_dir_all(root.join("decoy")).expect("create replacement root");
    let error: io::Error = sandbox
        .resolve(&wire_path("decoy/file"))
        .expect_err("the replacement is not searched");
    assert_eq!(error.kind(), ErrorKind::NotFound);
    // Returned paths lead to the pinned root, not to the replacement at its former path.
    let resolved: PathBuf = sandbox
        .resolve(&wire_path("kept/file"))
        .expect("pinned entry");
    let expected: PathBuf = moved.canonicalize().expect("canonical moved root");
    assert_eq!(resolved, expected.join("kept").join("file"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_paths_are_not_spelled_from_a_removed_root() {
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let root: PathBuf = tmp.path().join("root");
    fs::create_dir(&root).expect("create root");
    let sandbox: Sandbox = Sandbox::new(root.clone()).expect("create sandbox");
    // `/proc` names a removed directory `root (deleted)`, which may be another directory.
    let decoy: PathBuf = tmp.path().join("root (deleted)");
    fs::create_dir(&decoy).expect("create decoy");
    fs::write(decoy.join("victim"), b"outside").expect("create victim");
    fs::remove_dir(&root).expect("remove root");
    let error: io::Error = sandbox
        .resolve(&wire_path("victim"))
        .expect_err("a removed root has no path");
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

#[test]
fn followed_dangling_links_are_not_returned() {
    if !symlinks_supported() {
        return;
    }
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("victim"), b"outside").expect("create outside file");
    let root: PathBuf = tmp.path().join("root");
    fs::create_dir(&root).expect("create root");
    let sandbox: Sandbox = Sandbox::new(root.clone()).expect("create sandbox");
    // The link spells the root path, and its target is missing there.
    symlink_file(&sandbox.root().join("victim"), &root.join("link")).expect("create link");
    // A host process moves the root and puts an outward link at its former path, which the host
    // would follow from a returned path to the link.
    fs::rename(&root, tmp.path().join("moved")).expect("move root");
    symlink_dir(outside.path(), &root).expect("create outward link");
    let error: io::Error = sandbox
        .resolve(&wire_path("link"))
        .expect_err("the target is missing in the pinned root");
    assert_eq!(error.kind(), ErrorKind::NotFound);
}

/// Opening the directory that a lookup holds needs no search permission on it, unlike a lookup of
/// `.` there, so a root that may be read but not searched opens, as on the host.
#[cfg(target_os = "linux")]
#[test]
fn linux_held_directories_open_without_search_permission() {
    use ::std::os::unix::fs::PermissionsExt;

    let (_tmp, sandbox) = make_sandbox();
    fs::set_permissions(sandbox.root(), fs::Permissions::from_mode(0o444)).expect("block root");
    let native: Option<ErrorKind> = File::open(sandbox.root()).err().map(|error| error.kind());
    let opened: Option<ErrorKind> = sandbox
        .lookup(&wire_path("/"), Final::Follow)
        .and_then(|mut lookup| lookup.open(OpenOptions::new().read(true)))
        .err()
        .map(|error| error.kind());
    fs::set_permissions(sandbox.root(), fs::Permissions::from_mode(0o755)).expect("unblock root");
    assert_eq!(opened, native);
}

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
fn windows_names_cannot_name_a_drive() {
    let (_tmp, sandbox) = make_sandbox();
    fs::create_dir(sandbox.root().join("dir")).expect("create directory");
    // Joined to a path, a drive-relative name would replace it with the drive's working directory.
    for path in ["dir/C:outside.txt", "dir/C:"] {
        let wire: HostResolvedPath = wire_path(path);
        for result in [sandbox.resolve(&wire), sandbox.resolve_nofollow(&wire)] {
            let error: io::Error = result.expect_err("a drive name is rejected");
            assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{path}");
        }
    }
}

#[test]
fn outward_links_are_rejected_without_probing_their_targets() {
    if !symlinks_supported() {
        return;
    }
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::create_dir(outside.path().join("present")).expect("create outside target");
    let (_tmp, sandbox) = make_sandbox();
    for name in ["present", "missing"] {
        symlink_dir(&outside.path().join(name), &sandbox.root().join(name))
            .expect("create outward link");
        // A missing target fails exactly like a present one: no outside path is inspected.
        assert_escape(&sandbox, name);
        assert_escape(&sandbox, &format!("{name}/child"));
        let link: PathBuf = sandbox.resolve_nofollow(&wire_path(name)).expect("link");
        assert_eq!(link, sandbox.root().join(name));
    }
}

#[test]
fn absolute_links_must_spell_the_root() {
    if !symlinks_supported() {
        return;
    }
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let real: PathBuf = tmp.path().join("real");
    fs::create_dir_all(real.join("dir")).expect("create root");
    let configured: PathBuf = tmp.path().join("configured");
    let other: PathBuf = tmp.path().join("other");
    for alias in [&configured, &other] {
        symlink_dir(&real, alias).expect("create root alias");
    }
    let sandbox: Sandbox = Sandbox::new(configured.clone()).expect("create sandbox");
    for (name, root) in [
        ("canonical", sandbox.root()),
        ("configured", configured.as_path()),
        ("other", other.as_path()),
    ] {
        symlink_dir(&root.join("dir"), &real.join(name)).expect("create absolute link");
    }
    for name in ["canonical", "configured"] {
        let resolved: PathBuf = sandbox.resolve(&wire_path(name)).expect("root spelling");
        assert_eq!(resolved, sandbox.root().join("dir"));
    }
    // Another alias of the root is rejected without resolving it on the host.
    assert_escape(&sandbox, "other");
}

#[test]
fn namespace_operations_stay_in_the_directories_that_lookups_reached() {
    if !symlinks_supported() {
        return;
    }
    let outside: TempDir = TempDir::new().expect("create outside directory");
    for name in ["file", "gone", "linked"] {
        fs::write(outside.path().join(name), b"outside").expect("create outside file");
    }
    fs::create_dir(outside.path().join("sub")).expect("create outside directory");
    let (_tmp, sandbox) = make_sandbox();
    let dir: PathBuf = sandbox.root().join("dir");
    fs::create_dir_all(dir.join("sub")).expect("create directories");
    for name in ["file", "gone"] {
        fs::write(dir.join(name), b"inside").expect("create file");
    }
    // Hold the directory, but none of its entries: Windows does not move a directory whose entries
    // are open.
    let lookup = |name: &str| {
        sandbox
            .lookup(&wire_path(&format!("dir/{name}")), Final::NoFollow)
            .expect("look up entry")
    };
    let (mut created, sub, gone, file) =
        (lookup("new"), lookup("sub"), lookup("gone"), lookup("file"));
    let (linked, mut renamed) = (lookup("linked"), lookup("renamed"));
    let moved: PathBuf = sandbox.root().join("moved");
    fs::rename(&dir, &moved).expect("move directory");
    symlink_dir(outside.path(), &dir).expect("create outward link");

    created.create_dir(0o755).expect("create directory");
    sub.remove_dir().expect("remove directory");
    gone.unlink().expect("remove file");
    file.link(&linked).expect("link file");
    file.rename(&mut renamed).expect("rename file");

    assert!(moved.join("new").is_dir());
    assert!(!moved.join("sub").exists() && !moved.join("gone").exists());
    assert!(!moved.join("file").exists());
    for name in ["linked", "renamed"] {
        assert_eq!(fs::read(moved.join(name)).expect("read moved entry"), b"inside", "{name}");
    }
    let mut names: Vec<OsString> = fs::read_dir(outside.path())
        .expect("list outside directory")
        .map(|entry| entry.expect("outside entry").file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["file", "gone", "linked", "sub"], "nothing changes outside the root");
    for name in ["file", "gone", "linked"] {
        assert_eq!(fs::read(outside.path().join(name)).expect("read outside file"), b"outside");
    }
}

#[test]
fn created_directories_replace_the_entries_that_lookups_found() {
    let (_tmp, sandbox) = make_sandbox();
    let entry: PathBuf = sandbox.root().join("entry");
    fs::write(&entry, b"file").expect("create file");
    let mut lookup = sandbox
        .lookup(&wire_path("entry"), Final::FollowOrLink)
        .expect("look up entry");
    assert!(lookup.metadata().expect("inspect file").is_file());
    // A host process moves the file away after the lookup, so the directory can be created.
    let moved: PathBuf = sandbox.root().join("moved");
    fs::rename(&entry, &moved).expect("move file");
    lookup.create_dir(0o700).expect("create directory");
    assert!(lookup.metadata().expect("inspect directory").is_dir());
    // As a long mkdir does, set the exact mode through the lookup: only the new directory changes.
    #[cfg(target_os = "linux")]
    {
        use ::std::os::unix::fs::PermissionsExt;

        let before: fs::Permissions = fs::metadata(&moved).expect("inspect file").permissions();
        lookup
            .set_permissions(fs::Permissions::from_mode(0o751))
            .expect("set mode");
        let mode: u32 = fs::metadata(&entry)
            .expect("inspect directory")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o751);
        assert_eq!(fs::metadata(&moved).expect("inspect file").permissions(), before);
    }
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

#[cfg(windows)]
#[test]
fn windows_junction_escapes_are_rejected() {
    use ::std::process::Command;

    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("secret"), b"secret").expect("create secret");
    let (_tmp, sandbox) = make_sandbox();
    let junction: PathBuf = sandbox.root().join("junction");
    let output = Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(outside.path())
        .output()
        .expect("run mklink");
    assert!(output.status.success(), "mklink /J: {}", String::from_utf8_lossy(&output.stderr));
    for path in ["junction", "junction/secret", "junction/../x"] {
        assert_escape(&sandbox, path);
    }
    let link: PathBuf = sandbox
        .resolve_nofollow(&wire_path("junction"))
        .expect("junction");
    assert_eq!(link, junction);
}
