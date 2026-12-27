// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn long_message_size_boundary() {
    assert!(is_valid_long_message_size(MAX_LONG_MESSAGE_SIZE));
    assert!(!is_valid_long_message_size(MAX_LONG_MESSAGE_SIZE + 1));
    assert!(!is_valid_long_message_size(0));
}

#[test]
#[cfg(feature = "std")]
fn long_link_round_trip() {
    let op_id: OperationId = OperationId::new(11);
    let bytes: Vec<u8> = serialize_long_link_request(op_id, 0x400, b"old/path", b"new/path")
        .expect("link request should serialize");
    let request: LongLinkRequest =
        deserialize_long_link(&bytes).expect("link request should deserialize");

    assert_eq!(request.op_id, op_id);
    assert_eq!(request.flags, 0x400);
    assert_eq!(request.old_path, "old/path");
    assert_eq!(request.new_path, "new/path");
}

#[test]
#[cfg(feature = "std")]
fn long_path_requests_round_trip() {
    let op_id: OperationId = OperationId::new(5);
    let wire: &[u8] = b"\x05\x00\x00\x00\xff\xff\xff\xff\x08\x00dir/file";
    for bytes in [
        serialize_long_unlink_request(op_id, b"dir/file"),
        serialize_long_rmdir_request(op_id, b"dir/file"),
        serialize_long_readlink_request(op_id, b"dir/file"),
        serialize_long_lstat_request(op_id, b"dir/file"),
    ] {
        assert_eq!(bytes.expect("request should serialize"), wire);
    }

    let unlink: LongUnlinkRequest = deserialize_long_unlink(wire).expect("unlink should decode");
    assert_eq!((unlink.op_id, unlink.base, unlink.path.as_str()), (op_id, -1, "dir/file"));
    let rmdir: LongRmdirRequest = deserialize_long_rmdir(wire).expect("rmdir should decode");
    assert_eq!((rmdir.op_id, rmdir.base, rmdir.path.as_str()), (op_id, -1, "dir/file"));
    let readlink: LongReadlinkRequest =
        deserialize_long_readlink(wire).expect("readlink should decode");
    assert_eq!((readlink.op_id, readlink.base, readlink.path.as_str()), (op_id, -1, "dir/file"));
    let lstat: LongLstatRequest = deserialize_long_lstat(wire).expect("lstat should decode");
    assert_eq!((lstat.op_id, lstat.base, lstat.path.as_str()), (op_id, -1, "dir/file"));
}

#[test]
#[cfg(feature = "std")]
fn long_path_request_rejects_malformed_bytes() {
    let header_size: usize = LSTAT_HEADER_SIZE;
    let wire: &[u8] = b"\x05\x00\x00\x00\xff\xff\xff\xff\x03\x00abc";
    assert!(deserialize_long_path_request(&wire[..header_size - 1], header_size).is_none());
    assert!(deserialize_long_path_request(&wire[..wire.len() - 1], header_size).is_none());
    let invalid: &[u8] = b"\x05\x00\x00\x00\xff\xff\xff\xff\x01\x00\xff";
    assert!(deserialize_long_path_request(invalid, header_size).is_none());
}

/// Each path of a request keeps the base descriptor that it is relative to.
#[test]
#[cfg(feature = "std")]
fn long_requests_carry_the_bases_of_their_paths() {
    let op_id: OperationId = OperationId::new(3);
    let (at_7, at_8): (RequestPath<'_>, RequestPath<'_>) =
        (RequestPath::at(7, b"old"), RequestPath::at(8, b"new"));

    let open = serialize_long_open_request(op_id, 1, 0o644, at_7)
        .and_then(|b| deserialize_long_open(&b).map(|r| (r.base, r.flags, r.mode, r.path)));
    assert_eq!(open, Some((7, 1, 0o644, "old".into())));
    let mkdir = serialize_long_mkdir_request(op_id, 0o755, at_7)
        .and_then(|b| deserialize_long_mkdir(&b).map(|r| (r.base, r.mode, r.path)));
    assert_eq!(mkdir, Some((7, 0o755, "old".into())));
    let unlink = serialize_long_unlink_request(op_id, at_7)
        .and_then(|b| deserialize_long_unlink(&b).map(|r| (r.base, r.path)));
    assert_eq!(unlink, Some((7, "old".into())));
    let rename = serialize_long_rename_request(op_id, at_7, at_8).and_then(|b| {
        deserialize_long_rename(&b).map(|r| (r.old_base, r.new_base, r.old_path, r.new_path))
    });
    assert_eq!(rename, Some((7, 8, "old".into(), "new".into())));
    let link = serialize_long_link_request(op_id, 2, at_7, at_8).and_then(|b| {
        deserialize_long_link(&b).map(|r| (r.old_base, r.new_base, r.flags, r.old_path, r.new_path))
    });
    assert_eq!(link, Some((7, 8, 2, "old".into(), "new".into())));
    let symlink = serialize_long_symlink_request(op_id, b"target", at_8)
        .and_then(|b| deserialize_long_symlink(&b).map(|r| (r.base, r.target, r.linkpath)));
    assert_eq!(symlink, Some((8, "target".into(), "new".into())));
    let chownat = serialize_long_chownat_request(op_id, 1, 2, 3, at_7).and_then(|b| {
        deserialize_long_chownat(&b).map(|r| (r.base, r.owner, r.group, r.flags, r.path))
    });
    assert_eq!(chownat, Some((7, 1, 2, 3, "old".into())));
    let times = [::sysapi::time::timespec {
        tv_sec: 4,
        tv_nsec: 5,
    }; 2];
    let update = serialize_long_update_times_request(op_id, 6, &times, at_7).and_then(|b| {
        deserialize_long_update_times(&b).map(|r| (r.base, r.flags, r.times[1].tv_sec, r.path))
    });
    assert_eq!(update, Some((7, 6, 4, "old".into())));
    let mode_path = serialize_long_mode_path_request(op_id, 0o700, 1, at_8).and_then(|b| {
        deserialize_long_mode_path(&b).map(|r| (r.base(), r.mode(), r.flags(), r.path().into()))
    });
    assert_eq!(mode_path, Some((8, 0o700, 1, String::from("new"))));
}

#[test]
fn mode_path_request_round_trip() {
    let bytes = serialize_long_mode_path_request(OperationId::new(9), 0o754, 2, b"dir/file")
        .expect("mode/path request should serialize");
    #[cfg(feature = "std")]
    {
        let request = deserialize_long_mode_path(&bytes).expect("request should deserialize");
        assert_eq!(request.op_id(), OperationId::new(9));
        assert_eq!(request.mode(), 0o754);
        assert_eq!(request.flags(), 2);
        assert_eq!(request.path(), "dir/file");
    }
}

#[test]
fn long_response_part_enforces_chunk_limit() {
    let chunk: [u8; LONG_RESPONSE_CHUNK_SIZE] = [0x5a; LONG_RESPONSE_CHUNK_SIZE];
    let part: [u8; Message::PAYLOAD_SIZE] =
        build_long_response_part(7, OperationId::new(11), 1, 0, &chunk)
            .expect("maximum-sized chunk should fit");
    assert_eq!(part[10] as usize, LONG_RESPONSE_CHUNK_SIZE);
    assert_eq!(&part[11..], &chunk);

    let oversized: [u8; LONG_RESPONSE_CHUNK_SIZE + 1] = [0; LONG_RESPONSE_CHUNK_SIZE + 1];
    assert!(build_long_response_part(7, OperationId::new(11), 1, 0, &oversized).is_none());
}
