// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration tests for the host mounts of the hostfsd handler.
//!
//! These tests serve several host directories in one namespace and check, through the wire format,
//! that each path reaches the mount that serves it, that the mount points are directories that the
//! guest can list but not change, that read-only mounts reject every change, and that descriptors
//! keep the policy of the mount that they were opened in.

use hostfs_api::{
    OperationId,
    *,
};
use hostfsd::{
    DeniedPath,
    HostFsHandler,
    HostMount,
};
use std::{
    ffi::OsString,
    fs,
    io,
    path::Path,
};
use sys::ipc::Message;
use sysapi::{
    fcntl::{
        file_access_mode::{
            O_RDONLY,
            O_RDWR,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CREAT,
            O_DIRECTORY,
            O_TRUNC,
        },
    },
    sys_stat::UTIME_NOW,
    time::timespec,
    unistd::access_mode::{
        R_OK,
        W_OK,
    },
};
use syscall::{
    SystemCallMessageKind,
    message::SystemCallMessagePart,
};
use tempfile::TempDir;

//==================================================================================================
// Test Helpers
//==================================================================================================

/// Operation identifier of every request.
const OP_ID: OperationId = OperationId::from_le_bytes([7, 0, 0, 0]);

/// Creates a handler that serves `mounts`, given as access, host directory, and guest directory.
fn handler(mounts: &[(&str, &Path, &str)]) -> HostFsHandler {
    denying(mounts, &[]).expect("create handler")
}

/// Creates a handler that serves `mounts`, as [`handler`] does, and denies the `denied` paths.
fn denying(mounts: &[(&str, &Path, &str)], denied: &[&str]) -> io::Result<HostFsHandler> {
    let mounts: Vec<HostMount> = mounts
        .iter()
        .map(|(access, host, guest)| {
            HostMount::parse(access, &host.to_string_lossy(), guest).expect("valid mount")
        })
        .collect();
    let denied: Vec<DeniedPath> = denied
        .iter()
        .map(|path| DeniedPath::new(path).expect("valid denied path"))
        .collect();
    HostFsHandler::with_mounts(mounts, denied)
}

/// Sends `data`, a serialized long request, in parts of `kind`, and returns the response.
fn long_request(
    handler: &mut HostFsHandler,
    kind: SystemCallMessageKind,
    data: Option<Vec<u8>>,
) -> [u8; Message::PAYLOAD_SIZE] {
    let data: Vec<u8> = data.expect("serialize request");
    let total: u16 = data.len().div_ceil(SystemCallMessagePart::PAYLOAD_SIZE) as u16;
    let mut response: Option<[u8; Message::PAYLOAD_SIZE]> = None;
    for (index, chunk) in data.chunks(SystemCallMessagePart::PAYLOAD_SIZE).enumerate() {
        // Kind, operation identifier, part count, part number, chunk length, and chunk.
        let mut part: [u8; Message::PAYLOAD_SIZE] = [0; Message::PAYLOAD_SIZE];
        set_kind(&mut part, kind as u16);
        set_op_id(&mut part, OP_ID);
        part[6..8].copy_from_slice(&total.to_le_bytes());
        part[8..10].copy_from_slice(&(index as u16).to_le_bytes());
        part[10] = chunk.len() as u8;
        part[11..11 + chunk.len()].copy_from_slice(chunk);
        response = handler.handle_request(&part);
    }
    response.expect("response to the final part")
}

/// Sends a single-message request, and returns its response, after dropping any continuation.
fn request(
    handler: &mut HostFsHandler,
    payload: [u8; Message::PAYLOAD_SIZE],
) -> [u8; Message::PAYLOAD_SIZE] {
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).expect("response");
    while handler.take_next_response_part().is_some() {}
    response
}

/// Returns the status that leads the data of `response`.
fn status(response: &[u8; Message::PAYLOAD_SIZE]) -> i32 {
    i32::from_le_bytes(
        response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
            .try_into()
            .expect("status"),
    )
}

/// Opens `path` with `flags`, and returns the remote descriptor or the error code.
fn open(handler: &mut HostFsHandler, path: &str, flags: i32) -> i32 {
    let data: Option<Vec<u8>> =
        long_msg::serialize_long_open_request(OP_ID, flags, 0o644, path.as_bytes());
    OpenResponse::decode(&long_request(handler, SystemCallMessageKind::HostFsOpenRequestPart, data))
        .fd
}

/// Returns the status of a path request of `kind` built by `serialize` for `path`.
fn path_status(
    handler: &mut HostFsHandler,
    kind: SystemCallMessageKind,
    data: Option<Vec<u8>>,
) -> i32 {
    let response: [u8; Message::PAYLOAD_SIZE] = long_request(handler, kind, data);
    while handler.take_next_response_part().is_some() {}
    status(&response)
}

/// Returns the metadata that a following stat of `path` reports.
fn stat_path(handler: &mut HostFsHandler, path: &str) -> LstatResponse {
    let data: Option<Vec<u8>> = long_msg::serialize_long_lstat_request(OP_ID, path.as_bytes());
    let response: [u8; Message::PAYLOAD_SIZE] =
        long_request(handler, SystemCallMessageKind::HostFsPathStatRequestPart, data);
    while handler.take_next_response_part().is_some() {}
    LstatResponse::decode(&response).expect("decode stat")
}

/// Lists the directory `path`, and returns the sorted names.
fn list(handler: &mut HostFsHandler, path: &str) -> Vec<String> {
    let fd: i32 = open(handler, path, O_RDONLY | O_DIRECTORY);
    assert!(fd > 0, "open {path:?}: {fd}");
    let names: Vec<String> = list_open(handler, fd);
    close(handler, fd);
    names
}

/// Lists the directory `path`, and returns each entry, sorted by name, as its name, followed by `/`
/// for a directory, then by a space and its size.
fn entries(handler: &mut HostFsHandler, path: &str) -> Vec<String> {
    let fd: i32 = open(handler, path, O_RDONLY | O_DIRECTORY);
    assert!(fd > 0, "open {path:?}: {fd}");
    let entries: Vec<(String, bool, u64)> = open_entries(handler, fd);
    close(handler, fd);
    entries
        .into_iter()
        .map(|(name, dir, size)| format!("{name}{} {size}", if dir { "/" } else { "" }))
        .collect()
}

/// Lists the open directory `fd`, and returns the sorted names.
fn list_open(handler: &mut HostFsHandler, fd: i32) -> Vec<String> {
    open_entries(handler, fd)
        .into_iter()
        .map(|(name, ..)| name)
        .collect()
}

/// Lists the open directory `fd`, and returns its entries, sorted: name, directory flag, and size.
fn open_entries(handler: &mut HostFsHandler, fd: i32) -> Vec<(String, bool, u64)> {
    let mut entries: Vec<(String, bool, u64)> = Vec::new();
    for offset in 0u32.. {
        let payload: [u8; Message::PAYLOAD_SIZE] = ReadDirRequest {
            fd,
            _reserved: 0,
            offset,
        }
        .serialize(SystemCallMessageKind::HostFsReadDirRequest as u16, OP_ID);
        let entry: ReadDirEntry = ReadDirEntry::decode(&request(handler, payload));
        assert_eq!(entry.status, 0, "list {fd}");
        if entry.name_len == 0 {
            break;
        }
        let name: &[u8] = &entry.name[..entry.name_len as usize];
        let name: String = String::from_utf8(name.to_vec()).expect("UTF-8 name");
        entries.push((name, entry.is_dir != 0, entry.size));
    }
    entries.sort();
    entries
}

/// Reads up to 64 bytes from the start of the file `path`.
fn read(handler: &mut HostFsHandler, path: &str) -> Vec<u8> {
    let fd: i32 = open(handler, path, O_RDONLY);
    assert!(fd > 0, "open {path:?}: {fd}");
    let payload: [u8; Message::PAYLOAD_SIZE] = ReadRequest {
        fd,
        count: 64,
        offset: 0,
    }
    .serialize(SystemCallMessageKind::HostFsReadRequest as u16, OP_ID);
    let response: ReadResponse = ReadResponse::decode(&request(handler, payload));
    close(handler, fd);
    let length: usize = usize::try_from(response.bytes_read).expect("read {path:?}");
    response.data[..length].to_vec()
}

/// Closes the remote descriptor `fd`.
fn close(handler: &mut HostFsHandler, fd: i32) {
    let payload: [u8; Message::PAYLOAD_SIZE] =
        CloseRequest { fd }.serialize(SystemCallMessageKind::HostFsCloseRequest as u16, OP_ID);
    assert_eq!(status(&request(handler, payload)), 0, "close {fd}");
}

/// Writes `data` at the start of the file of `fd`, and returns the count or the error code.
fn write(handler: &mut HostFsHandler, fd: i32, data: &[u8]) -> i32 {
    let payload: [u8; Message::PAYLOAD_SIZE] = WriteRequest::from_slice(fd, 0, data)
        .serialize(SystemCallMessageKind::HostFsWriteRequest as u16, OP_ID);
    WriteResponse::decode(&request(handler, payload)).bytes_written
}

/// Returns the statuses of the descriptor-based changes of `fd`: truncate, chmod, and utimens.
fn descriptor_changes(handler: &mut HostFsHandler, fd: i32) -> [i32; 3] {
    let truncate: [u8; Message::PAYLOAD_SIZE] = TruncateRequest { fd, length: 0 }
        .serialize(SystemCallMessageKind::HostFsTruncateRequest as u16, OP_ID);
    let chmod: [u8; Message::PAYLOAD_SIZE] = ChmodRequest::new(fd, 0o600)
        .serialize(SystemCallMessageKind::HostFsFchmodRequest as u16, OP_ID);
    let times: [timespec; 2] = [timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW,
    }; 2];
    let utimens: [u8; Message::PAYLOAD_SIZE] = UpdateTimesRequest { fd, times }
        .serialize(SystemCallMessageKind::HostFsUpdateTimesRequest as u16, OP_ID);
    [truncate, chmod, utimens].map(|payload| status(&request(handler, payload)))
}

/// Returns the flags of the statistics of the file system that holds `path`.
fn statvfs_flags(handler: &mut HostFsHandler, path: &str) -> u32 {
    let data: Option<Vec<u8>> = long_msg::serialize_long_lstat_request(OP_ID, path.as_bytes());
    let response: [u8; Message::PAYLOAD_SIZE] =
        long_request(handler, SystemCallMessageKind::HostFsStatVfsRequestPart, data);
    assert_eq!(StatVfsResponse::decode(&response).status, 0, "statvfs {path:?}");
    let files: [u8; Message::PAYLOAD_SIZE] =
        handler.take_next_response_part().expect("file-node counts");
    StatVfsFilesResponse::decode(&files).flags
}

/// Opens `path` for reading, closes it, and returns the identifier of its file that the open
/// reported.
fn open_id(handler: &mut HostFsHandler, path: &str) -> Option<HostFileId> {
    let data: Option<Vec<u8>> =
        long_msg::serialize_long_open_request(OP_ID, O_RDONLY, 0o644, path.as_bytes());
    let response: [u8; Message::PAYLOAD_SIZE] =
        long_request(handler, SystemCallMessageKind::HostFsOpenRequestPart, data);
    let response: OpenResponse = OpenResponse::decode(&response);
    assert!(response.fd > 0, "open {path:?}: {}", response.fd);
    close(handler, response.fd);
    response.id
}

/// Creates a temporary host directory that holds `files`, given as path and contents.
fn host_directory(files: &[(&str, &[u8])]) -> TempDir {
    let dir: TempDir = TempDir::new().expect("create tempdir");
    for (path, contents) in files {
        let path: std::path::PathBuf = dir.path().join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("create directories");
        fs::write(path, contents).expect("write file");
    }
    dir
}

/// A host directory that nobody may list while this lives, on Windows.
#[cfg(windows)]
struct Unlisted<'a>(&'a Path);

#[cfg(windows)]
impl<'a> Unlisted<'a> {
    /// Denies everyone the listing of `dir`, or returns `None` if the host still lists it, as it
    /// does for a user who bypasses such denials.
    fn new(dir: &'a Path) -> Option<Self> {
        let status: std::process::ExitStatus = std::process::Command::new("icacls")
            .arg(dir)
            .args(["/deny", "*S-1-1-0:(RD)"])
            .stdout(std::process::Stdio::null())
            .status()
            .expect("run icacls");
        assert!(status.success(), "deny the listing of {dir:?}");
        let unlisted: Self = Self(dir);
        fs::read_dir(dir).is_err().then_some(unlisted)
    }
}

#[cfg(windows)]
impl Drop for Unlisted<'_> {
    fn drop(&mut self) {
        // The temporary directory can be removed only once it can be listed again.
        let _ = std::process::Command::new("icacls")
            .arg(self.0)
            .args(["/remove:d", "*S-1-1-0"])
            .stdout(std::process::Stdio::null())
            .status();
    }
}

/// Makes `link` a symbolic link to `target`, and returns whether the host lets this process create
/// symbolic links, which Windows reserves to Developer Mode and administrators. hostfsd follows a
/// link itself, whether Windows takes it for a link to a file or to a directory.
fn symlink(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    let result: io::Result<()> = std::os::unix::fs::symlink(target, link);
    #[cfg(windows)]
    let result: io::Result<()> = std::os::windows::fs::symlink_file(target, link);
    result.is_ok()
}

//==================================================================================================
// Tests
//==================================================================================================

/// Each path reaches the mount whose guest directory is the longest one that it reaches, so files
/// with the same name never cross mounts, and the mount points show in synthetic directories and
/// in the listings of the directories that hold them.
#[test]
fn paths_reach_the_deepest_mount() {
    let rw: TempDir = host_directory(&[("same.txt", b"rw"), ("dir/inner.txt", b"inner")]);
    let ro: TempDir = host_directory(&[("same.txt", b"ro"), ("nested/same.txt", b"hidden")]);
    let nested: TempDir = host_directory(&[("same.txt", b"nested")]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", rw.path(), "/mnt/data/rw"),
        ("ro", ro.path(), "/mnt/data/ro"),
        ("rw", nested.path(), "/mnt/data/ro/nested"),
    ]);

    for (path, contents) in [
        ("data/rw/same.txt", &b"rw"[..]),
        ("data/ro/same.txt", b"ro"),
        ("data/ro/nested/same.txt", b"nested"),
        ("data/ro/nested/../same.txt", b"ro"),
        ("data/rw/dir/../../ro/same.txt", b"ro"),
    ] {
        assert_eq!(read(&mut handler, path), contents, "{path}");
    }
    assert_eq!(list(&mut handler, ""), ["data"]);
    assert_eq!(list(&mut handler, "data"), ["ro", "rw"]);
    // The mount point hides the directory of the same name of the enclosing mount.
    assert_eq!(list(&mut handler, "data/ro"), ["nested", "same.txt"]);
    assert_eq!(list(&mut handler, "data/ro/nested"), ["same.txt"]);

    let synthetic: LstatResponse = stat_path(&mut handler, "data");
    assert_eq!(synthetic.status, 0);
    assert_eq!(synthetic.kind, file_kind::DIRECTORY);
    assert_eq!(synthetic.mode & 0o777, 0o700);
    assert_eq!(stat_path(&mut handler, "data/missing").status, HOSTFS_ERR_NOT_FOUND);
    assert_eq!(stat_path(&mut handler, "data/ro").kind, file_kind::DIRECTORY);
}

/// A node hides every host entry whose name the host takes for its own, so on Windows, which
/// ignores case, listings show no other spelling of the name of a node.
#[test]
fn listings_hide_every_spelling_of_a_node() {
    let root: TempDir = host_directory(&[("Data/hidden.txt", b"hidden")]);
    let data: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", root.path(), "/mnt"),
        ("ro", data.path(), "/mnt/data"),
    ]);

    let expected: &[&str] = if cfg!(windows) {
        &["data"]
    } else {
        &["Data", "data"]
    };
    assert_eq!(list(&mut handler, ""), expected);
}

/// On Windows, a mount point named with the short name of a host entry hides that entry from the
/// listings of the directory that holds it, which list it under its long name.
#[cfg(windows)]
#[test]
fn listings_hide_entries_that_short_names_reach() {
    let root: TempDir = host_directory(&[("OtherLongName/secret.txt", b"hidden")]);
    if !root.path().join("OTHERL~1").exists() {
        println!("skipping: the volume creates no short names");
        return;
    }
    let data: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", root.path(), "/mnt"),
        ("ro", data.path(), "/mnt/OTHERL~1"),
    ]);

    assert_eq!(list(&mut handler, ""), ["OTHERL~1"]);
}

/// On Windows, a listing through a descriptor that the guest opened before the host denied the
/// listing of its directory still lists the host entries, but hides the entry that a mount point
/// named with its short name reaches: the records that the listing reads tell the short names, so
/// it needs no other query.
#[cfg(windows)]
#[test]
fn listings_of_open_directories_hide_entries_that_short_names_reach() {
    let root: TempDir = host_directory(&[
        ("OtherLongName/secret.txt", b"hidden"),
        ("visible.txt", b"listed"),
    ]);
    if !root.path().join("OTHERL~1").exists() {
        println!("skipping: the volume creates no short names");
        return;
    }
    let data: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", root.path(), "/mnt"),
        ("ro", data.path(), "/mnt/OTHERL~1"),
    ]);
    let fd: i32 = open(&mut handler, "", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0, "open the mount root: {fd}");
    let Some(_unlisted) = Unlisted::new(root.path()) else {
        println!("skipping: the host lets this user list any directory");
        return;
    };

    // The host entry next to the hidden one shows that the descriptor still lists the directory.
    assert_eq!(list_open(&mut handler, fd), ["OTHERL~1", "visible.txt"]);
    close(&mut handler, fd);
}

/// On Windows, the name of a stream of a host file that a mount point hides leads to the mount
/// point, so no stream of that file can be created through it, whether it exists or not.
#[cfg(windows)]
#[test]
fn hidden_files_get_no_streams() {
    let root: TempDir = host_directory(&[("notes", b"hidden")]);
    let data: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", root.path(), "/mnt"),
        ("ro", data.path(), "/mnt/notes"),
    ]);

    let flags: i32 = O_WRONLY | O_CREAT | ::sysapi::fcntl::file_creation_flags::O_EXCL;
    assert_eq!(open(&mut handler, "notes:new", flags), HOSTFS_ERR_EXISTS);
    assert!(fs::metadata(root.path().join("notes:new")).is_err(), "a stream was created");
}

/// On Windows, hostfsd tells the other names of a mount point apart from the records of the host
/// directory that holds it, which a path that spells the mount point, or a stream of it, does not
/// need, but a path that spells another entry there does: it fails if hostfsd may not list them.
/// The same goes for denied paths, so a mount still carves its subtree out of a denied directory.
#[cfg(windows)]
#[test]
fn unlisted_directories_lead_to_mount_points() {
    let root: TempDir = host_directory(&[("private/key.txt", b"key"), ("other.txt", b"other")]);
    let public: TempDir = host_directory(&[("file.txt", b"public")]);
    let mounts: [(&str, &Path, &str); 2] = [
        ("rw", root.path(), "/mnt"),
        ("ro", public.path(), "/mnt/private/public"),
    ];
    let mut handler: HostFsHandler = denying(&mounts, &["/mnt/private"]).expect("create handler");
    let Some(_unlisted) = Unlisted::new(root.path()) else {
        println!("skipping: the host lets this user list any directory");
        return;
    };

    for path in [
        "private/public/file.txt",
        "private::$INDEX_ALLOCATION/public/file.txt",
    ] {
        assert_eq!(read(&mut handler, path), b"public", "{path}");
    }
    assert_eq!(open(&mut handler, "private/key.txt", O_RDONLY), HOSTFS_ERR_PERMISSION);
    assert_eq!(stat_path(&mut handler, "other.txt").status, HOSTFS_ERR_PERMISSION);
}

/// A read-only mount may be read, but every change fails with `EROFS`, whatever the permissions of
/// the host, after the errors that Linux reports first.
#[test]
fn read_only_mount_rejects_every_change() {
    use SystemCallMessageKind::*;
    let ro: TempDir = host_directory(&[("file.txt", b"ro"), ("dir/inner.txt", b"inner")]);
    let rw: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler =
        handler(&[("ro", ro.path(), "/mnt/ro"), ("rw", rw.path(), "/mnt/rw")]);
    let now: [timespec; 2] = [timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW,
    }; 2];

    let changes: [(SystemCallMessageKind, Option<Vec<u8>>); 9] = [
        (HostFsMkdirRequestPart, long_msg::serialize_long_mkdir_request(OP_ID, 0o755, b"ro/new")),
        (HostFsUnlinkRequestPart, long_msg::serialize_long_unlink_request(OP_ID, b"ro/file.txt")),
        (HostFsRmdirRequestPart, long_msg::serialize_long_rmdir_request(OP_ID, b"ro/dir")),
        (
            HostFsRenameRequestPart,
            long_msg::serialize_long_rename_request(OP_ID, b"ro/file.txt", b"ro/moved.txt"),
        ),
        (
            HostFsLinkRequestPart,
            long_msg::serialize_long_link_request(OP_ID, 0, b"ro/file.txt", b"ro/link.txt"),
        ),
        (
            HostFsSymlinkRequestPart,
            long_msg::serialize_long_symlink_request(OP_ID, b"file.txt", b"ro/symlink"),
        ),
        (
            HostFsChmodRequestPart,
            long_msg::serialize_long_mode_path_request(OP_ID, 0o600, 0, b"ro/file.txt"),
        ),
        (
            HostFsAccessRequestPart,
            long_msg::serialize_long_mode_path_request(OP_ID, W_OK, 0, b"ro/dir"),
        ),
        (
            HostFsUpdateTimesAtRequestPart,
            long_msg::serialize_long_update_times_request(OP_ID, 0, &now, b"ro/file.txt"),
        ),
    ];
    for (kind, data) in changes {
        assert_eq!(path_status(&mut handler, kind, data), HOSTFS_ERR_READ_ONLY, "{kind:?}");
    }
    for flags in [O_WRONLY, O_RDWR, O_RDONLY | O_TRUNC, O_WRONLY | O_CREAT] {
        assert_eq!(open(&mut handler, "ro/file.txt", flags), HOSTFS_ERR_READ_ONLY, "{flags:#x}");
    }
    assert_eq!(open(&mut handler, "ro/new.txt", O_RDONLY | O_CREAT), HOSTFS_ERR_READ_ONLY);

    // As on Linux, an entry to create that exists fails with `EEXIST`, a missing entry to update
    // fails with `ENOENT`, a missing entry to remove fails with `EROFS`, and moving an entry to
    // another mount fails with `EXDEV` first.
    let mkdir: Option<Vec<u8>> = long_msg::serialize_long_mkdir_request(OP_ID, 0o755, b"ro/dir");
    assert_eq!(path_status(&mut handler, HostFsMkdirRequestPart, mkdir), HOSTFS_ERR_EXISTS);
    let chmod: Option<Vec<u8>> =
        long_msg::serialize_long_mode_path_request(OP_ID, 0o600, 0, b"ro/missing");
    assert_eq!(path_status(&mut handler, HostFsChmodRequestPart, chmod), HOSTFS_ERR_NOT_FOUND);
    assert_eq!(open(&mut handler, "ro/missing", O_WRONLY), HOSTFS_ERR_NOT_FOUND);
    let unlink: Option<Vec<u8>> = long_msg::serialize_long_unlink_request(OP_ID, b"ro/missing");
    assert_eq!(path_status(&mut handler, HostFsUnlinkRequestPart, unlink), HOSTFS_ERR_READ_ONLY);
    let rename: Option<Vec<u8>> =
        long_msg::serialize_long_rename_request(OP_ID, b"ro/file.txt", b"rw/file.txt");
    assert_eq!(path_status(&mut handler, HostFsRenameRequestPart, rename), HOSTFS_ERR_CROSS_DEVICE);

    // Reads, listings, searches, statistics, and opens that create nothing still work.
    assert_eq!(read(&mut handler, "ro/file.txt"), b"ro");
    assert_eq!(list(&mut handler, "ro"), ["dir", "file.txt"]);
    let access: Option<Vec<u8>> =
        long_msg::serialize_long_mode_path_request(OP_ID, R_OK, 0, b"ro/dir");
    assert_eq!(path_status(&mut handler, HostFsAccessRequestPart, access), 0);
    assert_ne!(statvfs_flags(&mut handler, "ro/file.txt") & STATVFS_READ_ONLY, 0);
    assert_eq!(statvfs_flags(&mut handler, "rw") & STATVFS_READ_ONLY, 0);
    let fd: i32 = open(&mut handler, "ro/file.txt", O_RDONLY | O_CREAT);
    assert!(fd > 0, "open of an existing file with O_CREAT: {fd}");
    close(&mut handler, fd);

    assert_eq!(fs::read(ro.path().join("file.txt")).expect("read host file"), b"ro");
    let mut names: Vec<String> = fs::read_dir(ro.path())
        .expect("list host directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    assert_eq!(names, ["dir", "file.txt"], "the host directory must not change");
}

/// The mount points and the synthetic directories keep their names and cannot hold new entries,
/// and an entry cannot move or link to another mount.
#[test]
fn mount_points_keep_their_names() {
    use SystemCallMessageKind::*;
    let one: TempDir = host_directory(&[("file.txt", b"one")]);
    let two: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", one.path(), "/mnt/x/one"),
        ("rw", two.path(), "/mnt/x/two"),
    ]);

    let rmdir = |path: &[u8]| long_msg::serialize_long_rmdir_request(OP_ID, path);
    assert_eq!(path_status(&mut handler, HostFsRmdirRequestPart, rmdir(b"x/one")), HOSTFS_ERR_BUSY);
    assert_eq!(path_status(&mut handler, HostFsRmdirRequestPart, rmdir(b"x")), HOSTFS_ERR_BUSY);
    let unlink: Option<Vec<u8>> = long_msg::serialize_long_unlink_request(OP_ID, b"x/one");
    assert_eq!(path_status(&mut handler, HostFsUnlinkRequestPart, unlink), HOSTFS_ERR_IS_DIR);
    let mkdir = |path: &[u8]| long_msg::serialize_long_mkdir_request(OP_ID, 0o755, path);
    assert_eq!(
        path_status(&mut handler, HostFsMkdirRequestPart, mkdir(b"x/one")),
        HOSTFS_ERR_EXISTS
    );
    assert_eq!(
        path_status(&mut handler, HostFsMkdirRequestPart, mkdir(b"x/new")),
        HOSTFS_ERR_READ_ONLY
    );
    assert_eq!(open(&mut handler, "x/new.txt", O_WRONLY | O_CREAT), HOSTFS_ERR_READ_ONLY);
    assert_eq!(open(&mut handler, "x/missing.txt", O_RDONLY), HOSTFS_ERR_NOT_FOUND);
    let rename = |from: &[u8], to: &[u8]| long_msg::serialize_long_rename_request(OP_ID, from, to);
    for (from, to, expected) in [
        (&b"x/one"[..], &b"x/three"[..], HOSTFS_ERR_BUSY),
        (b"x/one/file.txt", b"x/two", HOSTFS_ERR_BUSY),
        (b"x/one/file.txt", b"x/two/file.txt", HOSTFS_ERR_CROSS_DEVICE),
        (b"x/one/file.txt", b"x/file.txt", HOSTFS_ERR_CROSS_DEVICE),
        (b"x/one/file.txt", b"x/one/moved.txt", 0),
    ] {
        let status: i32 = path_status(&mut handler, HostFsRenameRequestPart, rename(from, to));
        assert_eq!(status, expected, "{from:?} -> {to:?}");
    }
    let link: Option<Vec<u8>> =
        long_msg::serialize_long_link_request(OP_ID, 0, b"x/one/moved.txt", b"x/two/link.txt");
    assert_eq!(path_status(&mut handler, HostFsLinkRequestPart, link), HOSTFS_ERR_CROSS_DEVICE);
    assert!(one.path().join("moved.txt").exists() && !two.path().join("link.txt").exists());

    // So does the mount point, whose wire path is empty, whether a mount serves it or not.
    for guest in ["/mnt", "/mnt/x/two"] {
        let mut handler: HostFsHandler = crate::handler(&[("rw", two.path(), guest)]);
        let unlink: Option<Vec<u8>> = long_msg::serialize_long_unlink_request(OP_ID, b"");
        assert_eq!(path_status(&mut handler, HostFsUnlinkRequestPart, unlink), HOSTFS_ERR_IS_DIR);
        assert_eq!(path_status(&mut handler, HostFsRmdirRequestPart, rmdir(b"")), HOSTFS_ERR_BUSY);
        let status: i32 = path_status(&mut handler, HostFsRenameRequestPart, rename(b"", b"x"));
        assert_eq!(status, HOSTFS_ERR_BUSY, "{guest}");
    }
}

/// A synthetic directory can be opened, listed, and searched like a directory of a read-only mount,
/// and has stable metadata of its own.
#[test]
fn synthetic_directories_open_as_directories() {
    let a: TempDir = host_directory(&[]);
    let mut handler: HostFsHandler = handler(&[("rw", a.path(), "/mnt/x/a")]);

    for flags in [
        O_RDONLY,
        O_RDONLY | O_DIRECTORY,
        sysapi::fcntl::file_access_mode::O_SEARCH,
    ] {
        let fd: i32 = open(&mut handler, "x", flags);
        assert!(fd > 0, "open {flags:#x}: {fd}");
        close(&mut handler, fd);
    }
    assert_eq!(open(&mut handler, "x", O_RDWR), HOSTFS_ERR_IS_DIR);
    let fd: i32 = open(&mut handler, "x", O_RDONLY);
    let payload: [u8; Message::PAYLOAD_SIZE] =
        StatRequest { fd }.serialize(SystemCallMessageKind::HostFsStatRequest as u16, OP_ID);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).expect("stat");
    let stat: StatResponse = StatResponse::decode(&response);
    assert_eq!((stat.status, stat.is_dir, stat.size, stat.mode & 0o777), (0, 1, 0, 0o700));
    let times: [u8; Message::PAYLOAD_SIZE] = handler.take_next_response_part().expect("times");
    let times: StatTimesResponse = StatTimesResponse::decode(&times).expect("decode times");
    assert_eq!(times.mtim.tv_sec, 315_532_800, "the FAT epoch");
    let payload: [u8; Message::PAYLOAD_SIZE] = ReadRequest {
        fd,
        count: 1,
        offset: 0,
    }
    .serialize(SystemCallMessageKind::HostFsReadRequest as u16, OP_ID);
    assert!(ReadResponse::decode(&request(&mut handler, payload)).bytes_read < 0);
    assert_eq!(descriptor_changes(&mut handler, fd)[1..], [HOSTFS_ERR_READ_ONLY; 2]);
    close(&mut handler, fd);
    assert_eq!(list(&mut handler, "x"), ["a"]);
    assert_ne!(statvfs_flags(&mut handler, "x") & STATVFS_READ_ONLY, 0);
}

/// A descriptor keeps the access of the mount that it was opened in for its lifetime, whatever
/// descriptors the guest opens or closes, so changes through descriptors of read-only mounts fail.
#[test]
fn descriptors_keep_the_access_of_their_mount() {
    let ro: TempDir = host_directory(&[("file.txt", b"ro")]);
    let rw: TempDir = host_directory(&[("file.txt", b"rw")]);
    let mut handler: HostFsHandler =
        handler(&[("rw", rw.path(), "/mnt"), ("ro", ro.path(), "/mnt/ro")]);

    let read_only: i32 = open(&mut handler, "ro/file.txt", O_RDONLY);
    let read_write: i32 = open(&mut handler, "file.txt", O_RDWR);
    assert!(read_only > 0 && read_write > 0);
    assert_eq!(write(&mut handler, read_only, b"x"), HOSTFS_ERR_READ_ONLY);
    assert_eq!(descriptor_changes(&mut handler, read_only), [HOSTFS_ERR_READ_ONLY; 3]);
    assert_eq!(write(&mut handler, read_write, b"RW"), 2);
    close(&mut handler, read_only);
    let reopened: i32 = open(&mut handler, "ro/../file.txt", O_RDWR);
    assert!(reopened > 0, "open: {reopened}");
    assert_eq!(write(&mut handler, reopened, b"rW"), 2);
    let flush: [u8; Message::PAYLOAD_SIZE] = FlushRequest { fd: reopened }
        .serialize(SystemCallMessageKind::HostFsFlushRequest as u16, OP_ID);
    assert_eq!(status(&request(&mut handler, flush)), 0);
    close(&mut handler, reopened);
    close(&mut handler, read_write);
    assert_eq!(fs::read(ro.path().join("file.txt")).expect("read ro"), b"ro");
    assert_eq!(fs::read(rw.path().join("file.txt")).expect("read rw"), b"rW");
}

/// The opens of a synthetic directory report its node, whatever path reaches it, and the opens of
/// the files of the mounts report the files, so that the files of different mounts differ.
#[test]
fn opens_identify_synthetic_directories_and_files() {
    let a: TempDir = host_directory(&[("file", b"a")]);
    let b: TempDir = host_directory(&[("file", b"b")]);
    let mut handler: HostFsHandler =
        handler(&[("rw", a.path(), "/mnt/x/a"), ("rw", b.path(), "/mnt/x/b")]);

    let synthetic: Option<HostFileId> = open_id(&mut handler, "x");
    assert!(matches!(synthetic, Some(HostFileId::Synthetic(_))), "x should be synthetic");
    assert_eq!(open_id(&mut handler, "x/a/.."), synthetic, "`..` should return to x");
    assert_ne!(open_id(&mut handler, ""), synthetic, "the root should be another node");
    let file: Option<HostFileId> = open_id(&mut handler, "x/a/file");
    assert!(matches!(file, Some(HostFileId::File { .. })), "the file should be identified");
    assert_eq!(open_id(&mut handler, "x/b/../a/file"), file, "another path to the file");
    assert_ne!(open_id(&mut handler, "x/b/file"), file, "the file of b is another file");
}

/// A denied file or directory keeps its name and type in the listing of its directory, without its
/// size, but every operation on it, or on a path beneath it, fails with `EACCES`, even one that
/// would create it, beneath a missing entry or a file too, however long the path or the name, and
/// the host keeps it unchanged. Moving a directory from or to a path that a denied path extends
/// fails too, unlike moving a file there.
#[test]
fn denied_paths_are_listed_but_not_accessible() {
    use SystemCallMessageKind::*;
    use hostfs_api::long_msg::*;
    let repo: String = format!("{}/{}", "d".repeat(100), "e".repeat(100));
    let public: String = format!("{repo}/public");
    let root: TempDir = host_directory(&[
        (&format!("{repo}/secrets/key"), b"key"),
        (&format!("{repo}/token"), b"token"),
        (&public, b"public"),
        ("source/secret", b"secret"),
    ]);
    // A name too long for the host fails its lookups, but neither its denial nor those beneath it.
    let long: String = "n".repeat(300);
    let beneath: String = format!("{}/inner", "o".repeat(300));
    let names: [&str; 7] = [
        "secrets",
        "token",
        "missing",
        "public/inner",
        "gone/inner",
        long.as_str(),
        beneath.as_str(),
    ];
    let rules: [String; 7] = names.map(|name| format!("/mnt/{repo}/{name}"));
    let denied: Vec<&str> = rules
        .iter()
        .map(String::as_str)
        .chain(["/mnt/guarded/secret"])
        .collect();
    let mut handler: HostFsHandler =
        denying(&[("rw", root.path(), "/mnt")], &denied).expect("create handler");
    let now: [timespec; 2] = [timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW,
    }; 2];

    assert_eq!(entries(&mut handler, &repo), ["public 6", "secrets/ 0", "token 0"]);
    let source: &[u8] = public.as_bytes();
    for name in names.into_iter().chain(["secrets/key", "secrets/new"]) {
        let path: String = format!("{repo}/{name}");
        let bytes: &[u8] = path.as_bytes();
        let operations: [(SystemCallMessageKind, Option<Vec<u8>>); 16] = [
            (HostFsLstatRequestPart, serialize_long_lstat_request(OP_ID, bytes)),
            (HostFsPathStatRequestPart, serialize_long_lstat_request(OP_ID, bytes)),
            (HostFsStatVfsRequestPart, serialize_long_lstat_request(OP_ID, bytes)),
            (HostFsReadlinkRequestPart, serialize_long_readlink_request(OP_ID, bytes)),
            (HostFsAccessRequestPart, serialize_long_mode_path_request(OP_ID, R_OK, 0, bytes)),
            (HostFsChmodRequestPart, serialize_long_mode_path_request(OP_ID, 0o600, 0, bytes)),
            (HostFsChownAtRequestPart, serialize_long_chownat_request(OP_ID, 0, 0, 0, bytes)),
            (
                HostFsUpdateTimesAtRequestPart,
                serialize_long_update_times_request(OP_ID, 0, &now, bytes),
            ),
            (HostFsMkdirRequestPart, serialize_long_mkdir_request(OP_ID, 0o755, bytes)),
            (HostFsRmdirRequestPart, serialize_long_rmdir_request(OP_ID, bytes)),
            (HostFsUnlinkRequestPart, serialize_long_unlink_request(OP_ID, bytes)),
            (HostFsSymlinkRequestPart, serialize_long_symlink_request(OP_ID, b"public", bytes)),
            (HostFsRenameRequestPart, serialize_long_rename_request(OP_ID, bytes, b"moved")),
            (HostFsRenameRequestPart, serialize_long_rename_request(OP_ID, source, bytes)),
            (HostFsLinkRequestPart, serialize_long_link_request(OP_ID, 0, bytes, b"linked")),
            (HostFsLinkRequestPart, serialize_long_link_request(OP_ID, 0, source, bytes)),
        ];
        for (kind, data) in operations {
            let status: i32 = path_status(&mut handler, kind, data);
            assert_eq!(status, HOSTFS_ERR_PERMISSION, "{kind:?} {name}");
        }
        for flags in [O_RDONLY, O_DIRECTORY, O_RDWR, O_WRONLY | O_CREAT] {
            assert_eq!(open(&mut handler, &path, flags), HOSTFS_ERR_PERMISSION, "{name} {flags}");
        }
    }
    let rename = |from: &str, to: &[u8]| serialize_long_rename_request(OP_ID, from.as_bytes(), to);
    let moved: i32 = path_status(&mut handler, HostFsRenameRequestPart, rename(&repo, b"moved"));
    assert_eq!(moved, HOSTFS_ERR_PERMISSION, "a directory that holds denied paths moved");
    let moved: i32 =
        path_status(&mut handler, HostFsRenameRequestPart, rename("source", b"guarded"));
    assert_eq!(moved, HOSTFS_ERR_PERMISSION, "a directory moved where denied paths extend");
    let gone: String = format!("{repo}/gone");
    let moved: i32 = path_status(&mut handler, HostFsRenameRequestPart, rename(&gone, b"moved"));
    assert_eq!(moved, HOSTFS_ERR_NOT_FOUND, "a missing entry moved");
    let moved: i32 =
        path_status(&mut handler, HostFsRenameRequestPart, rename(&public, b"guarded"));
    assert_eq!(moved, 0, "a file did not move where denied paths extend");

    let host: std::path::PathBuf = root.path().join(&repo);
    assert_eq!(fs::read(host.join("secrets").join("key")).expect("key"), b"key");
    assert_eq!(fs::read(host.join("token")).expect("token"), b"token");
    assert!(!host.join("missing").exists() && !host.join("secrets").join("new").exists());
    assert!(!root.path().join("linked").exists(), "a denied entry was linked");
}

/// A deeper mount carves an allowed subtree out of a denied directory, which the guest may pass
/// through to that mount but neither list nor access otherwise, and a denied path prevails over a
/// mount at the same place, in any order. A denied path must lie in or above a mount.
#[test]
fn deeper_mounts_carve_subtrees_out_of_denied_paths() {
    let root: TempDir = host_directory(&[("a/inner.txt", b"inner"), ("same.txt", b"root")]);
    let b: TempDir = host_directory(&[("file.txt", b"b")]);
    let c: TempDir = host_directory(&[("file.txt", b"c")]);
    let mounts: [(&str, &Path, &str); 3] = [
        ("rw", root.path(), "/mnt"),
        ("rw", b.path(), "/mnt/a/b"),
        ("ro", c.path(), "/mnt/c"),
    ];
    let reversed: [(&str, &Path, &str); 3] = [mounts[2], mounts[1], mounts[0]];
    for (mounts, denied) in [
        (mounts, ["/mnt/a", "/mnt/c"]),
        (reversed, ["/mnt/c", "/mnt/a"]),
    ] {
        let mut handler: HostFsHandler = denying(&mounts, &denied).expect("create handler");
        assert_eq!(entries(&mut handler, ""), ["a/ 0", "c/ 0", "same.txt 4"]);
        assert_eq!(read(&mut handler, "a/b/file.txt"), b"b");
        assert_eq!(list(&mut handler, "a/b"), ["file.txt"]);
        assert_eq!(read(&mut handler, "a/b/../../same.txt"), b"root");
        for path in ["a", "a/inner.txt", "a/missing", "c", "c/file.txt", "a/b/.."] {
            assert_eq!(open(&mut handler, path, O_RDONLY), HOSTFS_ERR_PERMISSION, "{path}");
            assert_eq!(stat_path(&mut handler, path).status, HOSTFS_ERR_PERMISSION, "{path}");
        }
    }

    let error: io::Error = denying(&[("rw", b.path(), "/mnt/a/b")], &["/mnt/a/c"])
        .err()
        .expect("a denied path beside the only mount");
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

/// Links lead to denied paths no more than the paths themselves do, from any mount, whether their
/// targets are relative or absolute, but they may still be inspected themselves.
#[test]
fn links_cannot_reach_denied_paths() {
    let root: TempDir = host_directory(&[("secrets/key.txt", b"key")]);
    let other: TempDir = host_directory(&[]);
    let key: std::path::PathBuf = Path::new("secrets").join("key.txt");
    let absolute: std::path::PathBuf = root.path().canonicalize().expect("canonical").join(&key);
    let links: [(&Path, std::path::PathBuf, &str); 4] = [
        (root.path(), "secrets".into(), "dir"),
        (root.path(), key.clone(), "file"),
        (root.path(), absolute, "absolute"),
        (other.path(), Path::new("..").join(&key), "up"),
    ];
    for (dir, target, name) in links {
        if !symlink(&target, &dir.join(name)) {
            println!("skipping: host cannot create symlinks");
            return;
        }
    }
    let mounts: [(&str, &Path, &str); 2] = [
        ("rw", root.path(), "/mnt"),
        ("rw", other.path(), "/mnt/other"),
    ];
    let mut handler: HostFsHandler = denying(&mounts, &["/mnt/secrets"]).expect("create handler");

    for path in ["dir", "dir/key.txt", "file", "absolute", "other/up"] {
        assert_eq!(open(&mut handler, path, O_RDONLY), HOSTFS_ERR_PERMISSION, "{path}");
    }
    let lstat: Option<Vec<u8>> = long_msg::serialize_long_lstat_request(OP_ID, b"file");
    assert_eq!(path_status(&mut handler, SystemCallMessageKind::HostFsLstatRequestPart, lstat), 0);
}

/// On Windows, neither another spelling of the name of a denied entry, such as its short name, nor
/// the name of one of its streams reaches the entry. The denied paths that spell the name of an
/// entry differently all apply to it, and its listing has no size, whichever spelling they use.
/// Every spelling of the name of a denied directory still leads to the mounts beneath it, but each
/// denied path through that directory applies through all of them, as hostfsd does not read the
/// directory to tell whether the names that it spells there are other names of the mount points.
#[cfg(windows)]
#[test]
fn denied_paths_have_no_aliases() {
    let root: TempDir = host_directory(&[
        ("SecretFolder/key.txt", b"key"),
        ("PrivateFolder/key.txt", b"key"),
        ("Locked/OtherLongName/key.txt", b"key"),
        ("token.txt", b"token"),
        ("LongTokenFile.txt", b"long"),
        ("Documents/private.txt", b"private"),
        ("Documents/public.txt", b"public"),
    ]);
    let public: TempDir = host_directory(&[("file.txt", b"carved"), ("secret.txt", b"secret")]);
    let short: bool = ["SECRET~1", "PRIVAT~1", "LONGTO~1.TXT", "DOCUME~1"]
        .iter()
        .all(|name| root.path().join(name).exists());
    // The denied paths spelled with short names come first, so that the walk must combine the paths
    // that apply to an entry, whatever their order.
    let mut denied: Vec<&str> = Vec::new();
    let mut paths: Vec<&str> = vec![
        "SECRETFOLDER/key.txt",
        "SecretFolder::$INDEX_ALLOCATION/key.txt",
        "PrivateFolder/key.txt",
        "TOKEN.TXT",
        "token.txt::$DATA",
        "token.txt:stream",
        "Locked/OtherLongName/file.txt",
        "PrivateFolder/public/secret.txt",
    ];
    let mut carved: Vec<&str> = vec![
        "PrivateFolder/public/file.txt",
        "Locked/OTHERL~1/deep/file.txt",
    ];
    if short {
        denied.extend([
            "/mnt/SECRET~1/other",
            "/mnt/LONGTO~1.TXT",
            "/mnt/DOCUME~1/private.txt",
        ]);
        paths.extend([
            "SECRET~1/key.txt",
            "PRIVAT~1/key.txt",
            "LongTokenFile.txt",
            "Documents/private.txt",
        ]);
        carved.push("PRIVAT~1/public/file.txt");
    } else {
        println!("skipping short names: the volume creates none");
    }
    denied.extend(["/mnt/secretfolder", "/mnt/PrivateFolder", "/mnt/token.txt"]);
    denied.extend(["/mnt/Locked", "/mnt/Locked/OTHERL~1"]);
    denied.push("/mnt/PrivateFolder/PUBLIC~1/secret.txt");
    let mounts: [(&str, &Path, &str); 4] = [
        ("rw", root.path(), "/mnt"),
        ("ro", public.path(), "/mnt/PrivateFolder/public"),
        ("ro", public.path(), "/mnt/Locked/OtherLongName"),
        ("ro", public.path(), "/mnt/Locked/OTHERL~1/deep"),
    ];
    let mut handler: HostFsHandler = denying(&mounts, &denied).expect("create handler");

    for path in paths {
        assert_eq!(open(&mut handler, path, O_RDONLY), HOSTFS_ERR_PERMISSION, "{path}");
    }
    for path in carved {
        assert_eq!(read(&mut handler, path), b"carved", "{path}");
    }
    assert_eq!(open(&mut handler, "token.txt:new", O_WRONLY | O_CREAT), HOSTFS_ERR_PERMISSION);
    assert!(fs::metadata(root.path().join("token.txt:new")).is_err(), "a stream was created");
    assert_eq!(read(&mut handler, "Documents/public.txt"), b"public");
    let listed: Vec<String> = entries(&mut handler, "");
    let size: u64 = if short { 0 } else { 4 };
    assert!(listed.contains(&format!("LongTokenFile.txt {size}")), "{listed:?}");
}

//==================================================================================================
// Tests: Paths Relative to Directory Descriptors
//==================================================================================================

/// Returns the status and the size that an lstat of `path`, relative to the directory of `fd`,
/// reports.
fn lstat_at(handler: &mut HostFsHandler, fd: i32, path: &str) -> (i32, u64) {
    let data: Option<Vec<u8>> = long_msg::serialize_long_lstat_request(
        OP_ID,
        long_msg::RequestPath::at(fd, path.as_bytes()),
    );
    let response: [u8; Message::PAYLOAD_SIZE] =
        long_request(handler, SystemCallMessageKind::HostFsLstatRequestPart, data);
    while handler.take_next_response_part().is_some() {}
    let response: LstatResponse = LstatResponse::decode(&response).expect("decode lstat");
    (response.status, response.size)
}

/// Returns the path from the hostfs mount point of the directory of `fd`, or the error code.
fn directory_path(handler: &mut HostFsHandler, fd: i32) -> Result<String, i32> {
    let payload: [u8; Message::PAYLOAD_SIZE] = StatRequest { fd }
        .serialize(SystemCallMessageKind::HostFsDirectoryPathRequest as u16, OP_ID);
    let first: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).expect("response");
    let kind: u16 = u16::from_ne_bytes([first[0], first[1]]);
    let path: Vec<u8> = if kind == SystemCallMessageKind::HostFsReadlinkResponsePart as u16 {
        // Each part carries its chunk after its count, its number, and the length of the chunk.
        let mut body: Vec<u8> = Vec::new();
        let mut part: Option<[u8; Message::PAYLOAD_SIZE]> = Some(first);
        while let Some(payload) = part {
            body.extend_from_slice(&payload[11..11 + payload[10] as usize]);
            part = handler.take_next_response_part();
        }
        let response = long_msg::deserialize_long_readlink_response(&body).expect("long path");
        response.target.to_vec()
    } else {
        assert_eq!(kind, SystemCallMessageKind::HostFsReadlinkResponse as u16);
        let response: ReadlinkResponse = ReadlinkResponse::decode(&first).expect("inline path");
        if response.status < 0 {
            return Err(response.status);
        }
        response.target[..response.target_len as usize].to_vec()
    };
    Ok(String::from_utf8(path).expect("UTF-8 path"))
}

/// The path of a directory descriptor follows the directory wherever a rename takes it, even after
/// another directory takes its old path, in as many response parts as it takes.
#[test]
fn the_path_of_a_directory_follows_its_renames() {
    let host: TempDir = host_directory(&[("dir/file", b"file")]);
    let mut handler: HostFsHandler = handler(&[("rw", host.path(), "/mnt")]);
    let fd: i32 = open(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0, "open dir: {fd}");
    assert_eq!(directory_path(&mut handler, fd), Ok("dir".into()));
    let renamed: &str = "a-directory-whose-path-takes-several-response-parts";
    fs::rename(host.path().join("dir"), host.path().join(renamed)).expect("host rename");
    fs::create_dir(host.path().join("dir")).expect("create a replacement");
    assert_eq!(directory_path(&mut handler, fd), Ok(renamed.into()));
}

/// Every request with a path relative to a directory descriptor acts in that directory, wherever
/// the guest or a host process renames it, even after another directory takes its old path.
#[test]
fn paths_relative_to_a_directory_follow_its_renames() {
    use SystemCallMessageKind::*;

    let host: TempDir = host_directory(&[("dir/only-here", b"opened")]);
    let mut handler: HostFsHandler = handler(&[("rw", host.path(), "/mnt")]);
    let fd: i32 = open(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0, "open dir: {fd}");
    let data: Option<Vec<u8>> = long_msg::serialize_long_rename_request(OP_ID, b"dir", b"renamed");
    assert_eq!(path_status(&mut handler, HostFsRenameRequestPart, data), 0, "guest rename");
    fs::create_dir(host.path().join("dir")).expect("create a replacement");
    fs::rename(host.path().join("renamed"), host.path().join("moved")).expect("host rename");

    let at = |path: &'static str| long_msg::RequestPath::at(fd, path.as_bytes());
    let times: [timespec; 2] = [timespec {
        tv_sec: 0,
        tv_nsec: UTIME_NOW,
    }; 2];
    assert_eq!(lstat_at(&mut handler, fd, "only-here"), (0, 6), "lstat");
    assert_eq!(lstat_at(&mut handler, fd, ".").0, 0, "lstat of the directory itself");
    let root: i32 = open(&mut handler, "", O_RDONLY | O_DIRECTORY);
    assert_eq!(lstat_at(&mut handler, root, ".").0, 0, "lstat of the root of the mount itself");
    let requests: [(SystemCallMessageKind, Option<Vec<u8>>, i32); 10] = [
        (
            HostFsMkdirRequestPart,
            long_msg::serialize_long_mkdir_request(OP_ID, 0o755, at("sub")),
            0,
        ),
        (HostFsPathStatRequestPart, long_msg::serialize_long_lstat_request(OP_ID, at("sub/..")), 0),
        (HostFsRmdirRequestPart, long_msg::serialize_long_rmdir_request(OP_ID, at("sub")), 0),
        (
            HostFsRenameRequestPart,
            long_msg::serialize_long_rename_request(OP_ID, at("only-here"), at("renamed")),
            0,
        ),
        // A path without a base is relative to the hostfs mount point, here in the replacement.
        (
            HostFsLinkRequestPart,
            long_msg::serialize_long_link_request(OP_ID, 0, at("renamed"), b"dir/linked"),
            0,
        ),
        (
            HostFsReadlinkRequestPart,
            long_msg::serialize_long_readlink_request(OP_ID, at("renamed")),
            HOSTFS_ERR_INVALID,
        ),
        (
            HostFsAccessRequestPart,
            long_msg::serialize_long_mode_path_request(OP_ID, R_OK, 0, at("renamed")),
            0,
        ),
        (
            HostFsChmodRequestPart,
            long_msg::serialize_long_mode_path_request(OP_ID, 0o644, 0, at("renamed")),
            0,
        ),
        (
            HostFsUpdateTimesAtRequestPart,
            long_msg::serialize_long_update_times_request(OP_ID, 0, &times, at("renamed")),
            0,
        ),
        (HostFsUnlinkRequestPart, long_msg::serialize_long_unlink_request(OP_ID, at("renamed")), 0),
    ];
    for (kind, data, expected) in requests {
        assert_eq!(path_status(&mut handler, kind, data), expected, "{kind:?}");
    }
    let data: Option<Vec<u8>> =
        long_msg::serialize_long_open_request(OP_ID, O_WRONLY | O_CREAT, 0o644, at("created"));
    let created: i32 =
        OpenResponse::decode(&long_request(&mut handler, HostFsOpenRequestPart, data)).fd;
    assert!(created > 0, "create: {created}");
    close(&mut handler, created);

    // Each directory holds a single entry.
    let names = |dir: &str| -> Vec<OsString> {
        let entries: fs::ReadDir = fs::read_dir(host.path().join(dir)).expect("list directory");
        entries
            .map(|entry| entry.expect("entry").file_name())
            .collect()
    };
    assert_eq!(names("moved"), ["created"]);
    assert_eq!(names("dir"), ["linked"]);
    assert_eq!(fs::read(host.path().join("dir/linked")).expect("read link"), b"opened");
}

/// A path relative to a directory descriptor fails once the directory leaves the root of its
/// mount, without reaching anything outside the root, or once it is removed, and so do paths
/// relative to unknown descriptors or to descriptors of files, and empty paths. So does the path of
/// the directory.
#[test]
fn paths_relative_to_a_directory_fail_once_it_leaves_the_root() {
    let host: TempDir = host_directory(&[("dir/file", b"inside"), ("file", b"file")]);
    let outside: TempDir = TempDir::new().expect("create outside directory");
    let mut handler: HostFsHandler = handler(&[("rw", host.path(), "/mnt")]);
    let dir: i32 = open(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    let file: i32 = open(&mut handler, "file", O_RDONLY);
    assert!(dir > 0 && file > 0, "open: {dir}, {file}");
    assert_eq!(lstat_at(&mut handler, dir, ""), (HOSTFS_ERR_NOT_FOUND, 0));
    assert_eq!(lstat_at(&mut handler, file, "x").0, HOSTFS_ERR_NOT_DIR);
    assert_eq!(lstat_at(&mut handler, 999, "x").0, HOSTFS_ERR_BAD_FD);
    assert_eq!(directory_path(&mut handler, file), Err(HOSTFS_ERR_NOT_DIR));
    assert_eq!(directory_path(&mut handler, 999), Err(HOSTFS_ERR_BAD_FD));

    fs::rename(host.path().join("dir"), outside.path().join("dir")).expect("move out of the root");
    assert_eq!(lstat_at(&mut handler, dir, "file").0, HOSTFS_ERR_NOT_FOUND);
    assert_eq!(directory_path(&mut handler, dir), Err(HOSTFS_ERR_NOT_FOUND));
    fs::rename(outside.path().join("dir"), host.path().join("back")).expect("move back");
    assert_eq!(lstat_at(&mut handler, dir, "file"), (0, 6));
    assert_eq!(directory_path(&mut handler, dir), Ok("back".into()));

    fs::remove_file(host.path().join("back/file")).expect("empty the directory");
    let data: Option<Vec<u8>> = long_msg::serialize_long_rmdir_request(OP_ID, b"back");
    let kind: SystemCallMessageKind = SystemCallMessageKind::HostFsRmdirRequestPart;
    assert_eq!(path_status(&mut handler, kind, data), 0, "rmdir");
    assert_eq!(lstat_at(&mut handler, dir, "file").0, HOSTFS_ERR_NOT_FOUND);
    assert_eq!(directory_path(&mut handler, dir), Err(HOSTFS_ERR_NOT_FOUND));
}

/// A path relative to a directory descriptor is looked up from the hostfs mount point, below the
/// path of the directory, so its `..` crosses the mounts as a guest path does, and the mount points
/// and the denied paths keep their rules: a directory that a mount point hides, or that a denied
/// path holds, is reached no more through its descriptor than through its path, and its path stays
/// hidden.
#[test]
fn paths_relative_to_a_directory_keep_the_rules_of_the_namespace() {
    let a: TempDir = host_directory(&[("sub/file", b"a"), ("hidden/file", b"a")]);
    let b: TempDir = host_directory(&[("file", b"b")]);
    let c: TempDir = host_directory(&[("file", b"c")]);
    let mounts: [(&str, &Path, &str); 3] = [
        ("rw", a.path(), "/mnt/a"),
        ("rw", b.path(), "/mnt/b"),
        ("rw", c.path(), "/mnt/a/hidden"),
    ];
    let mut handler: HostFsHandler = denying(&mounts, &["/mnt/a/secret"]).expect("create handler");
    let root: i32 = open(&mut handler, "", O_RDONLY | O_DIRECTORY);
    assert!(root > 0, "open the synthetic root: {root}");
    assert_eq!(directory_path(&mut handler, root), Ok(String::new()));
    assert_eq!(lstat_at(&mut handler, root, "b/file"), (0, 1));
    assert_eq!(lstat_at(&mut handler, root, ".").0, 0, "lstat of the synthetic root itself");
    let sub: i32 = open(&mut handler, "a/sub", O_RDONLY | O_DIRECTORY);
    assert!(sub > 0, "open a/sub: {sub}");
    assert_eq!(directory_path(&mut handler, sub), Ok("a/sub".into()));
    assert_eq!(lstat_at(&mut handler, sub, "../../b/file"), (0, 1));
    assert_eq!(lstat_at(&mut handler, sub, "../hidden/file"), (0, 1));

    fs::rename(a.path().join("sub"), a.path().join("secret")).expect("rename to a denied path");
    assert_eq!(lstat_at(&mut handler, sub, "file").0, HOSTFS_ERR_PERMISSION);
    assert_eq!(directory_path(&mut handler, sub), Err(HOSTFS_ERR_PERMISSION));
    fs::rename(a.path().join("hidden"), a.path().join("other")).expect("move the hidden entry");
    fs::rename(a.path().join("secret"), a.path().join("hidden")).expect("hide the directory");
    assert_eq!(lstat_at(&mut handler, sub, "file").0, HOSTFS_ERR_NOT_FOUND);
    assert_eq!(directory_path(&mut handler, sub), Err(HOSTFS_ERR_NOT_FOUND));
}

/// On Windows, a mount point that names a directory by its short name hides it from the paths
/// relative to its descriptor too, which do not reach into the mount.
#[cfg(windows)]
#[test]
fn paths_relative_to_a_directory_that_a_short_name_hides_fail() {
    let host: TempDir = host_directory(&[("dir/file", b"opened")]);
    let other: TempDir = host_directory(&[("file", b"mount")]);
    let mut handler: HostFsHandler = handler(&[
        ("rw", host.path(), "/mnt"),
        ("ro", other.path(), "/mnt/OTHERL~1"),
    ]);
    let dir: i32 = open(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(dir > 0, "open dir: {dir}");
    fs::rename(host.path().join("dir"), host.path().join("OtherLongName")).expect("host rename");
    // A volume that creates no short names has none to check.
    if host.path().join("OTHERL~1").exists() {
        assert_eq!(lstat_at(&mut handler, dir, "file").0, HOSTFS_ERR_NOT_FOUND);
    }
}
