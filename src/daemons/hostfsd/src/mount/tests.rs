// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

/// Guest directories are kept normalized, the mount point itself included.
#[test]
fn guest_directories_are_normalized() {
    for (directory, normalized) in [
        ("/mnt", "/mnt"),
        ("/mnt/", "/mnt"),
        ("/mnt//data/", "/mnt/data"),
        ("/mnt/a/b", "/mnt/a/b"),
    ] {
        let mount: HostMount = HostMount::parse("rw", "host", directory).expect("valid mount");
        assert_eq!(mount.guest_directory(), normalized, "{directory}");
    }
    let mount: HostMount = HostMount::parse("ro", "host", "/mnt//a//b/").expect("valid mount");
    assert_eq!(mount.access(), MountAccess::ReadOnly);
    assert_eq!(mount.host_directory(), Path::new("host"));
}

/// Guest directories must be the mount point or lie beneath it, with plain components only.
#[test]
fn invalid_guest_directories_are_rejected() {
    for directory in [
        "",
        "mnt",
        "mnt/data",
        "/",
        "/mntdata",
        "//mnt",
        "/tmp",
        "/mnt/.",
        "/mnt/..",
        "/mnt/a/../b",
        "/mnt/./a",
        "/mnt/a\\b",
    ] {
        assert_eq!(
            HostMount::parse("rw", "host", directory),
            Err(InvalidHostMount::GuestDirectory(directory.to_string())),
            "{directory:?}"
        );
    }
}

/// The access is `ro` or `rw`, and nothing else.
#[test]
fn access_is_ro_or_rw() {
    assert_eq!("rw".parse::<MountAccess>(), Ok(MountAccess::ReadWrite));
    assert_eq!("ro".parse::<MountAccess>(), Ok(MountAccess::ReadOnly));
    for access in ["", "RO", "r", "read-only", "rw "] {
        assert_eq!(
            HostMount::parse(access, "host", "/mnt"),
            Err(InvalidHostMount::Access(access.to_string())),
            "{access:?}"
        );
    }
    assert_eq!(MountAccess::ReadOnly.to_string(), "ro");
    assert_eq!(MountAccess::ReadWrite.to_string(), "rw");
}

/// Denied paths are normalized and checked as guest directories are, and must lie in or above a
/// host mount, compared component by component.
#[test]
fn denied_paths_lie_in_or_above_a_mount() {
    let denied: DeniedPath = DeniedPath::new("/mnt//a/b/").expect("valid denied path");
    assert_eq!(denied.guest_path(), "/mnt/a/b");
    for path in ["/tmp", "/mnt/..", "/mnt/a:b"] {
        assert_eq!(DeniedPath::new(path), Err(InvalidHostMount::DeniedPath(path.to_string())));
    }
    let mounts: [HostMount; 1] = [HostMount::parse("rw", "host", "/mnt/a/b").expect("valid mount")];
    for (path, mapped) in [
        ("/mnt", true),
        ("/mnt/a", true),
        ("/mnt/a/b", true),
        ("/mnt/a/b/c", true),
        ("/mnt/a/bc", false),
        ("/mnt/a/c", false),
        ("/mnt/c", false),
    ] {
        let denied: DeniedPath = DeniedPath::new(path).expect("valid denied path");
        let expected: Result<(), InvalidHostMount> = match mapped {
            true => Ok(()),
            false => Err(InvalidHostMount::UnmappedDeniedPath(path.to_string())),
        };
        assert_eq!(denied.check(&mounts), expected, "{path}");
    }
}
