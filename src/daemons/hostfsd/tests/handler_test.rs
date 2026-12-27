// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Integration tests for the hostfsd handler.
//!
//! These tests exercise the full request/response cycle of [`HostFsHandler`] by encoding
//! wire-format request payloads, dispatching them through `handle_request()`, and decoding
//! the response payloads. A temporary directory is used as the sandbox root so tests are
//! hermetic and do not depend on external state.

use hostfs_api::{
    OperationId,
    *,
};
use hostfsd::HostFsHandler;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    path::PathBuf,
};
use sys::ipc::Message;
use sysapi::{
    fcntl::{
        atflags::AT_SYMLINK_NOFOLLOW,
        file_access_mode::{
            O_EXEC,
            O_RDONLY,
            O_RDWR,
            O_SEARCH,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CREAT,
            O_DIRECTORY,
            O_EXCL,
            O_NOFOLLOW,
            O_TRUNC,
        },
    },
    sys_stat::{
        UTIME_NOW,
        UTIME_OMIT,
    },
    time::timespec,
    unistd::file_seek::{
        SEEK_END,
        SEEK_SET,
    },
};
use syscall::SystemCallMessageKind;
use tempfile::TempDir;

//==================================================================================================
// Test Helpers
//==================================================================================================

/// Creates a handler rooted at a fresh temporary directory and returns both.
fn setup() -> (HostFsHandler, TempDir) {
    let tmp: TempDir = TempDir::new().expect("failed to create temp dir");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("failed to create handler");
    (handler, tmp)
}

/// Builds an Open request payload for the given path, flags, and mode.
fn make_open_request(path: &str, flags: i32, mode: u32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: OpenRequest = OpenRequest::from_path(flags, mode, path.as_bytes())
        .expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsOpenRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Close request payload.
fn make_close_request(fd: i32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: CloseRequest = CloseRequest { fd };
    req.serialize(
        SystemCallMessageKind::HostFsCloseRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Read request payload.
fn make_read_request(fd: i32, count: u32, offset: i64) -> [u8; Message::PAYLOAD_SIZE] {
    let req: ReadRequest = ReadRequest { fd, count, offset };
    req.serialize(
        SystemCallMessageKind::HostFsReadRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Write request payload.
fn make_write_request(fd: i32, data: &[u8], offset: i64) -> [u8; Message::PAYLOAD_SIZE] {
    let data_len: u16 = data.len().min(MAX_INLINE_WRITE_DATA) as u16;
    let mut data_arr: [u8; MAX_INLINE_WRITE_DATA] = [0u8; MAX_INLINE_WRITE_DATA];
    data_arr[..data_len as usize].copy_from_slice(&data[..data_len as usize]);

    let req: WriteRequest = WriteRequest {
        fd,
        count: data_len as u32,
        offset,
        data_len,
        data: data_arr,
    };
    req.serialize(
        SystemCallMessageKind::HostFsWriteRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Stat request payload.
fn make_stat_request(fd: i32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: StatRequest = StatRequest { fd };
    req.serialize(
        SystemCallMessageKind::HostFsStatRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Mkdir request payload.
fn make_mkdir_request(path: &str, mode: u32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: MkdirRequest = MkdirRequest::from_path(mode, path.as_bytes())
        .expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsMkdirRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds an Unlink request payload.
fn make_unlink_request(path: &str) -> [u8; Message::PAYLOAD_SIZE] {
    let req: UnlinkRequest =
        UnlinkRequest::from_path(path.as_bytes()).expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsUnlinkRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Rmdir request payload.
fn make_rmdir_request(path: &str) -> [u8; Message::PAYLOAD_SIZE] {
    let req: RmdirRequest =
        RmdirRequest::from_path(path.as_bytes()).expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsRmdirRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Rename request payload.
fn make_rename_request(old_path: &str, new_path: &str) -> [u8; Message::PAYLOAD_SIZE] {
    let req: RenameRequest = RenameRequest::from_paths(old_path.as_bytes(), new_path.as_bytes())
        .expect("test paths fit in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsRenameRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds an Lseek request payload.
fn make_lseek_request(fd: i32, offset: i64, whence: i32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: LseekRequest = LseekRequest { fd, offset, whence };
    req.serialize(
        SystemCallMessageKind::HostFsLseekRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Truncate request payload.
fn make_truncate_request(fd: i32, length: i64) -> [u8; Message::PAYLOAD_SIZE] {
    let req: TruncateRequest = TruncateRequest { fd, length };
    req.serialize(
        SystemCallMessageKind::HostFsTruncateRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a Flush request payload.
fn make_flush_request(fd: i32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: FlushRequest = FlushRequest { fd };
    req.serialize(
        SystemCallMessageKind::HostFsFlushRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a descriptor-based timestamp update request payload.
fn make_update_times_request(fd: i32, times: [timespec; 2]) -> [u8; Message::PAYLOAD_SIZE] {
    UpdateTimesRequest { fd, times }.serialize(
        SystemCallMessageKind::HostFsUpdateTimesRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds a ReadDir request payload.
fn make_readdir_request(fd: i32) -> [u8; Message::PAYLOAD_SIZE] {
    make_readdir_request_at(fd, 0)
}

/// Builds a ReadDir request payload with a specified offset.
fn make_readdir_request_at(fd: i32, offset: u32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: ReadDirRequest = ReadDirRequest {
        fd,
        _reserved: 0,
        offset,
    };
    req.serialize(
        SystemCallMessageKind::HostFsReadDirRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Opens a file via the handler and returns the remote FD.
fn open_file(handler: &mut HostFsHandler, path: &str, flags: i32) -> i32 {
    let payload: [u8; Message::PAYLOAD_SIZE] = make_open_request(path, flags, 0o666);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: OpenResponse = OpenResponse::decode(&response);
    resp.fd
}

/// Writes `data` through a remote FD at `offset`, or at its position if `offset` is -1.
fn write_at(handler: &mut HostFsHandler, fd: i32, data: &[u8], offset: i64) -> WriteResponse {
    let payload: [u8; Message::PAYLOAD_SIZE] = make_write_request(fd, data, offset);
    WriteResponse::decode(&handler.handle_request(&payload).unwrap())
}

/// Lists a directory FD from its first entry, as a guest listing does, and returns the sorted names.
fn list_directory(handler: &mut HostFsHandler, fd: i32) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for offset in 0u32..64 {
        let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request_at(fd, offset);
        let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
        let entry: ReadDirEntry = ReadDirEntry::decode(&response);
        assert_eq!(entry.status, 0, "readdir at offset {offset} failed");
        if entry.name_len == 0 {
            names.sort();
            return names;
        }
        let name: &str =
            core::str::from_utf8(&entry.name[..entry.name_len as usize]).expect("valid utf8");
        names.push(name.to_string());
    }
    panic!("directory listing did not end: {names:?}");
}

//==================================================================================================
// Tests: Decoded Path Boundaries
//==================================================================================================

/// Invalid paths must fail before dispatch without losing response routing or queuing continuations.
fn assert_invalid_path_response(
    handler: &mut HostFsHandler,
    response: &[u8; Message::PAYLOAD_SIZE],
    request_kind: SystemCallMessageKind,
    op_id: OperationId,
) {
    let response_kind = request_kind
        .hostfs_response_kind()
        .expect("path response kind");
    assert_eq!(u16::from_ne_bytes([response[0], response[1]]), response_kind as u16);
    assert_eq!(get_op_id(response), op_id);
    let status = i32::from_le_bytes(
        response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
            .try_into()
            .expect("response status"),
    );
    assert_eq!(status, HOSTFS_ERR_INVALID, "invalid path in {request_kind:?}");
    assert!(handler.take_next_response_part().is_none(), "invalid paths must not queue a reply");
}

#[test]
fn test_inline_paths_reject_invalid_wire_spelling() {
    use SystemCallMessageKind::*;

    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file"), b"unchanged").expect("create sentinel");
    let op_id = OperationId::from_raw(91);
    for invalid in [b"file\0name".as_slice(), b"file\xff".as_slice()] {
        let requests = [
            (
                HostFsOpenRequest,
                OpenRequest::from_path(O_RDWR | O_TRUNC, 0, invalid)
                    .expect("inline path")
                    .serialize(HostFsOpenRequest as u16, op_id),
            ),
            (
                HostFsMkdirRequest,
                MkdirRequest::from_path(0o700, invalid)
                    .expect("inline path")
                    .serialize(HostFsMkdirRequest as u16, op_id),
            ),
            (
                HostFsRmdirRequest,
                RmdirRequest::from_path(invalid)
                    .expect("inline path")
                    .serialize(HostFsRmdirRequest as u16, op_id),
            ),
            (
                HostFsUnlinkRequest,
                UnlinkRequest::from_path(invalid)
                    .expect("inline path")
                    .serialize(HostFsUnlinkRequest as u16, op_id),
            ),
            (
                HostFsLstatRequest,
                LstatRequest::from_path(invalid)
                    .expect("inline path")
                    .serialize(HostFsLstatRequest as u16, op_id),
            ),
            (
                HostFsPathStatRequest,
                LstatRequest::from_path(invalid)
                    .expect("inline path")
                    .serialize(HostFsPathStatRequest as u16, op_id),
            ),
            (
                HostFsReadlinkRequest,
                ReadlinkRequest::from_path(invalid)
                    .expect("inline path")
                    .serialize(HostFsReadlinkRequest as u16, op_id),
            ),
            (
                HostFsRenameRequest,
                RenameRequest::from_paths(invalid, b"new")
                    .expect("inline paths")
                    .serialize(HostFsRenameRequest as u16, op_id),
            ),
            (
                HostFsRenameRequest,
                RenameRequest::from_paths(b"file", invalid)
                    .expect("inline paths")
                    .serialize(HostFsRenameRequest as u16, op_id),
            ),
        ];
        for (kind, payload) in requests {
            let response = handler.handle_request(&payload).expect("inline response");
            assert_invalid_path_response(&mut handler, &response, kind, op_id);
        }
    }
    assert_eq!(fs::read(tmp.path().join("file")).expect("read sentinel"), b"unchanged");
    assert_eq!(fs::read_dir(tmp.path()).expect("list sandbox").count(), 1);
}

#[test]
fn test_multipart_paths_reject_invalid_wire_spelling() {
    use SystemCallMessageKind::*;
    use long_msg::*;

    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file"), b"unchanged").expect("create sentinel");
    let op_id = OperationId::from_raw(92);
    let times = [timespec {
        tv_sec: 0,
        tv_nsec: UTIME_OMIT,
    }; 2];
    for invalid in [b"file\0name".as_slice(), b"file\xff".as_slice()] {
        let requests = [
            (
                HostFsOpenRequestPart,
                serialize_long_open_request(op_id, O_RDWR | O_TRUNC, 0, invalid),
            ),
            (HostFsMkdirRequestPart, serialize_long_mkdir_request(op_id, 0o700, invalid)),
            (HostFsRmdirRequestPart, serialize_long_rmdir_request(op_id, invalid)),
            (HostFsUnlinkRequestPart, serialize_long_unlink_request(op_id, invalid)),
            (HostFsLstatRequestPart, serialize_long_lstat_request(op_id, invalid)),
            (HostFsPathStatRequestPart, serialize_long_lstat_request(op_id, invalid)),
            (HostFsReadlinkRequestPart, serialize_long_readlink_request(op_id, invalid)),
            (HostFsRenameRequestPart, serialize_long_rename_request(op_id, invalid, b"new")),
            (HostFsRenameRequestPart, serialize_long_rename_request(op_id, b"file", invalid)),
            (HostFsLinkRequestPart, serialize_long_link_request(op_id, 0, invalid, b"new")),
            (HostFsLinkRequestPart, serialize_long_link_request(op_id, 0, b"file", invalid)),
            (HostFsSymlinkRequestPart, serialize_long_symlink_request(op_id, b"file", invalid)),
            (
                HostFsChownAtRequestPart,
                serialize_long_chownat_request(op_id, u32::MAX, u32::MAX, 0, invalid),
            ),
            (
                HostFsUpdateTimesAtRequestPart,
                serialize_long_update_times_request(op_id, 0, &times, invalid),
            ),
            (HostFsChmodRequestPart, serialize_long_mode_path_request(op_id, 0o600, 0, invalid)),
            (HostFsAccessRequestPart, serialize_long_mode_path_request(op_id, 0, 0, invalid)),
        ];
        for (kind, data) in requests {
            let parts = split_into_parts(kind, &data.expect("serialize path request"));
            let response = feed_parts(&mut handler, &parts);
            assert_invalid_path_response(&mut handler, &response, kind, op_id);
        }
    }
    assert_eq!(fs::read(tmp.path().join("file")).expect("read sentinel"), b"unchanged");
    assert_eq!(fs::read_dir(tmp.path()).expect("list sandbox").count(), 1);
}

/// A base, the remote descriptor of a directory, that no descriptor has.
const UNKNOWN_BASE: i32 = 999;

/// Every request that carries a path relative to a descriptor that no directory has fails with
/// `EBADF`, whichever path of a rename or a link has it, without reaching the host, so no handler
/// treats such a path as relative to the hostfs mount point.
#[test]
fn test_multipart_paths_with_an_unknown_base_fail() {
    use SystemCallMessageKind::*;
    use long_msg::*;

    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file"), b"unchanged").expect("create sentinel");
    let op_id = OperationId::from_raw(94);
    let times = [timespec {
        tv_sec: 0,
        tv_nsec: UTIME_OMIT,
    }; 2];
    let at = |path: &'static [u8]| RequestPath::at(UNKNOWN_BASE, path);
    let requests = [
        (
            HostFsOpenRequestPart,
            serialize_long_open_request(op_id, O_RDWR | O_TRUNC, 0, at(b"file")),
        ),
        (HostFsMkdirRequestPart, serialize_long_mkdir_request(op_id, 0o700, at(b"new"))),
        (HostFsRmdirRequestPart, serialize_long_rmdir_request(op_id, at(b"file"))),
        (HostFsUnlinkRequestPart, serialize_long_unlink_request(op_id, at(b"file"))),
        (HostFsLstatRequestPart, serialize_long_lstat_request(op_id, at(b"file"))),
        (HostFsPathStatRequestPart, serialize_long_lstat_request(op_id, at(b"file"))),
        (HostFsStatVfsRequestPart, serialize_long_lstat_request(op_id, at(b"file"))),
        (HostFsReadlinkRequestPart, serialize_long_readlink_request(op_id, at(b"file"))),
        (HostFsRenameRequestPart, serialize_long_rename_request(op_id, at(b"file"), b"new")),
        (HostFsRenameRequestPart, serialize_long_rename_request(op_id, b"file", at(b"new"))),
        (HostFsLinkRequestPart, serialize_long_link_request(op_id, 0, at(b"file"), b"new")),
        (HostFsLinkRequestPart, serialize_long_link_request(op_id, 0, b"file", at(b"new"))),
        (HostFsSymlinkRequestPart, serialize_long_symlink_request(op_id, b"file", at(b"new"))),
        (
            HostFsChownAtRequestPart,
            serialize_long_chownat_request(op_id, u32::MAX, u32::MAX, 0, at(b"file")),
        ),
        (
            HostFsUpdateTimesAtRequestPart,
            serialize_long_update_times_request(op_id, 0, &times, at(b"file")),
        ),
        (HostFsChmodRequestPart, serialize_long_mode_path_request(op_id, 0o600, 0, at(b"file"))),
        (HostFsAccessRequestPart, serialize_long_mode_path_request(op_id, 0, 0, at(b"file"))),
    ];
    for (kind, data) in requests {
        let parts = split_into_parts(kind, &data.expect("serialize path request"));
        let response = feed_parts(&mut handler, &parts);
        let response_kind = kind.hostfs_response_kind().expect("path response kind");
        assert_eq!(u16::from_ne_bytes([response[0], response[1]]), response_kind as u16);
        assert_eq!(get_op_id(&response), op_id);
        let status = i32::from_le_bytes(
            response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
                .try_into()
                .expect("response status"),
        );
        assert_eq!(status, HOSTFS_ERR_BAD_FD, "path with a base in {kind:?}");
        assert!(handler.take_next_response_part().is_none(), "no reply may follow a failure");
    }
    assert_eq!(fs::read(tmp.path().join("file")).expect("read sentinel"), b"unchanged");
    assert_eq!(fs::read_dir(tmp.path()).expect("list sandbox").count(), 1);
}

#[test]
fn test_decoded_paths_do_not_strip_a_second_mount_prefix() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("mnt")).expect("create host directory named mnt");
    fs::write(tmp.path().join("file"), b"decoy").expect("create decoy");
    fs::write(tmp.path().join("mnt/file"), b"host-relative").expect("create target");
    let op_id = OperationId::from_raw(93);
    for spelling in ["mnt/file", "/mnt/file", "//mnt//./file"] {
        let parts = make_long_open_parts(spelling, O_RDONLY, 0, op_id);
        for response in [
            handler
                .handle_request(&make_open_request(spelling, O_RDONLY, 0))
                .expect("inline open"),
            feed_parts(&mut handler, &parts),
        ] {
            let fd = OpenResponse::decode(&response).fd;
            assert!(fd > 0, "open should accept {spelling}");
            let response = handler
                .handle_request(&make_read_request(fd, 32, 0))
                .expect("read");
            let read = ReadResponse::decode(&response);
            assert_eq!(read.bytes_read, b"host-relative".len() as i32);
            assert_eq!(&read.data[..read.bytes_read as usize], b"host-relative");
            handler
                .handle_request(&make_close_request(fd))
                .expect("close");
        }
    }
    for spelling in ["", "/", "//"] {
        let fd = open_file(&mut handler, spelling, O_RDONLY | O_DIRECTORY);
        assert!(fd > 0, "root spelling should remain valid: {spelling:?}");
        handler
            .handle_request(&make_close_request(fd))
            .expect("close root");
    }
}

//==================================================================================================
// Tests: File Open/Close
//==================================================================================================

#[test]
fn test_open_execute_search() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file"), b"data").expect("create file");
    fs::create_dir(tmp.path().join("dir")).expect("create directory");
    fs::write(tmp.path().join("dir/child"), b"data").expect("create child");
    #[cfg(unix)]
    {
        fs::set_permissions(tmp.path().join("file"), fs::Permissions::from_mode(0o600))
            .expect("set non-executable mode");
        fs::set_permissions(tmp.path().join("dir"), fs::Permissions::from_mode(0o100))
            .expect("allow searching without reading");
    }
    for multipart in [false, true] {
        let open = |handler: &mut HostFsHandler, path: &str, flags: i32| -> i32 {
            if multipart {
                let parts = make_long_open_parts(path, flags, 0o700, OperationId::from_raw(96));
                OpenResponse::decode(&feed_parts(handler, &parts)).fd
            } else {
                open_file(handler, path, flags)
            }
        };
        assert_eq!(open(&mut handler, "file", O_EXEC), HOSTFS_ERR_PERMISSION);
        assert_eq!(open(&mut handler, "file", O_EXEC | O_WRONLY), HOSTFS_ERR_INVALID);
        let fd: i32 = open(&mut handler, "dir", O_SEARCH | O_DIRECTORY);
        assert!(fd > 0, "search-only directory open: {fd}");
        let response = handler
            .handle_request(&make_readdir_request(fd))
            .expect("directory read response");
        assert_eq!(ReadDirEntry::decode(&response).status, HOSTFS_ERR_BAD_FD);
        let response = handler
            .handle_request(&make_stat_request(fd))
            .expect("directory stat");
        assert_eq!(StatResponse::decode(&response).status, 0);
        let times: [timespec; 2] = [timespec {
            tv_sec: 0,
            tv_nsec: UTIME_NOW,
        }; 2];
        let response = handler
            .handle_request(&make_update_times_request(fd, times))
            .expect("search descriptor timestamps");
        assert_eq!(response_status(&response), 0);
        handler
            .handle_request(&make_close_request(fd))
            .expect("close directory");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        use sysapi::unistd::file_seek::SEEK_CUR;
        fs::set_permissions(tmp.path().join("file"), fs::Permissions::from_mode(0o100))
            .expect("allow execution without reading");
        let fd: i32 = open_file(&mut handler, "file", O_EXEC);
        assert!(fd > 0, "execute-only file open: {fd}");
        let moved: PathBuf = tmp.path().join("moved");
        fs::rename(tmp.path().join("file"), &moved).expect("rename opened executable");
        fs::write(tmp.path().join("file"), b"replacement").expect("replace original path");
        for (offset, whence, expected) in [
            (0, SEEK_SET, 0),
            (2, SEEK_CUR, 2),
            (-1, SEEK_END, 3),
            (-4, SEEK_CUR, HOSTFS_ERR_INVALID as i64),
            (0, SEEK_CUR, 3),
            (i64::MAX, SEEK_SET, i64::MAX),
            (1, SEEK_CUR, HOSTFS_ERR_OVERFLOW as i64),
            (0, SEEK_CUR, i64::MAX),
        ] {
            let response = handler
                .handle_request(&make_lseek_request(fd, offset, whence))
                .expect("execute-only seek");
            assert_eq!(LseekResponse::decode(&response).offset, expected);
        }
        let chmod = ChmodRequest::new(fd, 0o300).serialize(
            SystemCallMessageKind::HostFsFchmodRequest as u16,
            OperationId::from_raw(97),
        );
        assert_eq!(response_status(&handler.handle_request(&chmod).expect("fchmod")), 0);
        assert_eq!(fs::metadata(&moved).expect("stat moved").mode() & 0o777, 0o300);
        let chown = ChownRequest {
            fd,
            owner: u32::MAX,
            group: u32::MAX,
        }
        .serialize(SystemCallMessageKind::HostFsChownRequest as u16, OperationId::from_raw(98));
        assert_eq!(response_status(&handler.handle_request(&chown).expect("fchown")), 0);
        let times: [timespec; 2] = [timespec {
            tv_sec: 1_700_000_000,
            tv_nsec: 0,
        }; 2];
        assert_eq!(
            response_status(
                &handler
                    .handle_request(&make_update_times_request(fd, times))
                    .expect("update times")
            ),
            0
        );
        assert_eq!(fs::metadata(&moved).expect("stat moved").mtime(), times[1].tv_sec);
        assert_ne!(
            fs::metadata(tmp.path().join("file"))
                .expect("stat replacement")
                .mtime(),
            times[1].tv_sec
        );
        for offset in [-1, 0] {
            let response = handler
                .handle_request(&make_read_request(fd, 1, offset))
                .expect("read response");
            assert_eq!(ReadResponse::decode(&response).bytes_read, HOSTFS_ERR_BAD_FD);
            let response = handler
                .handle_request(&make_write_request(fd, b"x", offset))
                .expect("write response");
            assert_eq!(WriteResponse::decode(&response).bytes_written, HOSTFS_ERR_BAD_FD);
        }
        let response = handler
            .handle_request(&make_truncate_request(fd, 0))
            .expect("truncate response");
        assert_eq!(response_status(&response), HOSTFS_ERR_BAD_FD);
        handler
            .handle_request(&make_close_request(fd))
            .expect("close executable");
        for (path, flags) in [
            ("created-exec", O_EXEC | O_CREAT),
            ("exclusive-exec", O_EXEC | O_CREAT | O_EXCL),
        ] {
            let response = handler
                .handle_request(&make_open_request(path, flags, 0o100))
                .expect("create executable");
            let fd: i32 = OpenResponse::decode(&response).fd;
            assert!(fd > 0, "create execute-only file: {fd}");
            let response = handler
                .handle_request(&make_write_request(fd, b"x", 0))
                .expect("write response");
            assert_eq!(WriteResponse::decode(&response).bytes_written, HOSTFS_ERR_BAD_FD);
            handler
                .handle_request(&make_close_request(fd))
                .expect("close created file");
        }
        host_symlink(std::path::Path::new("absent"), &tmp.path().join("dangling-exec"))
            .expect("create dangling link");
        assert_eq!(
            open_file(&mut handler, "dangling-exec", O_EXEC | O_CREAT),
            HOSTFS_ERR_NOT_FOUND
        );
        fs::set_permissions(tmp.path().join("dir"), fs::Permissions::from_mode(0o700))
            .expect("restore directory permissions for cleanup");
    }
}

#[test]
fn test_open_nofollow() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("dir")).expect("create directory");
    fs::write(tmp.path().join("dir/file"), b"unchanged").expect("create target");
    for (target, link) in [("dir/file", "link"), ("missing", "dangling")] {
        if let Err(error) = host_symlink(std::path::Path::new(target), &tmp.path().join(link)) {
            if is_privilege_error(&error) {
                println!("skipping: host cannot create symlinks ({error})");
                return;
            }
            panic!("host_symlink failed: {error}");
        }
    }
    host_symlink_dir(std::path::Path::new("dir"), &tmp.path().join("alias"))
        .expect("create directory link");

    for multipart in [false, true] {
        for (path, flags, expected) in [
            ("link", O_RDONLY, HOSTFS_ERR_LOOP),
            ("dangling", O_RDONLY, HOSTFS_ERR_LOOP),
            ("dangling/", O_RDONLY, HOSTFS_ERR_NOT_FOUND),
            ("absent/", O_WRONLY | O_CREAT, HOSTFS_ERR_NOT_FOUND),
            ("dangling", O_WRONLY | O_CREAT, HOSTFS_ERR_LOOP),
            ("link", O_WRONLY | O_TRUNC, HOSTFS_ERR_LOOP),
            ("link", O_WRONLY | O_CREAT | O_EXCL, HOSTFS_ERR_EXISTS),
            ("dangling", O_WRONLY | O_CREAT | O_EXCL, HOSTFS_ERR_EXISTS),
            ("alias", O_RDONLY | O_DIRECTORY, HOSTFS_ERR_LOOP),
            ("absent", O_RDONLY, HOSTFS_ERR_NOT_FOUND),
            ("dir/file", O_RDONLY | O_DIRECTORY, HOSTFS_ERR_NOT_DIR),
        ] {
            let flags: i32 = flags | O_NOFOLLOW;
            let response = if multipart {
                let parts = make_long_open_parts(path, flags, 0o600, OperationId::from_raw(94));
                feed_parts(&mut handler, &parts)
            } else {
                handler
                    .handle_request(&make_open_request(path, flags, 0o600))
                    .expect("open response")
            };
            assert_eq!(
                OpenResponse::decode(&response).fd,
                expected,
                "path={path}, flags={flags:#x}, multipart={multipart}"
            );
        }
        for path in ["dir/file", "alias/file", "alias/", ".", "dir/..", "/"] {
            let response = if multipart {
                let parts =
                    make_long_open_parts(path, O_RDONLY | O_NOFOLLOW, 0, OperationId::from_raw(95));
                feed_parts(&mut handler, &parts)
            } else {
                handler
                    .handle_request(&make_open_request(path, O_RDONLY | O_NOFOLLOW, 0))
                    .expect("open response")
            };
            let fd: i32 = OpenResponse::decode(&response).fd;
            assert!(fd > 0, "open {path} (multipart={multipart}) returned {fd}");
            handler
                .handle_request(&make_close_request(fd))
                .expect("close response");
        }
    }
    assert_eq!(fs::read(tmp.path().join("dir/file")).expect("read target"), b"unchanged");
    assert!(!tmp.path().join("missing").exists(), "no target may be created through a link");
}

#[test]
fn test_open_and_close_existing_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("hello.txt"), b"world").unwrap();

    // Open for reading.
    let fd: i32 = open_file(&mut handler, "hello.txt", O_RDONLY);
    assert!(fd > 0, "expected positive fd, got {fd}");

    // Close.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_close_request(fd);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    // Status starts at HOSTFS_DATA_START (after header[2] + op_id[4]).
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "close should succeed");
}

#[test]
fn test_open_nonexistent_file_fails() {
    let (mut handler, _tmp) = setup();

    let fd: i32 = open_file(&mut handler, "does-not-exist.txt", O_RDONLY);
    assert!(fd < 0, "expected negative fd for nonexistent file, got {fd}");
}

#[test]
fn test_open_create_read_only_retains_read_only_handle() {
    let (mut handler, _tmp) = setup();
    let payload: [u8; Message::PAYLOAD_SIZE] =
        make_open_request("read-only-create.txt", O_RDONLY | O_CREAT, 0);
    let response: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&payload)
        .expect("open should return a response");
    let fd: i32 = OpenResponse::decode(&response).fd;
    assert!(fd > 0, "O_CREAT | O_RDONLY should create the file");

    let write_response: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_write_request(fd, b"x", -1))
        .expect("write should return a response");
    assert!(
        WriteResponse::decode(&write_response).bytes_written < 0,
        "created read-only descriptor must not be writable"
    );

    let read_response: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_read_request(fd, 1, -1))
        .expect("read should return a response");
    assert_eq!(ReadResponse::decode(&read_response).bytes_read, 0);

    #[cfg(unix)]
    assert_eq!(
        fs::metadata(_tmp.path().join("read-only-create.txt"))
            .expect("created file should have metadata")
            .permissions()
            .mode()
            & 0o777,
        0
    );
}

#[cfg(windows)]
#[test]
fn test_windows_read_only_create_flags() {
    use sysapi::fcntl::file_status_flags::O_APPEND;

    for multipart in [false, true] {
        for flags in [
            O_RDONLY | O_CREAT,
            O_RDONLY | O_CREAT | O_EXCL,
            O_RDONLY | O_CREAT | O_APPEND,
        ] {
            let (mut handler, tmp) = setup();
            let open = |handler: &mut HostFsHandler| {
                let response = if multipart {
                    feed_parts(
                        handler,
                        &make_long_open_parts("readonly", flags, 0, OperationId::from_raw(171)),
                    )
                } else {
                    handler
                        .handle_request(&make_open_request("readonly", flags, 0))
                        .expect("open response")
                };
                OpenResponse::decode(&response).fd
            };
            let fd = open(&mut handler);
            assert!(fd > 0, "create readonly, flags={flags:#x}, multipart={multipart}");
            let response = handler
                .handle_request(&make_write_request(fd, b"x", -1))
                .expect("write response");
            assert!(
                WriteResponse::decode(&response).bytes_written < 0,
                "creation must not grant data writes"
            );
            let response = handler
                .handle_request(&make_truncate_request(fd, 1))
                .expect("truncate response");
            let status = i32::from_le_bytes(
                response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
                    .try_into()
                    .expect("truncate status"),
            );
            assert!(status < 0, "creation must not grant truncation rights");
            let response = handler
                .handle_request(&make_read_request(fd, 1, -1))
                .expect("read response");
            assert_eq!(ReadResponse::decode(&response).bytes_read, 0);
            handler
                .handle_request(&make_close_request(fd))
                .expect("close response");

            fs::write(tmp.path().join("readonly"), b"existing").expect("seed existing file");
            let reopened = open(&mut handler);
            if flags & O_EXCL != 0 {
                assert_eq!(
                    reopened, HOSTFS_ERR_EXISTS,
                    "exclusive create must reject existing files"
                );
            } else {
                assert!(reopened > 0);
                let response = handler
                    .handle_request(&make_write_request(reopened, b"x", -1))
                    .expect("write response");
                assert!(
                    WriteResponse::decode(&response).bytes_written < 0,
                    "existing handle must remain read-only"
                );
                handler
                    .handle_request(&make_close_request(reopened))
                    .expect("close response");
            }
            assert_eq!(
                fs::read(tmp.path().join("readonly")).expect("read existing file"),
                b"existing"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn test_open_create_read_only_dangling_symlink_fails() {
    let (mut handler, tmp) = setup();
    std::os::unix::fs::symlink("missing.txt", tmp.path().join("dangling.txt"))
        .expect("symlink creation should succeed");

    let fd: i32 = open_file(&mut handler, "dangling.txt", O_RDONLY | O_CREAT);
    assert!(fd < 0, "opening a dangling symlink should fail");
}

#[test]
fn test_open_create_flag() {
    let (mut handler, tmp) = setup();

    let fd: i32 = open_file(&mut handler, "new-file.txt", O_WRONLY | O_CREAT | O_TRUNC);
    assert!(fd > 0, "expected positive fd for created file, got {fd}");

    // Verify file was actually created on disk.
    assert!(tmp.path().join("new-file.txt").exists());
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(tmp.path().join("new-file.txt"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o666,
        "open should apply the requested creation mode"
    );

    let exclusive_fd: i32 = open_file(&mut handler, "new-file.txt", O_WRONLY | O_CREAT | O_EXCL);
    assert!(exclusive_fd < 0, "exclusive creation of an existing file should fail");

    #[cfg(unix)]
    {
        let payload: [u8; Message::PAYLOAD_SIZE] =
            make_open_request("new-file.txt", O_WRONLY | O_CREAT, 0o600);
        let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
        let existing_fd: i32 = OpenResponse::decode(&response).fd;
        assert!(existing_fd > 0, "opening an existing file with O_CREAT should succeed");
        assert_eq!(
            fs::metadata(tmp.path().join("new-file.txt"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o666,
            "open should preserve the mode of an existing file"
        );
        handler
            .handle_request(&make_close_request(existing_fd))
            .unwrap();
    }

    // Close.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_close_request(fd);
    handler.handle_request(&payload).unwrap();
}

#[test]
fn test_close_invalid_fd_fails() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_close_request(999);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_IO, "close of invalid fd should fail");
}

//==================================================================================================
// Tests: Read/Write
//==================================================================================================

#[test]
fn test_read_file_contents() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("data.txt"), b"hello hostfsd").unwrap();

    let fd: i32 = open_file(&mut handler, "data.txt", O_RDONLY);
    assert!(fd > 0);

    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(fd, 42, -1);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: ReadResponse = ReadResponse::decode(&response);
    assert_eq!(resp.bytes_read, 13);
    assert_eq!(&resp.data[..13], b"hello hostfsd");
}

#[test]
fn test_write_and_read_back() {
    let (mut handler, tmp) = setup();

    // Create and open for write.
    let fd: i32 = open_file(&mut handler, "output.txt", O_WRONLY | O_CREAT | O_TRUNC);
    assert!(fd > 0);

    // Write data.
    let write_data: &[u8] = b"test-data-12345";
    let payload: [u8; Message::PAYLOAD_SIZE] = make_write_request(fd, write_data, -1);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: WriteResponse = WriteResponse::decode(&response);
    assert_eq!(resp.bytes_written, write_data.len() as i32);

    // Close.
    handler.handle_request(&make_close_request(fd)).unwrap();

    // Verify on disk.
    let contents: Vec<u8> = fs::read(tmp.path().join("output.txt")).unwrap();
    assert_eq!(contents, write_data);
}

#[test]
fn test_read_at_offset() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("offset.txt"), b"abcdefghij").unwrap();

    let fd: i32 = open_file(&mut handler, "offset.txt", O_RDONLY);
    assert!(fd > 0);

    // Read 5 bytes starting at offset 3.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(fd, 5, 3);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: ReadResponse = ReadResponse::decode(&response);
    assert_eq!(resp.bytes_read, 5);
    assert_eq!(&resp.data[..5], b"defgh");
}

#[test]
fn test_read_invalid_fd() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(999, 10, -1);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: ReadResponse = ReadResponse::decode(&response);
    assert_eq!(resp.bytes_read, -1);
}

/// Verifies the file-offset sharing contract that makes `fork()` work over hostfs.
///
/// After `fork()`, the guest's parent and child share a single remote descriptor in hostfsd's
/// (global) FD table, backed by one host `File`. Because `vfsd` forwards ordinary reads with a
/// "use current position" offset (`-1`), the file position lives in that one `File` and advances on
/// every read regardless of which guest process issued it. This test models that contract at the
/// daemon boundary: three sequential current-position reads on one descriptor walk three disjoint
/// windows of a deterministic ramp.
#[test]
fn test_fork_shared_offset_across_descriptor() {
    let (mut handler, tmp) = setup();

    // Deterministic ramp: byte i holds value i.
    let ramp: Vec<u8> = (0u8..64).collect();
    fs::write(tmp.path().join("forkfd.dat"), &ramp).unwrap();

    let fd: i32 = open_file(&mut handler, "forkfd.dat", O_RDONLY);
    assert!(fd > 0, "expected positive fd, got {fd}");

    // Window 1 (parent prelude): bytes 0..16, advancing the shared offset to 16.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(fd, 16, -1);
    let resp: ReadResponse = ReadResponse::decode(&handler.handle_request(&payload).unwrap());
    assert_eq!(resp.bytes_read, 16);
    assert_eq!(&resp.data[..16], &ramp[0..16]);

    // Window 2 (child chunk): bytes 16..48 — continues from the offset the prelude advanced.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(fd, 32, -1);
    let resp: ReadResponse = ReadResponse::decode(&handler.handle_request(&payload).unwrap());
    assert_eq!(resp.bytes_read, 32);
    assert_eq!(&resp.data[..32], &ramp[16..48]);

    // Window 3 (parent tail): bytes 48..64 — continues from where the child chunk left off.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(fd, 16, -1);
    let resp: ReadResponse = ReadResponse::decode(&handler.handle_request(&payload).unwrap());
    assert_eq!(resp.bytes_read, 16);
    assert_eq!(&resp.data[..16], &ramp[48..64]);
}

/// A descriptor opened with `O_APPEND` appends its writes without an offset, wherever its position
/// is, and leaves its position past them, while a positional write lands at its offset, as POSIX
/// requires of `pwrite()`.
#[test]
fn test_append_descriptor_writes_at_positional_offsets() {
    use sysapi::{
        fcntl::file_status_flags::O_APPEND,
        unistd::file_seek::SEEK_CUR,
    };

    let (mut handler, tmp) = setup();
    let path: PathBuf = tmp.path().join("append.txt");
    fs::write(&path, b"abcd").unwrap();
    let fd: i32 = open_file(&mut handler, "append.txt", O_RDWR | O_APPEND);
    assert!(fd > 0, "open with O_APPEND failed ({fd})");

    let resp: WriteResponse = write_at(&mut handler, fd, b"Z", 1);
    assert_eq!(resp.bytes_written, 1, "positional write");
    assert_eq!(fs::read(&path).unwrap(), b"aZcd", "a positional write must not append");

    // The position is still at the start of the file, but a write without an offset appends.
    let resp: WriteResponse = write_at(&mut handler, fd, b"e", -1);
    assert_eq!((resp.bytes_written, resp.offset), (1, 5), "append");
    assert_eq!(fs::read(&path).unwrap(), b"aZcde");

    // The position is past the appended byte, at the end of the file.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_lseek_request(fd, 0, SEEK_CUR);
    assert_eq!(LseekResponse::decode(&handler.handle_request(&payload).unwrap()).offset, 5);
}

/// A descriptor may be opened with both `O_TRUNC` and `O_APPEND`, which the host rejects in append
/// mode: the file is truncated, and the writes then append.
#[test]
fn test_append_descriptor_truncates() {
    use sysapi::fcntl::file_status_flags::O_APPEND;

    let (mut handler, tmp) = setup();
    let path: PathBuf = tmp.path().join("append.txt");
    fs::write(&path, b"stale").unwrap();
    let fd: i32 = open_file(&mut handler, "append.txt", O_WRONLY | O_TRUNC | O_APPEND);
    assert!(fd > 0, "open with O_TRUNC | O_APPEND failed ({fd})");
    assert_eq!(fs::read(&path).unwrap(), b"", "the file is truncated");

    let resp: WriteResponse = write_at(&mut handler, fd, b"abcd", -1);
    assert_eq!((resp.bytes_written, resp.offset), (4, 4), "append to the truncated file");
    assert_eq!(fs::read(&path).unwrap(), b"abcd");
}

/// A write without an offset appends, also through a descriptor opened without `O_APPEND`: vfsd
/// sends that way the writes of a descriptor that `F_SETFL` gave `O_APPEND`, and every other write
/// at its offset.
#[test]
fn test_write_without_offset_appends() {
    let (mut handler, tmp) = setup();
    let path: PathBuf = tmp.path().join("append.txt");
    fs::write(&path, b"abcd").unwrap();
    let fd: i32 = open_file(&mut handler, "append.txt", O_RDWR);
    assert!(fd > 0, "open failed ({fd})");

    let resp: WriteResponse = write_at(&mut handler, fd, b"e", -1);
    assert_eq!((resp.bytes_written, resp.offset), (1, 5), "append");
    let resp: WriteResponse = write_at(&mut handler, fd, b"Z", 0);
    assert_eq!(resp.bytes_written, 1, "positional write");
    assert_eq!(fs::read(&path).unwrap(), b"Zbcde");
}

//==================================================================================================
// Tests: Stat
//==================================================================================================

#[test]
fn test_stat_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("stat-me.txt"), b"0123456789").unwrap();

    let fd: i32 = open_file(&mut handler, "stat-me.txt", O_RDONLY);
    assert!(fd > 0);

    let payload: [u8; Message::PAYLOAD_SIZE] = make_stat_request(fd);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: StatResponse = StatResponse::decode(&response);
    assert_eq!(resp.status, 0);
    assert_eq!(resp.size, 10);
    assert_eq!(resp.is_dir, 0);

    let times_payload = handler
        .take_next_response_part()
        .expect("missing stat timestamps");
    let kind = u16::from_ne_bytes([times_payload[0], times_payload[1]]);
    assert_eq!(kind, SystemCallMessageKind::HostFsStatTimesResponse as u16);
    assert_eq!(get_op_id(&times_payload), OperationId::from_raw(0));
    let times = StatTimesResponse::decode(&times_payload).expect("valid stat timestamps");
    assert!(times.mtim.tv_nsec < 1_000_000_000);
    assert!(handler.take_next_response_part().is_none());
}

#[test]
fn test_stat_directory() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("mydir")).unwrap();

    // Open directory.
    let fd: i32 = open_file(&mut handler, "mydir", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    let payload: [u8; Message::PAYLOAD_SIZE] = make_stat_request(fd);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: StatResponse = StatResponse::decode(&response);
    assert_eq!(resp.status, 0);
    assert_eq!(resp.is_dir, 1);
}

#[test]
fn test_stat_invalid_fd() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_stat_request(999);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: StatResponse = StatResponse::decode(&response);
    assert!(resp.status < 0, "stat of invalid fd should fail");
    assert!(handler.take_next_response_part().is_none());
}

/// A descriptor reports the file that it was opened on, even after a host process moves that file
/// and puts a link to a file outside the root in its place.
#[test]
fn test_stat_reports_the_open_file_after_it_moves() {
    let (mut handler, tmp) = setup();
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("secret"), b"a longer secret").unwrap();
    fs::write(tmp.path().join("file"), b"data").unwrap();
    let fd: i32 = open_file(&mut handler, "file", O_RDONLY);
    assert!(fd > 0);

    fs::rename(tmp.path().join("file"), tmp.path().join("moved")).expect("move the open file");
    if let Err(error) = host_symlink(&outside.path().join("secret"), &tmp.path().join("file")) {
        assert!(is_privilege_error(&error), "create link: {error}");
        return;
    }
    let response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_stat_request(fd)).unwrap();
    let resp: StatResponse = StatResponse::decode(&response);
    assert_eq!(resp.status, 0);
    assert_eq!(resp.size, 4, "stat must not follow the link that replaced the file");
}

//==================================================================================================
// Tests: File-System Statistics
//==================================================================================================

/// Builds a descriptor-based file-system statistics request payload.
fn make_statvfs_request(fd: i32) -> [u8; Message::PAYLOAD_SIZE] {
    let req: StatRequest = StatRequest { fd };
    req.serialize(SystemCallMessageKind::HostFsStatVfsRequest as u16, OperationId::from_raw(21))
}

/// Builds the parts of a path-based file-system statistics request.
fn make_long_statvfs_parts(path: &str, op_id: OperationId) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let data: Vec<u8> = long_msg::serialize_long_lstat_request(op_id, path.as_bytes())
        .expect("test path fits in a long request");
    split_into_parts(SystemCallMessageKind::HostFsStatVfsRequestPart, &data)
}

/// Decodes a successful statistics response and the file-node counts that follow it.
fn take_statvfs(
    handler: &mut HostFsHandler,
    response: &[u8; Message::PAYLOAD_SIZE],
) -> (StatVfsResponse, StatVfsFilesResponse) {
    let blocks: StatVfsResponse = StatVfsResponse::decode(response);
    assert_eq!(blocks.status, 0, "statvfs should succeed");
    let files: [u8; Message::PAYLOAD_SIZE] = handler
        .take_next_response_part()
        .expect("missing file-node counts");
    let kind: u16 = u16::from_ne_bytes([files[0], files[1]]);
    assert_eq!(kind, SystemCallMessageKind::HostFsStatVfsFilesResponse as u16);
    assert_eq!(get_op_id(&files), get_op_id(response));
    assert!(handler.take_next_response_part().is_none());
    (blocks, StatVfsFilesResponse::decode(&files))
}

#[test]
fn test_statvfs_reports_host_file_system() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("statvfs.txt"), b"data").unwrap();
    let fd: i32 = open_file(&mut handler, "statvfs.txt", O_RDONLY);

    let response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_statvfs_request(fd)).unwrap();
    let (blocks, files): (StatVfsResponse, StatVfsFilesResponse) =
        take_statvfs(&mut handler, &response);
    assert!(blocks.frsize > 0 && blocks.blocks > 0);
    assert!(blocks.bavail <= blocks.bfree && blocks.bfree <= blocks.blocks);
    assert!(files.ffree <= files.files && files.bsize > 0 && files.namemax > 0);
    assert_eq!(files.flags & STATVFS_READ_ONLY, 0);

    let parts = make_long_statvfs_parts("statvfs.txt", OperationId::from_raw(22));
    let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &parts);
    let (path_blocks, path_files): (StatVfsResponse, StatVfsFilesResponse) =
        take_statvfs(&mut handler, &response);
    assert_eq!((path_blocks.frsize, path_blocks.blocks), (blocks.frsize, blocks.blocks));
    assert_eq!((path_files.bsize, path_files.namemax), (files.bsize, files.namemax));
}

#[test]
fn test_statvfs_rejects_missing_files() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("statvfs.txt"), b"data").unwrap();

    let response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_statvfs_request(999)).unwrap();
    assert_eq!(StatVfsResponse::decode(&response).status, HOSTFS_ERR_BAD_FD);
    let parts = make_long_statvfs_parts("missing.txt", OperationId::from_raw(23));
    let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &parts);
    assert_eq!(StatVfsResponse::decode(&response).status, HOSTFS_ERR_NOT_FOUND);
    // A trailing separator requires a directory.
    let parts = make_long_statvfs_parts("statvfs.txt/", OperationId::from_raw(24));
    let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &parts);
    assert_eq!(StatVfsResponse::decode(&response).status, HOSTFS_ERR_NOT_DIR);
    assert!(handler.take_next_response_part().is_none());
}

/// The statistics of a path come from the entry that its lookup reached: a path that leaves the
/// root through a link (a junction on Windows), as an intermediate component or as a followed
/// final component, fails with `EACCES` instead of reporting the file system outside the root.
#[test]
fn test_statvfs_rejects_outward_links() {
    let (mut handler, tmp) = setup();
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("file"), b"outside").unwrap();
    host_dir_link(outside.path(), &tmp.path().join("escape"));
    for path in ["escape/file", "escape", "escape/"] {
        let parts = make_long_statvfs_parts(path, OperationId::from_raw(25));
        let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &parts);
        assert_eq!(StatVfsResponse::decode(&response).status, HOSTFS_ERR_PERMISSION, "{path}");
        assert!(handler.take_next_response_part().is_none());
    }
}

//==================================================================================================
// Tests: Mkdir / Rmdir
//==================================================================================================

#[test]
fn test_mkdir_and_rmdir() {
    let (mut handler, tmp) = setup();

    // Create directory.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_mkdir_request("newdir", 0o755);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "mkdir should succeed");
    assert!(tmp.path().join("newdir").is_dir());

    // Remove directory.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_rmdir_request("newdir");
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "rmdir should succeed");
    assert!(!tmp.path().join("newdir").exists());
}

#[test]
fn test_rmdir_nonexistent_fails() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_rmdir_request("ghost");
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert!(status < 0, "rmdir of nonexistent dir should return negative error, got {status}");
}

//==================================================================================================
// Tests: Unlink
//==================================================================================================

#[test]
fn test_unlink_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("remove-me.txt"), b"bye").unwrap();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_unlink_request("remove-me.txt");
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0);
    assert!(!tmp.path().join("remove-me.txt").exists());
}

#[test]
fn test_unlink_nonexistent_fails() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_unlink_request("nope.txt");
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert!(status < 0, "unlink of nonexistent file should return negative error, got {status}");
}

//==================================================================================================
// Tests: Rename
//==================================================================================================

#[test]
fn test_rename_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("old.txt"), b"data").unwrap();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_rename_request("old.txt", "new.txt");
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0);
    assert!(!tmp.path().join("old.txt").exists());
    assert!(tmp.path().join("new.txt").exists());
    assert_eq!(fs::read(tmp.path().join("new.txt")).unwrap(), b"data");
}

/// A path that ends with a separator, `.` or `..` requires a directory: the unlink of a file named
/// so, and its rename from or to such a path, inline or in parts, fail with `ENOTDIR` and leave the
/// files in place, also on Windows with a backslash, while the unlink of a directory named so, and
/// the rename of a file onto one, fail with `EISDIR`, the rename of a missing entry with `ENOENT`,
/// and an unlink of, or a rename from or to, a final `..` as its prefix does, and a directory
/// renames to such a path, but a link to a directory does not, nor does a directory replace one:
/// the link and its directory stay.
#[test]
fn test_trailing_separator_requires_a_directory() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file"), b"file").unwrap();
    fs::write(tmp.path().join("other"), b"other").unwrap();
    fs::create_dir(tmp.path().join("dir")).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status = |response: [u8; Message::PAYLOAD_SIZE]| -> i32 {
        i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap())
    };
    for payload in [
        make_unlink_request("file/"),
        make_unlink_request("file/."),
        make_unlink_request("file/.."),
        make_rename_request("file/", "renamed"),
        make_rename_request("file", "missing/"),
        make_rename_request("file", "other/"),
        make_rename_request("file/..", "renamed"),
        make_rename_request("dir", "file/.."),
    ] {
        assert_eq!(status(handler.handle_request(&payload).unwrap()), HOSTFS_ERR_NOT_DIR);
    }
    for parts in [
        make_long_unlink_parts("file/", OperationId::from_raw(190)),
        make_long_unlink_parts("file/..", OperationId::from_raw(197)),
        make_long_rename_parts("file", "missing/", OperationId::from_raw(191)),
        make_long_rename_parts("file/..", "renamed", OperationId::from_raw(195)),
    ] {
        assert_eq!(status(feed_parts(&mut handler, &parts)), HOSTFS_ERR_NOT_DIR);
    }
    for payload in [
        make_unlink_request("missing/.."),
        make_rename_request("missing/", "file"),
        make_rename_request("missing", "file/"),
        make_rename_request("missing/..", "file"),
        make_rename_request("dir", "missing/.."),
    ] {
        assert_eq!(status(handler.handle_request(&payload).unwrap()), HOSTFS_ERR_NOT_FOUND);
    }
    for parts in [
        make_long_unlink_parts("missing/..", OperationId::from_raw(198)),
        make_long_rename_parts("missing/", "file", OperationId::from_raw(194)),
        make_long_rename_parts("missing/..", "file", OperationId::from_raw(196)),
    ] {
        assert_eq!(status(feed_parts(&mut handler, &parts)), HOSTFS_ERR_NOT_FOUND);
    }
    #[cfg(windows)]
    for payload in [
        make_unlink_request("file\\"),
        make_rename_request("file", "other\\."),
    ] {
        assert_eq!(status(handler.handle_request(&payload).unwrap()), HOSTFS_ERR_NOT_DIR);
    }
    for payload in [
        make_unlink_request("dir/"),
        make_unlink_request("dir/.."),
        make_rename_request("file", "dir/"),
    ] {
        assert_eq!(status(handler.handle_request(&payload).unwrap()), HOSTFS_ERR_IS_DIR);
    }
    assert!(tmp.path().join("dir").is_dir());
    assert_eq!(fs::read(tmp.path().join("file")).unwrap(), b"file");
    assert_eq!(fs::read(tmp.path().join("other")).unwrap(), b"other");
    assert!(!tmp.path().join("missing").exists() && !tmp.path().join("renamed").exists());
    let response = handler
        .handle_request(&make_rename_request("dir", "moved/"))
        .unwrap();
    assert_eq!(status(response), 0);
    assert!(tmp.path().join("moved").is_dir());

    // A link to a directory is not one: a rename that requires a directory moves neither the link
    // nor the directory that it leads to.
    host_dir_link(&tmp.path().join("moved"), &tmp.path().join("alias"));
    for payload in [
        make_rename_request("alias/", "renamed"),
        make_rename_request("alias", "missing/"),
    ] {
        assert_eq!(status(handler.handle_request(&payload).unwrap()), HOSTFS_ERR_NOT_DIR);
    }
    let parts = make_long_rename_parts("alias/", "renamed", OperationId::from_raw(192));
    assert_eq!(status(feed_parts(&mut handler, &parts)), HOSTFS_ERR_NOT_DIR);
    // Nor does a directory replace the link, or the empty directory that the link leads to.
    fs::create_dir(tmp.path().join("source")).unwrap();
    let payload = make_rename_request("source", "alias/");
    assert_eq!(status(handler.handle_request(&payload).unwrap()), HOSTFS_ERR_NOT_DIR);
    let parts = make_long_rename_parts("source", "alias/", OperationId::from_raw(193));
    assert_eq!(status(feed_parts(&mut handler, &parts)), HOSTFS_ERR_NOT_DIR);
    assert!(tmp.path().join("source").is_dir());
    assert!(tmp.path().join("moved").is_dir());
    assert!(fs::symlink_metadata(tmp.path().join("alias")).is_ok());
    assert!(!tmp.path().join("renamed").exists() && !tmp.path().join("missing").exists());
}

/// Paths relative to a directory descriptor follow the same rules: the unlink of a file named with
/// a trailing separator, and its rename from or to such a path, or its unlink or rename from a final
/// `..` after it, fail with `ENOTDIR`, and the rename of a missing entry named so with `ENOENT`, and
/// the file stays.
#[test]
fn test_trailing_separator_relative_to_a_directory() {
    use SystemCallMessageKind::*;
    use long_msg::*;

    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("sub")).unwrap();
    fs::write(tmp.path().join("sub/file"), b"file").unwrap();
    let sub: i32 = open_file(&mut handler, "sub", O_RDONLY | O_DIRECTORY);
    assert!(sub > 0, "open sub: {sub}");
    let at = |path: &'static str| RequestPath::at(sub, path.as_bytes());
    let op_id: OperationId = OperationId::from_raw(197);
    let requests = [
        (
            HostFsUnlinkRequestPart,
            serialize_long_unlink_request(op_id, at("file/")),
            HOSTFS_ERR_NOT_DIR,
        ),
        (
            HostFsUnlinkRequestPart,
            serialize_long_unlink_request(op_id, at("file/..")),
            HOSTFS_ERR_NOT_DIR,
        ),
        (
            HostFsRenameRequestPart,
            serialize_long_rename_request(op_id, at("file/"), at("new")),
            HOSTFS_ERR_NOT_DIR,
        ),
        (
            HostFsRenameRequestPart,
            serialize_long_rename_request(op_id, at("file"), at("new/")),
            HOSTFS_ERR_NOT_DIR,
        ),
        (
            HostFsRenameRequestPart,
            serialize_long_rename_request(op_id, at("file/.."), at("new")),
            HOSTFS_ERR_NOT_DIR,
        ),
        (
            HostFsRenameRequestPart,
            serialize_long_rename_request(op_id, at("missing/"), at("file")),
            HOSTFS_ERR_NOT_FOUND,
        ),
    ];
    for (kind, data, expected) in requests {
        let parts = split_into_parts(kind, &data.expect("serialize request"));
        let response = feed_parts(&mut handler, &parts);
        let status = i32::from_le_bytes(
            response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
                .try_into()
                .expect("response status"),
        );
        assert_eq!(status, expected, "{kind:?}");
    }
    assert_eq!(fs::read(tmp.path().join("sub/file")).unwrap(), b"file");
    assert!(!tmp.path().join("sub/new").exists());
}

//==================================================================================================
// Tests: Lseek
//==================================================================================================

#[test]
fn test_lseek_set_and_read() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("seek.txt"), b"abcdefghij").unwrap();

    // Open for reading.
    let fd: i32 = open_file(&mut handler, "seek.txt", O_RDONLY);
    assert!(fd > 0);

    // Seek to offset 5.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_lseek_request(fd, 5, SEEK_SET);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: LseekResponse = LseekResponse::decode(&response);
    assert_eq!(resp.offset, 5);

    // Read from current position (offset = -1 means current pos).
    let payload: [u8; Message::PAYLOAD_SIZE] = make_read_request(fd, 5, -1);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: ReadResponse = ReadResponse::decode(&response);
    assert_eq!(resp.bytes_read, 5);
    assert_eq!(&resp.data[..5], b"fghij");
}

#[test]
fn test_lseek_end() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("end.txt"), b"12345").unwrap();

    let fd: i32 = open_file(&mut handler, "end.txt", O_RDONLY);
    assert!(fd > 0);

    // Seek to end.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_lseek_request(fd, 0, SEEK_END);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: LseekResponse = LseekResponse::decode(&response);
    assert_eq!(resp.offset, 5);
}

#[test]
fn test_lseek_set_negative_offset_fails() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("neg.txt"), b"12345").unwrap();

    let fd: i32 = open_file(&mut handler, "neg.txt", O_RDONLY);
    assert!(fd > 0);

    // SEEK_SET with negative offset should fail.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_lseek_request(fd, -1, SEEK_SET);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let resp: LseekResponse = LseekResponse::decode(&response);
    assert_eq!(
        resp.offset, HOSTFS_ERR_INVALID as i64,
        "SEEK_SET with negative offset should fail with EINVAL"
    );
}

//==================================================================================================
// Tests: Truncate
//==================================================================================================

#[test]
fn test_truncate_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("trunc.txt"), b"hello world").unwrap();

    // Open for writing.
    let fd: i32 = open_file(&mut handler, "trunc.txt", O_RDWR);
    assert!(fd > 0);

    // Truncate to 5 bytes.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_truncate_request(fd, 5);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0);

    // Close and verify on disk.
    handler.handle_request(&make_close_request(fd)).unwrap();
    let contents: Vec<u8> = fs::read(tmp.path().join("trunc.txt")).unwrap();
    assert_eq!(contents, b"hello");
}

#[test]
fn test_truncate_negative_length_fails() {
    let (mut handler, _tmp) = setup();

    let fd: i32 = open_file(&mut handler, "neg-trunc.txt", O_RDWR | O_CREAT | O_TRUNC);
    assert!(fd > 0);

    // Truncate with a negative length should fail.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_truncate_request(fd, -1);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_INVALID, "truncate with negative length should fail with EINVAL");
}

//==================================================================================================
// Tests: Timestamps
//==================================================================================================

#[test]
fn test_update_times_by_descriptor() {
    let (mut handler, tmp) = setup();
    let path: PathBuf = tmp.path().join("times.txt");
    fs::write(&path, b"data").unwrap();
    let fd: i32 = open_file(&mut handler, "times.txt", O_RDONLY);

    let times: [timespec; 2] = [
        timespec {
            tv_sec: 1_700_000_000,
            tv_nsec: 123_456_700,
        },
        timespec {
            tv_sec: 1_700_000_010,
            tv_nsec: 234_567_800,
        },
    ];
    let response = handler
        .handle_request(&make_update_times_request(fd, times))
        .unwrap();
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0);

    let modified = fs::metadata(&path)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    assert_eq!(modified.as_secs(), times[1].tv_sec as u64);
    assert_eq!(modified.subsec_nanos(), times[1].tv_nsec as u32);

    let now: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_NOW,
        },
    ];
    let before = std::time::SystemTime::now();
    let response = handler
        .handle_request(&make_update_times_request(fd, now))
        .unwrap();
    let after = std::time::SystemTime::now();
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0);
    let modified = fs::metadata(path).unwrap().modified().unwrap();
    assert!(modified >= before && modified <= after);
}

#[test]
fn test_update_times_rejects_invalid_fd() {
    let (mut handler, _tmp) = setup();
    let times: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_NOW,
        },
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_NOW,
        },
    ];
    let response = handler
        .handle_request(&make_update_times_request(999, times))
        .unwrap();
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), HOSTFS_ERR_BAD_FD);
}

#[test]
fn test_update_times_rejects_invalid_nanoseconds() {
    let (mut handler, _tmp) = setup();
    let fd: i32 = open_file(&mut handler, "invalid-times.txt", O_RDWR | O_CREAT);
    let times: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: -1,
        },
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
    ];
    let response = handler
        .handle_request(&make_update_times_request(fd, times))
        .unwrap();
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), HOSTFS_ERR_INVALID);
}

//==================================================================================================
// Tests: Flush
//==================================================================================================

#[test]
fn test_flush_succeeds() {
    let (mut handler, tmp) = setup();

    let fd: i32 = open_file(&mut handler, "flush.txt", O_WRONLY | O_CREAT | O_TRUNC);
    assert!(fd > 0);

    // Write something.
    handler
        .handle_request(&make_write_request(fd, b"data", -1))
        .unwrap();

    // Flush.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_flush_request(fd);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0);

    // Verify data persisted.
    let _ = tmp; // keep tmp alive
    handler.handle_request(&make_close_request(fd)).unwrap();
    assert_eq!(fs::read(tmp.path().join("flush.txt")).unwrap(), b"data");
}

#[test]
fn test_flush_invalid_fd() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_flush_request(999);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_IO);
}

//==================================================================================================
// Tests: ReadDir
//==================================================================================================

#[test]
fn test_readdir_lists_entry() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file1.txt"), b"a").unwrap();
    fs::write(tmp.path().join("file2.txt"), b"bb").unwrap();

    // Open directory.
    let fd: i32 = open_file(&mut handler, "/", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    // Read one entry.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request(fd);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let entry: ReadDirEntry = ReadDirEntry::decode(&response);
    assert_eq!(entry.status, 0);
    assert!(entry.name_len > 0, "expected at least one directory entry");

    let name: &str =
        core::str::from_utf8(&entry.name[..entry.name_len as usize]).expect("valid utf8");
    // The entry should be one of the files we created.
    assert!(name == "file1.txt" || name == "file2.txt", "unexpected entry name: {name}");
}

#[test]
fn test_readdir_iterates_all_entries() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("alpha.txt"), b"a").unwrap();
    fs::write(tmp.path().join("beta.txt"), b"bb").unwrap();
    fs::write(tmp.path().join("gamma.txt"), b"ccc").unwrap();

    // Open directory.
    let fd: i32 = open_file(&mut handler, "/", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    // Iterate through all entries using increasing offsets.
    let mut names: Vec<String> = Vec::new();
    for offset in 0u32..10 {
        let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request_at(fd, offset);
        let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
        let entry: ReadDirEntry = ReadDirEntry::decode(&response);
        if entry.name_len == 0 {
            break;
        }
        let name: String = core::str::from_utf8(&entry.name[..entry.name_len as usize])
            .expect("valid utf8")
            .to_string();
        names.push(name);
    }

    // We should have gotten exactly 3 entries.
    assert_eq!(names.len(), 3, "expected 3 entries, got {:?}", names);
    names.sort();
    assert_eq!(names, vec!["alpha.txt", "beta.txt", "gamma.txt"]);
}

#[test]
fn test_readdir_past_end_returns_empty() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("only.txt"), b"x").unwrap();

    let fd: i32 = open_file(&mut handler, "/", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    // Offset 0 should return the entry.
    let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request_at(fd, 0);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let entry: ReadDirEntry = ReadDirEntry::decode(&response);
    assert!(entry.name_len > 0);

    // Offset 1 should return empty (end of directory).
    let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request_at(fd, 1);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let entry: ReadDirEntry = ReadDirEntry::decode(&response);
    assert_eq!(entry.status, 0);
    assert_eq!(entry.name_len, 0, "expected end-of-directory signal");
}

/// A listing that restarts at offset zero, as after a guest `rewinddir()`, lists the current
/// entries, including those changed out of band (not through hostfsd), which leave the cache valid.
#[test]
fn test_readdir_restart_lists_current_entries() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("first.txt"), b"a").unwrap();

    let fd: i32 = open_file(&mut handler, "/", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);
    assert_eq!(list_directory(&mut handler, fd), ["first.txt"]);

    fs::write(tmp.path().join("second.txt"), b"b").unwrap();
    assert_eq!(list_directory(&mut handler, fd), ["first.txt", "second.txt"]);

    fs::remove_file(tmp.path().join("first.txt")).unwrap();
    assert_eq!(list_directory(&mut handler, fd), ["second.txt"]);
}

/// A directory descriptor lists the directory that it was opened on, even after a host process
/// moves that directory and puts a link to a directory outside the root in its place.
#[test]
fn test_readdir_lists_the_open_directory_after_it_moves() {
    let (mut handler, tmp) = setup();
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("secret"), b"s").unwrap();
    fs::create_dir(tmp.path().join("dir")).unwrap();
    fs::write(tmp.path().join("dir").join("inside"), b"i").unwrap();
    let fd: i32 = open_file(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    fs::rename(tmp.path().join("dir"), tmp.path().join("moved")).expect("move the open directory");
    host_dir_link(outside.path(), &tmp.path().join("dir"));
    assert_eq!(list_directory(&mut handler, fd), ["inside"]);
}

/// Modification time that a test gives the directory that a descriptor is opened on.
const OPENED_MTIME: i64 = 1_000_000_000;

/// Modification time that a test gives the directory that takes the old name of another one.
const REPLACEMENT_MTIME: i64 = 1_100_000_000;

/// Sets the modification time of the directory that `fd` refers to through that descriptor.
fn set_mtime(handler: &mut HostFsHandler, fd: i32, seconds: i64) {
    let times: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        timespec {
            tv_sec: seconds,
            tv_nsec: 0,
        },
    ];
    let response: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_update_times_request(fd, times))
        .unwrap();
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0, "set mtime");
}

/// Returns whether `fstat()` of `fd` reports a directory, and the modification time that it reports.
fn stat_mtime(handler: &mut HostFsHandler, fd: i32) -> (bool, i64) {
    let response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_stat_request(fd)).unwrap();
    let stat: StatResponse = StatResponse::decode(&response);
    assert_eq!(stat.status, 0, "fstat");
    let times: [u8; Message::PAYLOAD_SIZE] = handler
        .take_next_response_part()
        .expect("missing stat timestamps");
    let times: StatTimesResponse = StatTimesResponse::decode(&times).expect("valid timestamps");
    (stat.is_dir != 0, times.mtim.tv_sec)
}

/// Returns the status of a listing of `fd` from its first entry, as after a guest `rewinddir()`.
fn readdir_status(handler: &mut HostFsHandler, fd: i32) -> i32 {
    let response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_readdir_request(fd)).unwrap();
    let entry: ReadDirEntry = ReadDirEntry::decode(&response);
    assert_eq!(entry.name_len, 0, "a failed listing reports no entry");
    entry.status
}

/// A directory descriptor keeps listing and reporting the directory that it was opened on after the
/// guest or a host process renames that directory and creates another one at its old path: a
/// listing that starts again from the first entry, as after `rewinddir()`, lists it, and `fstat()`
/// reports it.
#[test]
fn test_directory_descriptor_follows_renames() {
    for guest in [true, false] {
        let who: &str = if guest { "guest" } else { "host" };
        let (mut handler, tmp) = setup();
        fs::create_dir(tmp.path().join("dir")).unwrap();
        fs::write(tmp.path().join("dir").join("opened"), b"o").unwrap();
        let fd: i32 = open_file(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
        assert!(fd > 0, "{who}: open the directory");
        set_mtime(&mut handler, fd, OPENED_MTIME);
        assert_eq!(list_directory(&mut handler, fd), ["opened"], "{who}");

        let ds: usize = HOSTFS_DATA_START;
        if guest {
            for request in [
                make_rename_request("dir", "moved"),
                make_mkdir_request("dir", 0o755),
            ] {
                let response: [u8; Message::PAYLOAD_SIZE] =
                    handler.handle_request(&request).unwrap();
                assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0);
            }
        } else {
            fs::rename(tmp.path().join("dir"), tmp.path().join("moved")).expect("move directory");
            fs::create_dir(tmp.path().join("dir")).expect("create replacement");
        }
        fs::write(tmp.path().join("dir").join("replacement"), b"r").unwrap();
        let other: i32 = open_file(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
        assert!(other > 0, "{who}: open the replacement");
        set_mtime(&mut handler, other, REPLACEMENT_MTIME);

        assert_eq!(list_directory(&mut handler, fd), ["opened"], "{who}");
        assert_eq!(stat_mtime(&mut handler, fd), (true, OPENED_MTIME), "{who}");
        assert_eq!(list_directory(&mut handler, other), ["replacement"], "{who}");
        assert_eq!(stat_mtime(&mut handler, other), (true, REPLACEMENT_MTIME), "{who}");
    }
}

/// A directory descriptor fails to list its directory with `ENOENT` while a host process keeps the
/// directory out of the root, so that no listing shows the entries outside the root, and lists it
/// again once it is back; a listing that started in the root goes on from its cache. `fstat()`
/// reports the directory all along, as it reports an open file.
#[test]
fn test_readdir_fails_while_the_directory_is_out_of_the_root() {
    let (mut handler, tmp) = setup();
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::create_dir(tmp.path().join("dir")).unwrap();
    fs::write(tmp.path().join("dir").join("inside"), b"i").unwrap();
    let fd: i32 = open_file(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);
    assert_eq!(list_directory(&mut handler, fd), ["inside"]);

    let moved: PathBuf = outside.path().join("moved");
    fs::rename(tmp.path().join("dir"), &moved).expect("move the open directory out of the root");
    fs::write(moved.join("secret"), b"s").unwrap();
    // The listing that started in the root goes on from its cache, without the entry added outside.
    let response: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_readdir_request_at(fd, 1))
        .unwrap();
    let entry: ReadDirEntry = ReadDirEntry::decode(&response);
    assert_eq!((entry.status, entry.name_len), (0, 0), "the cached listing ends");
    assert_eq!(readdir_status(&mut handler, fd), HOSTFS_ERR_NOT_FOUND);
    // A listing that the failure left uncached fails at any offset.
    let response: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_readdir_request_at(fd, 1))
        .unwrap();
    assert_eq!(ReadDirEntry::decode(&response).status, HOSTFS_ERR_NOT_FOUND);
    assert!(stat_mtime(&mut handler, fd).0, "fstat reports the directory");

    fs::rename(&moved, tmp.path().join("back")).expect("move the directory back into the root");
    assert_eq!(list_directory(&mut handler, fd), ["inside", "secret"]);
}

/// A directory descriptor fails to list its directory with `ENOENT` once the directory is removed,
/// as on Linux, instead of listing it as empty.
#[test]
fn test_readdir_fails_once_the_directory_is_removed() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("dir")).unwrap();
    let fd: i32 = open_file(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);
    assert!(list_directory(&mut handler, fd).is_empty());

    let response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_rmdir_request("dir")).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0, "rmdir");
    assert_eq!(readdir_status(&mut handler, fd), HOSTFS_ERR_NOT_FOUND);
}

#[test]
fn test_readdir_invalid_fd_reports_error() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request(999);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let entry: ReadDirEntry = ReadDirEntry::decode(&response);
    assert_eq!(entry.status, HOSTFS_ERR_IO);
    assert_eq!(entry.name_len, 0);
}

#[test]
fn test_readdir_reports_directory_flag_and_size() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("subdir")).unwrap();
    fs::write(tmp.path().join("data.bin"), b"hello world").unwrap();

    let fd: i32 = open_file(&mut handler, "/", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    // Collect every entry, recording the is_dir flag and size reported by hostfsd.
    // vfsd's getdents conversion (step_getdents) consumes only is_dir to set d_type;
    // size is exercised here to confirm hostfsd reports it correctly for files.
    let mut seen: Vec<(String, bool, u64)> = Vec::new();
    for offset in 0u32..10 {
        let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request_at(fd, offset);
        let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
        let entry: ReadDirEntry = ReadDirEntry::decode(&response);
        if entry.name_len == 0 {
            break;
        }
        let name: String = core::str::from_utf8(&entry.name[..entry.name_len as usize])
            .expect("valid utf8")
            .to_string();
        seen.push((name, entry.is_dir != 0, entry.size));
    }

    let subdir: &(String, bool, u64) = seen
        .iter()
        .find(|(n, _, _)| n == "subdir")
        .expect("subdir listed");
    assert!(subdir.1, "subdir should be flagged as a directory");

    let data: &(String, bool, u64) = seen
        .iter()
        .find(|(n, _, _)| n == "data.bin")
        .expect("data.bin listed");
    assert!(!data.1, "data.bin should not be flagged as a directory");
    assert_eq!(data.2, 11, "data.bin size should be reported");
}

#[test]
fn test_readdir_long_name_multipart_response() {
    let (mut handler, tmp) = setup();
    // A name longer than the inline `ReadDirEntry` capacity forces the multi-part
    // response path. Use a name that comfortably exceeds MAX_DIR_ENTRY_NAME_LEN.
    let long_name: String = "l".repeat(180) + ".txt";
    assert!(long_name.len() > MAX_DIR_ENTRY_NAME_LEN, "test name must exceed the inline cap");
    fs::write(tmp.path().join(&long_name), b"payload!!").unwrap();

    let fd: i32 = open_file(&mut handler, "/", O_RDONLY | O_DIRECTORY);
    assert!(fd > 0);

    let payload: [u8; Message::PAYLOAD_SIZE] = make_readdir_request_at(fd, 0);
    let first: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();

    // The entry must be returned as a `HostFsReadDirResponsePart` stream.
    let header_raw: u16 = u16::from_ne_bytes([first[0], first[1]]);
    assert_eq!(
        header_raw,
        SystemCallMessageKind::HostFsReadDirResponsePart as u16,
        "long-name readdir must use the multi-part response header"
    );

    let body: Vec<u8> = drain_multipart_response(
        &mut handler,
        first,
        SystemCallMessageKind::HostFsReadDirResponsePart,
    );
    let resp = hostfs_api::long_msg::deserialize_long_readdir_response(&body)
        .expect("readdir long response must deserialize");
    assert!(!resp.is_dir, "regular file should not be flagged as a directory");
    assert_eq!(resp.size, 9, "file size should be reported");
    assert_eq!(resp.name, long_name.as_bytes(), "full name must round-trip");
}

//==================================================================================================
// Tests: Sandbox Security
//==================================================================================================

#[test]
fn test_path_traversal_rejected() {
    let (mut handler, tmp) = setup();
    // Write a file outside the sandbox (in the parent of tmp).
    let outside_path: PathBuf = tmp.path().parent().unwrap().join("secret.txt");
    fs::write(&outside_path, b"secret").unwrap();

    // Try to open with path traversal.
    let fd: i32 = open_file(&mut handler, "../secret.txt", O_RDONLY);
    assert!(fd < 0, "path traversal should be rejected, got fd={fd}");

    // Clean up.
    let _ = fs::remove_file(&outside_path);
}

#[test]
fn test_absolute_path_normalized() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("abs.txt"), b"content").unwrap();

    // Leading slash should be stripped and resolved within sandbox.
    let fd: i32 = open_file(&mut handler, "/abs.txt", O_RDONLY);
    assert!(fd > 0, "absolute path should be resolved within sandbox");
}

#[test]
fn test_mkdir_path_traversal_rejected() {
    let (mut handler, _tmp) = setup();

    let payload: [u8; Message::PAYLOAD_SIZE] = make_mkdir_request("../../escape", 0o755);
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_PERMISSION, "mkdir with path traversal should fail");
}

//==================================================================================================
// Tests: Multiple Operations (workflow)
//==================================================================================================

#[test]
fn test_create_write_close_reopen_read() {
    let (mut handler, _tmp) = setup();

    // Create, write, close.
    let fd: i32 = open_file(&mut handler, "roundtrip.txt", O_WRONLY | O_CREAT | O_TRUNC);
    assert!(fd > 0);
    let resp: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_write_request(fd, b"round-trip-data", -1))
        .unwrap();
    let wr: WriteResponse = WriteResponse::decode(&resp);
    assert_eq!(wr.bytes_written, 15);
    handler.handle_request(&make_close_request(fd)).unwrap();

    // Reopen for reading.
    let fd2: i32 = open_file(&mut handler, "roundtrip.txt", O_RDONLY);
    assert!(fd2 > 0);

    // Read back.
    let resp: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_read_request(fd2, 42, -1))
        .unwrap();
    let rd: ReadResponse = ReadResponse::decode(&resp);
    assert_eq!(rd.bytes_read, 15);
    assert_eq!(&rd.data[..15], b"round-trip-data");
}

#[test]
fn test_nested_directory_workflow() {
    let (mut handler, tmp) = setup();

    // Create nested directories.
    handler
        .handle_request(&make_mkdir_request("a", 0o755))
        .unwrap();
    handler
        .handle_request(&make_mkdir_request("a/b", 0o755))
        .unwrap();
    assert!(tmp.path().join("a/b").is_dir());

    // Create a file inside nested dir.
    let fd: i32 = open_file(&mut handler, "a/b/deep.txt", O_WRONLY | O_CREAT | O_TRUNC);
    assert!(fd > 0);
    handler
        .handle_request(&make_write_request(fd, b"deep", -1))
        .unwrap();
    handler.handle_request(&make_close_request(fd)).unwrap();

    // Verify.
    assert_eq!(fs::read(tmp.path().join("a/b/deep.txt")).unwrap(), b"deep");

    // Clean up: unlink file, rmdir b, rmdir a.
    let resp: [u8; Message::PAYLOAD_SIZE] = handler
        .handle_request(&make_unlink_request("a/b/deep.txt"))
        .unwrap();
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(resp[ds..ds + 4].try_into().unwrap()), 0);
    let resp: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_rmdir_request("a/b")).unwrap();
    assert_eq!(i32::from_le_bytes(resp[ds..ds + 4].try_into().unwrap()), 0);
    let resp: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&make_rmdir_request("a")).unwrap();
    assert_eq!(i32::from_le_bytes(resp[ds..ds + 4].try_into().unwrap()), 0);
    assert!(!tmp.path().join("a").exists());
}

//==================================================================================================
// Tests: Operation ID echoing
//==================================================================================================

#[test]
fn test_op_id_echoed_in_response() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("opid.txt"), b"test").unwrap();

    // Build a request with a specific op_id.
    let mut payload: [u8; Message::PAYLOAD_SIZE] = make_open_request("opid.txt", O_RDONLY, 0);
    set_op_id(&mut payload, OperationId::from_raw(42));

    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    assert_eq!(
        get_op_id(&response),
        OperationId::from_raw(42),
        "op_id should be echoed in response"
    );

    let resp: OpenResponse = OpenResponse::decode(&response);
    assert!(resp.fd > 0, "open should succeed");

    // Close with a different op_id.
    let mut close_payload: [u8; Message::PAYLOAD_SIZE] = make_close_request(resp.fd);
    set_op_id(&mut close_payload, OperationId::from_raw(99));
    let close_response: [u8; Message::PAYLOAD_SIZE] =
        handler.handle_request(&close_payload).unwrap();
    assert_eq!(
        get_op_id(&close_response),
        OperationId::from_raw(99),
        "op_id should be echoed for close"
    );
}

#[test]
fn test_op_id_zero_is_valid() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("zero.txt"), b"z").unwrap();

    let mut payload: [u8; Message::PAYLOAD_SIZE] = make_open_request("zero.txt", O_RDONLY, 0);
    set_op_id(&mut payload, OperationId::from_raw(0));

    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&payload).unwrap();
    assert_eq!(get_op_id(&response), OperationId::from_raw(0), "op_id 0 should be echoed");
}

//==================================================================================================
// Multi-part Request Tests
//==================================================================================================

use syscall::message::SystemCallMessagePart;

/// Builds a raw IKC payload representing a `SystemCallMessagePart` with the given header.
fn make_part_payload(
    header: SystemCallMessageKind,
    total_parts: u16,
    part_number: u16,
    payload_size: u8,
    part_payload: &[u8],
) -> [u8; Message::PAYLOAD_SIZE] {
    let mut buf: [u8; Message::PAYLOAD_SIZE] = [0u8; Message::PAYLOAD_SIZE];
    // Bytes [0..2]: header.
    let h: u16 = header as u16;
    buf[0] = h as u8;
    buf[1] = (h >> 8) as u8;
    // Bytes [2..6]: request identifier (unused by these hostfs request fixtures).
    if part_number == 0 && part_payload.len() >= OperationId::SERIALIZED_SIZE {
        buf[2..6].copy_from_slice(&part_payload[..OperationId::SERIALIZED_SIZE]);
    }
    // Bytes [6..8]: total_parts.
    buf[6] = total_parts as u8;
    buf[7] = (total_parts >> 8) as u8;
    // Bytes [8..10]: part_number.
    buf[8] = part_number as u8;
    buf[9] = (part_number >> 8) as u8;
    // Byte [10]: payload_size.
    buf[10] = payload_size;
    // Bytes [11..]: payload.
    let copy_len: usize = part_payload.len().min(SystemCallMessagePart::PAYLOAD_SIZE);
    buf[11..11 + copy_len].copy_from_slice(&part_payload[..copy_len]);
    buf
}

/// Serializes a long mode/path request into multi-part IKC payloads.
#[cfg(unix)]
fn make_long_mode_path_parts(
    header: SystemCallMessageKind,
    path: &str,
    mode: i32,
    flags: i32,
    op_id: OperationId,
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let data: Vec<u8> =
        long_msg::serialize_long_mode_path_request(op_id, mode, flags, path.as_bytes())
            .expect("mode/path request should serialize");
    let chunk_size: usize = SystemCallMessagePart::PAYLOAD_SIZE;
    let num_parts: u16 = data.len().div_ceil(chunk_size) as u16;

    data.chunks(chunk_size)
        .enumerate()
        .map(|(index, chunk)| {
            let mut part: [u8; Message::PAYLOAD_SIZE] =
                make_part_payload(header, num_parts, index as u16, chunk.len() as u8, chunk);
            set_op_id(&mut part, op_id);
            part
        })
        .collect()
}

#[cfg(unix)]
fn run_long_request(
    handler: &mut HostFsHandler,
    parts: &[[u8; Message::PAYLOAD_SIZE]],
) -> [u8; Message::PAYLOAD_SIZE] {
    for part in &parts[..parts.len() - 1] {
        assert!(handler.handle_request(part).is_none());
    }
    handler
        .handle_request(parts.last().expect("request has at least one part"))
        .expect("final request part should return a response")
}

const OFFSET_OF_RESPONSE_STATUS: usize = HOSTFS_DATA_START;
const SIZE_OF_RESPONSE_STATUS: usize = ::core::mem::size_of::<i32>();

fn response_status(response: &[u8; Message::PAYLOAD_SIZE]) -> i32 {
    i32::from_le_bytes(
        response[OFFSET_OF_RESPONSE_STATUS..OFFSET_OF_RESPONSE_STATUS + SIZE_OF_RESPONSE_STATUS]
            .try_into()
            .expect("response contains status"),
    )
}

/// Serializes a long OPEN request into multi-part IKC payloads.
fn make_long_open_parts(
    path: &str,
    flags: i32,
    mode: u32,
    op_id: OperationId,
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let path_bytes: &[u8] = path.as_bytes();
    let path_len: u16 = path_bytes.len() as u16;

    // Serialize: [op_id:4][base:4][flags:4][mode:4][path_len:2][path:N]
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&flags.to_le_bytes());
    data.extend_from_slice(&mode.to_le_bytes());
    data.extend_from_slice(&path_len.to_le_bytes());
    data.extend_from_slice(path_bytes);

    let chunk_size: usize = SystemCallMessagePart::PAYLOAD_SIZE;
    let num_parts: u16 = data.len().div_ceil(chunk_size) as u16;
    let header: SystemCallMessageKind = SystemCallMessageKind::HostFsOpenRequestPart;

    let mut parts: Vec<[u8; Message::PAYLOAD_SIZE]> = Vec::new();
    for (i, chunk) in data.chunks(chunk_size).enumerate() {
        let mut part: [u8; Message::PAYLOAD_SIZE] =
            make_part_payload(header, num_parts, i as u16, chunk.len() as u8, chunk);
        set_op_id(&mut part, op_id);
        parts.push(part);
    }
    parts
}

#[cfg(unix)]
#[test]
fn test_chmod_and_fchmod() {
    use sysapi::fcntl::atflags::AT_SYMLINK_NOFOLLOW;

    let (mut handler, tmp) = setup();
    let path: PathBuf = tmp.path().join("mode.txt");
    fs::write(&path, b"data").unwrap();

    let chmod = make_long_mode_path_parts(
        SystemCallMessageKind::HostFsChmodRequestPart,
        "mode.txt",
        0o400,
        0,
        OperationId::from_raw(101),
    );
    assert_eq!(response_status(&run_long_request(&mut handler, &chmod)), 0);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o400);

    let fd: i32 = open_file(&mut handler, "mode.txt", O_RDONLY);
    let fchmod: [u8; Message::PAYLOAD_SIZE] = ChmodRequest::new(fd, 0o600)
        .serialize(SystemCallMessageKind::HostFsFchmodRequest as u16, OperationId::from_raw(104));
    let response = handler.handle_request(&fchmod).expect("fchmod response");
    assert_eq!(response_status(&response), 0);
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);

    let invalid_fchmod: [u8; Message::PAYLOAD_SIZE] = ChmodRequest::new(-1, 0o600)
        .serialize(SystemCallMessageKind::HostFsFchmodRequest as u16, OperationId::from_raw(105));
    let response = handler
        .handle_request(&invalid_fchmod)
        .expect("fchmod response");
    assert_eq!(response_status(&response), HOSTFS_ERR_BAD_FD);

    let hard_link: PathBuf = tmp.path().join("hard-link.txt");
    fs::hard_link(&path, &hard_link).unwrap();
    let hard_link_chmod = make_long_mode_path_parts(
        SystemCallMessageKind::HostFsChmodRequestPart,
        "hard-link.txt",
        0o640,
        AT_SYMLINK_NOFOLLOW,
        OperationId::from_raw(106),
    );
    assert_eq!(response_status(&run_long_request(&mut handler, &hard_link_chmod)), 0);

    let symlink: PathBuf = tmp.path().join("symlink.txt");
    std::os::unix::fs::symlink(&path, &symlink).unwrap();
    let symlink_chmod = make_long_mode_path_parts(
        SystemCallMessageKind::HostFsChmodRequestPart,
        "symlink.txt",
        0o777,
        AT_SYMLINK_NOFOLLOW,
        OperationId::from_raw(107),
    );
    assert_eq!(
        response_status(&run_long_request(&mut handler, &symlink_chmod)),
        HOSTFS_ERR_NOT_SUPPORTED
    );
    assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o640);
}

#[cfg(unix)]
#[test]
fn test_access_uses_owner_permission_bits() {
    use sysapi::unistd::access_mode::{
        R_OK,
        W_OK,
    };

    let (mut handler, tmp) = setup();
    let path: PathBuf = tmp.path().join("mode.txt");
    fs::write(&path, b"data").expect("test file creation should succeed");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400))
        .expect("setting test permissions should succeed");

    let read_access = make_long_mode_path_parts(
        SystemCallMessageKind::HostFsAccessRequestPart,
        "mode.txt",
        R_OK,
        0,
        OperationId::from_raw(102),
    );
    assert_eq!(response_status(&run_long_request(&mut handler, &read_access)), 0);
    let write_access = make_long_mode_path_parts(
        SystemCallMessageKind::HostFsAccessRequestPart,
        "mode.txt",
        W_OK,
        0,
        OperationId::from_raw(103),
    );
    assert_eq!(
        response_status(&run_long_request(&mut handler, &write_access)),
        HOSTFS_ERR_PERMISSION
    );
}

#[cfg(unix)]
#[test]
fn test_access_rejects_unknown_mode_and_flags() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("access.txt"), b"data").unwrap();

    for (op_id, mode, flags) in [(107, 8, 0), (108, 0, 4)] {
        let request = make_long_mode_path_parts(
            SystemCallMessageKind::HostFsAccessRequestPart,
            "access.txt",
            mode,
            flags,
            OperationId::from_raw(op_id),
        );
        assert_eq!(response_status(&run_long_request(&mut handler, &request)), HOSTFS_ERR_INVALID);
    }
}

#[test]
fn test_long_open_single_part() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("short.txt"), b"data").unwrap();

    let parts = make_long_open_parts("short.txt", O_RDONLY, 0, OperationId::from_raw(7));
    assert_eq!(parts.len(), 1, "short path should fit in one part");

    let response = handler.handle_request(&parts[0]);
    assert!(response.is_some(), "single-part request should produce a response");
    let response = response.unwrap();
    assert_eq!(get_op_id(&response), OperationId::from_raw(7));
    let resp: OpenResponse = OpenResponse::decode(&response);
    assert!(resp.fd > 0, "open should succeed");
}

#[cfg(unix)]
#[test]
fn test_long_open_create_preserves_existing_mode() {
    let (mut handler, tmp) = setup();
    let host_path: PathBuf = tmp.path().join("existing.txt");
    fs::write(&host_path, b"data").unwrap();
    fs::set_permissions(&host_path, fs::Permissions::from_mode(0o640)).unwrap();

    let parts: Vec<[u8; Message::PAYLOAD_SIZE]> =
        make_long_open_parts("existing.txt", O_WRONLY | O_CREAT, 0o600, OperationId::from_raw(8));
    let response: [u8; Message::PAYLOAD_SIZE] = handler.handle_request(&parts[0]).unwrap();
    let resp: OpenResponse = OpenResponse::decode(&response);
    assert!(resp.fd > 0, "opening an existing file with O_CREAT should succeed");
    assert_eq!(
        fs::metadata(&host_path).unwrap().permissions().mode() & 0o777,
        0o640,
        "long open should preserve the mode of an existing file"
    );
}

#[test]
fn test_long_open_multi_part() {
    let (mut handler, tmp) = setup();
    // Create a deeply nested path that requires multiple parts.
    let long_name: String = "a".repeat(50);
    fs::create_dir(tmp.path().join(&long_name)).unwrap();
    let file_name: String = format!("{}/file.txt", long_name);
    fs::write(tmp.path().join(&file_name), b"hello").unwrap();

    let parts = make_long_open_parts(&file_name, O_RDONLY, 0, OperationId::from_raw(42));
    assert!(parts.len() >= 2, "long path should require multiple parts, got {}", parts.len());

    // Feed intermediate parts — should return None.
    for part in &parts[..parts.len() - 1] {
        let result = handler.handle_request(part);
        assert!(result.is_none(), "intermediate part should return None");
    }

    // Feed final part — should return the response.
    let response = handler.handle_request(parts.last().unwrap());
    assert!(response.is_some(), "final part should produce a response");
    let response = response.unwrap();
    assert_eq!(get_op_id(&response), OperationId::from_raw(42));
    let resp: OpenResponse = OpenResponse::decode(&response);
    assert!(resp.fd > 0, "open should succeed for long path");
}

#[test]
fn test_long_open_nonexistent_file() {
    let (mut handler, _tmp) = setup();

    let parts = make_long_open_parts("does-not-exist.txt", O_RDONLY, 0, OperationId::from_raw(10));
    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(10));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert!(status < 0, "open of nonexistent file should fail");
}

#[test]
fn test_assembler_rejects_zero_total_parts() {
    let (mut handler, _tmp) = setup();

    let payload = make_part_payload(
        SystemCallMessageKind::HostFsOpenRequestPart,
        0, // total_parts = 0
        0,
        10,
        &[0u8; 10],
    );
    let response = handler.handle_request(&payload);
    // Should return an error response (not None).
    assert!(response.is_some(), "zero total_parts should produce error response");
    let response = response.unwrap();
    assert_eq!(get_op_id(&response), OperationId::from_raw(0));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_INVALID);
}

#[test]
fn test_assembler_rejects_out_of_order_parts() {
    let (mut handler, _tmp) = setup();

    // Send a valid part 0 of a 3-part request. The first 4 bytes of the
    // assembled wire format are the op_id; embed a non-zero value so we can
    // verify it is echoed back in the assembler error response.
    let op_id_bytes: [u8; 4] = OperationId::from_raw(77).to_le_bytes();
    let mut part0_payload: [u8; 10] = [0u8; 10];
    part0_payload[..4].copy_from_slice(&op_id_bytes);
    let payload0 =
        make_part_payload(SystemCallMessageKind::HostFsOpenRequestPart, 3, 0, 10, &part0_payload);
    let result = handler.handle_request(&payload0);
    assert!(result.is_none(), "first part should return None");

    // Send part 2 (skipping part 1) — out-of-order should produce error.
    let payload2 =
        make_part_payload(SystemCallMessageKind::HostFsOpenRequestPart, 3, 2, 10, &[0u8; 10]);
    let response = handler.handle_request(&payload2);
    assert!(response.is_some(), "out-of-order part should produce error response");
    let response = response.unwrap();
    // The error response must echo the in-flight op_id recovered from part 0,
    // so vfsd can match it against its pending-op table and unblock the caller.
    assert_eq!(get_op_id(&response), OperationId::from_raw(77));
}

#[test]
fn test_assembler_rejects_header_mismatch() {
    let (mut handler, _tmp) = setup();

    // Send part 0 with OpenRequestPart header, embedding a non-zero op_id in
    // the first 4 bytes so we can verify it is echoed back on the error path.
    let op_id_bytes: [u8; 4] = OperationId::from_raw(123).to_le_bytes();
    let mut part0_payload: [u8; 10] = [0u8; 10];
    part0_payload[..4].copy_from_slice(&op_id_bytes);
    let payload0 =
        make_part_payload(SystemCallMessageKind::HostFsOpenRequestPart, 2, 0, 10, &part0_payload);
    let result = handler.handle_request(&payload0);
    assert!(result.is_none(), "first part should return None");

    // Send part 1 with a DIFFERENT header (MkdirRequestPart) — should produce error.
    let payload1 =
        make_part_payload(SystemCallMessageKind::HostFsMkdirRequestPart, 2, 1, 10, &[0u8; 10]);
    let response = handler.handle_request(&payload1);
    assert!(response.is_some(), "header mismatch should produce error response");
    let response = response.unwrap();
    // The error response must echo the in-flight op_id recovered from part 0
    // (recorded under the original header), not the mismatching part's header.
    assert_eq!(get_op_id(&response), OperationId::from_raw(123));
}

#[test]
fn test_assembler_rejects_stray_part_zero_mid_stream() {
    // A new part_number == 0 arriving while a multi-part stream is still in flight
    // must surface an error so the in-flight op_id can be reported back to vfsd,
    // then be retained as the start of the replacement request.
    let (mut handler, _tmp) = setup();

    // Begin a 3-part stream with a recoverable op_id in part 0.
    let op_id_bytes: [u8; 4] = OperationId::from_raw(99).to_le_bytes();
    let mut part0_payload: [u8; 10] = [0u8; 10];
    part0_payload[..4].copy_from_slice(&op_id_bytes);
    let payload0 =
        make_part_payload(SystemCallMessageKind::HostFsOpenRequestPart, 3, 0, 10, &part0_payload);
    let result = handler.handle_request(&payload0);
    assert!(result.is_none(), "first part should return None");

    // Send a complete replacement request. The old stream should fail first, and the
    // replacement response should be queued rather than dropped.
    let replacement_op_id: OperationId = OperationId::from_raw(100);
    let replacement_parts: Vec<[u8; Message::PAYLOAD_SIZE]> =
        make_long_open_parts("new.txt", O_RDONLY, 0, replacement_op_id);
    assert_eq!(replacement_parts.len(), 1, "replacement request should fit in one part");
    let response = handler.handle_request(&replacement_parts[0]);
    assert!(response.is_some(), "stray part 0 should produce error response");
    let response = response.unwrap();
    // The error response must echo the original in-flight op_id, not the
    // stray new stream's bytes.
    assert_eq!(get_op_id(&response), OperationId::from_raw(99));

    let replacement_response: [u8; Message::PAYLOAD_SIZE] = handler
        .take_next_response_part()
        .expect("replacement request should produce a queued response");
    assert_eq!(get_op_id(&replacement_response), replacement_op_id);
    assert!(handler.take_next_response_part().is_none());
}

//==================================================================================================
// Multi-part Request Tests: Unlink / Rmdir / Mkdir / Rename
//==================================================================================================

/// Splits a serialized long-message wire-format buffer into IKC parts using the given header.
fn split_into_parts(
    header: SystemCallMessageKind,
    data: &[u8],
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let chunk_size: usize = SystemCallMessagePart::PAYLOAD_SIZE;
    let num_parts: u16 = data.len().div_ceil(chunk_size).max(1) as u16;
    let op_id: OperationId = OperationId::from_le_bytes(
        data[..OperationId::SERIALIZED_SIZE]
            .try_into()
            .expect("long request should begin with an op_id"),
    );
    let mut parts: Vec<[u8; Message::PAYLOAD_SIZE]> = Vec::new();
    for (i, chunk) in data.chunks(chunk_size).enumerate() {
        let mut part: [u8; Message::PAYLOAD_SIZE] =
            make_part_payload(header, num_parts, i as u16, chunk.len() as u8, chunk);
        set_op_id(&mut part, op_id);
        parts.push(part);
    }
    parts
}

/// Serializes a long UNLINK request: `[op_id:4][base:4][path_len:2][path:N]`.
fn make_long_unlink_parts(path: &str, op_id: OperationId) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let path_bytes: &[u8] = path.as_bytes();
    let path_len: u16 = path_bytes.len() as u16;
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&path_len.to_le_bytes());
    data.extend_from_slice(path_bytes);
    split_into_parts(SystemCallMessageKind::HostFsUnlinkRequestPart, &data)
}

/// Serializes a long RMDIR request: `[op_id:4][base:4][path_len:2][path:N]`.
fn make_long_rmdir_parts(path: &str, op_id: OperationId) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let path_bytes: &[u8] = path.as_bytes();
    let path_len: u16 = path_bytes.len() as u16;
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&path_len.to_le_bytes());
    data.extend_from_slice(path_bytes);
    split_into_parts(SystemCallMessageKind::HostFsRmdirRequestPart, &data)
}

/// Serializes a long MKDIR request: `[op_id:4][base:4][mode:4][path_len:2][path:N]`.
fn make_long_mkdir_parts(
    path: &str,
    mode: u32,
    op_id: OperationId,
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let path_bytes: &[u8] = path.as_bytes();
    let path_len: u16 = path_bytes.len() as u16;
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&mode.to_le_bytes());
    data.extend_from_slice(&path_len.to_le_bytes());
    data.extend_from_slice(path_bytes);
    split_into_parts(SystemCallMessageKind::HostFsMkdirRequestPart, &data)
}

fn make_long_update_times_parts(
    path: &str,
    flags: i32,
    times: &[timespec; 2],
    op_id: OperationId,
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let data = hostfs_api::long_msg::serialize_long_update_times_request(
        op_id,
        flags,
        times,
        path.as_bytes(),
    )
    .unwrap();
    split_into_parts(SystemCallMessageKind::HostFsUpdateTimesAtRequestPart, &data)
}

/// Serializes a long RENAME request:
/// `[op_id:4][old_base:4][new_base:4][old_path_len:2][new_path_len:2][old_path][new_path]`.
fn make_long_rename_parts(
    old_path: &str,
    new_path: &str,
    op_id: OperationId,
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let old_bytes: &[u8] = old_path.as_bytes();
    let new_bytes: &[u8] = new_path.as_bytes();
    let old_len: u16 = old_bytes.len() as u16;
    let new_len: u16 = new_bytes.len() as u16;
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&old_len.to_le_bytes());
    data.extend_from_slice(&new_len.to_le_bytes());
    data.extend_from_slice(old_bytes);
    data.extend_from_slice(new_bytes);
    split_into_parts(SystemCallMessageKind::HostFsRenameRequestPart, &data)
}

/// Serializes a long LINK request.
fn make_long_link_parts(
    old_path: &str,
    new_path: &str,
    flags: i32,
    op_id: OperationId,
) -> Result<Vec<[u8; Message::PAYLOAD_SIZE]>, &'static str> {
    let data: Vec<u8> = long_msg::serialize_long_link_request(
        op_id,
        flags,
        old_path.as_bytes(),
        new_path.as_bytes(),
    )
    .ok_or("link request is too long")?;
    Ok(split_into_parts(SystemCallMessageKind::HostFsLinkRequestPart, &data))
}

/// Feeds all parts of a multi-part request through the handler and returns the final response.
fn feed_parts(
    handler: &mut HostFsHandler,
    parts: &[[u8; Message::PAYLOAD_SIZE]],
) -> [u8; Message::PAYLOAD_SIZE] {
    assert!(!parts.is_empty(), "must have at least one part");
    for part in &parts[..parts.len() - 1] {
        let result = handler.handle_request(part);
        assert!(result.is_none(), "intermediate part should return None");
    }
    handler
        .handle_request(parts.last().unwrap())
        .expect("final part should produce a response")
}

#[test]
fn test_long_update_times_path() {
    let (mut handler, tmp) = setup();
    let path: String = format!("{}/file.txt", "t".repeat(60));
    fs::create_dir(tmp.path().join("t".repeat(60))).unwrap();
    fs::write(tmp.path().join(&path), b"data").unwrap();
    let times: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        timespec {
            tv_sec: 1_700_000_020,
            tv_nsec: 345_678_900,
        },
    ];
    let parts = make_long_update_times_parts(&path, 0, &times, OperationId::from_raw(10));
    let response = feed_parts(&mut handler, &parts);
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0);
    let modified = fs::metadata(tmp.path().join(path))
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    assert_eq!(modified.as_secs(), times[1].tv_sec as u64);
    assert_eq!(modified.subsec_nanos(), times[1].tv_nsec as u32);
}

#[test]
fn test_long_update_times_nofollow_updates_symlink() {
    let (mut handler, tmp) = setup();
    let target: PathBuf = tmp.path().join("target.txt");
    let link: PathBuf = tmp.path().join("link.txt");
    fs::write(&target, b"data").unwrap();
    if let Err(error) = host_symlink(std::path::Path::new("target.txt"), &link) {
        if is_privilege_error(&error) {
            println!("skipping: host cannot create symlinks ({error})");
            return;
        }
        panic!("host_symlink failed: {error}");
    }

    let target_times: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        timespec {
            tv_sec: 1_700_000_030,
            tv_nsec: 0,
        },
    ];
    let response = feed_parts(
        &mut handler,
        &make_long_update_times_parts("target.txt", 0, &target_times, OperationId::from_raw(14)),
    );
    let ds: usize = HOSTFS_DATA_START;
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0);

    let link_times: [timespec; 2] = [
        timespec {
            tv_sec: 0,
            tv_nsec: UTIME_OMIT,
        },
        timespec {
            tv_sec: 1_700_000_040,
            tv_nsec: 0,
        },
    ];
    let response = feed_parts(
        &mut handler,
        &make_long_update_times_parts(
            "link.txt",
            AT_SYMLINK_NOFOLLOW,
            &link_times,
            OperationId::from_raw(15),
        ),
    );
    assert_eq!(i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap()), 0);

    let target_modified = fs::metadata(target)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let link_modified = fs::symlink_metadata(link)
        .unwrap()
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    assert_eq!(target_modified.as_secs(), target_times[1].tv_sec as u64);
    assert_eq!(link_modified.as_secs(), link_times[1].tv_sec as u64);
}

#[test]
fn test_long_unlink_multi_part() {
    let (mut handler, tmp) = setup();
    // Use a path long enough to require multiple parts.
    let long_dir: String = "u".repeat(60);
    fs::create_dir(tmp.path().join(&long_dir)).unwrap();
    let path: String = format!("{}/victim.txt", long_dir);
    fs::write(tmp.path().join(&path), b"x").unwrap();

    let parts = make_long_unlink_parts(&path, OperationId::from_raw(11));
    assert!(parts.len() >= 2, "long unlink should require multiple parts, got {}", parts.len());

    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(11));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "long unlink should succeed");
    assert!(!tmp.path().join(&path).exists());
}

/// Ensures that unlinking a symbolic link via the multi-part long-request path
/// removes the link itself and leaves the target intact. Exercises the long-unlink
/// decoding code path, which is distinct from the inline one covered by
/// `test_unlink_removes_symlink_not_target`.
#[test]
fn test_long_unlink_symlink_removes_link_not_target() {
    let (mut handler, tmp) = setup();
    // Use a long parent dir so the encoded path exceeds the inline limit and the
    // request must be split across multiple parts.
    let long_dir: String = "u".repeat(60);
    fs::create_dir(tmp.path().join(&long_dir)).unwrap();
    let target_rel: String = format!("{}/target.txt", long_dir);
    let link_rel: String = format!("{}/link", long_dir);
    fs::write(tmp.path().join(&target_rel), b"keep me").unwrap();
    // Use a relative target so the link is portable within the sandbox.
    if let Err(e) = host_symlink(std::path::Path::new("target.txt"), &tmp.path().join(&link_rel)) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }

    let parts = make_long_unlink_parts(&link_rel, OperationId::from_raw(13));
    assert!(parts.len() >= 2, "long unlink should require multiple parts, got {}", parts.len());

    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(13));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "long unlink of symlink should succeed");
    assert!(tmp.path().join(&link_rel).symlink_metadata().is_err(), "symlink should be removed");
    assert!(tmp.path().join(&target_rel).exists(), "symlink target must not be removed");
}

#[test]
fn test_long_rmdir_multi_part() {
    let (mut handler, tmp) = setup();
    let long_parent: String = "r".repeat(60);
    let inner: String = format!("{}/inner", long_parent);
    fs::create_dir(tmp.path().join(&long_parent)).unwrap();
    fs::create_dir(tmp.path().join(&inner)).unwrap();

    let parts = make_long_rmdir_parts(&inner, OperationId::from_raw(12));
    assert!(parts.len() >= 2, "long rmdir should require multiple parts, got {}", parts.len());

    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(12));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "long rmdir should succeed");
    assert!(!tmp.path().join(&inner).exists());
}

#[test]
fn test_long_mkdir_multi_part() {
    let (mut handler, tmp) = setup();
    let long_parent: String = "m".repeat(60);
    fs::create_dir(tmp.path().join(&long_parent)).unwrap();
    let new_dir: String = format!("{}/child", long_parent);

    let parts = make_long_mkdir_parts(&new_dir, 0o755, OperationId::from_raw(13));
    assert!(parts.len() >= 2, "long mkdir should require multiple parts, got {}", parts.len());

    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(13));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "long mkdir should succeed");
    assert!(tmp.path().join(&new_dir).is_dir());
}

/// A long mkdir sets the requested mode exactly, through the new directory, without the umask.
#[cfg(unix)]
#[test]
fn test_long_mkdir_sets_the_exact_mode() {
    let (mut handler, tmp) = setup();
    let path: String = format!("{}/child", "m".repeat(60));
    fs::create_dir(tmp.path().join("m".repeat(60))).unwrap();
    // The usual umask (022) would clear the group and other write bits.
    let response =
        feed_parts(&mut handler, &make_long_mkdir_parts(&path, 0o767, OperationId::from_raw(14)));
    assert_eq!(response_status(&response), 0);
    let mode: u32 = fs::metadata(tmp.path().join(&path))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o767);
}

#[test]
fn test_long_rename_multi_part() {
    let (mut handler, tmp) = setup();
    // Use two long paths so the wire format spans multiple parts.
    let long_dir: String = "n".repeat(50);
    fs::create_dir(tmp.path().join(&long_dir)).unwrap();
    let old_path: String = format!("{}/before.txt", long_dir);
    let new_path: String = format!("{}/after.txt", long_dir);
    fs::write(tmp.path().join(&old_path), b"payload").unwrap();

    let parts = make_long_rename_parts(&old_path, &new_path, OperationId::from_raw(14));
    assert!(parts.len() >= 2, "long rename should require multiple parts, got {}", parts.len());

    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(14));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "long rename should succeed");
    assert!(!tmp.path().join(&old_path).exists());
    assert_eq!(fs::read(tmp.path().join(&new_path)).unwrap(), b"payload");
}

#[test]
fn test_long_link_missing_parent() -> Result<(), &'static str> {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("old.txt"), b"payload").unwrap();

    let parts: Vec<[u8; Message::PAYLOAD_SIZE]> =
        make_long_link_parts("old.txt", "missing/new.txt", 0, OperationId::from_raw(16))?;
    let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &parts);
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_NOT_FOUND);
    Ok(())
}

#[test]
fn test_long_link() -> Result<(), &'static str> {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("old.txt"), b"payload").unwrap();

    let parts: Vec<[u8; Message::PAYLOAD_SIZE]> =
        make_long_link_parts("old.txt", "new.txt", 0, OperationId::from_raw(15))?;
    let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(15));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "long link should succeed");
    assert_eq!(fs::read(tmp.path().join("new.txt")).unwrap(), b"payload");
    Ok(())
}

//==================================================================================================
// Symlink Tests (lstat / readlink / symlink)
//==================================================================================================

/// Builds an inline Lstat request payload.
fn make_lstat_request(path: &str) -> [u8; Message::PAYLOAD_SIZE] {
    let req: LstatRequest =
        LstatRequest::from_path(path.as_bytes()).expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsLstatRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Builds an inline path-based following-stat request payload.
fn make_pathstat_request(path: &str) -> [u8; Message::PAYLOAD_SIZE] {
    let req: LstatRequest =
        LstatRequest::from_path(path.as_bytes()).expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsPathStatRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Serializes a long PATHSTAT (following stat) request: `[op_id:4][base:4][path_len:2][path:N]`.
///
/// Reuses the lstat wire body but tags the parts with the PathStat part header so the
/// handler dispatches to `handle_long_pathstat` (the multi-part following-stat path).
fn make_long_pathstat_parts(path: &str, op_id: OperationId) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let path_bytes: &[u8] = path.as_bytes();
    let path_len: u16 = path_bytes.len() as u16;
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&path_len.to_le_bytes());
    data.extend_from_slice(path_bytes);
    split_into_parts(SystemCallMessageKind::HostFsPathStatRequestPart, &data)
}

/// Builds an inline Readlink request payload.
fn make_readlink_request(path: &str) -> [u8; Message::PAYLOAD_SIZE] {
    let req: ReadlinkRequest =
        ReadlinkRequest::from_path(path.as_bytes()).expect("test path fits in MAX_INLINE_PATH_LEN");
    req.serialize(
        SystemCallMessageKind::HostFsReadlinkRequest as u16,
        OperationId::from_le_bytes([0; 4]),
    )
}

/// Serializes a long Symlink request:
/// `[op_id:4][base:4][target_len:2][linkpath_len:2][target:N][linkpath:M]`.
fn make_long_symlink_parts(
    target: &str,
    linkpath: &str,
    op_id: OperationId,
) -> Vec<[u8; Message::PAYLOAD_SIZE]> {
    let t: &[u8] = target.as_bytes();
    let l: &[u8] = linkpath.as_bytes();
    let mut data: Vec<u8> = Vec::new();
    data.extend_from_slice(&op_id.to_le_bytes());
    data.extend_from_slice(&HOSTFS_NO_BASE.to_le_bytes());
    data.extend_from_slice(&(t.len() as u16).to_le_bytes());
    data.extend_from_slice(&(l.len() as u16).to_le_bytes());
    data.extend_from_slice(t);
    data.extend_from_slice(l);
    split_into_parts(SystemCallMessageKind::HostFsSymlinkRequestPart, &data)
}

/// Creates a symbolic link on the host. Returns `Ok(())` on success or an error.
///
/// On Windows this requires Developer Mode (or admin); if not enabled, returns
/// `Err(_)` with `ErrorKind::PermissionDenied`. Tests that depend on host symlink
/// creation should skip gracefully in that case.
fn host_symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        // Use symlink_file by default; tests that need dir links create them explicitly.
        std::os::windows::fs::symlink_file(target, link)
    }
}

/// Creates a symbolic link to a directory on the host.
///
/// On Windows, directory symlinks are a distinct object type from file symlinks
/// (`symlink_dir` vs `symlink_file`); using the file variant for a directory target
/// produces a link the OS will not traverse. On Unix there is a single `symlink(2)`.
fn host_symlink_dir(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link)
    }
}

/// Creates a link to a directory on the host, which is a junction on Windows: it needs no
/// privilege, and the host follows it like a symbolic link.
fn host_dir_link(target: &std::path::Path, link: &std::path::Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).expect("create directory link");
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .expect("run mklink");
        assert!(output.status.success(), "mklink /J: {}", String::from_utf8_lossy(&output.stderr));
    }
}

/// Returns true if the OS refused to create the symlink due to insufficient privileges.
/// On Windows non-Developer-Mode setups, symlink creation fails with
/// `ERROR_PRIVILEGE_NOT_HELD` (1314); tests should skip in that case. On Unix, host
/// `symlink(2)` does not require special privileges, so this always returns `false`.
fn is_privilege_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        // ERROR_PRIVILEGE_NOT_HELD = 1314
        err.raw_os_error() == Some(1314)
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
    }
}

#[test]
fn test_lstat_regular_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file.txt"), b"hello").unwrap();
    let req = make_lstat_request("file.txt");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "lstat should succeed");
    assert_eq!(r.kind, file_kind::REGULAR);
    assert_eq!(r.size, 5);
    let times = handler
        .take_next_response_part()
        .expect("missing lstat timestamps");
    assert_eq!(
        u16::from_ne_bytes([times[0], times[1]]),
        SystemCallMessageKind::HostFsStatTimesResponse as u16
    );
}

#[test]
fn test_lstat_directory() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("dir")).unwrap();
    let req = make_lstat_request("dir");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "lstat should succeed");
    assert_eq!(r.kind, file_kind::DIRECTORY);
}

#[test]
fn test_lstat_nonexistent_fails() {
    let (mut handler, _tmp) = setup();
    let req = make_lstat_request("missing");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, HOSTFS_ERR_NOT_FOUND);
}

#[test]
fn test_lstat_symlink_does_not_follow() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("target.txt"), b"contents").unwrap();
    if let Err(e) = host_symlink(std::path::Path::new("target.txt"), &tmp.path().join("link")) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let req = make_lstat_request("link");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "lstat should succeed");
    assert_eq!(r.kind, file_kind::SYMLINK, "lstat must NOT follow the symlink");
}

#[test]
fn test_pathstat_regular_file() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file.txt"), b"hello").unwrap();
    let req = make_pathstat_request("file.txt");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "pathstat should succeed");
    assert_eq!(r.kind, file_kind::REGULAR);
    assert_eq!(r.size, 5);
    let times = handler
        .take_next_response_part()
        .expect("missing pathstat timestamps");
    assert_eq!(
        u16::from_ne_bytes([times[0], times[1]]),
        SystemCallMessageKind::HostFsStatTimesResponse as u16
    );
}

#[test]
fn test_pathstat_directory() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("dir")).unwrap();
    let req = make_pathstat_request("dir");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "pathstat should succeed");
    assert_eq!(r.kind, file_kind::DIRECTORY);
}

/// Checks both stat wire forms, including the successful metadata/timestamp continuation.
fn stat_path_response(
    handler: &mut HostFsHandler,
    path: &str,
    follow: bool,
    multipart: bool,
) -> LstatResponse {
    let op_id = OperationId::from_raw(161);
    let response = if multipart {
        let kind = if follow {
            SystemCallMessageKind::HostFsPathStatRequestPart
        } else {
            SystemCallMessageKind::HostFsLstatRequestPart
        };
        let data = long_msg::serialize_long_lstat_request(op_id, path.as_bytes())
            .expect("serialize stat path");
        feed_parts(handler, &split_into_parts(kind, &data))
    } else {
        let kind = if follow {
            SystemCallMessageKind::HostFsPathStatRequest
        } else {
            SystemCallMessageKind::HostFsLstatRequest
        };
        let payload = LstatRequest::from_path(path.as_bytes())
            .expect("inline path")
            .serialize(kind as u16, op_id);
        handler.handle_request(&payload).expect("stat response")
    };
    let expected_kind = if follow {
        SystemCallMessageKind::HostFsPathStatResponse
    } else {
        SystemCallMessageKind::HostFsLstatResponse
    };
    assert_eq!(u16::from_ne_bytes([response[0], response[1]]), expected_kind as u16);
    assert_eq!(get_op_id(&response), op_id);
    let metadata = LstatResponse::decode(&response).expect("stat metadata");
    if metadata.status == 0 {
        let continuation = handler
            .take_next_response_part()
            .expect("timestamp continuation");
        assert_eq!(get_op_id(&continuation), op_id);
        assert!(StatTimesResponse::decode(&continuation).is_some());
    }
    assert!(handler.take_next_response_part().is_none());
    metadata
}

#[test]
fn test_symlink_traversal_errors_keep_errno() {
    use std::path::PathBuf;

    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file"), b"not a directory").expect("create ordinary file");
    for directory_link in [false, true] {
        for (label, target, expected) in [
            ("cycle", None, HOSTFS_ERR_LOOP),
            ("leaf", Some(PathBuf::from("missing")), HOSTFS_ERR_NOT_FOUND),
            ("parent", Some(PathBuf::from("missing").join("leaf")), HOSTFS_ERR_NOT_FOUND),
            ("notdir", Some(PathBuf::from("file").join("child")), HOSTFS_ERR_NOT_DIR),
        ] {
            let name = format!("{label}-{}", u8::from(directory_link));
            let target = target.unwrap_or_else(|| PathBuf::from(&name));
            let link = tmp.path().join(&name);
            let create = if directory_link {
                host_symlink_dir
            } else {
                host_symlink
            };
            if let Err(error) = create(&target, &link) {
                if is_privilege_error(&error) {
                    println!("skipping: host cannot create symlinks ({error})");
                    return;
                }
                panic!("create {name}: {error}");
            }
            for multipart in [false, true] {
                let following = stat_path_response(&mut handler, &name, true, multipart);
                assert_eq!(following.status, expected, "{name}, multipart={multipart}");
                let nofollow = stat_path_response(&mut handler, &name, false, multipart);
                assert_eq!(nofollow.status, 0, "lstat {name}, multipart={multipart}");
                assert_eq!(nofollow.kind, file_kind::SYMLINK);
                // No-follow affects only the final component, not a symlink ancestor.
                let child = format!("{name}/child");
                for follow in [false, true] {
                    assert_eq!(
                        stat_path_response(&mut handler, &child, follow, multipart).status,
                        expected,
                        "{child}, follow={follow}, multipart={multipart}"
                    );
                }
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn test_windows_symlink_target_matrix() {
    use std::path::{
        Path,
        PathBuf,
    };

    // Forms: native/POSIX relative, native/POSIX root-relative, DOS absolute, verbatim absolute.
    // Cross each with both Windows link kinds, both object kinds, both stat modes and wire forms.
    for form in 0..6 {
        for target_is_directory in [false, true] {
            for directory_link in [false, true] {
                let (mut handler, tmp) = setup();
                let root = tmp.path().canonicalize().expect("canonical root");
                fs::create_dir_all(root.join("assets/sub")).expect("create directories");
                let target = root.join("assets/item");
                if target_is_directory {
                    fs::create_dir(&target).expect("create target directory");
                    fs::write(target.join("child"), b"child").expect("create child");
                } else {
                    fs::write(&target, b"target").expect("create target file");
                }
                let rooted = target.components().skip(1).collect::<PathBuf>();
                let spelling = match form {
                    0 => PathBuf::from(r"assets\item"),
                    1 => PathBuf::from("./assets//sub/../item"),
                    2 => rooted.clone(),
                    3 => PathBuf::from(rooted.to_string_lossy().replace('\\', "/")),
                    4 => PathBuf::from(
                        target
                            .to_string_lossy()
                            .strip_prefix(r"\\?\")
                            .expect("verbatim disk root"),
                    ),
                    _ => target.clone(),
                };
                let link = root.join("link");
                let create = if directory_link {
                    host_symlink_dir
                } else {
                    host_symlink
                };
                if let Err(error) = create(&spelling, &link) {
                    if is_privilege_error(&error) {
                        println!("skipping: host cannot create symlinks ({error})");
                        return;
                    }
                    panic!("create link to {spelling:?}: {error}");
                }
                let stored = fs::read_link(&link).expect("stored target");
                for follow in [false, true] {
                    for multipart in [false, true] {
                        let context = format!(
                            "target={spelling:?}, dir_target={target_is_directory}, \
                             dir_link={directory_link}, follow={follow}, multipart={multipart}"
                        );
                        let result = stat_path_response(&mut handler, "link", follow, multipart);
                        assert_eq!(result.status, 0, "{context}");
                        let expected_kind = if !follow {
                            file_kind::SYMLINK
                        } else if target_is_directory {
                            file_kind::DIRECTORY
                        } else {
                            file_kind::REGULAR
                        };
                        assert_eq!(result.kind, expected_kind, "{context}");
                        if follow && !target_is_directory {
                            assert_eq!(result.size, 6, "{context}");
                        }
                        let child =
                            stat_path_response(&mut handler, "link/child", follow, multipart);
                        if target_is_directory {
                            assert_eq!(child.status, 0, "child: {context}");
                            assert_eq!(child.size, 5, "child: {context}");
                        } else {
                            assert_eq!(child.status, HOSTFS_ERR_NOT_DIR, "child: {context}");
                        }
                    }
                }
                if target_is_directory {
                    fs::remove_dir_all(&target).expect("remove target directory");
                } else {
                    fs::remove_file(&target).expect("remove target file");
                }
                for missing_parent in [false, true] {
                    if missing_parent {
                        fs::remove_dir_all(root.join("assets")).expect("remove target parent");
                    }
                    for follow in [false, true] {
                        for multipart in [false, true] {
                            let result =
                                stat_path_response(&mut handler, "link", follow, multipart);
                            assert_eq!(
                                result.status,
                                if follow { HOSTFS_ERR_NOT_FOUND } else { 0 },
                                "dangling {spelling:?}, parent_missing={missing_parent}, \
                                 follow={follow}, multipart={multipart}"
                            );
                            if !follow {
                                assert_eq!(result.kind, file_kind::SYMLINK);
                            }
                            assert_eq!(
                                stat_path_response(&mut handler, "link/child", follow, multipart)
                                    .status,
                                HOSTFS_ERR_NOT_FOUND,
                                "dangling ancestor {spelling:?}, parent_missing={missing_parent}"
                            );
                        }
                    }
                }
                assert_eq!(fs::read_link(&link).expect("target remains"), stored);
                // Test an outward target of the same link kind and spelling class as well.
                let outside = TempDir::new().expect("outside root");
                let outside_target = outside
                    .path()
                    .canonicalize()
                    .expect("canonical outside")
                    .join("item");
                if target_is_directory {
                    fs::create_dir(&outside_target).expect("outside directory");
                } else {
                    fs::write(&outside_target, b"outside").expect("outside file");
                }
                let outside_rooted = outside_target.components().skip(1).collect::<PathBuf>();
                let outward = match form {
                    0 | 1 => {
                        let relative = Path::new("..")
                            .join(outside.path().file_name().expect("outside name"))
                            .join("item");
                        if form == 1 {
                            PathBuf::from(relative.to_string_lossy().replace('\\', "/"))
                        } else {
                            relative
                        }
                    },
                    2 => outside_rooted,
                    3 => PathBuf::from(outside_rooted.to_string_lossy().replace('\\', "/")),
                    4 => PathBuf::from(
                        outside_target
                            .to_string_lossy()
                            .strip_prefix(r"\\?\")
                            .expect("verbatim outside"),
                    ),
                    _ => outside_target.clone(),
                };
                create(&outward, &root.join("escape")).expect("outward symlink");
                for multipart in [false, true] {
                    assert_eq!(
                        stat_path_response(&mut handler, "escape", true, multipart).status,
                        HOSTFS_ERR_PERMISSION,
                        "outward target={outward:?}"
                    );
                    assert_eq!(
                        stat_path_response(&mut handler, "escape", false, multipart).kind,
                        file_kind::SYMLINK,
                        "nofollow must not dereference {outward:?}"
                    );
                }
                if target_is_directory {
                    fs::remove_dir(&outside_target).expect("remove outside target directory");
                } else {
                    fs::remove_file(&outside_target).expect("remove outside target file");
                }
                for missing_parent in [false, true] {
                    if missing_parent {
                        fs::remove_dir(outside.path()).expect("remove outside target parent");
                    }
                    for multipart in [false, true] {
                        // The host is not probed outside the root, so a missing outward target is
                        // rejected exactly like an existing one.
                        assert_eq!(
                            stat_path_response(&mut handler, "escape", true, multipart).status,
                            HOSTFS_ERR_PERMISSION,
                            "unresolved outward target={outward:?}, \
                             parent_missing={missing_parent}"
                        );
                        assert_eq!(
                            stat_path_response(&mut handler, "escape", false, multipart).kind,
                            file_kind::SYMLINK
                        );
                    }
                }
            }
        }
    }
}

#[cfg(windows)]
#[test]
fn test_windows_junction_and_hard_link_paths() {
    use std::process::Command;

    let (mut handler, tmp) = setup();
    fs::create_dir_all(tmp.path().join("real/child")).expect("create directories");
    fs::write(tmp.path().join("marker"), b"lexical").expect("create decoy");
    fs::write(tmp.path().join("real/marker"), b"physical-parent").expect("create target");
    let junction = tmp.path().join("junction");
    let output = Command::new("cmd.exe")
        .current_dir(tmp.path())
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(tmp.path().join("real").join("child"))
        .output()
        .expect("create junction");
    assert!(
        output.status.success(),
        "mklink /J failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::hard_link(tmp.path().join("real/marker"), tmp.path().join("hardlink"))
        .expect("create hard link");
    for follow in [false, true] {
        for multipart in [false, true] {
            let junction_stat = stat_path_response(&mut handler, "junction", follow, multipart);
            assert_eq!(junction_stat.status, 0);
            assert_eq!(
                junction_stat.kind,
                if follow {
                    file_kind::DIRECTORY
                } else {
                    file_kind::SYMLINK
                }
            );
            for path in ["junction/../marker", "hardlink"] {
                let result = stat_path_response(&mut handler, path, follow, multipart);
                assert_eq!(result.status, 0, "{path}, follow={follow}, multipart={multipart}");
                assert_eq!(result.kind, file_kind::REGULAR);
                assert_eq!(result.size, 15);
            }
            assert_eq!(
                stat_path_response(&mut handler, "hardlink/child", follow, multipart).status,
                HOSTFS_ERR_NOT_DIR
            );
        }
    }
    for link in ["junction", "hardlink"] {
        let response = handler
            .handle_request(&make_unlink_request(link))
            .expect("unlink response");
        assert_eq!(
            i32::from_le_bytes(
                response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
                    .try_into()
                    .expect("unlink status")
            ),
            0,
            "unlink {link}"
        );
        assert!(fs::symlink_metadata(tmp.path().join(link)).is_err());
    }
    assert!(tmp.path().join("real/child").is_dir());
    assert_eq!(
        fs::read(tmp.path().join("real/marker")).expect("target survives"),
        b"physical-parent"
    );
}

#[test]
fn test_pathstat_preserves_symlink_resolution_errors() {
    let (mut handler, tmp) = setup();
    for (name, target, expected) in [
        ("cycle", PathBuf::from("cycle"), HOSTFS_ERR_LOOP),
        ("missing", PathBuf::from("missing-parent").join("file"), HOSTFS_ERR_NOT_FOUND),
    ] {
        if let Err(error) = host_symlink(&target, &tmp.path().join(name)) {
            if is_privilege_error(&error) {
                println!("skipping: host cannot create symlinks ({error})");
                return;
            }
            panic!("create {name}: {error}");
        }
        let inline = handler
            .handle_request(&make_pathstat_request(name))
            .expect("inline stat");
        let multipart =
            feed_parts(&mut handler, &make_long_pathstat_parts(name, OperationId::from_raw(161)));
        for response in [inline, multipart] {
            assert_eq!(
                LstatResponse::decode(&response)
                    .expect("stat response")
                    .status,
                expected,
                "{name} must not become a permission error"
            );
            assert!(handler.take_next_response_part().is_none(), "failed stat has no timestamps");
        }
    }
}

#[test]
fn test_pathstat_nonexistent_fails() {
    let (mut handler, _tmp) = setup();
    let req = make_pathstat_request("missing");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, HOSTFS_ERR_NOT_FOUND);
}

#[test]
fn test_pathstat_symlink_follows_to_target() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("target.txt"), b"contents").unwrap();
    if let Err(e) = host_symlink(std::path::Path::new("target.txt"), &tmp.path().join("link")) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let req = make_pathstat_request("link");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "pathstat should succeed");
    assert_eq!(
        r.kind,
        file_kind::REGULAR,
        "pathstat must FOLLOW the symlink and report the target's kind"
    );
    assert_eq!(r.size, 8, "size should be the target file's size");
}

#[test]
fn test_pathstat_symlink_to_directory_follows() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("realdir")).unwrap();
    if let Err(e) = host_symlink_dir(std::path::Path::new("realdir"), &tmp.path().join("dlink")) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let req = make_pathstat_request("dlink");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "pathstat should succeed");
    assert_eq!(
        r.kind,
        file_kind::DIRECTORY,
        "pathstat must follow a symlink that points at a directory"
    );
}

#[test]
fn test_pathstat_dangling_symlink_fails() {
    let (mut handler, tmp) = setup();
    if let Err(e) =
        host_symlink(std::path::Path::new("does_not_exist"), &tmp.path().join("dangling"))
    {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let req = make_pathstat_request("dangling");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = LstatResponse::decode(&resp).expect("decode");
    assert_eq!(
        r.status, HOSTFS_ERR_NOT_FOUND,
        "following a dangling symlink must surface the target's ENOENT"
    );
}

#[test]
fn test_pathstat_long_path_multipart_follows_symlink() {
    let (mut handler, tmp) = setup();
    // Use a link name long enough that the request body exceeds the inline limit,
    // forcing the multi-part assembler / `handle_long_pathstat` dispatch path.
    let link_name: &str = "long-pathstat-link-name-padding-AAAAAAAAAAAA";
    assert!(
        link_name.len() > MAX_INLINE_PATH_LEN,
        "link name must exceed the inline path limit to exercise the multi-part path"
    );
    fs::write(tmp.path().join("target.txt"), b"contents").unwrap();
    if let Err(e) = host_symlink(std::path::Path::new("target.txt"), &tmp.path().join(link_name)) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let parts = make_long_pathstat_parts(link_name, OperationId::from_raw(77));
    assert!(parts.len() >= 2, "long pathstat should require multiple parts, got {}", parts.len());
    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(77));
    let r = LstatResponse::decode(&response).expect("decode");
    assert_eq!(r.status, 0, "long pathstat should succeed");
    assert_eq!(
        r.kind,
        file_kind::REGULAR,
        "multi-part pathstat must FOLLOW the symlink and report the target's kind"
    );
    assert_eq!(r.size, 8, "size should be the target file's size");
}

#[test]
fn test_readlink_returns_target() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("target.txt"), b"x").unwrap();
    let target_str = "target.txt";
    if let Err(e) = host_symlink(std::path::Path::new(target_str), &tmp.path().join("link")) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let req = make_readlink_request("link");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = ReadlinkResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, 0, "readlink should succeed");
    let got = &r.target[..r.target_len as usize];
    assert_eq!(got, target_str.as_bytes());
}

#[test]
fn test_readlink_regular_file_fails() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("file.txt"), b"x").unwrap();
    let req = make_readlink_request("file.txt");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = ReadlinkResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, HOSTFS_ERR_INVALID, "readlink on non-symlink must fail with EINVAL");
}

#[test]
fn test_readlink_nonexistent_fails() {
    let (mut handler, _tmp) = setup();
    let req = make_readlink_request("missing");
    let resp = handler.handle_request(&req).expect("response expected");
    let r = ReadlinkResponse::decode(&resp).expect("decode");
    assert_eq!(r.status, HOSTFS_ERR_NOT_FOUND);
}

#[test]
fn test_unlink_removes_symlink_not_target() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("target.txt"), b"preserve me").unwrap();
    if let Err(e) = host_symlink(std::path::Path::new("target.txt"), &tmp.path().join("link")) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }
    let req = make_unlink_request("link");
    let resp = handler.handle_request(&req).expect("response expected");
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(resp[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, 0, "unlink of symlink should succeed");
    // Target file must survive.
    assert_eq!(fs::read(tmp.path().join("target.txt")).unwrap(), b"preserve me");
    // Symlink itself must be gone.
    assert!(
        !tmp.path().join("link").exists() && fs::symlink_metadata(tmp.path().join("link")).is_err()
    );
}

#[test]
fn test_unlink_directory_symlink_preserves_target() {
    use std::path::Path;

    for multipart in [false, true] {
        for dangling in [false, true] {
            let (mut handler, tmp) = setup();
            fs::create_dir(tmp.path().join("target")).expect("create target directory");
            let link = tmp.path().join("link");
            if let Err(error) = host_symlink_dir(Path::new("target"), &link) {
                if is_privilege_error(&error) {
                    println!("skipping: host cannot create symlinks ({error})");
                    return;
                }
                panic!("directory symlink failed: {error}");
            }
            if dangling {
                fs::remove_dir(tmp.path().join("target")).expect("remove dangling target");
            } else {
                fs::write(tmp.path().join("target/marker"), b"keep").expect("create sentinel");
            }
            let response = if multipart {
                feed_parts(
                    &mut handler,
                    &make_long_unlink_parts("link", OperationId::from_raw(141)),
                )
            } else {
                handler
                    .handle_request(&make_unlink_request("link"))
                    .expect("unlink response")
            };
            let status = i32::from_le_bytes(
                response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
                    .try_into()
                    .expect("status"),
            );
            assert_eq!(
                status, 0,
                "directory symlink unlink (multipart={multipart}, dangling={dangling})"
            );
            assert!(fs::symlink_metadata(&link).is_err(), "link must be removed");
            if !dangling {
                assert_eq!(
                    fs::read(tmp.path().join("target/marker")).expect("read sentinel"),
                    b"keep"
                );
            }

            fs::create_dir(tmp.path().join("empty")).expect("create ordinary directory");
            let response = if multipart {
                feed_parts(
                    &mut handler,
                    &make_long_unlink_parts("empty", OperationId::from_raw(142)),
                )
            } else {
                handler
                    .handle_request(&make_unlink_request("empty"))
                    .expect("unlink response")
            };
            let status = i32::from_le_bytes(
                response[HOSTFS_DATA_START..HOSTFS_DATA_START + 4]
                    .try_into()
                    .expect("status"),
            );
            assert!(status < 0, "unlink must still reject an ordinary directory");
            assert!(tmp.path().join("empty").is_dir());
        }
    }
}

#[test]
fn test_symlink_creates_link() {
    let (mut handler, tmp) = setup();
    // Build multi-part symlink request.
    let parts = make_long_symlink_parts("target.txt", "link", OperationId::from_raw(101));
    let response = feed_parts(&mut handler, &parts);
    assert_eq!(get_op_id(&response), OperationId::from_raw(101));
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    if status == HOSTFS_ERR_NOT_SUPPORTED {
        println!("skipping: host cannot create symlinks (ENOTSUP)");
        return;
    }
    assert_eq!(status, 0, "symlink should succeed, got {}", status);
    // Verify the link exists and points to the intended target.
    let meta = fs::symlink_metadata(tmp.path().join("link")).expect("link should exist");
    assert!(meta.file_type().is_symlink(), "created entry must be a symlink");
    let target = fs::read_link(tmp.path().join("link")).expect("readlink");
    assert_eq!(target, std::path::PathBuf::from("target.txt"));
}

/// Links that hostfsd creates on Windows match those of `CreateSymbolicLinkW()`: they store the
/// same target, and link to a directory as such if Windows follows them to a directory within the
/// root, applying the `..` components of their target lexically.
#[cfg(windows)]
#[test]
fn test_windows_symlink_matches_create_symbolic_link() {
    use std::os::windows::fs::{
        FileTypeExt,
        symlink_dir,
        symlink_file,
    };

    let (mut handler, tmp) = setup();
    let root: PathBuf = tmp.path().canonicalize().expect("canonical root");
    fs::create_dir(root.join("dir")).unwrap();
    fs::write(root.join("file"), b"file").unwrap();
    // Skip if the host cannot create links, but not if only hostfsd cannot.
    if let Err(error) = symlink_dir(r"missing\..\dir", root.join("alias")) {
        assert!(is_privilege_error(&error), "create directory link: {error}");
        println!("skipping: host cannot create symlinks");
        return;
    }
    let outside: TempDir = TempDir::new().expect("create outside directory");
    host_dir_link(outside.path(), &tmp.path().join("escape"));
    let spell = |path: PathBuf| path.to_string_lossy().replace(r"\\?\", "");
    let absolute: String = spell(root.join("dir"));
    // Format the strings: pushing `..` onto a verbatim path would remove it.
    let name: String = root.file_name().unwrap().to_string_lossy().into_owned();
    let reentering: String = format!(r"{}\..\{name}\dir", spell(root.clone()));
    // Without its drive, a rooted target leads from the drive of the link.
    let spelled: String = spell(root.clone());
    let rooted: String = format!(r"{}\missing\..\dir", &spelled[spelled.find('\\').unwrap()..]);
    symlink_dir(&rooted, root.join("rooted-alias")).expect("create rooted directory link");
    let targets: [(&str, bool); 12] = [
        ("file", false),
        ("dir", true),
        (r"dir\..\file", false),
        ("missing", false),
        (&absolute, true),
        (&reentering, true),
        (r"missing\..\dir", true),
        (r"escape\..\dir", true),
        (r"missing\..", true),
        ("alias", true),
        (&rooted, true),
        ("rooted-alias", true),
    ];
    for (index, (target, directory)) in targets.into_iter().enumerate() {
        let reference: PathBuf = root.join(format!("reference{index}"));
        let create = if directory { symlink_dir } else { symlink_file };
        if let Err(error) = create(target, &reference) {
            assert!(is_privilege_error(&error), "create reference link: {error}");
            println!("skipping: host cannot create symlinks");
            return;
        }
        let name: String = format!("link{index}");
        let parts = make_long_symlink_parts(target, &name, OperationId::from_raw(170));
        assert_eq!(response_status(&feed_parts(&mut handler, &parts)), 0, "{target}");
        let link: PathBuf = root.join(&name);
        assert_eq!(fs::read_link(&link).unwrap(), fs::read_link(&reference).unwrap(), "{target}");
        let file_type = fs::symlink_metadata(&link).unwrap().file_type();
        assert_eq!(file_type.is_symlink_dir(), directory, "{target}");
    }
}

#[test]
fn test_symlink_rejects_empty_target() {
    let (mut handler, _tmp) = setup();
    let parts = make_long_symlink_parts("", "link", OperationId::from_raw(102));
    let response = feed_parts(&mut handler, &parts);
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_INVALID);
}

#[test]
fn test_symlink_rejects_nul_in_target() {
    let (mut handler, _tmp) = setup();
    let parts = make_long_symlink_parts("a\0b", "link", OperationId::from_raw(103));
    let response = feed_parts(&mut handler, &parts);
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_INVALID);
}

#[test]
fn test_symlink_linkpath_escapes_sandbox() {
    let (mut handler, _tmp) = setup();
    let parts = make_long_symlink_parts("target.txt", "../escape", OperationId::from_raw(104));
    let response = feed_parts(&mut handler, &parts);
    let ds: usize = HOSTFS_DATA_START;
    let status: i32 = i32::from_le_bytes(response[ds..ds + 4].try_into().unwrap());
    assert_eq!(status, HOSTFS_ERR_PERMISSION);
}

/// Every namespace operation rejects a path that leaves the root through a link (a junction on
/// Windows), as an intermediate component or as a final component that it follows, and leaves
/// the directory outside the root unchanged.
#[test]
fn test_namespace_operations_reject_outward_links() {
    use sysapi::fcntl::atflags::AT_SYMLINK_FOLLOW;

    let (mut handler, tmp) = setup();
    let outside: TempDir = TempDir::new().expect("create outside directory");
    fs::write(outside.path().join("file"), b"outside").unwrap();
    fs::create_dir(outside.path().join("dir")).unwrap();
    fs::write(tmp.path().join("inside"), b"inside").unwrap();
    host_dir_link(outside.path(), &tmp.path().join("escape"));

    let op_id: OperationId = OperationId::from_raw(160);
    let link = |old: &str, new: &str, flags: i32| {
        make_long_link_parts(old, new, flags, op_id).expect("link request")
    };
    let requests: [(&str, Vec<[u8; Message::PAYLOAD_SIZE]>); 17] = [
        ("mkdir", vec![make_mkdir_request("escape/new", 0o755)]),
        ("mkdir link", vec![make_mkdir_request("escape", 0o755)]),
        ("long mkdir", make_long_mkdir_parts("escape/new", 0o755, op_id)),
        ("rmdir", vec![make_rmdir_request("escape/dir")]),
        ("rmdir link", vec![make_rmdir_request("escape")]),
        ("long rmdir", make_long_rmdir_parts("escape/dir", op_id)),
        ("unlink", vec![make_unlink_request("escape/file")]),
        ("long unlink", make_long_unlink_parts("escape/file", op_id)),
        ("rename from", vec![make_rename_request("escape/file", "moved")]),
        ("rename link", vec![make_rename_request("escape", "moved")]),
        ("rename to", vec![make_rename_request("inside", "escape/moved")]),
        ("long rename", make_long_rename_parts("inside", "escape/moved", op_id)),
        ("link from", link("escape/file", "linked", 0)),
        ("link follow", link("escape", "linked", AT_SYMLINK_FOLLOW)),
        ("link to", link("inside", "escape/linked", 0)),
        ("symlink", make_long_symlink_parts("inside", "escape/symlink", op_id)),
        ("create", vec![make_open_request("escape/new", O_WRONLY | O_CREAT, 0o644)]),
    ];
    for (name, request) in requests {
        let response: [u8; Message::PAYLOAD_SIZE] = feed_parts(&mut handler, &request);
        assert_eq!(response_status(&response), HOSTFS_ERR_PERMISSION, "{name}");
    }

    let mut names: Vec<String> = fs::read_dir(outside.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["dir", "file"]);
    assert_eq!(fs::read(outside.path().join("file")).unwrap(), b"outside");
    assert_eq!(fs::read(tmp.path().join("inside")).unwrap(), b"inside");
}

/// Every metadata operation by path rejects a path that leaves the root through a link (a
/// junction on Windows), as an intermediate component or as a final component that it follows,
/// and leaves the file outside the root unchanged.
#[test]
fn test_metadata_operations_reject_outward_links() {
    let (mut handler, tmp) = setup();
    let outside: TempDir = TempDir::new().expect("create outside directory");
    let file: PathBuf = outside.path().join("file");
    fs::write(&file, b"outside").unwrap();
    let before: fs::Metadata = fs::metadata(&file).unwrap();
    host_dir_link(outside.path(), &tmp.path().join("escape"));

    let op_id: OperationId = OperationId::from_raw(180);
    let times: [timespec; 2] = [timespec {
        tv_sec: 1,
        tv_nsec: 0,
    }; 2];
    for path in ["escape/file", "escape"] {
        let path_bytes: &[u8] = path.as_bytes();
        let requests = [
            (
                "chmod",
                SystemCallMessageKind::HostFsChmodRequestPart,
                long_msg::serialize_long_mode_path_request(op_id, 0o600, 0, path_bytes),
            ),
            (
                "chown",
                SystemCallMessageKind::HostFsChownAtRequestPart,
                long_msg::serialize_long_chownat_request(op_id, u32::MAX, u32::MAX, 0, path_bytes),
            ),
            (
                "utimes",
                SystemCallMessageKind::HostFsUpdateTimesAtRequestPart,
                long_msg::serialize_long_update_times_request(op_id, 0, &times, path_bytes),
            ),
        ];
        for (name, kind, data) in requests {
            let parts = split_into_parts(kind, &data.expect("serialize request"));
            let status: i32 = response_status(&feed_parts(&mut handler, &parts));
            assert_eq!(status, HOSTFS_ERR_PERMISSION, "{name} {path}");
        }
    }
    let after: fs::Metadata = fs::metadata(&file).unwrap();
    assert_eq!(after.permissions(), before.permissions());
    assert_eq!(after.modified().unwrap(), before.modified().unwrap());
}

/// Reassembles a sequence of multi-part response messages into the raw body.
///
/// Each part has the wire layout:
/// `[header:2][request_id:4][total_parts:2 LE][part_number:2 LE][payload_size:1][payload:N]`
/// (see `build_long_readlink_response_part` in handler.rs).
fn drain_multipart_response(
    handler: &mut HostFsHandler,
    first: [u8; Message::PAYLOAD_SIZE],
    expected_header: SystemCallMessageKind,
) -> Vec<u8> {
    fn read_part(
        payload: &[u8; Message::PAYLOAD_SIZE],
        expected_header: SystemCallMessageKind,
    ) -> (u16, u16, Vec<u8>) {
        let header_raw: u16 = u16::from_ne_bytes([payload[0], payload[1]]);
        assert_eq!(header_raw, expected_header as u16, "unexpected response header");
        let total_parts: u16 = u16::from_le_bytes([payload[6], payload[7]]);
        let part_number: u16 = u16::from_le_bytes([payload[8], payload[9]]);
        let payload_size: usize = payload[10] as usize;
        let chunk: Vec<u8> = payload[11..11 + payload_size].to_vec();
        (total_parts, part_number, chunk)
    }

    let (total_parts, part_number, chunk0) = read_part(&first, expected_header);
    assert_eq!(part_number, 0, "first response part must have part_number == 0");
    let expected_op_id: OperationId = OperationId::from_le_bytes(
        chunk0[..4]
            .try_into()
            .expect("multipart body should begin with an op_id"),
    );
    assert_eq!(get_op_id(&first), expected_op_id, "first response part should echo op_id");

    let mut body: Vec<u8> = chunk0;
    for expected_pn in 1..total_parts {
        let next: [u8; Message::PAYLOAD_SIZE] = handler
            .take_next_response_part()
            .expect("expected another response part");
        let (tp, pn, chunk) = read_part(&next, expected_header);
        assert_eq!(tp, total_parts, "total_parts mismatch across parts");
        assert_eq!(pn, expected_pn, "out-of-order response part");
        assert_eq!(get_op_id(&next), expected_op_id, "response part should echo op_id");
        body.extend_from_slice(&chunk);
    }
    assert!(handler.take_next_response_part().is_none(), "unexpected extra response parts queued");
    body
}

#[test]
fn test_readlink_long_target_multipart_response() {
    let (mut handler, tmp) = setup();
    fs::write(tmp.path().join("target.txt"), b"x").unwrap();

    // Construct a target longer than the inline cap so the handler is forced into
    // the multi-part response path.
    let target_str: String = "a/".repeat(120) + "tail.txt";
    assert!(target_str.len() > MAX_INLINE_READLINK_TARGET, "test target must exceed inline cap");
    assert!(target_str.len() <= ::sysapi::limits::PATH_MAX, "test target must fit long cap");

    if let Err(e) = host_symlink(std::path::Path::new(&target_str), &tmp.path().join("link")) {
        if is_privilege_error(&e) {
            println!("skipping: host cannot create symlinks ({})", e);
            return;
        }
        panic!("host_symlink failed: {}", e);
    }

    let req = make_readlink_request("link");
    let first = handler.handle_request(&req).expect("response expected");

    let body = drain_multipart_response(
        &mut handler,
        first,
        SystemCallMessageKind::HostFsReadlinkResponsePart,
    );
    assert!(body.len() >= hostfs_api::long_msg::READLINK_RESPONSE_HEADER_SIZE, "body too short");
    let resp = hostfs_api::long_msg::deserialize_long_readlink_response(&body)
        .expect("readlink long response must deserialize");
    assert_eq!(resp.status, 0, "readlink should succeed");
    assert_eq!(resp.target.len(), target_str.len());
    assert_eq!(resp.target, target_str.as_bytes());
}

//==================================================================================================
// Tests: File Identifiers
//==================================================================================================

/// Opens `path` with `flags`, closes it, and returns the identifier of its file that the open
/// reported.
fn open_id(handler: &mut HostFsHandler, path: &str, flags: i32) -> Option<HostFileId> {
    let payload: [u8; Message::PAYLOAD_SIZE] = make_open_request(path, flags, 0o666);
    let resp: OpenResponse = OpenResponse::decode(&handler.handle_request(&payload).unwrap());
    assert!(resp.fd > 0, "open {path:?}: {}", resp.fd);
    handler
        .handle_request(&make_close_request(resp.fd))
        .unwrap();
    resp.id
}

/// The opens of a file report one identifier, whatever names reach it, which the file keeps as it
/// moves, while another file, and a file created where a moved one was, report others.
#[test]
fn test_open_identifies_files() {
    let (mut handler, tmp) = setup();
    fs::create_dir(tmp.path().join("dir")).unwrap();
    fs::write(tmp.path().join("dir/file"), b"data").unwrap();
    fs::write(tmp.path().join("other"), b"other").unwrap();
    fs::hard_link(tmp.path().join("other"), tmp.path().join("link")).unwrap();

    let file: Option<HostFileId> = open_id(&mut handler, "dir/file", O_RDONLY);
    assert!(matches!(file, Some(HostFileId::File { .. })), "the file should be identified");
    assert_eq!(open_id(&mut handler, "dir/../dir/file", O_RDWR), file, "another path to it");
    let other: Option<HostFileId> = open_id(&mut handler, "other", O_RDONLY);
    assert_ne!(other, file, "another file should have another identifier");
    assert_eq!(open_id(&mut handler, "link", O_RDONLY), other, "a link to the other file");
    let dir: Option<HostFileId> = open_id(&mut handler, "dir", O_RDONLY | O_DIRECTORY);
    assert!(matches!(dir, Some(HostFileId::File { .. })), "the directory should be identified");
    assert_ne!(dir, file, "the directory is another file");

    fs::rename(tmp.path().join("dir"), tmp.path().join("moved")).unwrap();
    assert_eq!(open_id(&mut handler, "moved/file", O_RDONLY), file, "the moved file");
    assert_eq!(open_id(&mut handler, "moved", O_RDONLY), dir, "the moved directory");
    fs::create_dir(tmp.path().join("dir")).unwrap();
    fs::write(tmp.path().join("dir/file"), b"new").unwrap();
    assert_ne!(open_id(&mut handler, "dir/file", O_RDONLY), file, "a new file in its place");
}
