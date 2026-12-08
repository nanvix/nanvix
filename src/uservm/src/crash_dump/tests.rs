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
        Child,
        Command,
        Output,
        Stdio,
    },
    sync::{
        Arc,
        Barrier,
    },
    time::{
        Duration,
        Instant,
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
        IncludeModuleCallback,
        RaiseException,
    },
};

/// Signature at the start of every minidump.
const MINIDUMP_SIGNATURE: &[u8] = b"MDMP";

/// Type of the minidump stream that holds the exception (`ExceptionStream`).
const EXCEPTION_STREAM: u32 = 6;

/// Environment variable that is set when a test runs in a child process.
const CHILD_PROCESS_VAR: &str = "USERVM_CRASH_DUMP_TESTS_CHILD_PROCESS";

/// Environment variable that names the hook with which a child process dumps a crash, if any.
const DUMP_HOOK_VAR: &str = "USERVM_CRASH_DUMP_TESTS_DUMP_HOOK";

/// Hook that blocks while the dump is written from the snapshot.
const BLOCKED_WRITE_HOOK: &str = "blocked-write";

/// Maximum time (in milliseconds) that a crashing thread waits for the dump in a child process
/// whose dump has a hook.
const BLOCKED_DUMP_TIMEOUT_MS: u32 = 5_000;

/// Maximum time that a child process runs before a test fails.
const TIME_LIMIT: Duration = Duration::from_secs(120);

/// Prefix of the line that a child process prints before a thread raises an exception.
const FAULTING_THREAD_PREFIX: &str = "faulting thread ";

/// Line that [`exit_filter()`] prints, once the crash dump handler has handed the exception over.
const EXIT_FILTER_LINE: &str = "exit filter";

/// Name of the file that [`blocking_callback()`] creates in the current directory before it blocks.
const BLOCKED_FILE_NAME: &str = "blocked";

/// Contents of the file that [`blocking_callback()`] creates.
const BLOCKED_FILE: &[u8] = b"dump blocked";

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
/// Reporting. It prints [`EXIT_FILTER_LINE`] first.
unsafe extern "system" fn exit_filter(_exception: *const EXCEPTION_POINTERS) -> i32 {
    println!("{EXIT_FILTER_LINE}");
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
    _callback: *const MINIDUMP_CALLBACK_INFORMATION,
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

/// Callback of `MiniDumpWriteDump()` for the hooks: answers like [`snapshot_callback()`], but
/// blocks forever in the first callback that includes a module, after it creates
/// [`BLOCKED_FILE_NAME`] in the current directory (the crash dump directory of the child
/// processes), so that tests can tell that the dump blocked. That callback comes once the threads
/// are enumerated (and those of a live process suspended), whereas the first module callback can
/// come seconds later on a loaded host.
unsafe extern "system" fn blocking_callback(
    param: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> BOOL {
    // SAFETY: `MiniDumpWriteDump()` passes valid input.
    if unsafe { (*input).CallbackType } == IncludeModuleCallback.0.cast_unsigned() {
        let _ = fs::write(BLOCKED_FILE_NAME, BLOCKED_FILE);
        loop {
            thread::park();
        }
    }
    // SAFETY: the callback is called by `MiniDumpWriteDump()`.
    unsafe { snapshot_callback(param, input, output) }
}

/// `MiniDumpWriteDump()` of the [`BLOCKED_WRITE_HOOK`] hook: dumps the snapshot like
/// `MiniDumpWriteDump()`, but blocks forever in [`blocking_callback()`].
unsafe extern "system" fn blocking_write_dump(
    snapshot: HANDLE,
    process_id: u32,
    file: HANDLE,
    dump_type: MINIDUMP_TYPE,
    exception: *const MINIDUMP_EXCEPTION_INFORMATION,
    user_streams: *const c_void,
    _callback: *const MINIDUMP_CALLBACK_INFORMATION,
) -> BOOL {
    let Ok(write_dump) = load_minidump_write_dump() else {
        return BOOL::from(false);
    };
    let callback: MINIDUMP_CALLBACK_INFORMATION = MINIDUMP_CALLBACK_INFORMATION {
        CallbackRoutine: Some(blocking_callback),
        CallbackParam: ptr::null_mut(),
    };
    // SAFETY: the caller passes valid arguments, and `callback` is valid for the duration of the
    // call.
    unsafe { write_dump(snapshot, process_id, file, dump_type, exception, user_streams, &callback) }
}

/// Loads [`blocking_write_dump()`] for the [`BLOCKED_WRITE_HOOK`] hook.
fn load_blocking_write_dump() -> Result<MiniDumpWriteDumpFn> {
    Ok(blocking_write_dump)
}

/// Creates an empty directory for a test.
fn test_directory(name: &str) -> Result<PathBuf> {
    let directory: PathBuf =
        env::temp_dir().join(format!("nanvix-crash-dump-test-{}-{name}", process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory)?;
    Ok(directory)
}

/// Reruns the test `test_name` in a child process, which runs in `directory`, writes crash dumps
/// to `dump_directory` unless it is empty, and dumps a crash with the hook `hook`, if any. Returns
/// the output of the child process, which fails the test if it runs longer than [`TIME_LIMIT`].
fn rerun_in_child_process(
    test_name: &str,
    directory: &Path,
    dump_directory: &OsStr,
    hook: Option<&str>,
) -> Result<Output> {
    let mut command: Command = Command::new(env::current_exe()?);
    command
        .args([
            "--exact",
            &format!("crash_dump::tests::{test_name}"),
            "--nocapture",
        ])
        .env(CHILD_PROCESS_VAR, "1")
        .env(CRASH_DUMP_DIR_VAR, dump_directory)
        .current_dir(directory)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(hook) = hook {
        command.env(DUMP_HOOK_VAR, hook);
    }

    let mut child: Child = command.spawn()?;
    let start: Instant = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > TIME_LIMIT {
            child.kill()?;
            anyhow::bail!("child process runs longer than {TIME_LIMIT:?}");
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(child.wait_with_output()?)
}

/// Enables crash dumps in a child process like [`install()`], but with the hook of the test, if
/// any, in which case a crashing thread waits [`BLOCKED_DUMP_TIMEOUT_MS`] at most for the dump.
fn enable_dumps_in_child_process() -> Result<()> {
    let (load_write_dump, timeout_ms): (LoadWriteDumpFn, u32) =
        match env::var(DUMP_HOOK_VAR).as_deref() {
            Ok(BLOCKED_WRITE_HOOK) => (load_blocking_write_dump, BLOCKED_DUMP_TIMEOUT_MS),
            _ => (load_minidump_write_dump, DUMP_TIMEOUT_MS),
        };
    try_install(load_write_dump, timeout_ms)?;
    Ok(())
}

/// Reruns the calling test in a child process, which enables crash dumps on top of
/// [`exit_filter()`] (see [`enable_dumps_in_child_process()`]), then raises an unhandled access
/// violation on `threads` threads at once, each of which prints its identifier first. The child
/// process runs in a new directory, which is its crash dump directory if `enable_dumps` is set,
/// and dumps the crash with the hook `hook`, if any. Checks that the child process ends with the
/// access violation, and returns its output and the contents of the files in its directory. In the
/// child process, returns `None`.
fn crash_in_child_process(
    test_name: &str,
    threads: usize,
    enable_dumps: bool,
    hook: Option<&str>,
) -> Result<Option<(Output, Vec<Vec<u8>>)>> {
    if env::var_os(CHILD_PROCESS_VAR).is_some() {
        // SAFETY: `exit_filter()` can run on any thread at any time.
        unsafe { SetUnhandledExceptionFilter(Some(exit_filter)) };
        enable_dumps_in_child_process()?;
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
    let output: Output = rerun_in_child_process(test_name, &directory, dump_directory, hook)?;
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
    let result: Result<()> = writer.create().and_then(|file: File| {
        writer.write_with(file, fake_write_dump, HANDLE::default(), 0, 0, 0)
    });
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

/// Returns whether [`exit_filter()`] ran in a child process.
fn exit_filter_ran(output: &Output) -> bool {
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .any(|line: &str| line == EXIT_FILTER_LINE)
}

/// Checks that a minidump of a snapshot of the calling process is written to a file named after the
/// process.
#[test]
fn write_dumps_calling_process() -> Result<()> {
    let directory: PathBuf = test_directory("write")?;

    let writer: MiniDumpWriter = MiniDumpWriter::new(&directory)?;
    // SAFETY: `GetCurrentProcess()` has no preconditions.
    let result: Result<()> =
        Snapshot::capture(unsafe { GetCurrentProcess() }).and_then(|snapshot: Snapshot| {
            writer.write_with(
                writer.create()?,
                load_minidump_write_dump()?,
                snapshot.as_process(),
                process::id(),
                0,
                0,
            )
        });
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
    let Some((output, dumps)) =
        crash_in_child_process("crash_writes_dump_of_exception", 1, true, None)?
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
        crash_in_child_process("simultaneous_crashes_write_one_dump", 2, true, None)?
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
        crash_in_child_process("crash_without_dump_directory_writes_no_dump", 1, false, None)?
    else {
        return Ok(());
    };

    assert!(files.is_empty(), "unexpected files in the working directory");

    Ok(())
}

/// Checks that a crash still ends the process with the exception code if the dump blocks while it
/// is written from the snapshot: the crashing thread stops waiting by itself.
#[test]
fn crash_ends_process_if_write_blocks() -> Result<()> {
    let Some((output, files)) = crash_in_child_process(
        "crash_ends_process_if_write_blocks",
        1,
        true,
        Some(BLOCKED_WRITE_HOOK),
    )?
    else {
        return Ok(());
    };

    assert!(files.iter().any(|file: &Vec<u8>| file == BLOCKED_FILE), "dump did not block");
    assert!(exit_filter_ran(&output), "process did not end by itself: {output:?}");

    Ok(())
}
