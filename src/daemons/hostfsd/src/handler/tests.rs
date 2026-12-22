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
    let mut lookup: Lookup<'_> = handler
        .namespace
        .lookup(&path, Final::NoFollow)
        .expect("preflight file");
    let resolved: PathBuf = lookup.path().expect("host path");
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
        open_regular_file(&mut lookup, 0, flags).expect_err("native open must reject the link");
    assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP);
    assert_eq!(fs::read(&target).expect("read target"), b"unchanged");
    let error: io::Error = open_regular_file(&mut lookup, 0, O_EXEC | O_NOFOLLOW)
        .expect_err("execute-only open must also reject the link");
    assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP);
    #[cfg(unix)]
    {
        fs::remove_file(&target).expect("leave a dangling link");
        let error: Option<i32> = handler.resolve_open_path(&path, O_EXEC | O_CREAT).err();
        assert_eq!(error, Some(HOSTFS_ERR_NOT_FOUND), "creation must not follow a dangling link");
        let error: io::Error = open_regular_file(&mut lookup, 0, O_EXEC | O_CREAT)
            .expect_err("creation must not retry a dangling link forever");
        assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP);
    }
}

/// An open that follows links acts on the entry that its lookup found: a link that a host process
/// puts in its place afterwards is rejected, not followed out of the root.
#[test]
fn follow_open_rejects_link_installed_after_lookup() {
    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let outside: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create outside");
    let victim: PathBuf = outside.path().join("victim");
    fs::write(&victim, b"outside").expect("create victim");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("create handler");
    let file: PathBuf = tmp.path().join("file");
    fs::write(&file, b"inside").expect("create file");
    let path: HostResolvedPath =
        HostResolvedPath::from_wire(String::from("file")).expect("decode path");
    let flags: i32 = O_WRONLY | O_TRUNC;
    let Ok(mut lookup) = handler.resolve_open_path(&path, flags) else {
        panic!("look up file");
    };
    fs::rename(&file, tmp.path().join("moved")).expect("move file");
    #[cfg(unix)]
    let link: io::Result<()> = std::os::unix::fs::symlink(&victim, &file);
    #[cfg(windows)]
    let link: io::Result<()> = std::os::windows::fs::symlink_file(&victim, &file);
    if let Err(error) = link {
        #[cfg(windows)]
        if error.raw_os_error() == Some(1314) {
            println!("skipping: host cannot create symlinks ({error})");
            return;
        }
        panic!("create link: {error}");
    }
    let error: io::Error =
        open_regular_file(&mut lookup, 0, flags).expect_err("the open must reject the link");
    assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP);
    assert_eq!(fs::read(&victim).expect("read victim"), b"outside");
}

/// An open with `O_CREAT` of a file of a read-only mount creates nothing, even if a host process
/// moves the file away after the lookup found it: the open then fails as a creation there would.
#[test]
fn read_only_open_never_creates() {
    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create mount");
    let mount: HostMount =
        HostMount::parse("ro", &tmp.path().to_string_lossy(), "/mnt").expect("valid mount");
    let handler: HostFsHandler =
        HostFsHandler::with_mounts(vec![mount], Vec::new()).expect("create handler");
    let path: HostResolvedPath =
        HostResolvedPath::from_wire(String::from("file")).expect("decode path");
    let file: PathBuf = tmp.path().join("file");
    for flags in [O_RDONLY | O_CREAT, O_EXEC | O_CREAT] {
        fs::write(&file, b"ro").expect("create file");
        let Ok(mut lookup) = handler.resolve_open_path(&path, flags) else {
            panic!("look up file");
        };
        fs::rename(&file, tmp.path().join("moved")).expect("move file");
        let error: io::Error =
            open_regular_file(&mut lookup, 0o644, flags).expect_err("the open must create nothing");
        assert_eq!(io_error_to_code(&error), HOSTFS_ERR_READ_ONLY, "{flags:#x}");
        assert!(!file.exists(), "{flags:#x}");
    }
}

/// An open acts in the directory that its lookup reached, even if a host process moves that
/// directory and puts a link to a directory outside the root in its place.
#[test]
fn open_stays_in_the_directory_that_the_lookup_reached() {
    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let outside: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create outside");
    fs::write(outside.path().join("file"), b"outside").expect("create outside file");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("create handler");
    let dir: PathBuf = tmp.path().join("dir");
    fs::create_dir(&dir).expect("create directory");
    fs::write(dir.join("file"), b"inside").expect("create file");
    let path: HostResolvedPath =
        HostResolvedPath::from_wire(String::from("dir/file")).expect("decode path");
    // Hold the directory but not the file: Windows does not move a directory with open children.
    let mut lookup: Lookup<'_> = handler
        .namespace
        .lookup(&path, Final::NoFollow)
        .expect("look up file");
    fs::rename(&dir, tmp.path().join("moved")).expect("move directory");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), &dir).expect("create link");
    #[cfg(windows)]
    {
        let output = std::process::Command::new("cmd.exe")
            .args(["/D", "/C", "mklink", "/J"])
            .arg(&dir)
            .arg(outside.path())
            .output()
            .expect("run mklink");
        assert!(output.status.success(), "mklink /J: {}", String::from_utf8_lossy(&output.stderr));
    }
    let (mut file, created): (File, bool) =
        open_regular_file(&mut lookup, 0, O_RDONLY).expect("open file");
    assert!(!created);
    let mut data: Vec<u8> = Vec::new();
    io::Read::read_to_end(&mut file, &mut data).expect("read file");
    assert_eq!(data, b"inside");
}

/// On Windows, a reparse point that is not a link, such as a cloud file placeholder, is opened
/// again through the handle that its lookup holds: a link that a host process puts in its place
/// is not followed, so the open cannot report whether its target outside the root is in use or
/// exists.
#[cfg(windows)]
#[test]
fn filtered_open_ignores_a_link_that_replaced_the_entry() {
    use ::windows_sys::Win32::Foundation::ERROR_CANT_ACCESS_FILE;
    use std::os::windows::fs::OpenOptionsExt;

    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let outside: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create outside");
    let victim: PathBuf = outside.path().join("victim");
    fs::write(&victim, b"outside").expect("create victim");
    // Any open of the victim fails with a sharing violation while this handle is open.
    let _exclusive: File = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&victim)
        .expect("hold the victim");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("create handler");
    let mut errors: Vec<Option<i32>> = Vec::new();
    for (name, target) in [
        ("present", victim.clone()),
        ("missing", outside.path().join("gone")),
    ] {
        let file: PathBuf = tmp.path().join(name);
        fs::write(&file, b"inside").expect("create file");
        set_unhandled_reparse_point(&file);
        let path: HostResolvedPath =
            HostResolvedPath::from_wire(String::from(name)).expect("decode path");
        let Ok(mut lookup) = handler.resolve_open_path(&path, O_RDONLY) else {
            panic!("look up {name}");
        };
        fs::rename(&file, tmp.path().join(format!("{name}.moved"))).expect("move file");
        if let Err(error) = std::os::windows::fs::symlink_file(&target, &file) {
            assert_eq!(error.raw_os_error(), Some(1314), "create link: {error}");
            println!("skipping: host cannot create symlinks ({error})");
            return;
        }
        let error: io::Error =
            open_regular_file(&mut lookup, 0, O_RDONLY).expect_err("no filter handles the tag");
        errors.push(error.raw_os_error());
    }
    // Both opens reach the reparse point that the lookup found, which no filter handles.
    let expected: Option<i32> = Some(ERROR_CANT_ACCESS_FILE as i32);
    assert_eq!(errors, [expected, expected]);
}

/// On Windows, an open that finds a reparse point that its lookup did not see as a link opens the
/// object that the lookup found through its filter. A host process that makes a junction of that
/// object in place cannot lead the open out of the root: it fails the same way whether the target
/// is in use or missing.
#[cfg(windows)]
#[test]
fn filtered_open_refuses_a_junction_made_in_place() {
    use ::windows_sys::Win32::{
        Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS,
        System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT,
    };
    use std::{
        ffi::OsString,
        os::windows::{
            ffi::OsStrExt,
            fs::OpenOptionsExt,
        },
    };

    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let outside: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create outside");
    // Any open of the outside directory fails with a sharing violation while this handle is open.
    let _held: File = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(outside.path())
        .expect("hold outside");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("create handler");
    for (name, target) in [
        ("held", outside.path().to_path_buf()),
        ("missing", outside.path().join("gone")),
    ] {
        let dir: PathBuf = tmp.path().join(name);
        fs::create_dir(&dir).expect("create directory");
        let path: HostResolvedPath =
            HostResolvedPath::from_wire(String::from(name)).expect("decode path");
        let Ok(mut lookup) = handler.resolve_open_path(&path, O_RDONLY | O_DIRECTORY) else {
            panic!("look up {name}");
        };
        // Mount point data: tag, length, reserved field, offsets and lengths of the substitute and
        // print names, then the names, each followed by a NUL.
        let mut names: OsString = OsString::from(r"\??\");
        names.push(&target);
        let length: u16 = 2 * names.encode_wide().count() as u16;
        let mut data: Vec<u8> = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
        for field in [length + 12, 0, 0, length, length + 2, 0] {
            data.extend(field.to_le_bytes());
        }
        data.extend(names.encode_wide().chain([0, 0]).flat_map(u16::to_le_bytes));
        set_reparse_point(&dir, &data);
        // Reaching the target would fail with a sharing violation or as missing.
        let error: io::Error =
            open_dir_handle(&mut lookup, O_RDONLY).expect_err("the open must fail");
        assert_eq!(io_error_to_code(&error), HOSTFS_ERR_LOOP, "{name}: {error}");
    }
}

/// On Windows, an open that finds a reparse point that is not a link where its lookup found a
/// regular file, or nothing, opens it through its filter too, not as a raw reparse point.
#[cfg(windows)]
#[test]
fn filtered_open_reaches_a_reparse_point_put_there_after_lookup() {
    use ::windows_sys::Win32::Foundation::ERROR_CANT_ACCESS_FILE;

    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let handler: HostFsHandler =
        HostFsHandler::new(tmp.path().to_path_buf()).expect("create handler");
    fs::write(tmp.path().join("file"), b"inside").expect("create file");
    for (name, flags) in [("file", O_RDONLY), ("new", O_RDONLY | O_CREAT)] {
        let path: HostResolvedPath =
            HostResolvedPath::from_wire(String::from(name)).expect("decode path");
        let Ok(mut lookup) = handler.resolve_open_path(&path, flags) else {
            panic!("look up {name}");
        };
        // A host process replaces the file, or creates the missing entry, as such a reparse point.
        let file: PathBuf = tmp.path().join(name);
        if file.exists() {
            fs::rename(&file, tmp.path().join("moved")).expect("move file");
        }
        fs::write(&file, b"raw").expect("create replacement");
        set_unhandled_reparse_point(&file);
        let error: io::Error =
            open_regular_file(&mut lookup, 0, flags).expect_err("no filter handles the tag");
        assert_eq!(error.raw_os_error(), Some(ERROR_CANT_ACCESS_FILE as i32), "{name}");
    }
}

/// Gives `path` a reparse point whose tag no file system filter handles.
#[cfg(windows)]
fn set_unhandled_reparse_point(path: &Path) {
    // A `REPARSE_GUID_DATA_BUFFER`: a tag outside Microsoft's range, the length of the data, a
    // reserved field, a GUID, and the data.
    let mut data: Vec<u8> = Vec::new();
    data.extend(0x0000_4567u32.to_le_bytes());
    data.extend(4u16.to_le_bytes());
    data.extend(0u16.to_le_bytes());
    data.extend([0x11; 16]);
    data.extend(*b"data");
    set_reparse_point(path, &data);
}

/// Sets `data`, a reparse data buffer, as the reparse point of `path`, which may be a directory.
#[cfg(windows)]
fn set_reparse_point(path: &Path, data: &[u8]) {
    use ::windows_sys::Win32::{
        Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS,
            FILE_FLAG_OPEN_REPARSE_POINT,
        },
        System::{
            IO::DeviceIoControl,
            Ioctl::FSCTL_SET_REPARSE_POINT,
        },
    };
    use std::os::windows::{
        fs::OpenOptionsExt,
        io::AsRawHandle,
    };

    let file: File = fs::OpenOptions::new()
        .write(true)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .expect("open file");
    let mut returned: u32 = 0;
    // SAFETY: the input buffer is valid for its length, and `file` is an open handle.
    let succeeded: i32 = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_REPARSE_POINT,
            data.as_ptr().cast(),
            data.len() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(succeeded, 0, "set reparse point: {}", io::Error::last_os_error());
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

/// Without `RWF_APPEND`, an append sets `O_APPEND` on the open file description for the write only:
/// the write lands at the end of the file, whatever the position is, and leaves the position past
/// it, and a positional write afterwards lands at its offset.
#[cfg(target_os = "linux")]
#[test]
fn status_flag_append_writes_at_end_and_clears_the_flag() {
    use std::os::fd::AsRawFd;

    let tmp: ::tempfile::TempDir = ::tempfile::TempDir::new().expect("create sandbox");
    let path: PathBuf = tmp.path().join("append.txt");
    fs::write(&path, b"abcd").expect("create file");
    let mut file: File = File::options()
        .read(true)
        .write(true)
        .open(&path)
        .expect("open file");

    assert_eq!(append_with_status_flag(&mut file, b"e").expect("append"), 1);
    assert_eq!(file.stream_position().expect("read position"), 5);
    // SAFETY: The descriptor of `file` is open, and `F_GETFL` takes no argument.
    let flags: i32 = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    assert_eq!(flags & libc::O_APPEND, 0, "O_APPEND must be cleared after the write");
    file.seek(SeekFrom::Start(0)).expect("seek to the start");
    file.write_all(b"Z").expect("positional write");
    assert_eq!(fs::read(&path).expect("read file"), b"Zbcde");
}
