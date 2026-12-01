// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;

#[test]
fn nofollow_rejects_link_installed_after_preflight() {
    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("create handler");
    fs::write(tmp.path().join("file"), b"unchanged").expect("create target");
    let path: HostResolvedPath =
        HostResolvedPath::from_wire(String::from("file")).expect("decode path");
    let flags: i32 = O_WRONLY | O_TRUNC | O_NOFOLLOW;
    let resolved: PathBuf = handler
        .resolve_open_path(&path, flags)
        .expect("preflight file");
    let target: PathBuf = tmp.path().join("target");
    fs::rename(&resolved, &target).expect("move target");
    #[cfg(unix)]
    let link: io::Result<()> = std::os::unix::fs::symlink(&target, &resolved);
    #[cfg(windows)]
    let link: io::Result<()> = std::os::windows::fs::symlink_file(&target, &resolved);
    if let Err(error) = link {
        #[cfg(windows)]
        if error.raw_os_error() == Some(1314) {
            println!("skipping: host cannot create symlinks ({error})");
            return;
        }
        panic!("create link: {error}");
    }
    let error: io::Error =
        open_regular_file(&resolved, 0, flags).expect_err("native open must reject the link");
    assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP);
    assert_eq!(fs::read(&target).expect("read target"), b"unchanged");
    let error: io::Error = open_regular_file(&resolved, 0, O_EXEC | O_NOFOLLOW)
        .expect_err("execute-only open must also reject the link");
    assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP);
    #[cfg(unix)]
    {
        fs::remove_file(&target).expect("leave a dangling link");
        let error: io::Error = open_regular_file(&resolved, 0, O_EXEC | O_CREAT)
            .expect_err("creation must not retry a dangling link forever");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }
}

fn part(total_parts: u16, part_number: u16) -> SystemCallMessagePart {
    SystemCallMessagePart {
        total_parts,
        part_number,
        payload_size: SystemCallMessagePart::PAYLOAD_SIZE as u8,
        payload: [0; SystemCallMessagePart::PAYLOAD_SIZE],
    }
}

#[test]
fn assembler_size_boundary() {
    assert_eq!(MAX_LONG_BUFFER_SIZE % SystemCallMessagePart::PAYLOAD_SIZE, 0);

    let mut assembler: HostFsAssembler = HostFsAssembler::new();
    for part_number in 0..MAX_TOTAL_PARTS {
        let expected: AssemblyStatus = if part_number + 1 == MAX_TOTAL_PARTS {
            AssemblyStatus::Complete
        } else {
            AssemblyStatus::NeedMore
        };
        assert_eq!(
            assembler.add_part(
                SystemCallMessageKind::HostFsOpenRequestPart,
                OperationId::from_raw(1),
                part(MAX_TOTAL_PARTS, part_number),
            ),
            expected
        );
    }
    assert_eq!(assembler.buffer.len(), MAX_LONG_BUFFER_SIZE);

    let mut assembler: HostFsAssembler = HostFsAssembler::new();
    assert_eq!(
        assembler.add_part(
            SystemCallMessageKind::HostFsOpenRequestPart,
            OperationId::from_raw(1),
            part(MAX_TOTAL_PARTS + 1, 0),
        ),
        AssemblyStatus::Error
    );
}
