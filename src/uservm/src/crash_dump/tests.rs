// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    cell::Cell,
    io::{
        self,
        Write,
    },
    mem::ManuallyDrop,
    os::windows::io::FromRawHandle,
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
    Foundation::{
        ERROR_ACCESS_DENIED,
        STATUS_ACCESS_VIOLATION,
        SetLastError,
        WIN32_ERROR,
    },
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

/// Line that a child process prints once the test that it reruns has passed.
const CHILD_PASSED_LINE: &str = "child process passed";

/// Data that [`fake_write_dump()`] writes before it fails. It is longer than [`COMPLETE_DUMP`], so
/// that it shows in the dump file unless the file is emptied before the next attempt.
const PARTIAL_DUMP: &[u8] = &[0xAA; 4096];

/// Data that [`fake_write_dump()`] writes when it succeeds.
const COMPLETE_DUMP: &[u8] = b"MDMP complete dump";

/// Behavior and calls of [`fake_write_dump()`] on a thread.
#[derive(Clone, Copy)]
struct FakeWriteDump {
    /// Error with which the calls fail.
    error: WIN32_ERROR,
    /// Number of calls that fail before the calls succeed.
    failures: u32,
    /// Number of calls so far.
    calls: u32,
}

thread_local! {
    /// Behavior and calls of [`fake_write_dump()`] on the calling thread.
    static FAKE_WRITE_DUMP: Cell<FakeWriteDump> = const {
        Cell::new(FakeWriteDump {
            error: WIN32_ERROR(0),
            failures: 0,
            calls: 0,
        })
    };
}

/// Filter that a child process installs before it enables crash dumps. Like the default handler,
/// it ends the process with the exception code, but it does not report the crash to Windows Error
/// Reporting.
unsafe extern "system" fn exit_filter(_exception: *const EXCEPTION_POINTERS) -> i32 {
    EXCEPTION_EXECUTE_HANDLER
}

/// Fake `MiniDumpWriteDump()`, which follows [`FAKE_WRITE_DUMP`]: as long as calls are to fail, it
/// writes [`PARTIAL_DUMP`] to `file` and fails with the error, then it writes [`COMPLETE_DUMP`].
unsafe extern "system" fn fake_write_dump(
    _process: HANDLE,
    _process_id: u32,
    file: HANDLE,
    _dump_type: MINIDUMP_TYPE,
    _exception: *const MINIDUMP_EXCEPTION_INFORMATION,
    _user_streams: *const c_void,
    _callback: *const c_void,
) -> BOOL {
    let mut fake: FakeWriteDump = FAKE_WRITE_DUMP.get();
    fake.calls += 1;
    FAKE_WRITE_DUMP.set(fake);

    // SAFETY: `file` is a valid file handle, which its owner closes.
    let mut file: ManuallyDrop<File> = ManuallyDrop::new(unsafe { File::from_raw_handle(file.0) });
    if fake.calls > fake.failures {
        return BOOL::from(file.write_all(COMPLETE_DUMP).is_ok());
    }
    let _ = file.write_all(PARTIAL_DUMP);
    // SAFETY: `SetLastError()` has no preconditions.
    unsafe { SetLastError(fake.error) };
    BOOL::from(false)
}

/// Creates an empty directory for a test.
fn test_directory(name: &str) -> Result<PathBuf> {
    let directory: PathBuf =
        env::temp_dir().join(format!("nanvix-crash-dump-test-{}-{name}", process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

/// Reruns the test `test_name` in a child process, which runs in `directory` and writes crash dumps
/// to `dump_directory` unless it is empty, and returns the output of the child process.
fn rerun_in_child_process(
    test_name: &str,
    directory: &Path,
    dump_directory: &OsStr,
) -> Result<Output> {
    Ok(Command::new(env::current_exe()?)
        .args([
            "--exact",
            &format!("crash_dump::tests::{test_name}"),
            "--nocapture",
        ])
        .env(CHILD_PROCESS_VAR, "1")
        .env(CRASH_DUMP_DIR_VAR, dump_directory)
        .current_dir(directory)
        .output()?)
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
    let output: Output = rerun_in_child_process(test_name, &directory, dump_directory)?;
    let files: io::Result<Vec<Vec<u8>>> = fs::read_dir(&directory)?
        .map(|entry: io::Result<fs::DirEntry>| fs::read(entry?.path()))
        .collect();
    let _ = fs::remove_dir_all(&directory);

    assert_eq!(output.status.code(), Some(STATUS_ACCESS_VIOLATION.0), "{output:?}");
    Ok(Some((output, files?)))
}

/// Writes a dump with [`fake_write_dump()`], whose first `failures` calls fail with `error`.
/// Returns the result, the number of calls, and the contents of the dump file.
fn write_with_fake(
    name: &str,
    error: WIN32_ERROR,
    failures: u32,
) -> Result<(Result<()>, u32, Vec<u8>)> {
    FAKE_WRITE_DUMP.set(FakeWriteDump {
        error,
        failures,
        calls: 0,
    });
    let directory: PathBuf = test_directory(name)?;

    let writer: MiniDumpWriter = MiniDumpWriter::new(&directory)?;
    let result: Result<()> = writer.write_with(fake_write_dump, 0, ptr::null_mut());
    let dump: io::Result<Vec<u8>> = fs::read(&writer.path);
    let _ = fs::remove_dir_all(&directory);

    Ok((result, FAKE_WRITE_DUMP.get().calls, dump?))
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
    // The threads of other tests can make `MiniDumpWriteDump()` fail, by changing memory that it
    // reads, or hang, so the test reruns in a child process, in which no other test runs.
    if env::var_os(CHILD_PROCESS_VAR).is_none() {
        let output: Output = rerun_in_child_process(
            "write_dumps_calling_process",
            &env::temp_dir(),
            OsStr::new(""),
        )?;
        let passed: bool = String::from_utf8_lossy(&output.stdout).contains(CHILD_PASSED_LINE);
        assert!(output.status.success() && passed, "{output:?}");
        return Ok(());
    }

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

    println!("{CHILD_PASSED_LINE}");
    Ok(())
}

/// Checks that a dump is written again, to the emptied file, if writing it fails with
/// `ERROR_PARTIAL_COPY`.
#[test]
fn write_retries_partial_copy() -> Result<()> {
    let (result, calls, dump): (Result<()>, u32, Vec<u8>) =
        write_with_fake("retry", ERROR_PARTIAL_COPY, 1)?;

    result?;
    assert_eq!(calls, 2, "unexpected number of attempts");
    assert_eq!(dump, COMPLETE_DUMP, "dump file holds data of the failed attempt");

    Ok(())
}

/// Checks that writing a dump fails after [`DUMP_ATTEMPTS`] attempts that fail with
/// `ERROR_PARTIAL_COPY`.
#[test]
fn write_gives_up_after_partial_copies() -> Result<()> {
    let (result, calls, _): (Result<()>, u32, Vec<u8>) =
        write_with_fake("give-up", ERROR_PARTIAL_COPY, DUMP_ATTEMPTS)?;

    assert!(result.is_err(), "failure to write the dump is not reported");
    assert_eq!(calls, DUMP_ATTEMPTS, "unexpected number of attempts");

    Ok(())
}

/// Checks that a dump is not written again if writing it fails with another error than
/// `ERROR_PARTIAL_COPY`.
#[test]
fn write_does_not_retry_other_errors() -> Result<()> {
    let (result, calls, _): (Result<()>, u32, Vec<u8>) =
        write_with_fake("no-retry", ERROR_ACCESS_DENIED, 1)?;

    assert!(result.is_err(), "failure to write the dump is not reported");
    assert_eq!(calls, 1, "unexpected number of attempts");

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
