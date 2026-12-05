// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    io,
    process::{
        Command,
        Output,
    },
    sync::{
        Arc,
        Barrier,
    },
};
use ::windows::Win32::{
    Foundation::STATUS_ACCESS_VIOLATION,
    System::Diagnostics::Debug::{
        EXCEPTION_EXECUTE_HANDLER,
        RaiseException,
    },
};

/// Signature at the start of every minidump.
const MINIDUMP_SIGNATURE: &[u8] = b"MDMP";

/// Type of the minidump stream that holds the exception (`ExceptionStream`).
const EXCEPTION_STREAM: u32 = 6;

/// Environment variable that is set when a test runs in a child process.
const CHILD_PROCESS_VAR: &str = "USERVM_CRASH_DUMP_TESTS_CHILD_PROCESS";

/// Prefix of the line that a child process prints before a thread raises an exception.
const FAULTING_THREAD_PREFIX: &str = "faulting thread ";

/// Filter that a child process installs before it enables crash dumps. Like the default handler,
/// it ends the process with the exception code, but it does not report the crash to Windows Error
/// Reporting.
unsafe extern "system" fn exit_filter(_exception: *const EXCEPTION_POINTERS) -> i32 {
    EXCEPTION_EXECUTE_HANDLER
}

/// Creates an empty directory for a test.
fn test_directory(name: &str) -> Result<PathBuf> {
    let directory: PathBuf =
        env::temp_dir().join(format!("nanvix-crash-dump-test-{}-{name}", process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

/// Reruns the calling test in a child process, which enables crash dumps on top of
/// [`exit_filter()`], then raises an unhandled access violation on `threads` threads at once, each
/// of which prints its identifier first. The child process runs in a new directory, which is its
/// crash dump directory if `enable_dumps` is set. Checks that the child process ends with the
/// access violation, and returns its output and the contents of the files in its directory. In the
/// child process, returns `None`.
fn crash_in_child_process(
    test_name: &str,
    threads: usize,
    enable_dumps: bool,
) -> Result<Option<(Output, Vec<Vec<u8>>)>> {
    if env::var_os(CHILD_PROCESS_VAR).is_some() {
        // SAFETY: `exit_filter()` can run on any thread at any time.
        unsafe { SetUnhandledExceptionFilter(Some(exit_filter)) };
        install();
        let barrier: Arc<Barrier> = Arc::new(Barrier::new(threads));
        let handles: Vec<JoinHandle<()>> = (0..threads)
            .map(|_| {
                let barrier: Arc<Barrier> = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    // SAFETY: `GetCurrentThreadId()` has no preconditions.
                    println!("{FAULTING_THREAD_PREFIX}{}", unsafe { GetCurrentThreadId() });
                    // SAFETY: nothing handles the exception, so it crashes the process.
                    unsafe { RaiseException(STATUS_ACCESS_VIOLATION.0.cast_unsigned(), 0, None) };
                })
            })
            .collect();
        for handle in handles {
            let _ = handle.join();
        }
        return Ok(None);
    }

    let directory: PathBuf = test_directory(test_name)?;
    let dump_directory: &OsStr = if enable_dumps {
        directory.as_os_str()
    } else {
        OsStr::new("")
    };
    let output: Output = Command::new(env::current_exe()?)
        .args([
            "--exact",
            &format!("crash_dump::tests::{test_name}"),
            "--nocapture",
        ])
        .env(CHILD_PROCESS_VAR, "1")
        .env(CRASH_DUMP_DIR_VAR, dump_directory)
        .current_dir(&directory)
        .output()?;
    let files: io::Result<Vec<Vec<u8>>> = fs::read_dir(&directory)?
        .map(|entry: io::Result<fs::DirEntry>| fs::read(entry?.path()))
        .collect();
    let _ = fs::remove_dir_all(&directory);

    assert_eq!(output.status.code(), Some(STATUS_ACCESS_VIOLATION.0), "{output:?}");
    Ok(Some((output, files?)))
}

/// Returns the identifiers of the threads that a child process printed before they raised an
/// exception.
fn faulting_threads(output: &Output) -> Vec<u32> {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line: &str| line.strip_prefix(FAULTING_THREAD_PREFIX)?.parse().ok())
        .collect()
}

/// Returns the identifier of the faulting thread and the exception code that a minidump records.
fn exception_in(dump: &[u8]) -> Option<(u32, i32)> {
    let read = |offset: usize| -> Option<[u8; 4]> { dump.get(offset..offset + 4)?.try_into().ok() };
    let offset = |offset: usize| -> Option<usize> {
        usize::try_from(u32::from_le_bytes(read(offset)?)).ok()
    };
    if !dump.starts_with(MINIDUMP_SIGNATURE) {
        return None;
    }

    // The header holds the number of streams at offset 8 and the offset of the stream directory at
    // offset 12. Each entry of the directory holds the type, the size, and the offset of a stream.
    let directory: usize = offset(12)?;
    (0..offset(8)?).find_map(|index: usize| {
        let entry: usize = directory + 12 * index;
        if u32::from_le_bytes(read(entry)?) != EXCEPTION_STREAM {
            return None;
        }
        // The exception stream holds the identifier of the faulting thread at offset 0 and the
        // exception record, which starts with the exception code, at offset 8.
        let stream: usize = offset(entry + 8)?;
        Some((u32::from_le_bytes(read(stream)?), i32::from_le_bytes(read(stream + 8)?)))
    })
}

/// Checks that a minidump of the calling process is written to a file named after the process.
#[test]
fn write_dumps_calling_process() -> Result<()> {
    let directory: PathBuf = test_directory("write")?;

    let writer: MiniDumpWriter = MiniDumpWriter::new(&directory)?;
    // SAFETY: `GetCurrentThreadId()` has no preconditions.
    let result: Result<()> = writer.write(unsafe { GetCurrentThreadId() }, ptr::null_mut());
    let dump: io::Result<Vec<u8>> = fs::read(&writer.path);
    let _ = fs::remove_dir_all(&directory);

    result?;
    assert!(dump?.starts_with(MINIDUMP_SIGNATURE), "dump lacks the minidump signature");
    let name: Cow<'_, str> = writer
        .path
        .file_name()
        .map(OsStr::to_string_lossy)
        .unwrap_or_default();
    assert!(
        name.contains(&format!("-{}-", process::id())) && name.ends_with(".dmp"),
        "unexpected dump file name {name}"
    );

    Ok(())
}

/// Checks that a crash writes a dump of the exception of the faulting thread, and that the process
/// still ends with the exception code.
#[test]
fn crash_writes_dump_of_exception() -> Result<()> {
    let Some((output, dumps)) = crash_in_child_process("crash_writes_dump_of_exception", 1, true)?
    else {
        return Ok(());
    };

    assert_eq!(dumps.len(), 1, "unexpected number of dumps");
    let (thread_id, code): (u32, i32) =
        exception_in(&dumps[0]).ok_or_else(|| anyhow::anyhow!("dump lacks an exception"))?;
    assert_eq!(code, STATUS_ACCESS_VIOLATION.0, "unexpected exception code");
    assert_eq!(faulting_threads(&output), [thread_id], "unexpected faulting thread");

    Ok(())
}

/// Checks that threads that crash at the same time write a single dump.
#[test]
fn simultaneous_crashes_write_one_dump() -> Result<()> {
    let Some((output, dumps)) =
        crash_in_child_process("simultaneous_crashes_write_one_dump", 2, true)?
    else {
        return Ok(());
    };

    assert_eq!(dumps.len(), 1, "unexpected number of dumps");
    let (thread_id, _): (u32, i32) =
        exception_in(&dumps[0]).ok_or_else(|| anyhow::anyhow!("dump lacks an exception"))?;
    assert!(faulting_threads(&output).contains(&thread_id), "unexpected faulting thread");

    Ok(())
}

/// Checks that a crash writes no dump if the crash dump directory is empty.
#[test]
fn crash_without_dump_directory_writes_no_dump() -> Result<()> {
    let Some((_, files)) =
        crash_in_child_process("crash_without_dump_directory_writes_no_dump", 1, false)?
    else {
        return Ok(());
    };

    assert!(files.is_empty(), "unexpected files in the working directory");

    Ok(())
}
