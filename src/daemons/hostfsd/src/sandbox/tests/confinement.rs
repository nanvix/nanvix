// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Confinement of lookups to the pinned root.

use super::*;
use crate::{
    DeniedPath,
    HostMount,
    namespace::{
        AnchoredPath,
        LookupPath,
        MountId,
    },
};
use ::std::{
    ffi::OsStr,
    fs::FileTimes,
    time::{
        Duration,
        SystemTime,
    },
};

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
    let (linked, mut renamed, symlink) = (lookup("linked"), lookup("renamed"), lookup("symlink"));
    let moved: PathBuf = sandbox.root().join("moved");
    fs::rename(&dir, &moved).expect("move directory");
    symlink_dir(outside.path(), &dir).expect("create outward link");

    created.create_dir(0o755).expect("create directory");
    sub.remove_dir().expect("remove directory");
    gone.unlink().expect("remove file");
    file.link(&linked).expect("link file");
    file.rename(&mut renamed).expect("rename file");
    symlink.symlink(OsStr::new("renamed")).expect("create link");

    assert!(moved.join("new").is_dir());
    assert!(!moved.join("sub").exists() && !moved.join("gone").exists());
    assert!(!moved.join("file").exists());
    for name in ["linked", "renamed", "symlink"] {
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

/// Returns `name` anchored at the directory at `path` of `namespace`.
fn anchored_at(namespace: &Namespace, path: &str, name: &str) -> AnchoredPath {
    let mut lookup: Lookup<'_> = namespace
        .lookup(&wire_path(path), Final::Follow)
        .expect("look up directory");
    let mount: MountId = lookup.mount().expect("mount of the directory");
    let dir: &File = lookup.handle().expect("open directory").expect("directory");
    namespace
        .anchor(mount, dir, wire_path(name))
        .expect("anchor path")
}

/// Walks the path of the directory of `anchor` in `namespace`, as a lookup of an anchored path does
/// before it resumes from that directory.
fn walk_to<'a>(namespace: &'a Namespace, anchor: &Anchor) -> Walker<'a> {
    let base: &Path = Path::new(anchor.base.as_str());
    let mut walker: Walker<'a> = Walker::in_namespace(namespace, base).expect("start walk");
    let walked = walk(&mut walker, FinalComponent::FollowExisting, MAX_SYMLINK_EXPANSIONS);
    assert!(walked.is_ok(), "walk the path of the directory");
    walker
}

/// Returns the kind of the error with which `walker` fails to resume from the directory of
/// `anchor`, if it does.
fn resume_error(walker: Walker<'_>, anchor: &Anchor) -> Option<ErrorKind> {
    let relative: &Path = Path::new(anchor.relative.as_str());
    walker
        .resume(relative, anchor)
        .err()
        .map(|error| error.kind())
}

/// A walk from the directory of an anchored path goes on only while that directory, and those that
/// the walk holds above it, still lie where the walk found them: once a host process moves the
/// directory, or on Linux a directory above it, out of the root after the walk of its path reached
/// it, the rest of the walk fails as missing instead of reaching entries out of the root, even if
/// the directory moves back to its path, below another directory.
#[test]
fn anchored_walks_stop_once_their_directory_leaves_the_root() {
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    let (root, outside): (PathBuf, PathBuf) = (tmp.path().join("root"), tmp.path().join("outside"));
    fs::create_dir_all(root.join("up/dir")).expect("create directories");
    fs::create_dir(&outside).expect("create outside directory");
    let mounts: Vec<HostMount> =
        vec![HostMount::parse("rw", &root.to_string_lossy(), "/mnt").expect("parse mount")];
    let namespace: Namespace = Namespace::new(mounts, Vec::new()).expect("create namespace");
    let anchored: AnchoredPath = anchored_at(&namespace, "up/dir", "name");
    let anchor: &Anchor = anchored.anchor().expect("anchored path");
    let walker: Walker<'_> = walk_to(&namespace, anchor);
    assert_eq!(resume_error(walker, anchor), None, "the directory lies at its path");

    let walker: Walker<'_> = walk_to(&namespace, anchor);
    fs::rename(root.join("up/dir"), outside.join("dir")).expect("move directory out");
    assert_eq!(resume_error(walker, anchor), Some(ErrorKind::NotFound));
    fs::rename(outside.join("dir"), root.join("up/dir")).expect("move directory back");

    // Windows moves no directory that holds an open entry.
    #[cfg(target_os = "linux")]
    {
        let walker: Walker<'_> = walk_to(&namespace, anchor);
        fs::rename(root.join("up"), outside.join("up")).expect("move directory above out");
        assert_eq!(resume_error(walker, anchor), Some(ErrorKind::NotFound));
        fs::rename(outside.join("up"), root.join("up")).expect("move directory above back");

        // The directory moves back to its path, but the one that the walk holds above it, to which
        // `..` returns, stays out of the root.
        let walker: Walker<'_> = walk_to(&namespace, anchor);
        fs::rename(root.join("up"), outside.join("up")).expect("move directory above out");
        fs::create_dir(root.join("up")).expect("replace directory above");
        fs::rename(outside.join("up/dir"), root.join("up/dir")).expect("move directory back");
        assert_eq!(resume_error(walker, anchor), Some(ErrorKind::NotFound));
    }
}

/// A walk from the directory of an anchored path goes on only while the directories that it holds
/// above it, to which `..` returns, are still those that their names name, across the mounts below
/// them too: once a host process renames one of them, here to a denied name, and puts another
/// directory at its name, the rest of the walk fails as missing instead of reaching the denied
/// directory through the one that it holds.
#[test]
fn anchored_walks_stop_once_a_directory_above_them_is_renamed() {
    let [outer, inner]: [TempDir; 2] =
        ::std::array::from_fn(|_| TempDir::new().expect("create tempdir"));
    fs::create_dir(outer.path().join("up")).expect("create directory above the mount");
    fs::create_dir(inner.path().join("dir")).expect("create directory in the mount");
    let mounts: Vec<HostMount> = [(outer.path(), "/mnt"), (inner.path(), "/mnt/up/cut")]
        .iter()
        .map(|(host, guest)| {
            HostMount::parse("rw", &host.to_string_lossy(), guest).expect("parse mount")
        })
        .collect();
    let denied: Vec<DeniedPath> = vec![DeniedPath::new("/mnt/secret").expect("parse denied path")];
    let namespace: Namespace = Namespace::new(mounts, denied).expect("create namespace");
    let anchored: AnchoredPath = anchored_at(&namespace, "up/cut/dir", "../../file");
    let anchor: &Anchor = anchored.anchor().expect("anchored path");
    let walker: Walker<'_> = walk_to(&namespace, anchor);
    assert_eq!(resume_error(walker, anchor), None, "the directories lie at their paths");

    let walker: Walker<'_> = walk_to(&namespace, anchor);
    let up: PathBuf = outer.path().join("up");
    fs::rename(&up, outer.path().join("secret")).expect("rename directory above to a denied name");
    fs::create_dir(&up).expect("replace directory above");
    assert_eq!(resume_error(walker, anchor), Some(ErrorKind::NotFound));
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

#[test]
fn metadata_operations_stay_in_the_directories_that_lookups_reached() {
    if !symlinks_supported() {
        return;
    }
    let outside: TempDir = TempDir::new().expect("create outside directory");
    let victim: PathBuf = outside.path().join("file");
    fs::write(&victim, b"outside").expect("create outside file");
    let before: fs::Metadata = fs::metadata(&victim).expect("inspect outside file");
    let (_tmp, sandbox) = make_sandbox();
    let dir: PathBuf = sandbox.root().join("dir");
    fs::create_dir(&dir).expect("create directory");
    fs::write(dir.join("file"), b"inside").expect("create file");
    let lookup = || {
        sandbox
            .lookup(&wire_path("dir/file"), Final::NoFollow)
            .expect("look up file")
    };
    let (mut times, mut permissions) = (lookup(), lookup());
    let moved: PathBuf = sandbox.root().join("moved");
    fs::rename(&dir, &moved).expect("move directory");
    symlink_dir(outside.path(), &dir).expect("create outward link");

    let time: SystemTime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    times
        .set_times(FileTimes::new().set_modified(time))
        .expect("set times");
    let mut readonly: fs::Permissions = before.permissions();
    readonly.set_readonly(true);
    permissions
        .set_permissions(readonly)
        .expect("set permissions");

    let inside: fs::Metadata = fs::metadata(moved.join("file")).expect("inspect moved file");
    assert_eq!(inside.modified().expect("modification time"), time);
    assert!(inside.permissions().readonly());
    let after: fs::Metadata = fs::metadata(&victim).expect("inspect outside file");
    assert_eq!(after.permissions(), before.permissions(), "nothing changes outside the root");
    assert_eq!(after.modified().expect("time"), before.modified().expect("time"));
}

#[test]
fn link_times_go_to_the_link_that_the_lookup_found() {
    if !symlinks_supported() {
        return;
    }
    let (_tmp, sandbox) = make_sandbox();
    fs::write(sandbox.root().join("file"), b"inside").expect("create file");
    symlink_file(Path::new("file"), &sandbox.root().join("link")).expect("create link");
    let mut lookup = sandbox
        .lookup(&wire_path("link"), Final::NoFollow)
        .expect("look up link");
    assert_eq!(lookup.inspect().expect("inspect link"), Some(EntryKind::Symlink));
    // A host process moves the link away and puts another link at its name.
    fs::rename(sandbox.root().join("link"), sandbox.root().join("moved")).expect("move link");
    symlink_file(Path::new("file"), &sandbox.root().join("link")).expect("replace link");
    let time: SystemTime = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
    lookup
        .set_times(FileTimes::new().set_modified(time))
        .expect("set times");
    let modified = |name: &str| {
        fs::symlink_metadata(sandbox.root().join(name))
            .and_then(|metadata| metadata.modified())
            .expect("link time")
    };
    assert_eq!(modified("moved"), time);
    assert_ne!(modified("link"), time);
    assert_ne!(modified("file"), time);
}

#[cfg(target_os = "linux")]
#[test]
fn owners_go_to_the_entries_that_lookups_found() {
    use ::std::os::unix::fs::MetadataExt;

    let (_tmp, sandbox) = make_sandbox();
    let root: &Path = sandbox.root();
    fs::write(root.join("file"), b"inside").expect("create file");
    symlink_file(Path::new("file"), &root.join("link")).expect("create link");
    let lookup = |name: &str, last: Final| {
        sandbox
            .lookup(&wire_path(name), last)
            .expect("look up entry")
    };
    let (mut file, mut link) = (lookup("file", Final::Follow), lookup("link", Final::NoFollow));
    assert!(file.metadata().expect("inspect file").is_file());
    assert!(link.metadata().expect("inspect link").is_symlink());
    // A host process moves both entries away and puts others at their names.
    for name in ["file", "link"] {
        fs::rename(root.join(name), root.join(format!("moved-{name}"))).expect("move entry");
    }
    fs::write(root.join("file"), b"replacement").expect("replace file");
    symlink_file(Path::new("moved-file"), &root.join("link")).expect("replace link");
    // Only root may give the entries another owner, but setting the same one updates their change
    // time, after a tick of the coarse clock that the file system may use.
    // SAFETY: the call only reads the effective user of the process.
    let privileged: bool = unsafe { libc::geteuid() } == 0;
    let owner: u32 = if privileged {
        4242
    } else {
        fs::metadata(root).expect("inspect root").uid()
    };
    let status = |name: &str| {
        let metadata: fs::Metadata = fs::symlink_metadata(root.join(name)).expect("inspect entry");
        (metadata.uid(), metadata.ctime(), metadata.ctime_nsec())
    };
    let names: [&str; 4] = ["moved-file", "moved-link", "file", "link"];
    let before: Vec<(u32, i64, i64)> = names.iter().map(|name| status(name)).collect();
    ::std::thread::sleep(Duration::from_millis(50));
    file.chown(Some(owner), None)
        .expect("change the owner of the file");
    link.chown(Some(owner), None)
        .expect("change the owner of the link");
    for (name, before) in names.into_iter().zip(before) {
        let after: (u32, i64, i64) = status(name);
        let pinned: bool = name.starts_with("moved-");
        assert_eq!(after != before, pinned, "{name}");
        assert_eq!(after.0 == owner, pinned || !privileged, "{name}");
    }
}

#[test]
fn dotdot_cannot_leave_the_root_through_a_link() {
    if !symlinks_supported() {
        return;
    }
    let (tmp, sandbox) = make_sandbox();
    fs::create_dir(sandbox.root().join("dir")).expect("create directory");
    symlink_dir(Path::new("dir"), &sandbox.root().join("alias")).expect("create link");
    symlink_dir(Path::new(".."), &sandbox.root().join("up")).expect("create parent link");
    for path in ["alias/../..", "alias/../../x", "up", "up/x", "dir/../up/x"] {
        assert_escape(&sandbox, path);
    }
    // Leaving the root and entering it again through its own name is an escape as well.
    let name: String = tmp
        .path()
        .file_name()
        .expect("root name")
        .to_string_lossy()
        .into_owned();
    assert_escape(&sandbox, &format!("../{name}/dir"));
}

#[test]
fn links_into_another_root_are_rejected() {
    if !symlinks_supported() {
        return;
    }
    let tmp: TempDir = TempDir::new().expect("create tempdir");
    for name in ["a", "b"] {
        fs::create_dir_all(tmp.path().join(name).join("dir")).expect("create root");
    }
    let a: Sandbox = Sandbox::new(tmp.path().join("a")).expect("create first sandbox");
    let b: Sandbox = Sandbox::new(tmp.path().join("b")).expect("create second sandbox");
    symlink_dir(&b.root().join("dir"), &a.root().join("absolute")).expect("absolute link");
    let relative: PathBuf = Path::new("..").join("b").join("dir");
    symlink_dir(&relative, &a.root().join("relative")).expect("relative link");
    for name in ["absolute", "relative"] {
        assert_escape(&a, name);
        assert_escape(&a, &format!("{name}/child"));
    }
    assert!(b.resolve(&wire_path("dir")).is_ok(), "each root reaches its own entries");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_link_targets_with_a_trailing_separator_require_a_directory() {
    let (_tmp, sandbox) = make_sandbox();
    fs::write(sandbox.root().join("file"), b"x").expect("create file");
    fs::create_dir(sandbox.root().join("dir")).expect("create directory");
    for (name, target) in [
        ("file-slash", "file/"),
        ("file-dot", "file/."),
        ("dir-slash", "dir/"),
    ] {
        symlink_file(Path::new(target), &sandbox.root().join(name)).expect("create link");
    }
    for name in ["file-slash", "file-dot"] {
        let error: io::Error = sandbox
            .resolve(&wire_path(name))
            .expect_err("as for the kernel, the target must be a directory");
        assert_eq!(error.kind(), ErrorKind::NotADirectory);
    }
    let resolved: PathBuf = sandbox
        .resolve(&wire_path("dir-slash"))
        .expect("directory target");
    assert_eq!(resolved, sandbox.root().join("dir"));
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
