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
//! stack in a process that may be corrupted, does almost no work. The dump thread then loads
//! `dbghelp.dll`, which [`install()`] leaves out because loading it would slow down the start of
//! the process, and writes the dump, trying again if other threads change the memory that it reads
//! meanwhile. Finally, the filter hands the exception over to the default handler, so the process
//! still terminates with the exception code, and Windows Error Reporting still records the crash
//! in the Application event log.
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
            HANDLE,
            HMODULE,
            SYSTEMTIME,
            WAIT_OBJECT_0,
        },
        System::{
            Diagnostics::Debug::{
                EXCEPTION_CONTINUE_SEARCH,
                EXCEPTION_POINTERS,
                LPTOP_LEVEL_EXCEPTION_FILTER,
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
            LibraryLoader::{
                GetProcAddress,
                LOAD_LIBRARY_SEARCH_SYSTEM32,
                LoadLibraryExW,
            },
            SystemInformation::GetSystemTime,
            Threading::{
                CreateEventW,
                GetCurrentProcess,
                GetCurrentProcessId,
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
/// the process alive.
const DUMP_TIMEOUT_MS: u32 = 30_000;

/// Maximum number of times that `MiniDumpWriteDump()` is called to write a dump. It reads the
/// memory of the process while other threads of the process may run, and it fails with
/// `ERROR_PARTIAL_COPY` if they change that memory meanwhile, in which case it is called again.
/// Attempts are few, since a crashing thread waits for the dump for [`DUMP_TIMEOUT_MS`] at most.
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
    callback: *const c_void,
) -> BOOL;

/// Writes a minidump of the calling process to a file.
struct MiniDumpWriter {
    /// Path of the dump file.
    path: PathBuf,
}

/// Event object, which the exception filter and the dump thread use to synchronize.
struct Event(HANDLE);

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

    /// Writes a minidump of the calling process to the dump file, which must not exist, creating
    /// the directory of the file if needed. The dump records the exception that `exception` points
    /// to, which the thread `thread_id` raised, unless `exception` is null. If
    /// `MiniDumpWriteDump()` fails with `ERROR_PARTIAL_COPY`, the dump is written again, up to
    /// [`DUMP_ATTEMPTS`] times in all, each time to the emptied file.
    fn write(&self, thread_id: u32, exception: *mut EXCEPTION_POINTERS) -> Result<()> {
        self.write_with(load_minidump_write_dump()?, thread_id, exception)
    }

    /// Writes the dump like [`Self::write()`], with `write_dump` in place of `MiniDumpWriteDump()`.
    fn write_with(
        &self,
        write_dump: MiniDumpWriteDumpFn,
        thread_id: u32,
        exception: *mut EXCEPTION_POINTERS,
    ) -> Result<()> {
        if let Some(directory) = self.path.parent() {
            fs::create_dir_all(directory).map_err(|error| {
                anyhow::anyhow!("failed to create {} (error={error})", directory.display())
            })?;
        }
        let mut file: File = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.path)
            .map_err(|error| {
                anyhow::anyhow!("failed to create {} (error={error})", self.path.display())
            })?;

        let exception_info: MINIDUMP_EXCEPTION_INFORMATION = MINIDUMP_EXCEPTION_INFORMATION {
            ThreadId: thread_id,
            ExceptionPointers: exception,
            // The exception is in the address space of the calling process.
            ClientPointers: BOOL::from(false),
        };
        let exception_info: *const MINIDUMP_EXCEPTION_INFORMATION = if exception.is_null() {
            ptr::null()
        } else {
            &exception_info
        };

        let mut attempt: u32 = 1;
        loop {
            // SAFETY: the process and file handles are valid, and `exception_info` is either null
            // or points to exception information that is valid for the duration of the call.
            let result: ::windows::core::Result<()> = unsafe {
                write_dump(
                    GetCurrentProcess(),
                    GetCurrentProcessId(),
                    HANDLE(file.as_raw_handle()),
                    DUMP_TYPE,
                    exception_info,
                    ptr::null(),
                    ptr::null(),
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

impl CrashDumpHandler {
    /// Creates a handler that writes the dump with `writer`. It has no dump thread and handles no
    /// exception until it is started.
    fn new(writer: MiniDumpWriter) -> Result<Self> {
        Ok(Self {
            writer,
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

    /// Runs the dump thread: waits until a crashing thread requests the dump, then writes it.
    fn serve(&self) {
        // SAFETY: `self.request` is a valid event handle.
        if unsafe { WaitForSingleObject(self.request.0, INFINITE) } != WAIT_OBJECT_0 {
            return;
        }

        let thread_id: u32 = self.faulting_thread_id.load(Ordering::Acquire);
        let exception: *mut EXCEPTION_POINTERS = self.exception.load(Ordering::Acquire);
        // The process is crashing, so it cannot report errors reliably: if the dump cannot be
        // written, the crash is only reported by the default handler.
        let _ = self.writer.write(thread_id, exception);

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
        let _ = unsafe { WaitForMultipleObjects(&handles, false, DUMP_TIMEOUT_MS) };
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
    match try_install() {
        Ok(Some(path)) => info!("install(): crash dumps enabled (path={})", path.display()),
        Ok(None) => {},
        Err(error) => error!("install(): failed to enable crash dumps (error={error})"),
    }
}

/// Enables crash dumps like [`install()`], and returns the path of the dump file, or `None` if
/// crash dumps are not enabled.
fn try_install() -> Result<Option<PathBuf>> {
    let Some(directory) =
        env::var_os(CRASH_DUMP_DIR_VAR).filter(|directory: &OsString| !directory.is_empty())
    else {
        return Ok(None);
    };

    let handler: CrashDumpHandler =
        CrashDumpHandler::new(MiniDumpWriter::new(Path::new(&directory))?)?;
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
