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
//! dump file and starts a thread that waits to write the dump. On a crash, the exception filter
//! only wakes that thread up and waits for it, so the faulting thread, which may have exhausted its
//! stack in a process that may be corrupted, does almost no work. The dump thread then takes a
//! snapshot of the process, a copy-on-write clone of its address space for which the kernel
//! suspends the threads of the process for some milliseconds. It loads `dbghelp.dll`, which
//! [`install()`] leaves out because loading it would slow down the start of the process, and
//! writes the dump from the snapshot while the threads of the process run again: unlike a process,
//! a snapshot can be dumped without suspending them, so the faulting thread stops waiting after
//! [`DUMP_TIMEOUT_MS`] even if the dump thread blocks. Finally, the filter hands the exception
//! over to the default handler, so the process still terminates with the exception code, and
//! Windows Error Reporting still records the crash in the Application event log.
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
    os::windows::io::AsRawHandle,
    path::{
        Path,
        PathBuf,
    },
    process,
    ptr,
    sync::{
        OnceLock,
        atomic::{
            AtomicBool,
            AtomicPtr,
            AtomicU32,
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
            ERROR_PARTIAL_COPY,
            ERROR_SUCCESS,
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
            SystemInformation::GetSystemTime,
            Threading::{
                CreateEventW,
                GetCurrentProcess,
                GetCurrentThreadId,
                GetThreadId,
                INFINITE,
                SetEvent,
                WaitForMultipleObjects,
                WaitForSingleObject,
            },
        },
    },
    core::{
        BOOL,
        s,
        w,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Environment variable that names the directory in which crash dumps are written.
pub const CRASH_DUMP_DIR_VAR: &str = "NANVIX_CRASH_DUMP_DIR";

/// Name of the thread that writes the dump.
const DUMP_THREAD_NAME: &str = "crash-dump";

/// Maximum time (in milliseconds) that a crashing thread waits for the dump to be written, so that
/// a dump thread that blocks (for instance, on a lock that the crashing thread holds) cannot keep
/// the process alive. The crashing thread is suspended only while the snapshot of the process is
/// taken, which takes milliseconds, so it stops waiting in time.
const DUMP_TIMEOUT_MS: u32 = 30_000;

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

/// Writes a minidump of a process to a file.
struct MiniDumpWriter {
    /// Path of the dump file.
    path: PathBuf,
}

/// Event object, which the exception filter and the dump thread use to synchronize.
struct Event(HANDLE);

/// Snapshot of a process, from which `MiniDumpWriteDump()` writes the dump of the process while
/// the process runs.
struct Snapshot(HPSS);

/// Thread that writes the dump.
struct DumpThread {
    /// Identifier of the thread.
    id: u32,
    /// Handle of the thread, which is signaled once the thread is gone.
    handle: JoinHandle<()>,
}

/// State shared by the exception filter and the dump thread.
struct CrashDumpHandler {
    /// Writes the dump.
    writer: MiniDumpWriter,
    /// Loads the `MiniDumpWriteDump()` with which the dump is written.
    load_write_dump: LoadWriteDumpFn,
    /// Maximum time (in milliseconds) that a crashing thread waits for the dump.
    timeout_ms: u32,
    /// Signaled by the exception filter to have the dump thread write the dump.
    request: Event,
    /// Signaled by the dump thread once it is done with the dump, whether or not it wrote it.
    done: Event,
    /// Whether a crashing thread already requested the dump.
    requested: AtomicBool,
    /// Identifier of the crashing thread.
    faulting_thread_id: AtomicU32,
    /// Exception of the crashing thread.
    exception: AtomicPtr<EXCEPTION_POINTERS>,
    /// Thread that writes the dump.
    dump_thread: OnceLock<DumpThread>,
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

impl CrashDumpHandler {
    /// Creates a handler that writes the dump with `writer` and the `MiniDumpWriteDump()` that
    /// `load_write_dump` loads, and for which a crashing thread waits `timeout_ms` at most. It has
    /// no dump thread and handles no exception until it is started.
    fn new(
        writer: MiniDumpWriter,
        load_write_dump: LoadWriteDumpFn,
        timeout_ms: u32,
    ) -> Result<Self> {
        Ok(Self {
            writer,
            load_write_dump,
            timeout_ms,
            request: Event::new(false)?,
            done: Event::new(true)?,
            requested: AtomicBool::new(false),
            faulting_thread_id: AtomicU32::new(0),
            exception: AtomicPtr::new(ptr::null_mut()),
            dump_thread: OnceLock::new(),
            previous_filter: OnceLock::new(),
        })
    }

    /// Starts the dump thread, then installs the exception filter of the process.
    fn start(&'static self) -> Result<()> {
        let handle: JoinHandle<()> = thread::Builder::new()
            .name(DUMP_THREAD_NAME.to_string())
            .spawn(move || self.serve())
            .map_err(|error| anyhow::anyhow!("failed to start dump thread (error={error})"))?;
        // SAFETY: `handle` owns a valid handle of the dump thread.
        let id: u32 = unsafe { GetThreadId(HANDLE(handle.as_raw_handle())) };
        if self.dump_thread.set(DumpThread { id, handle }).is_err() {
            anyhow::bail!("dump thread is already started");
        }

        // SAFETY: `exception_filter()` can run on any thread at any time.
        let previous_filter: LPTOP_LEVEL_EXCEPTION_FILTER =
            unsafe { SetUnhandledExceptionFilter(Some(exception_filter)) };
        if self.previous_filter.set(previous_filter).is_err() {
            anyhow::bail!("exception filter is already installed");
        }

        Ok(())
    }

    /// Runs the dump thread: waits until a crashing thread requests the dump, then takes a snapshot
    /// of the process and writes the dump from it.
    fn serve(&self) {
        // SAFETY: `self.request` is a valid event handle.
        if unsafe { WaitForSingleObject(self.request.0, INFINITE) } != WAIT_OBJECT_0 {
            return;
        }

        let thread_id: u32 = self.faulting_thread_id.load(Ordering::Acquire);
        let exception: *mut EXCEPTION_POINTERS = self.exception.load(Ordering::Acquire);
        // The process is crashing, so it cannot report errors reliably: if the dump cannot be
        // written, the crash is only reported by the default handler.
        // SAFETY: `GetCurrentProcess()` has no preconditions.
        let _ = Snapshot::capture(unsafe { GetCurrentProcess() }).and_then(|snapshot: Snapshot| {
            self.writer.write_with(
                self.writer.create()?,
                (self.load_write_dump)()?,
                snapshot.as_process(),
                process::id(),
                thread_id,
                exception.addr(),
            )
        });

        // SAFETY: `self.done` is a valid event handle.
        let _ = unsafe { SetEvent(self.done.0) };
    }

    /// Has the dump thread write the dump for `exception`, which the calling thread raised, and
    /// waits until the dump is written.
    fn dump(&self, exception: *const EXCEPTION_POINTERS) {
        let Some(dump_thread) = self.dump_thread.get() else {
            return;
        };

        // SAFETY: `GetCurrentThreadId()` has no preconditions.
        let thread_id: u32 = unsafe { GetCurrentThreadId() };
        // The dump thread cannot wait for itself.
        if thread_id == dump_thread.id {
            return;
        }

        // Only the first exception is dumped.
        if !self.requested.swap(true, Ordering::AcqRel) {
            self.faulting_thread_id.store(thread_id, Ordering::Release);
            self.exception
                .store(exception.cast_mut(), Ordering::Release);
            // SAFETY: `self.request` is a valid event handle.
            if unsafe { SetEvent(self.request.0) }.is_err() {
                return;
            }
        }

        // Threads that crash while the dump is written wait as well, so that none of them ends the
        // process before the dump is complete. Waiting for the dump thread as well returns at once
        // if it is gone, which is the case if the process crashes while it exits.
        let handles: [HANDLE; 2] = [self.done.0, HANDLE(dump_thread.handle.as_raw_handle())];
        // SAFETY: both handles are valid.
        let _ = unsafe { WaitForMultipleObjects(&handles, false, self.timeout_ms) };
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
/// Call this function once, as early as possible after the process starts. Crash dumps are a
/// diagnostic aid, so this function logs a failure to enable them instead of returning it.
///
pub fn install() {
    match try_install(load_minidump_write_dump, DUMP_TIMEOUT_MS) {
        Ok(Some(path)) => info!("install(): crash dumps enabled (path={})", path.display()),
        Ok(None) => {},
        Err(error) => error!("install(): failed to enable crash dumps (error={error})"),
    }
}

/// Enables crash dumps like [`install()`], with the `MiniDumpWriteDump()` that `load_write_dump`
/// loads, and for which a crashing thread waits `timeout_ms` at most. Returns the path of the dump
/// file, or `None` if crash dumps are not enabled.
fn try_install(load_write_dump: LoadWriteDumpFn, timeout_ms: u32) -> Result<Option<PathBuf>> {
    let Some(directory) =
        env::var_os(CRASH_DUMP_DIR_VAR).filter(|directory: &OsString| !directory.is_empty())
    else {
        return Ok(None);
    };

    let handler: CrashDumpHandler = CrashDumpHandler::new(
        MiniDumpWriter::new(Path::new(&directory))?,
        load_write_dump,
        timeout_ms,
    )?;
    let path: PathBuf = handler.writer.path.clone();
    if HANDLER.set(handler).is_err() {
        anyhow::bail!("crash dumps are already enabled");
    }
    let Some(handler) = HANDLER.get() else {
        anyhow::bail!("crash dump handler is missing");
    };
    handler.start()?;

    Ok(Some(path))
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
