// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Crash Dumps (Windows)
//!
//! This module writes a minidump of the calling process when the process crashes with an unhandled
//! exception (for example, an access violation), so that the crash can be analyzed with a debugger
//! after the fact. Processes that host User VMs enable it with [`install()`]. Crash dumps are
//! opt-in: they are written only if the [`CRASH_DUMP_DIR_VAR`] environment variable names a
//! directory. Unlike the `LocalDumps` settings of Windows Error Reporting, this needs no
//! administrator rights.
//!
//! [`install()`] prepares the dump while the process is still healthy: it chooses the path of the
//! dump file, installs the exception filter, and starts the dumper on another thread, off the
//! startup path of the process. The dumper is a process that runs the same executable with
//! [`DUMPER_VAR`] set, which makes [`run_dumper_if_requested()`] run the dumper. Since another
//! process writes the dump, the dump does not depend on locks that crashed threads may hold, such
//! as the loader lock. The dumper inherits no handle, so it keeps no pipe of the process open, and
//! it exits with the process. On a crash, the exception filter only records the exception, wakes
//! the dumper up, and waits for it, so the faulting thread, which may have exhausted its stack in a
//! process that may be corrupted, does almost no work. The dumper then takes a snapshot of the
//! process, a copy-on-write clone of its address space for which the kernel suspends the threads of
//! the process for some milliseconds, and writes the dump from the snapshot while the threads run
//! again. So the faulting thread stops waiting after [`DUMP_TIMEOUT_MS`] even if the dumper blocks
//! or is still starting, and the dumper gives the dump up at the same deadline, terminating the
//! process with the exception code if the snapshot is not taken by then. Finally, the filter hands
//! the exception over to the default handler, so the process still terminates with the exception
//! code, and Windows Error Reporting still records the crash in the Application event log.
//!
//! Fail-fast exceptions bypass unhandled exception filters, so they produce no dump. For example,
//! a panic in a release build aborts the process with a fail-fast exception, after it prints the
//! panic message.
//!

//==================================================================================================
// Imports
//==================================================================================================

use ::anyhow::Result;
use ::log::{
    error,
    info,
    warn,
};
use ::std::{
    borrow::Cow,
    env,
    ffi::{
        OsStr,
        OsString,
        c_void,
    },
    fs::{
        self,
        File,
        OpenOptions,
    },
    io::Seek,
    mem,
    os::windows::{
        ffi::OsStrExt,
        io::{
            AsRawHandle,
            FromRawHandle,
            OwnedHandle,
        },
    },
    path::{
        Path,
        PathBuf,
    },
    process,
    ptr,
    sync::{
        Arc,
        OnceLock,
        atomic::{
            AtomicBool,
            AtomicU32,
            AtomicU64,
            AtomicUsize,
            Ordering,
        },
    },
    thread::{
        self,
        JoinHandle,
    },
};
use ::windows::{
    Win32::{
        Foundation::{
            CloseHandle,
            DUPLICATE_SAME_ACCESS,
            DuplicateHandle,
            ERROR_PARTIAL_COPY,
            ERROR_SUCCESS,
            FILETIME,
            HANDLE,
            HMODULE,
            S_FALSE,
            SYSTEMTIME,
            WAIT_OBJECT_0,
            WIN32_ERROR,
        },
        System::{
            Diagnostics::{
                Debug::{
                    CONTEXT_ALL_AMD64,
                    EXCEPTION_CONTINUE_SEARCH,
                    EXCEPTION_POINTERS,
                    EXCEPTION_RECORD,
                    IsProcessSnapshotCallback,
                    LPTOP_LEVEL_EXCEPTION_FILTER,
                    MINIDUMP_CALLBACK_INFORMATION,
                    MINIDUMP_CALLBACK_INPUT,
                    MINIDUMP_CALLBACK_OUTPUT,
                    MINIDUMP_EXCEPTION_INFORMATION,
                    MINIDUMP_TYPE,
                    MiniDumpIgnoreInaccessibleMemory,
                    MiniDumpWithDataSegs,
                    MiniDumpWithFullMemoryInfo,
                    MiniDumpWithHandleData,
                    MiniDumpWithIndirectlyReferencedMemory,
                    MiniDumpWithProcessThreadData,
                    MiniDumpWithThreadInfo,
                    MiniDumpWithUnloadedModules,
                    ReadProcessMemory,
                    SetUnhandledExceptionFilter,
                },
                ProcessSnapshotting::{
                    HPSS,
                    PSS_CAPTURE_FLAGS,
                    PSS_CAPTURE_HANDLE_BASIC_INFORMATION,
                    PSS_CAPTURE_HANDLE_NAME_INFORMATION,
                    PSS_CAPTURE_HANDLE_TYPE_SPECIFIC_INFORMATION,
                    PSS_CAPTURE_HANDLES,
                    PSS_CAPTURE_THREAD_CONTEXT,
                    PSS_CAPTURE_THREAD_CONTEXT_EXTENDED,
                    PSS_CAPTURE_THREADS,
                    PSS_CAPTURE_VA_CLONE,
                    PssCaptureSnapshot,
                    PssFreeSnapshot,
                },
            },
            LibraryLoader::{
                GetProcAddress,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
                LoadLibraryExW,
            },
            SystemInformation::{
                GetSystemTime,
                GetTickCount64,
            },
            Threading::{
                CREATE_UNICODE_ENVIRONMENT,
                CreateEventW,
                CreateProcessW,
                DETACHED_PROCESS,
                GetCurrentProcess,
                GetCurrentThreadId,
                GetProcessTimes,
                INFINITE,
                OpenProcess,
                PROCESS_ACCESS_RIGHTS,
                PROCESS_CREATE_PROCESS,
                PROCESS_DUP_HANDLE,
                PROCESS_INFORMATION,
                PROCESS_QUERY_INFORMATION,
                PROCESS_SYNCHRONIZE,
                PROCESS_TERMINATE,
                PROCESS_VM_READ,
                STARTUPINFOW,
                SetEvent,
                TerminateProcess,
                WaitForMultipleObjects,
                WaitForSingleObject,
            },
        },
    },
    core::{
        BOOL,
        PCWSTR,
        PWSTR,
        s,
        w,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Environment variable that names the directory in which crash dumps are written.
pub const CRASH_DUMP_DIR_VAR: &str = "NANVIX_CRASH_DUMP_DIR";

/// Environment variable that makes a process the dumper of its parent process. The parent sets it,
/// in the environment of the dumper only, to the parameters of the dumper (see [`DumperParams`]).
const DUMPER_VAR: &str = "NANVIX_CRASH_DUMPER";

/// Name of the thread that starts the dumper.
const DUMP_THREAD_NAME: &str = "crash-dump";

/// Maximum time (in milliseconds) that a crashing thread waits for the dump to be written, so that
/// a dumper that blocks, or that is still starting, cannot keep the process alive, and after which
/// the dumper gives the dump up. The crashing thread is suspended only while the snapshot of the
/// process is taken, so it stops waiting in time, and if the snapshot is not taken by then, the
/// dumper ends the process.
const DUMP_TIMEOUT_MS: u32 = 30_000;

/// Maximum time (in milliseconds) that the dumper takes to start (seconds on some hosts), after
/// which [`install()`] reports that crash dumps are not enabled, and crashing threads stop waiting
/// for the dumper.
const DUMPER_START_TIMEOUT_MS: u32 = 60_000;

/// Maximum number of times that `MiniDumpWriteDump()` is called to write a dump. It fails with
/// `ERROR_PARTIAL_COPY` if the memory that it reads changes meanwhile, in which case it is called
/// again. The memory of a snapshot does not change, so this is only a safeguard. Attempts are few,
/// since a crashing thread waits for the dump for [`DUMP_TIMEOUT_MS`] at most.
const DUMP_ATTEMPTS: u32 = 3;

/// Contents of a dump, in addition to the exception, the threads, and the loaded modules: data
/// segments of the modules, handles, unloaded modules, memory referenced from the stacks, process
/// and thread environment blocks, the memory map, and thread times. To keep dumps small, the rest
/// of the memory is left out, so guest memory appears only where the stacks reference it.
const DUMP_TYPE: MINIDUMP_TYPE = MINIDUMP_TYPE(
    MiniDumpWithDataSegs.0
        | MiniDumpWithHandleData.0
        | MiniDumpWithUnloadedModules.0
        | MiniDumpWithIndirectlyReferencedMemory.0
        | MiniDumpWithProcessThreadData.0
        | MiniDumpWithFullMemoryInfo.0
        | MiniDumpWithThreadInfo.0
        | MiniDumpIgnoreInaccessibleMemory.0,
);

/// Contents of the snapshot of a crashing process: a copy-on-write clone of its address space, its
/// handles, and its threads with their contexts, which is what a dump of [`DUMP_TYPE`] needs.
const SNAPSHOT_FLAGS: PSS_CAPTURE_FLAGS = PSS_CAPTURE_FLAGS(
    PSS_CAPTURE_VA_CLONE.0
        | PSS_CAPTURE_HANDLES.0
        | PSS_CAPTURE_HANDLE_NAME_INFORMATION.0
        | PSS_CAPTURE_HANDLE_BASIC_INFORMATION.0
        | PSS_CAPTURE_HANDLE_TYPE_SPECIFIC_INFORMATION.0
        | PSS_CAPTURE_THREADS.0
        | PSS_CAPTURE_THREAD_CONTEXT.0
        | PSS_CAPTURE_THREAD_CONTEXT_EXTENDED.0,
);

/// Access rights of the dumper to the process that it dumps: to check the identity of the process,
/// duplicate its events, read its memory, clone it for a snapshot, wait for it, and terminate it.
const DUMPER_ACCESS: PROCESS_ACCESS_RIGHTS = PROCESS_ACCESS_RIGHTS(
    PROCESS_QUERY_INFORMATION.0
        | PROCESS_DUP_HANDLE.0
        | PROCESS_VM_READ.0
        | PROCESS_CREATE_PROCESS.0
        | PROCESS_SYNCHRONIZE.0
        | PROCESS_TERMINATE.0,
);

//==================================================================================================
// Global Variables
//==================================================================================================

/// Crash dump handler of the calling process, if crash dumps are enabled.
static HANDLER: OnceLock<CrashDumpHandler> = OnceLock::new();

//==================================================================================================
// Structures
//==================================================================================================

/// Signature of `MiniDumpWriteDump()`. It is loaded from `dbghelp.dll` only when a dump is written,
/// because loading that library takes milliseconds, which would slow down the start of every
/// process that enables crash dumps (for instance, each `nanvixd` that a benchmark spawns).
type MiniDumpWriteDumpFn = unsafe extern "system" fn(
    process: HANDLE,
    process_id: u32,
    file: HANDLE,
    dump_type: MINIDUMP_TYPE,
    exception: *const MINIDUMP_EXCEPTION_INFORMATION,
    user_streams: *const c_void,
    callback: *const MINIDUMP_CALLBACK_INFORMATION,
) -> BOOL;

/// Loads `MiniDumpWriteDump()`.
type LoadWriteDumpFn = fn() -> Result<MiniDumpWriteDumpFn>;

/// Takes a snapshot of a process, from which the dump of the process is written.
type CaptureFn = fn(process: HANDLE) -> Result<Snapshot>;

/// Writes a minidump of a process to a file.
struct MiniDumpWriter {
    /// Path of the dump file.
    path: PathBuf,
}

/// Event object, which a process and its dumper use to synchronize.
struct Event(HANDLE);

/// Snapshot of a process, from which `MiniDumpWriteDump()` writes the dump of the process while
/// the process runs.
struct Snapshot(HPSS);

/// Crash of a process, which the first crashing thread records for the dumper to read. The process
/// and its dumper run the same executable, so it has the same layout in both.
#[repr(C)]
#[derive(Default)]
struct Crash {
    /// Identifier of the crashing thread.
    thread_id: AtomicU32,
    /// Code of the exception.
    exception_code: AtomicU32,
    /// Address of the exception (`EXCEPTION_POINTERS`) of the crashing thread.
    exception: AtomicUsize,
    /// Time (`GetTickCount64()`, in milliseconds) at which the crashing thread stops waiting for the
    /// dump, and the dumper gives it up.
    deadline: AtomicU64,
}

/// Parameters of a dumper, which [`install()`] passes in the [`DUMPER_VAR`] environment variable.
struct DumperParams {
    /// Identifier of the process to dump.
    process_id: u32,
    /// Creation time of the process to dump, which tells it apart from a later process with the same
    /// identifier.
    creation_time: u64,
    /// Handle of the request event, in the process to dump.
    request: usize,
    /// Handle of the done event, in the process to dump.
    done: usize,
    /// Handle of the ready event, in the process to dump.
    ready: usize,
    /// Address of the crash record ([`Crash`]), in the process to dump.
    crash: usize,
    /// Path of the dump file.
    path: PathBuf,
}

/// Dumper of a process, which runs in a process of its own.
struct Dumper {
    /// Process to dump.
    process: OwnedHandle,
    /// Parameters of the dumper.
    params: DumperParams,
    /// Writes the dump.
    writer: MiniDumpWriter,
    /// Signaled by the process to dump when it crashes.
    request: Event,
    /// Signaled by the dumper once it is done with the dump.
    done: Event,
}

/// State shared by the exception filter and the dumper of the calling process.
struct CrashDumpHandler {
    /// Chooses the path of the dump file.
    writer: MiniDumpWriter,
    /// Maximum time (in milliseconds) that a crashing thread waits for the dump.
    timeout_ms: u32,
    /// Signaled by the exception filter to have the dumper write the dump.
    request: Event,
    /// Signaled by the dumper once it is done with the dump, whether or not it wrote it, or by
    /// [`install()`] if the dumper does not start.
    done: Event,
    /// Signaled by the dumper once it is ready to dump a crash.
    ready: Event,
    /// Whether a crashing thread already requested the dump.
    requested: AtomicBool,
    /// Crash that the dumper dumps.
    crash: Crash,
    /// Dumper process, once it is started.
    dumper: OnceLock<OwnedHandle>,
    /// Exception filter that was installed before ours, if any.
    previous_filter: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl MiniDumpWriter {
    /// Chooses the path of the dump file in `directory`. The file is named after the executable,
    /// the process identifier, and the current time (UTC), for instance
    /// `nanvixd-1234-20261204T170444Z.dmp`.
    fn new(directory: &Path) -> Result<Self> {
        Ok(Self {
            path: directory.join(dump_file_name()?),
        })
    }

    /// Creates the dump file, which must not exist, creating its directory if needed.
    fn create(&self) -> Result<File> {
        if let Some(directory) = self.path.parent() {
            fs::create_dir_all(directory).map_err(|error| {
                anyhow::anyhow!("failed to create {} (error={error})", directory.display())
            })?;
        }
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)
            .map_err(|error| {
                anyhow::anyhow!("failed to create {} (error={error})", self.path.display())
            })
    }

    /// Writes a minidump of `snapshot`, a snapshot of the process `process_id`, to `file`, which
    /// [`Self::create()`] created, with `write_dump` as `MiniDumpWriteDump()`. The dump records the
    /// exception at address `exception` of that process, which the thread `thread_id` raised,
    /// unless `exception` is 0. If writing the dump fails with `ERROR_PARTIAL_COPY`, it is written
    /// again, up to [`DUMP_ATTEMPTS`] times in all, each time to the emptied file.
    fn write_with(
        &self,
        mut file: File,
        write_dump: MiniDumpWriteDumpFn,
        snapshot: HANDLE,
        process_id: u32,
        thread_id: u32,
        exception: usize,
    ) -> Result<()> {
        let exception_info: MINIDUMP_EXCEPTION_INFORMATION = MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: thread_id,
            ExceptionPointers: ptr::without_provenance_mut(exception),
            // The exception is in the address space of the dumped process.
            ClientPointers: BOOL::from(true),
        };
        let exception_info: *const MINIDUMP_EXCEPTION_INFORMATION = if exception == 0 {
            ptr::null()
        } else {
            &exception_info
        };
        let callback: MINIDUMP_CALLBACK_INFORMATION = MINIDUMP_CALLBACK_INFORMATION {
            CallbackRoutine: Some(snapshot_callback),
            CallbackParam: ptr::null_mut(),
        };

        let mut attempt: u32 = 1;
        loop {
            // SAFETY: the snapshot and file handles are valid, and `exception_info` (unless it is
            // null) and `callback` are valid for the duration of the call.
            let result: ::windows::core::Result<()> = unsafe {
                write_dump(
                    snapshot,
                    process_id,
                    HANDLE(file.as_raw_handle()),
                    DUMP_TYPE,
                    exception_info,
                    ptr::null(),
                    &callback,
                )
            }
            .ok();
            let Err(error) = result else {
                return Ok(());
            };
            if error.code() != ERROR_PARTIAL_COPY.to_hresult() || attempt >= DUMP_ATTEMPTS {
                anyhow::bail!(
                    "failed to write {} (attempts={attempt}, error={error})",
                    self.path.display()
                );
            }

            attempt += 1;
            warn!(
                "write_with(): retrying dump (path={}, attempt={attempt}, error={error})",
                self.path.display()
            );
            // `MiniDumpWriteDump()` does not truncate the file, so data that the failed attempt
            // wrote past the end of the next dump would remain.
            file.set_len(0)
                .and_then(|()| file.rewind())
                .map_err(|error| {
                    anyhow::anyhow!("failed to empty {} (error={error})", self.path.display())
                })?;
        }
    }
}

impl Event {
    /// Creates an unnamed event that is not signaled. A manual-reset event stays signaled until it
    /// is reset, whereas an auto-reset event is reset when it releases a waiting thread.
    fn new(manual_reset: bool) -> Result<Self> {
        // SAFETY: an unnamed event with default security attributes has no preconditions.
        let handle: HANDLE = unsafe { CreateEventW(None, manual_reset, false, None) }
            .map_err(|error| anyhow::anyhow!("failed to create event (error={error})"))?;
        Ok(Self(handle))
    }

    /// Duplicates the event whose handle in `process` is `handle`.
    fn duplicate(process: &OwnedHandle, handle: usize) -> Result<Self> {
        let mut duplicate: HANDLE = HANDLE::default();
        // SAFETY: `process` is a valid process handle with `PROCESS_DUP_HANDLE` access, and
        // `duplicate` is valid for writes.
        unsafe {
            DuplicateHandle(
                HANDLE(process.as_raw_handle()),
                HANDLE(ptr::without_provenance_mut(handle)),
                GetCurrentProcess(),
                &mut duplicate,
                0,
                false,
                DUPLICATE_SAME_ACCESS,
            )
        }
        .map_err(|error| anyhow::anyhow!("failed to duplicate event (error={error})"))?;
        Ok(Self(duplicate))
    }

    /// Returns the value of the handle of the event.
    fn value(&self) -> usize {
        self.0.0.addr()
    }

    /// Signals the event.
    fn set(&self) -> ::windows::core::Result<()> {
        // SAFETY: `self.0` is a valid event handle.
        unsafe { SetEvent(self.0) }
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid handle that is closed only here.
        if let Err(error) = unsafe { CloseHandle(self.0) } {
            error!("drop(): failed to close event (error={error})");
        }
    }
}

// SAFETY: event handles have no thread affinity, and the operations on events (signaling and
// waiting) are thread-safe.
unsafe impl Send for Event {}
unsafe impl Sync for Event {}

impl Snapshot {
    /// Takes a snapshot of `process`, whose threads the kernel suspends meanwhile.
    fn capture(process: HANDLE) -> Result<Self> {
        let mut snapshot: HPSS = HPSS::default();
        // SAFETY: `process` is a valid process handle with the access rights that the snapshot
        // needs, and `snapshot` is valid for writes.
        let error: u32 = unsafe {
            PssCaptureSnapshot(process, SNAPSHOT_FLAGS, Some(CONTEXT_ALL_AMD64.0), &mut snapshot)
        };
        if error != ERROR_SUCCESS.0 {
            let error: ::windows::core::Error = WIN32_ERROR(error).into();
            anyhow::bail!("failed to take snapshot (error={error})");
        }
        Ok(Self(snapshot))
    }

    /// Returns the handle that stands for the snapshotted process in `MiniDumpWriteDump()`.
    fn as_process(&self) -> HANDLE {
        HANDLE(self.0.0)
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a valid snapshot, which the calling process owns and frees only here.
        let _ = unsafe { PssFreeSnapshot(GetCurrentProcess(), self.0) };
    }
}

impl DumperParams {
    /// Encodes the parameters as the value of [`DUMPER_VAR`]: the numbers, then the path of the
    /// dump file, separated by spaces.
    fn encode(&self) -> Result<String> {
        let Some(path) = self.path.to_str() else {
            anyhow::bail!("dump path is not valid Unicode (path={})", self.path.display());
        };
        Ok(format!(
            "{} {} {} {} {} {} {path}",
            self.process_id, self.creation_time, self.request, self.done, self.ready, self.crash
        ))
    }

    /// Decodes parameters that [`Self::encode()`] encoded.
    fn decode(value: &str) -> Result<Self> {
        let fields: Vec<&str> = value.splitn(7, ' ').collect();
        let [process_id, creation_time, request, done, ready, crash, path] = fields[..] else {
            anyhow::bail!("missing dumper parameters");
        };
        Ok(Self {
            process_id: process_id.parse()?,
            creation_time: creation_time.parse()?,
            request: request.parse()?,
            done: done.parse()?,
            ready: ready.parse()?,
            crash: crash.parse()?,
            path: PathBuf::from(path),
        })
    }
}

impl Dumper {
    /// Connects to the process to dump that `params` describes: opens it, checks that it is the
    /// process that started the dumper, duplicates its events, and tells it that the dumper is
    /// ready.
    fn connect(params: DumperParams) -> Result<Self> {
        // SAFETY: `OpenProcess()` has no preconditions.
        let process: HANDLE = unsafe { OpenProcess(DUMPER_ACCESS, false, params.process_id) }
            .map_err(|error| {
                anyhow::anyhow!("failed to open process {} (error={error})", params.process_id)
            })?;
        // SAFETY: `process` is a valid handle, which nothing else owns.
        let process: OwnedHandle = unsafe { OwnedHandle::from_raw_handle(process.0) };
        if creation_time(HANDLE(process.as_raw_handle()))? != params.creation_time {
            anyhow::bail!("process {} is gone", params.process_id);
        }

        let request: Event = Event::duplicate(&process, params.request)?;
        let done: Event = Event::duplicate(&process, params.done)?;
        Event::duplicate(&process, params.ready)?
            .set()
            .map_err(|error| anyhow::anyhow!("failed to signal readiness (error={error})"))?;

        Ok(Self {
            process,
            writer: MiniDumpWriter {
                path: params.path.clone(),
            },
            params,
            request,
            done,
        })
    }

    /// Waits until the process crashes, then dumps the crash: takes a snapshot of the process with
    /// `capture`, and writes the dump from the snapshot with the `MiniDumpWriteDump()` that
    /// `load_write_dump` loads. Returns at once if the process exits without crashing. Gives the
    /// dump up at the deadline of the crash (at once if it has passed), leaving no dump file, and
    /// terminating the process if the snapshot is not taken by then, since it may be suspended.
    fn serve(self, capture: CaptureFn, load_write_dump: LoadWriteDumpFn) -> Result<()> {
        let handles: [HANDLE; 2] = [self.request.0, HANDLE(self.process.as_raw_handle())];
        // SAFETY: both handles are valid.
        if unsafe { WaitForMultipleObjects(&handles, false, INFINITE) } != WAIT_OBJECT_0 {
            return Ok(());
        }
        let crash: Crash = self.read_crash()?;
        let exception_code: u32 = crash.exception_code.load(Ordering::Relaxed);
        let deadline: u64 = crash.deadline.load(Ordering::Relaxed);
        if remaining_ms(deadline)? == 0 {
            anyhow::bail!("crash deadline passed");
        }
        // The file is created here, so that no file can appear once the dump is given up.
        let file: File = self.writer.create()?;

        // Another thread writes the dump, so that this one can give it up at the deadline.
        let dumper: Arc<Self> = Arc::new(self);
        let captured: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
        let writer: ::std::io::Result<JoinHandle<Result<()>>> = {
            let dumper: Arc<Self> = Arc::clone(&dumper);
            let captured: Arc<AtomicBool> = Arc::clone(&captured);
            thread::Builder::new()
                .spawn(move || dumper.dump(file, &crash, &captured, capture, load_write_dump))
        };
        // Creating the file and the thread took part of the time left, which only decreases.
        let timeout_ms: u32 = remaining_ms(deadline).unwrap_or(0);
        let result: Result<()> = match writer {
            // SAFETY: `writer` owns a valid handle of the thread.
            Ok(writer)
                if unsafe { WaitForSingleObject(HANDLE(writer.as_raw_handle()), timeout_ms) }
                    == WAIT_OBJECT_0 =>
            {
                writer
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("dump thread panicked")))
            },
            Ok(_) => {
                if !captured.load(Ordering::Acquire) {
                    // SAFETY: the process handle is valid and has `PROCESS_TERMINATE` access.
                    let _ = unsafe {
                        TerminateProcess(HANDLE(dumper.process.as_raw_handle()), exception_code)
                    };
                }
                Err(anyhow::anyhow!("gave up dump after {timeout_ms} ms"))
            },
            Err(error) => Err(error.into()),
        };
        if result.is_err() {
            let _ = fs::remove_file(&dumper.writer.path);
        }
        result
    }

    /// Reads the crash record of the process.
    fn read_crash(&self) -> Result<Crash> {
        let mut crash: Crash = Crash::default();
        // SAFETY: the process handle is valid and has `PROCESS_VM_READ` access, and `crash` is valid
        // for writes of a crash record, of which any bits are valid.
        unsafe {
            ReadProcessMemory(
                HANDLE(self.process.as_raw_handle()),
                ptr::without_provenance(self.params.crash),
                (&raw mut crash).cast(),
                mem::size_of::<Crash>(),
                None,
            )
        }
        .map_err(|error| anyhow::anyhow!("failed to read crash (error={error})"))?;
        Ok(crash)
    }

    /// Dumps `crash` to `file` like [`Self::serve()`], setting `captured` once the snapshot is
    /// taken, then signals the done event, whether or not the dump is written.
    fn dump(
        &self,
        file: File,
        crash: &Crash,
        captured: &AtomicBool,
        capture: CaptureFn,
        load_write_dump: LoadWriteDumpFn,
    ) -> Result<()> {
        // A snapshot taken past the deadline could suspend the process past it.
        let result: Result<()> = match remaining_ms(crash.deadline.load(Ordering::Relaxed)) {
            Ok(0) => Err(anyhow::anyhow!("crash deadline passed")),
            remaining => remaining.and_then(|_: u32| capture(HANDLE(self.process.as_raw_handle()))),
        }
        .and_then(|snapshot: Snapshot| {
            captured.store(true, Ordering::Release);
            self.writer.write_with(
                file,
                load_write_dump()?,
                snapshot.as_process(),
                self.params.process_id,
                crash.thread_id.load(Ordering::Relaxed),
                crash.exception.load(Ordering::Relaxed),
            )
        });
        // Once the process is gone, nobody waits for the event.
        let _ = self.done.set();
        result
    }
}

impl CrashDumpHandler {
    /// Creates a handler that has the dump written by `writer`, and for which a crashing thread
    /// waits `timeout_ms` at most. It has no dumper and handles no exception until it is started.
    fn new(writer: MiniDumpWriter, timeout_ms: u32) -> Result<Self> {
        Ok(Self {
            writer,
            timeout_ms,
            request: Event::new(false)?,
            done: Event::new(true)?,
            ready: Event::new(true)?,
            requested: AtomicBool::new(false),
            crash: Crash::default(),
            dumper: OnceLock::new(),
            previous_filter: OnceLock::new(),
        })
    }

    /// Starts the dumper, which runs the executable of the calling process with `dumper_args`, then
    /// waits until the dumper is ready.
    fn start(&self, dumper_args: &[&str]) -> Result<()> {
        let params: DumperParams = DumperParams {
            process_id: process::id(),
            // SAFETY: `GetCurrentProcess()` has no preconditions.
            creation_time: creation_time(unsafe { GetCurrentProcess() })?,
            request: self.request.value(),
            done: self.done.value(),
            ready: self.ready.value(),
            crash: (&raw const self.crash).addr(),
            path: self.writer.path.clone(),
        };
        if self
            .dumper
            .set(spawn_dumper(&params.encode()?, dumper_args)?)
            .is_err()
        {
            anyhow::bail!("dumper is already started");
        }
        let Some(dumper) = self.dumper.get() else {
            anyhow::bail!("dumper is missing");
        };

        // A dumper that fails to start exits instead of becoming ready.
        let handles: [HANDLE; 2] = [self.ready.0, HANDLE(dumper.as_raw_handle())];
        // SAFETY: both handles are valid.
        match unsafe { WaitForMultipleObjects(&handles, false, DUMPER_START_TIMEOUT_MS) } {
            WAIT_OBJECT_0 => Ok(()),
            event if event.0 == WAIT_OBJECT_0.0 + 1 => anyhow::bail!("dumper exited"),
            _ => anyhow::bail!("dumper is not ready after {DUMPER_START_TIMEOUT_MS} ms"),
        }
    }

    /// Has the dumper write the dump for `exception`, which the calling thread raised, and
    /// waits until the dump is written.
    fn dump(&self, exception: *const EXCEPTION_POINTERS) {
        // Only the first exception is dumped.
        if !self.requested.swap(true, Ordering::AcqRel) {
            // SAFETY: `GetCurrentThreadId()` and `GetTickCount64()` have no preconditions.
            let (thread_id, now): (u32, u64) = unsafe { (GetCurrentThreadId(), GetTickCount64()) };
            self.crash.thread_id.store(thread_id, Ordering::Release);
            self.crash
                .exception_code
                .store(exception_code(exception), Ordering::Release);
            self.crash
                .exception
                .store(exception.addr(), Ordering::Release);
            self.crash
                .deadline
                .store(now.saturating_add(u64::from(self.timeout_ms)), Ordering::Release);
            if self.request.set().is_err() {
                return;
            }
        }

        // Threads that crash while the dump is written wait as well, so that none of them ends the
        // process before the dump is complete. Waiting for the dumper process as well returns at
        // once if the dumper is gone. A dumper that is still starting is waited for until the
        // deadline, unless it fails to start (see `done`).
        let dumper: Option<&OwnedHandle> = self.dumper.get();
        let handles: [HANDLE; 2] = [
            self.done.0,
            dumper.map_or(HANDLE::default(), |dumper: &OwnedHandle| HANDLE(dumper.as_raw_handle())),
        ];
        let count: usize = if dumper.is_some() { 2 } else { 1 };
        // SAFETY: the handles that are waited for are valid.
        let _ = unsafe { WaitForMultipleObjects(&handles[..count], false, self.timeout_ms) };
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Enables crash dumps for the calling process, if the [`CRASH_DUMP_DIR_VAR`] environment variable
/// names a directory, which is created when a dump is written if it does not exist. Otherwise, this
/// function does nothing.
///
/// A dumper process, which runs the same executable, writes the dumps, so the executable must call
/// [`run_dumper_if_requested()`] first thing in `main`. This function installs the exception filter
/// before it returns, but starts the dumper on another thread, off the startup path of the process,
/// which logs once crash dumps are enabled. A crash meanwhile waits for the dumper to start, within
/// the deadline of the crash, unless the dumper fails to start.
///
/// Call this function once, as early as possible after the process starts. Crash dumps are a
/// diagnostic aid, so this function logs a failure to enable them instead of returning it.
///
pub fn install() {
    let Some(directory) = dump_directory() else {
        return;
    };
    let handler: &'static CrashDumpHandler = match try_install(&directory, DUMP_TIMEOUT_MS) {
        Ok(handler) => handler,
        Err(error) => {
            error!("install(): failed to enable crash dumps (error={error})");
            return;
        },
    };

    // Crashing threads stop waiting for a dumper that does not start.
    let fail = move |error: anyhow::Error| {
        let _ = handler.done.set();
        error!("install(): failed to enable crash dumps (error={error})");
    };
    let spawned: ::std::io::Result<JoinHandle<()>> = thread::Builder::new()
        .name(DUMP_THREAD_NAME.to_string())
        .spawn(move || match handler.start(&[]) {
            Ok(()) => {
                info!("install(): crash dumps enabled (path={})", handler.writer.path.display());
            },
            Err(error) => fail(error),
        });
    if let Err(error) = spawned {
        fail(error.into());
    }
}

///
/// # Description
///
/// Runs the calling process as the dumper of its parent process, if the parent started it as such
/// (see [`install()`]): this function then waits until the parent crashes or exits, dumps the
/// crash, if any, and ends the process. Otherwise, it returns at once.
///
/// Executables that call [`install()`] must call this function first thing in `main`, so that a
/// dumper does nothing that the executable does, such as writing to its log file.
///
pub fn run_dumper_if_requested() {
    let Some(params) = env::var_os(DUMPER_VAR) else {
        return;
    };
    // The dumper has no console, so it cannot report errors.
    let result: Result<()> =
        run_dumper(&params.to_string_lossy(), Snapshot::capture, load_minidump_write_dump);
    process::exit(i32::from(result.is_err()));
}

/// Runs the dumper that `params` describes, which takes snapshots with `capture`, and writes dumps
/// with the `MiniDumpWriteDump()` that `load_write_dump` loads.
fn run_dumper(params: &str, capture: CaptureFn, load_write_dump: LoadWriteDumpFn) -> Result<()> {
    Dumper::connect(DumperParams::decode(params)?)?.serve(capture, load_write_dump)
}

/// Returns the directory that [`CRASH_DUMP_DIR_VAR`] names, or `None` if crash dumps are not
/// enabled.
fn dump_directory() -> Option<PathBuf> {
    env::var_os(CRASH_DUMP_DIR_VAR)
        .filter(|directory: &OsString| !directory.is_empty())
        .map(PathBuf::from)
}

/// Enables crash dumps like [`install()`], with dumps written to `directory`, and for which a
/// crashing thread waits `timeout_ms` at most, but does not start the dumper: installs the exception
/// filter of the process, and returns the handler, whose [`CrashDumpHandler::start()`] starts it.
fn try_install(directory: &Path, timeout_ms: u32) -> Result<&'static CrashDumpHandler> {
    // A dumper must not start a dumper of its own.
    if env::var_os(DUMPER_VAR).is_some() {
        anyhow::bail!("a dumper cannot enable crash dumps");
    }

    let handler: CrashDumpHandler =
        CrashDumpHandler::new(MiniDumpWriter::new(directory)?, timeout_ms)?;
    if HANDLER.set(handler).is_err() {
        anyhow::bail!("crash dumps are already enabled");
    }
    let Some(handler) = HANDLER.get() else {
        anyhow::bail!("crash dump handler is missing");
    };
    // SAFETY: `exception_filter()` can run on any thread at any time.
    let previous_filter: LPTOP_LEVEL_EXCEPTION_FILTER =
        unsafe { SetUnhandledExceptionFilter(Some(exception_filter)) };
    if handler.previous_filter.set(previous_filter).is_err() {
        anyhow::bail!("exception filter is already installed");
    }

    Ok(handler)
}

/// Starts the dumper of the calling process, which runs its executable with `args` (which must not
/// contain double quotes) and [`DUMPER_VAR`] set to `params`, and returns it. The dumper has no
/// console and inherits no handle, so that it keeps no pipe of the process open.
fn spawn_dumper(params: &str, args: &[&str]) -> Result<OwnedHandle> {
    let executable: PathBuf = env::current_exe()
        .map_err(|error| anyhow::anyhow!("failed to find executable (error={error})"))?;
    let application: Vec<u16> = executable.as_os_str().encode_wide().chain([0]).collect();
    let mut command_line: OsString = OsString::from("\"");
    command_line.push(&executable);
    command_line.push("\"");
    for arg in args {
        command_line.push(format!(" \"{arg}\""));
    }
    let mut command_line: Vec<u16> = command_line.encode_wide().chain([0]).collect();
    let environment: Vec<u16> = dumper_environment(params);

    let startup_info: STARTUPINFOW = STARTUPINFOW {
        cb: u32::try_from(mem::size_of::<STARTUPINFOW>())?,
        ..Default::default()
    };
    let mut process_info: PROCESS_INFORMATION = PROCESS_INFORMATION::default();
    // SAFETY: the strings are null-terminated, `environment` is a Unicode environment block, and
    // the structures are valid.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(command_line.as_mut_ptr())),
            None,
            None,
            false,
            DETACHED_PROCESS | CREATE_UNICODE_ENVIRONMENT,
            Some(environment.as_ptr().cast()),
            PCWSTR::null(),
            &startup_info,
            &mut process_info,
        )
    }
    .map_err(|error| anyhow::anyhow!("failed to start dumper (error={error})"))?;

    // SAFETY: `CreateProcessW()` returned a thread handle, which nothing else owns.
    let _ = unsafe { CloseHandle(process_info.hThread) };
    // SAFETY: `CreateProcessW()` returned a process handle, which nothing else owns.
    Ok(unsafe { OwnedHandle::from_raw_handle(process_info.hProcess.0) })
}

/// Returns the environment block of the dumper: the environment of the calling process, with
/// [`DUMPER_VAR`] set to `params`, sorted by name, as Windows expects.
fn dumper_environment(params: &str) -> Vec<u16> {
    let mut variables: Vec<(OsString, OsString)> = env::vars_os()
        .filter(|(name, _): &(OsString, OsString)| !name.eq_ignore_ascii_case(DUMPER_VAR))
        .chain([(OsString::from(DUMPER_VAR), OsString::from(params))])
        .collect();
    variables.sort_by_cached_key(|(name, _): &(OsString, OsString)| name.to_ascii_uppercase());

    let mut block: Vec<u16> = Vec::new();
    for (name, value) in variables {
        block.extend(name.encode_wide());
        block.push(u16::from(b'='));
        block.extend(value.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

/// Returns the creation time of `process`, which must have `PROCESS_QUERY_LIMITED_INFORMATION`
/// access.
fn creation_time(process: HANDLE) -> Result<u64> {
    let mut times: [FILETIME; 4] = [FILETIME::default(); 4];
    let [creation, exit, kernel, user] = &mut times;
    // SAFETY: `process` is a valid process handle with the needed access, and the times are valid
    // for writes.
    unsafe { GetProcessTimes(process, creation, exit, kernel, user) }
        .map_err(|error| anyhow::anyhow!("failed to query process times (error={error})"))?;
    Ok((u64::from(times[0].dwHighDateTime) << 32) | u64::from(times[0].dwLowDateTime))
}

/// Returns the time (in milliseconds) left until `deadline`, a time of `GetTickCount64()`, which
/// is 0 once the deadline has passed.
fn remaining_ms(deadline: u64) -> Result<u32> {
    // SAFETY: `GetTickCount64()` has no preconditions.
    Ok(u32::try_from(deadline.saturating_sub(unsafe { GetTickCount64() }))?)
}

/// Returns the code of the exception that `exception` points to, or 0 if it points to nothing.
fn exception_code(exception: *const EXCEPTION_POINTERS) -> u32 {
    // SAFETY: the system passes valid exception pointers to the exception filter.
    unsafe {
        exception
            .as_ref()
            .and_then(|exception: &EXCEPTION_POINTERS| exception.ExceptionRecord.as_ref())
    }
    .map_or(0, |record: &EXCEPTION_RECORD| record.ExceptionCode.0.cast_unsigned())
}

///
/// # Description
///
/// Unhandled exception filter of the process: writes the dump, then hands the exception over to
/// the filter that was installed before, if any, or to the default handler, by returning what that
/// filter returns, or `EXCEPTION_CONTINUE_SEARCH`.
///
/// # Safety
///
/// This function must only be called by the system, as the unhandled exception filter.
///
unsafe extern "system" fn exception_filter(exception: *const EXCEPTION_POINTERS) -> i32 {
    let Some(handler) = HANDLER.get() else {
        return EXCEPTION_CONTINUE_SEARCH;
    };
    handler.dump(exception);

    match handler.previous_filter.get().copied().flatten() {
        // SAFETY: the previous filter is called as the system would call it.
        Some(previous_filter) => unsafe { previous_filter(exception) },
        None => EXCEPTION_CONTINUE_SEARCH,
    }
}

///
/// # Description
///
/// Callback of `MiniDumpWriteDump()`, which tells it that the process to dump is a snapshot.
///
/// # Safety
///
/// This function must only be called by `MiniDumpWriteDump()`.
///
unsafe extern "system" fn snapshot_callback(
    _param: *mut c_void,
    input: *const MINIDUMP_CALLBACK_INPUT,
    output: *mut MINIDUMP_CALLBACK_OUTPUT,
) -> BOOL {
    // SAFETY: `MiniDumpWriteDump()` passes valid input and output.
    unsafe {
        if (*input).CallbackType == IsProcessSnapshotCallback.0.cast_unsigned() {
            (*output).Anonymous.Status = S_FALSE;
        }
    }
    BOOL::from(true)
}

/// Loads `MiniDumpWriteDump()` from `dbghelp.dll`, which stays loaded.
fn load_minidump_write_dump() -> Result<MiniDumpWriteDumpFn> {
    // SAFETY: the library name is a valid null-terminated string. Loading the library from the
    // system directory only prevents a copy elsewhere in the search path from being loaded.
    let dbghelp: HMODULE =
        unsafe { LoadLibraryExW(w!("dbghelp.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }
            .map_err(|error| anyhow::anyhow!("failed to load dbghelp.dll (error={error})"))?;

    // SAFETY: `dbghelp` is a valid module handle, which is never released, and the function name is
    // a valid null-terminated string.
    let Some(write_dump) = (unsafe { GetProcAddress(dbghelp, s!("MiniDumpWriteDump")) }) else {
        anyhow::bail!("failed to find MiniDumpWriteDump() in dbghelp.dll");
    };

    // SAFETY: `MiniDumpWriteDump()` has the signature of `MiniDumpWriteDumpFn`.
    Ok(unsafe {
        mem::transmute::<unsafe extern "system" fn() -> isize, MiniDumpWriteDumpFn>(write_dump)
    })
}

/// Returns the name of the dump file of the calling process: the name of the executable, the
/// process identifier, and the current time (UTC), separated by dashes, with the `.dmp` extension.
fn dump_file_name() -> Result<String> {
    let executable: PathBuf = env::current_exe()
        .map_err(|error| anyhow::anyhow!("failed to find executable (error={error})"))?;
    let name: Cow<'_, str> = executable
        .file_stem()
        .map(OsStr::to_string_lossy)
        .unwrap_or(Cow::Borrowed("process"));
    // SAFETY: `GetSystemTime()` has no preconditions.
    let now: SYSTEMTIME = unsafe { GetSystemTime() };
    Ok(format!(
        "{name}-{}-{:04}{:02}{:02}T{:02}{:02}{:02}Z.dmp",
        process::id(),
        now.wYear,
        now.wMonth,
        now.wDay,
        now.wHour,
        now.wMinute,
        now.wSecond
    ))
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(test)]
mod tests;
