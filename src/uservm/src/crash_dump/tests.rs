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
    process::{
        Child,
        Command,
        Output,
        Stdio,
    },
    sync::Barrier,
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
        WAIT_EVENT,
    },
    System::{
        Diagnostics::{
            Debug::{
                EXCEPTION_EXECUTE_HANDLER,
                IncludeModuleCallback,
                RaiseException,
            },
            ToolHelp::{
                CreateToolhelp32Snapshot,
                TH32CS_SNAPTHREAD,
                THREADENTRY32,
                Thread32First,
                Thread32Next,
            },
        },
        Threading::{
            GetExitCodeProcess,
            GetProcessId,
            OpenThread,
            SuspendThread,
            THREAD_SUSPEND_RESUME,
        },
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

/// Hook that blocks while the snapshot is taken, with the threads of the crashing process
/// suspended.
const BLOCKED_SNAPSHOT_HOOK: &str = "blocked-snapshot";

/// Hook that blocks while the dump is written from the snapshot.
const BLOCKED_WRITE_HOOK: &str = "blocked-write";

/// Hook with which a child process crashes before it starts its dumper, which the crashing thread
/// then waits for. The dumper itself writes the dump as usual.
const EARLY_CRASH_HOOK: &str = "early-crash";

/// Arguments with which the test executable runs as a dumper: only [`dumper_process()`] runs.
const DUMPER_ARGS: [&str; 2] = ["--exact", "crash_dump::tests::dumper_process"];

/// Maximum time (in milliseconds) that a crashing thread waits for the dump in a child process
/// whose dump has a hook. It leaves [`blocked_snapshot()`] ample time to suspend the crashing
/// thread before the thread stops waiting.
const BLOCKED_DUMP_TIMEOUT_MS: u32 = 5_000;

/// Maximum time (in milliseconds) that a crashing thread waits for the dump in a child process that
/// crashes before it starts its dumper. It leaves the dumper ample time to start, which takes tens
/// of seconds on hosts that scan executables before they run, but less than [`TIME_LIMIT`].
const EARLY_CRASH_TIMEOUT_MS: u32 = 90_000;

/// Maximum time that a child process or a dumper runs before a test fails.
const TIME_LIMIT: Duration = Duration::from_secs(120);

/// Prefix of the line that a child process prints before a thread raises an exception.
const FAULTING_THREAD_PREFIX: &str = "faulting thread ";

/// Line that [`exit_filter()`] prints, once the crash dump handler has handed the exception over.
const EXIT_FILTER_LINE: &str = "exit filter";

/// Line that [`exit_filter()`] prints if the crash dump handler handed the exception over before the
/// dump was written, while the child process was starting its dumper.
const DUMP_NOT_DONE_LINE: &str = "dump not done";

/// Name of the file that [`blocking_callback()`] creates in the current directory before it blocks.
const BLOCKED_FILE_NAME: &str = "blocked";

/// Contents of the file that [`blocking_callback()`] creates.
const BLOCKED_FILE: &[u8] = b"dump blocked";

/// Prefix of the line that a child process prints with the identifier and the creation time of its
/// dumper.
const DUMPER_PREFIX: &str = "dumper ";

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

/// Whether a child process is starting its dumper after a thread crashed (see
/// [`EARLY_CRASH_HOOK`]). Until it has printed the dumper, [`exit_filter()`] waits, so that a dump
/// that is written meanwhile cannot end the process before the dumper is printed.
static STARTING_DUMPER: AtomicBool = AtomicBool::new(false);

/// Filter that a child process installs before it enables crash dumps. Like the default handler,
/// it ends the process with the exception code, but it does not report the crash to Windows Error
/// Reporting. It prints [`EXIT_FILTER_LINE`] first, once the child process is no longer starting
/// its dumper (see [`STARTING_DUMPER`]). A crash dump handler that waits for the dump has the dump
/// written by then: if not, this filter prints [`DUMP_NOT_DONE_LINE`] and ends the process with
/// exit code 1 instead, since its own wait would hide that the handler did not wait.
unsafe extern "system" fn exit_filter(_exception: *const EXCEPTION_POINTERS) -> i32 {
    if STARTING_DUMPER.load(Ordering::Acquire) {
        let done: bool = HANDLER.get().is_some_and(|handler: &CrashDumpHandler| {
            // SAFETY: the done event of the handler is valid.
            let event: WAIT_EVENT = unsafe { WaitForSingleObject(handler.done.0, 0) };
            event == WAIT_OBJECT_0
        });
        if !done {
            println!("{DUMP_NOT_DONE_LINE}");
            process::exit(1);
        }
        while STARTING_DUMPER.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(1));
        }
    }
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

/// Takes the snapshot of the [`BLOCKED_SNAPSHOT_HOOK`] hook: suspends the threads of `process`, as
/// taking a snapshot does, and blocks forever after it creates [`BLOCKED_FILE_NAME`].
fn blocked_snapshot(process: HANDLE) -> Result<Snapshot> {
    let mut entry: THREADENTRY32 = THREADENTRY32 {
        dwSize: u32::try_from(mem::size_of::<THREADENTRY32>())?,
        ..Default::default()
    };
    // SAFETY: `process` is a valid process handle, and a snapshot of the threads of the system has
    // no preconditions.
    let (process_id, threads): (u32, HANDLE) =
        unsafe { (GetProcessId(process), CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?) };
    // SAFETY: `threads` is a valid snapshot of the threads, and `entry` is valid for writes.
    let mut found: ::windows::core::Result<()> = unsafe { Thread32First(threads, &mut entry) };
    while found.is_ok() {
        if entry.th32OwnerProcessID == process_id {
            // SAFETY: `OpenThread()` has no preconditions, and returns a valid thread handle.
            unsafe {
                if let Ok(thread) = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) {
                    SuspendThread(thread);
                    let _ = CloseHandle(thread);
                }
            }
        }
        // SAFETY: `threads` is a valid snapshot of the threads, and `entry` is valid for writes.
        found = unsafe { Thread32Next(threads, &mut entry) };
    }
    // SAFETY: `threads` is a valid handle, which is closed only here.
    let _ = unsafe { CloseHandle(threads) };
    let _ = fs::write(BLOCKED_FILE_NAME, BLOCKED_FILE);
    loop {
        thread::park();
    }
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

/// Whether [`failing_snapshot()`] was called.
static SNAPSHOT_TAKEN: AtomicBool = AtomicBool::new(false);

/// Takes no snapshot of a process, but records that it was asked to, in [`SNAPSHOT_TAKEN`].
fn failing_snapshot(_process: HANDLE) -> Result<Snapshot> {
    SNAPSHOT_TAKEN.store(true, Ordering::Relaxed);
    anyhow::bail!("no snapshot")
}

/// Creates an empty directory for a test. Its name holds a space, which dump paths may hold.
fn test_directory(name: &str) -> Result<PathBuf> {
    let directory: PathBuf =
        env::temp_dir().join(format!("nanvix-crash-dump-test {}-{name}", process::id()));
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

/// Enables crash dumps in a child process like [`install()`], but does not start the dumper (see
/// [`start_dumper_in_child_process()`]). With a hook that blocks the dump, dumping a crash takes
/// [`BLOCKED_DUMP_TIMEOUT_MS`] at most, and with [`EARLY_CRASH_HOOK`], [`EARLY_CRASH_TIMEOUT_MS`].
/// Returns the handler, or `None` if crash dumps are not enabled.
fn enable_dumps_in_child_process() -> Result<Option<&'static CrashDumpHandler>> {
    let Some(directory) = dump_directory() else {
        return Ok(None);
    };
    let timeout_ms: u32 = match env::var(DUMP_HOOK_VAR).as_deref() {
        Ok(BLOCKED_SNAPSHOT_HOOK | BLOCKED_WRITE_HOOK) => BLOCKED_DUMP_TIMEOUT_MS,
        Ok(EARLY_CRASH_HOOK) => EARLY_CRASH_TIMEOUT_MS,
        _ => DUMP_TIMEOUT_MS,
    };
    Ok(Some(try_install(&directory, timeout_ms)?))
}

/// Starts the dumper of a child process, unless `handler` is `None`: the dumper runs
/// [`dumper_process()`]. Waits until it is ready, then prints its identifier and creation time.
fn start_dumper_in_child_process(handler: Option<&CrashDumpHandler>) -> Result<()> {
    let Some(handler) = handler else {
        return Ok(());
    };
    handler.start(&DUMPER_ARGS)?;
    let Some(dumper) = handler.dumper.get() else {
        anyhow::bail!("dumper is missing");
    };
    let dumper: HANDLE = HANDLE(dumper.as_raw_handle());
    // SAFETY: `dumper` is a valid process handle.
    println!("{DUMPER_PREFIX}{} {}", unsafe { GetProcessId(dumper) }, creation_time(dumper)?);
    Ok(())
}

/// Waits until the dumper that a child process printed has exited, and returns its exit code, or
/// `None` if it was gone already. Fails if the dumper runs longer than [`TIME_LIMIT`].
fn wait_for_dumper(output: &Output) -> Result<Option<u32>> {
    let stdout: Cow<'_, str> = String::from_utf8_lossy(&output.stdout);
    let Some((process_id, created)) = stdout
        .lines()
        .find_map(|line: &str| line.strip_prefix(DUMPER_PREFIX)?.split_once(' '))
    else {
        anyhow::bail!("child process printed no dumper: {output:?}");
    };

    let access: PROCESS_ACCESS_RIGHTS = PROCESS_SYNCHRONIZE | PROCESS_QUERY_INFORMATION;
    // SAFETY: `OpenProcess()` has no preconditions.
    let Ok(process) = (unsafe { OpenProcess(access, false, process_id.parse()?) }) else {
        return Ok(None);
    };
    // SAFETY: `process` is a valid handle, which nothing else owns.
    let process: OwnedHandle = unsafe { OwnedHandle::from_raw_handle(process.0) };
    let process: HANDLE = HANDLE(process.as_raw_handle());
    // Another process may have taken the identifier of the dumper.
    if creation_time(process)? != created.parse::<u64>()? {
        return Ok(None);
    }
    let limit_ms: u32 = u32::try_from(TIME_LIMIT.as_millis())?;
    // SAFETY: `process` is a valid process handle with `SYNCHRONIZE` access.
    if unsafe { WaitForSingleObject(process, limit_ms) } != WAIT_OBJECT_0 {
        anyhow::bail!("dumper runs longer than {TIME_LIMIT:?}");
    }

    let mut exit_code: u32 = 0;
    // SAFETY: `process` is a valid process handle with the needed access, and `exit_code` is valid
    // for writes.
    unsafe { GetExitCodeProcess(process, &mut exit_code) }?;
    Ok(Some(exit_code))
}

/// Reruns the calling test in a child process, which enables crash dumps on top of
/// [`exit_filter()`] (see [`enable_dumps_in_child_process()`]), then raises an unhandled access
/// violation on `threads` threads at once, each of which prints its identifier first. The child
/// process starts its dumper before the threads crash, except with [`EARLY_CRASH_HOOK`], with which
/// it starts the dumper once a thread crashed. It runs in a new directory, which is its crash dump
/// directory if `enable_dumps` is set, and dumps the crash with the hook `hook`, if any. Checks
/// that the child process ends with the access violation, waits until its dumper has exited, and
/// returns the output of the child process and the contents of the files in its directory. In the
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
        let handler: Option<&CrashDumpHandler> = enable_dumps_in_child_process()?;
        let early: bool = hook == Some(EARLY_CRASH_HOOK);
        STARTING_DUMPER.store(early, Ordering::Release);
        if !early {
            start_dumper_in_child_process(handler)?;
        }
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
        if early {
            // The dumper starts only once a thread crashed, which waits for a dumper that does not
            // exist yet.
            while handler.is_some_and(|handler: &CrashDumpHandler| {
                !handler.requested.load(Ordering::Acquire)
            }) {
                thread::sleep(Duration::from_millis(1));
            }
            let started: Result<()> = start_dumper_in_child_process(handler);
            STARTING_DUMPER.store(false, Ordering::Release);
            started?;
        }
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
    assert_eq!(output.status.code(), Some(STATUS_ACCESS_VIOLATION.0), "{output:?}");
    // The dumper may hold the dump file open until it exits.
    if enable_dumps {
        wait_for_dumper(&output)?;
    }
    let files: io::Result<Vec<Vec<u8>>> = fs::read_dir(&directory)?
        .map(|entry: io::Result<fs::DirEntry>| fs::read(entry?.path()))
        .collect();
    let _ = fs::remove_dir_all(&directory);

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

/// Runs as the dumper of a child process of a crash test, if the child process started it as such
/// (see [`enable_dumps_in_child_process()`]), with the hook that [`DUMP_HOOK_VAR`] names, if any.
/// Otherwise, does nothing.
#[test]
fn dumper_process() {
    let Some(params) = env::var_os(DUMPER_VAR) else {
        return;
    };
    let (capture, load_write_dump): (CaptureFn, LoadWriteDumpFn) =
        match env::var(DUMP_HOOK_VAR).as_deref() {
            Ok(BLOCKED_SNAPSHOT_HOOK) => (blocked_snapshot, load_minidump_write_dump),
            Ok(BLOCKED_WRITE_HOOK) => (Snapshot::capture, load_blocking_write_dump),
            _ => (Snapshot::capture, load_minidump_write_dump),
        };
    let result: Result<()> = run_dumper(&params.to_string_lossy(), capture, load_write_dump);
    process::exit(i32::from(result.is_err()));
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

/// Checks that a crash before the dumper is started, which the exception filter catches already,
/// waits for the dumper, which then writes a dump of the exception of the faulting thread.
#[test]
fn crash_before_dumper_starts_writes_dump() -> Result<()> {
    let Some((output, dumps)) = crash_in_child_process(
        "crash_before_dumper_starts_writes_dump",
        1,
        true,
        Some(EARLY_CRASH_HOOK),
    )?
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

/// Checks that a crash still ends the process with the exception code if the dumper blocks while
/// it takes the snapshot, with the threads of the process suspended: the dumper terminates the
/// process, which cannot stop waiting by itself, and gives the dump up.
#[test]
fn crash_ends_process_if_snapshot_blocks() -> Result<()> {
    let Some((output, files)) = crash_in_child_process(
        "crash_ends_process_if_snapshot_blocks",
        1,
        true,
        Some(BLOCKED_SNAPSHOT_HOOK),
    )?
    else {
        return Ok(());
    };

    assert!(!exit_filter_ran(&output), "process ended by itself: {output:?}");
    assert_eq!(files, [BLOCKED_FILE], "snapshot did not block, or dump was not given up");

    Ok(())
}

/// Checks that a crash still ends the process with the exception code if the dumper blocks while
/// it writes the dump from the snapshot: the crashing thread stops waiting by itself, and the
/// dumper gives the dump up.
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

    assert_eq!(files, [BLOCKED_FILE], "dump did not block, or was not given up");
    assert!(exit_filter_ran(&output), "process did not end by itself: {output:?}");

    Ok(())
}

/// Checks that a dumper that notices a crash once the deadline of the crash has passed gives the
/// dump up without taking a snapshot, which would suspend the process past the deadline, and that
/// so does the thread that writes the dump if it starts once the deadline has passed. The dumper
/// runs in the calling process, and dumps a crash of it.
#[test]
fn late_dumper_takes_no_snapshot() -> Result<()> {
    let directory: PathBuf = test_directory("late-dumper")?;
    let (request, done, ready): (Event, Event, Event) =
        (Event::new(false)?, Event::new(true)?, Event::new(true)?);
    // The deadline of this crash is 0, which has passed.
    let crash: Crash = Crash::default();
    request.set()?;
    let params: DumperParams = DumperParams {
        process_id: process::id(),
        // SAFETY: `GetCurrentProcess()` has no preconditions.
        creation_time: creation_time(unsafe { GetCurrentProcess() })?,
        request: request.value(),
        done: done.value(),
        ready: ready.value(),
        crash: (&raw const crash).addr(),
        path: directory.join("late.dmp"),
    };
    let file: File = OpenOptions::new().write(true).open("NUL")?;

    let results: Result<(Result<()>, Result<()>)> =
        Dumper::connect(params).map(|dumper: Dumper| {
            let captured: AtomicBool = AtomicBool::new(false);
            let writer: Result<()> =
                dumper.dump(file, &crash, &captured, failing_snapshot, load_minidump_write_dump);
            (writer, dumper.serve(failing_snapshot, load_minidump_write_dump))
        });
    let files: usize = fs::read_dir(&directory)?.count();
    let _ = fs::remove_dir_all(&directory);

    let (writer, result): (Result<()>, Result<()>) = results?;
    assert!(writer.is_err() && result.is_err(), "late dumper did not give the dump up");
    assert!(!SNAPSHOT_TAKEN.load(Ordering::Relaxed), "late dumper took a snapshot");
    assert_eq!(files, 0, "late dumper created a dump file");

    Ok(())
}

/// Checks that the dumper exits once the process that it dumps exits without crashing.
#[test]
fn dumper_exits_with_process() -> Result<()> {
    if env::var_os(CHILD_PROCESS_VAR).is_some() {
        return enable_dumps_in_child_process().and_then(start_dumper_in_child_process);
    }

    let directory: PathBuf = test_directory("dumper-exits")?;
    let output: Result<Output> = rerun_in_child_process(
        "dumper_exits_with_process",
        &directory,
        directory.as_os_str(),
        None,
    );
    let exit_code: Result<Option<u32>> = output.as_ref().map_or(Ok(None), wait_for_dumper);
    let _ = fs::remove_dir_all(&directory);

    let output: Output = output?;
    assert!(output.status.success(), "{output:?}");
    assert!(matches!(exit_code?, None | Some(0)), "dumper failed");

    Ok(())
}
