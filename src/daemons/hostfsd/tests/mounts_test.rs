// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration tests for the host mounts of the hostfsd handler.
//!
//! These tests serve several host directories in one namespace and check, through the wire format,
//! that each path reaches the mount that serves it, and that the mount points are directories that
//! the guest can list but not change.

use hostfs_api::{
    OperationId,
    *,
};
use hostfsd::{
    HostFsHandler,
    HostMount,
};
use std::{
    fs,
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
        },
    },
    sys_stat::UTIME_NOW,
    time::timespec,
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
    let mounts: Vec<HostMount> = mounts
        .iter()
        .map(|(access, host, guest)| {
            HostMount::parse(access, &host.to_string_lossy(), guest).expect("valid mount")
        })
        .collect();
    HostFsHandler::with_mounts(mounts).expect("create handler")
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
    let mut names: Vec<String> = Vec::new();
    for offset in 0u32.. {
        let payload: [u8; Message::PAYLOAD_SIZE] = ReadDirRequest {
            fd,
            _reserved: 0,
            offset,
        }
        .serialize(SystemCallMessageKind::HostFsReadDirRequest as u16, OP_ID);
        let entry: ReadDirEntry = ReadDirEntry::decode(&request(handler, payload));
        assert_eq!(entry.status, 0, "list {path:?}");
        if entry.name_len == 0 {
            break;
        }
        let name: &[u8] = &entry.name[..entry.name_len as usize];
        names.push(String::from_utf8(name.to_vec()).expect("UTF-8 name"));
    }
    close(handler, fd);
    names.sort();
    names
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
