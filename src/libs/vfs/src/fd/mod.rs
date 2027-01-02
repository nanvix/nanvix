// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! VFS file descriptor table and POSIX-compatible FD operations.
//!
//! This module provides the system-wide file descriptor table that maps
//! integer FDs to backend-specific file handles, and POSIX-compatible
//! operations (`open`, `read`, `write`, `lseek`, `fstat`, `close`, `stat`)
//! that route through the FD table.
//!
//! # File Handle Abstraction
//!
//! [`VfsFileHandle`] is an enum that dispatches to concrete filesystem
//! backends. To add a new backend:
//! 1. Add a variant to [`VfsFileHandle`].
//! 2. Implement `read`, `write`, `seek`, and `size` for the new variant.
//! 3. Create the new variant where `vfs_open_anchored()` opens the files of the backend:
//!    [`vfs_open()`], [`vfs_openat()`], and [`vfs_open_resolved()`] all open through it. It opens
//!    the files of local mounts in `open_local_file()`, under the VFS lock.
//! 4. Tell the file system of the new variant in [`vfs_fstatvfs()`].

//==================================================================================================
// Modules
//==================================================================================================

/// File-system statistics of paths and descriptors.
mod statistics;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    devfs::{
        self,
        DevicePath,
    },
    filesystem,
    identifiers::{
        ConsoleInodeId,
        FilesystemDeviceId,
        HostFsInodeId,
        VfsInodeId,
    },
    identity::{
        FileIdentity,
        FileName,
    },
    line_discipline::{
        ConsoleReadOutcome,
        LineDiscipline,
        TerminalSignal,
    },
    mount::MountId,
    path::{
        AnchoredPath,
        ResolvedPath,
    },
    process::{
        current_cwd,
        current_pid,
        root_process_identifier,
        set_current_cwd,
        OpenFile,
        ProcessState,
        Slot,
        VfsEntry,
        DEFAULT_CWD,
        DEFAULT_OPEN_FILES_LIMITS,
        PROCESSES,
        ROOT_CONSOLE_SEEDED,
    },
    pty::{
        self,
        PtyEnd,
        PtySide,
    },
    record_lock,
    shm::SharedMemoryStatus,
    state::VfsState,
};
use ::alloc::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    string::String,
    sync::Arc,
    vec::Vec,
};
use ::config::fds::{
    MAX_INTERNAL_FDS,
    MAX_OPEN_FDS,
};
use ::core::{
    ops::Range,
    sync::atomic::Ordering,
};
use ::fat32::{
    Fat32Error,
    FatNode,
    FAT_EPOCH_SECS,
    MAX_FILE_SIZE,
};
use ::hostfs_api::HostFileId;
use ::spin::Mutex;
use ::sys::{
    error::ErrorCode,
    pm::{
        GroupIdentifier,
        ProcessIdentifier,
        UserIdentifier,
    },
};
use ::sysapi::{
    fcntl::{
        atflags::{
            AT_FDCWD,
            AT_SYMLINK_NOFOLLOW,
        },
        file_access_mode,
        file_control_request,
        file_creation_flags,
        file_status_flags,
    },
    ffi::{
        c_int,
        c_short,
    },
    poll::poll_flags::{
        POLLIN,
        POLLOUT,
        POLLRDNORM,
        POLLWRNORM,
    },
    sys_ioctl::Winsize,
    sys_resource::{
        rlimit,
        RLIMIT_NOFILE,
    },
    sys_stat::{
        file_mode,
        file_type,
        UTIME_NOW,
        UTIME_OMIT,
    },
    sys_types::{
        c_size_t,
        dev_t,
        gid_t,
        ino_t,
        mode_t,
        off_t,
        uid_t,
    },
    termios::Termios,
    time::timespec,
    unistd::{
        file_seek,
        STDERR_FILENO,
        STDIN_FILENO,
        STDOUT_FILENO,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Block size reported in stat results (bytes).
const STAT_BLOCK_SIZE: i64 = 4096;

/// Sector size used for `st_blocks` computation (POSIX convention: 512 bytes).
const STAT_SECTOR_SIZE: u64 = 512;

/// Last Unix second representable by FAT (2107-12-31T23:59:59Z).
const MAX_FAT_TIMESTAMP: i64 = 4_354_819_199;

/// Default file mode creation mask.
const DEFAULT_FILE_CREATION_MASK: mode_t = 0;

/// File permission bits affected by the file mode creation mask.
const FILE_PERMISSION_BITS: mode_t = file_mode::S_IRWXU | file_mode::S_IRWXG | file_mode::S_IRWXO;

/// Access mode and supported status flags retained by an open file description.
const OPEN_STATUS_FLAGS: c_int = file_access_mode::O_ACCMODE
    | file_status_flags::O_APPEND
    | file_status_flags::O_NONBLOCK
    | file_status_flags::O_SYNC;

/// Status flags of an open file description that `F_SETFL` changes.
const SETTABLE_STATUS_FLAGS: c_int = file_status_flags::O_APPEND | file_status_flags::O_NONBLOCK;

/// Internal descriptors, which only the C library takes (see [`vfs_dup_internal`]).
const INTERNAL_FDS: Range<c_int> = MAX_OPEN_FDS..(MAX_OPEN_FDS + MAX_INTERNAL_FDS);

//==================================================================================================
// Global State
//==================================================================================================

/// Shared console device retained independently of process descriptor tables.
static CONSOLE_TERMINAL: Mutex<Option<Arc<Mutex<LineDiscipline>>>> = Mutex::new(None);

/// Assigns the single Nanvix identity to a POSIX stat result.
fn set_root_ownership(buf: &mut ::sysapi::sys_stat::stat) {
    buf.st_uid = UserIdentifier::ROOT.as_usize() as uid_t;
    buf.st_gid = GroupIdentifier::ROOT.as_usize() as gid_t;
}

/// Returns the process-global console terminal, creating it on first use.
fn console_device() -> Arc<Mutex<LineDiscipline>> {
    let mut terminal: spin::MutexGuard<'_, Option<Arc<Mutex<LineDiscipline>>>> =
        CONSOLE_TERMINAL.lock();
    terminal
        .get_or_insert_with(|| Arc::new(Mutex::new(LineDiscipline::default())))
        .clone()
}

/// Access and line-discipline state of a terminal descriptor.
struct TerminalState {
    /// Standard stream identity, if this is a seeded console descriptor.
    stream: Option<ConsoleStream>,
    /// Shared console line discipline.
    terminal: Arc<Mutex<LineDiscipline>>,
    /// Whether reads are permitted.
    readable: bool,
    /// Whether writes are permitted.
    writable: bool,
}

//==================================================================================================
// Public Re-Exports
//==================================================================================================

pub use self::statistics::{
    vfs_fstatvfs,
    vfs_statvfs,
    vfs_statvfs_resolved,
};
pub use crate::{
    descriptor::{
        AccessMode,
        ConsoleHandle,
        ConsoleStream,
        DirectReadHandle,
        DirectoryHandle,
        FdFlags,
        HostFsHandle,
        NullHandle,
        PipeClosure,
        ProcessExitReclaim,
        SharedMemoryHandle,
        SocketHandle,
        TerminalDevice,
        TerminalHandle,
        TtyError,
        VfsFileHandle,
        VfsRoute,
    },
    process::set_current_process,
};

//==================================================================================================
// File Descriptor Table
//==================================================================================================

/// Returns a shared reference to the open file description for `fd` in the current process.
///
/// Indexing is flat: the descriptor number is the slot key directly, so the low console slots
/// (`0`/`1`/`2`) and the descriptors handed out by [`alloc_fd_with_flags`] are looked up the same
/// way. A descriptor with no slot in the current process is rejected. vfsd serves no I/O on console
/// or socket tokens; the I/O methods on [`VfsFileHandle`] reject those handles, so this accessor
/// does not need to special-case them.
pub(crate) fn entry_arc(fd: c_int) -> Result<OpenFile, Fat32Error> {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let state: &ProcessState = procs.get(&current_pid()).ok_or(Fat32Error::InvalidFd)?;
    state
        .slots
        .get(&fd)
        .map(|slot| slot.file.clone())
        .ok_or(Fat32Error::InvalidFd)
}

/// Allocates a new file descriptor for the given handle in the current process, with initial
/// per-descriptor flags and open-file status flags.
///
/// Allocation is flat and lowest-free: the descriptor is the smallest non-negative number not
/// already present in the process's slot table. Console descriptors `0`/`1`/`2` occupy low keys in
/// that same table, so the first `open` in a fresh process returns `3`, and a number freed by
/// `close` is reused before any higher one — matching POSIX.
///
/// The search spans the flat namespace below the soft `RLIMIT_NOFILE`: sockets, files, pipes, and
/// console streams all draw from this single range, with no carved-out sub-range. A socket's
/// application-visible number is therefore the lowest free flat descriptor like any other object,
/// while the `networkd` descriptor that backs it lives in `networkd`'s own space and is invisible
/// here.
///
/// The per-descriptor flags are set on the slot as it is inserted, under the same lock that
/// allocates it, so no `fork` or `exec` can observe the new descriptor without them.
fn alloc_fd_with_flags(
    handle: VfsFileHandle,
    fd_flags: FdFlags,
    status_flags: c_int,
) -> Result<c_int, Fat32Error> {
    alloc_named_fd_with_flags(handle, None, fd_flags, status_flags)
}

/// Allocates a new file descriptor as [`alloc_fd_with_flags()`] does, for a handle that opens the
/// named file whose identity is `file`, if any (see [`crate::identity`]).
fn alloc_named_fd_with_flags(
    handle: VfsFileHandle,
    file: Option<FileIdentity>,
    fd_flags: FdFlags,
    status_flags: c_int,
) -> Result<c_int, Fat32Error> {
    let entry = || Ok(VfsEntry::new(handle, file, status_flags));
    alloc_fd_for(Fat32Error::TooManyOpenFiles, entry, fd_flags)
}

/// Allocates the lowest free descriptor of the current process, as [`alloc_fd_with_flags()`] does,
/// for the open file description that `make` returns. `make` runs with the registry locked, which
/// it must not take, and only once a descriptor is free, so that it may do what only an allocation
/// that succeeds may do: if it fails, no descriptor is allocated.
///
/// # Errors
///
/// - `full`: The process has no free descriptor. `make` does not run then.
/// - Any error of `make`.
pub(crate) fn alloc_fd_for<E>(
    full: E,
    make: impl FnOnce() -> Result<VfsEntry, E>,
    fd_flags: FdFlags,
) -> Result<c_int, E> {
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.entry(current_pid()).or_insert_with(ProcessState::new);
    // Lowest free descriptor below the soft limit on open files.
    let Some(fd) =
        (0..state.descriptor_bound()).find(|candidate| !state.slots.contains_key(candidate))
    else {
        return Err(full);
    };
    let file: OpenFile = Arc::new(Mutex::new(make()?));
    state.slots.insert(fd, Slot::with_fd_flags(file, fd_flags));
    // Allocating a descriptor graduates a lazily-inserted placeholder into an active state: a
    // process holding a real descriptor must never be overwritten by a later fork-clone.
    state.initialized = true;
    // Allocating a descriptor mutates the table; advance the coherence generation.
    state.bump_generation();
    Ok(fd)
}

/// Returns the per-descriptor flags that the `open()` flags `flags` request for a new descriptor.
///
/// `O_CLOEXEC` requests `FD_CLOEXEC` and `O_CLOFORK` requests `FD_CLOFORK`; no other flag affects
/// the descriptor flags.
fn open_fd_flags(flags: c_int) -> FdFlags {
    let mut fd_flags: FdFlags = FdFlags::default();
    fd_flags.set_close_on_exec(flags & file_creation_flags::O_CLOEXEC != 0);
    fd_flags.set_close_on_fork(flags & file_creation_flags::O_CLOFORK != 0);
    fd_flags
}

/// Duplicates the filesystem state of `parent` onto a freshly forked `child`.
///
/// The child inherits a copy of the parent's open file descriptors — sharing the underlying open
/// file descriptions, and therefore file offsets, as POSIX requires — together with a private copy
/// of the parent's current working directory. The child's console descriptors (`0`/`1`/`2`) are
/// cloned like any other slot, so the standard streams the root process was seeded with flow down
/// every fork. A descriptor flagged `FD_CLOFORK` is the one exception: it is dropped in the child
/// rather than cloned, per POSIX close-on-fork semantics.
///
/// `procd` owns process lifecycle: it registers every process with the VFS when the process is
/// created and is the only component permitted to do so. A fork is therefore always cloned from a
/// parent that `procd` has already registered.
///
/// # Errors
///
/// - [`Fat32Error::NotFound`] if `parent` has no recorded state. Because `procd` registers a
///   process before it can ever fork, a missing parent is a lifecycle contract violation rather
///   than a recoverable condition, and the child is left unregistered. The `child` state is
///   examined before the `parent`, so an *active* `child` yields [`Fat32Error::AlreadyExists`]
///   even when `parent` is missing as well.
/// - [`Fat32Error::AlreadyExists`] if `child` already has an *active* recorded state. A forked
///   child must be a fresh process; overwriting an active table would drop its open file
///   descriptions and leak any host-backed remote handles they hold. The caller must reclaim that
///   state first (e.g., via [`vfs_process_exit`]). Activeness — not a descriptor count — is the
///   test: a state is active once it has been seeded, cloned, or has allocated a descriptor, so a
///   process that closed all of its descriptors is still protected. An uninitialized placeholder
///   state — which [`set_current_process`] inserts lazily when the child's first request races
///   ahead of this fork-clone notification — is overwritten in place; any working directory the
///   child set via `chdir` before the notification arrived is preserved rather than reverted to
///   the parent's.
pub fn vfs_fork_clone(
    parent: ProcessIdentifier,
    child: ProcessIdentifier,
) -> Result<(), Fat32Error> {
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    // The child's first request can reach the VFS before procd's fork-clone notification, in which
    // case `set_current_process` has already inserted an uninitialized placeholder state for it.
    // Such a placeholder is safe to overwrite. Refuse only when the existing state is active, since
    // clobbering a real table would orphan any host-backed remote handles its descriptors
    // reference. Activeness — rather than "holds no descriptors" — is the guard, so a seeded state
    // holding only console descriptors and an active state that has closed all of its descriptors
    // are each classified correctly.
    //
    // The placeholder can still carry a working directory: the racing child may have issued a
    // `chdir` before this notification arrived. Capture a directory that differs from the default
    // so the clone below keeps the child's own cwd instead of reverting it to the parent's. An
    // explicit file creation mask is preserved for the same reason, including `umask(0)`. The
    // limits on open files are not: the child gets those of its parent, whose hard limit binds it.
    let mut child_cwd: Option<String> = None;
    let mut child_file_creation_mask: Option<mode_t> = None;
    if let Some(existing) = procs.get(&child) {
        if existing.initialized {
            return Err(Fat32Error::AlreadyExists);
        }
        if existing.cwd != DEFAULT_CWD {
            child_cwd = Some(existing.cwd.clone());
        }
        child_file_creation_mask = existing.file_creation_mask;
    }
    // The parent must already be registered. `procd` registers every process at creation and is the
    // sole authority for doing so, so forking from an unregistered parent is a contract violation:
    // surface it rather than fabricating a default child that would mask the bug.
    let mut child_state: ProcessState = procs.get(&parent).ok_or(Fat32Error::NotFound)?.fork();
    // Honor close-on-fork: a descriptor flagged `FD_CLOFORK` in the parent is not inherited, so
    // drop it from the freshly cloned child table. The standard streams `0`/`1`/`2` are not flagged
    // by default, so they survive the fork.
    let pre_filter_len: usize = child_state.slots.len();
    child_state
        .slots
        .retain(|_fd, slot| !slot.fd_flags.close_on_fork());
    // `retain()` is the only table mutation here, so bump the generation at most once and only when
    // it actually dropped a descriptor.
    if child_state.slots.len() != pre_filter_len {
        child_state.bump_generation();
    }
    // Honor a working directory the child established before the fork-clone notification arrived.
    if let Some(cwd) = child_cwd {
        child_state.cwd = cwd;
    }
    if child_file_creation_mask.is_some() {
        child_state.file_creation_mask = child_file_creation_mask;
    }
    procs.insert(child, child_state);
    Ok(())
}

/// Sets the current process's file mode creation mask and returns the previous mask.
pub fn vfs_umask(mask: mode_t) -> mode_t {
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.entry(current_pid()).or_insert_with(ProcessState::new);
    let previous: mode_t = state
        .file_creation_mask
        .unwrap_or(DEFAULT_FILE_CREATION_MASK);
    state.file_creation_mask = Some(mask & FILE_PERMISSION_BITS);
    previous
}

/// Applies the current process's file mode creation mask to `mode`.
pub fn vfs_apply_umask(mode: mode_t) -> mode_t {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let mask: mode_t = procs
        .get(&current_pid())
        .and_then(|state| state.file_creation_mask)
        .unwrap_or(DEFAULT_FILE_CREATION_MASK);
    mode & !mask
}

/// Gets the soft and hard limits of the current process on `resource`. The VFS keeps the limits on
/// open files (`RLIMIT_NOFILE`) of each process, and allocates its descriptors below the soft one.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `resource` is not `RLIMIT_NOFILE`.
pub fn vfs_getrlimit(resource: c_int) -> Result<rlimit, ErrorCode> {
    if resource != RLIMIT_NOFILE {
        return Err(ErrorCode::InvalidArgument);
    }
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    Ok(procs
        .get(&current_pid())
        .map_or(DEFAULT_OPEN_FILES_LIMITS, |state| state.open_files_limits))
}

/// Sets the soft and hard limits of the current process on `resource` (see [`vfs_getrlimit()`]).
/// Either limit may be lowered, also below descriptors that are open, which stay usable, and the
/// soft limit may be raised up to the hard limit, which cannot be raised.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `resource` is not `RLIMIT_NOFILE`, or the soft limit in
///   `limits` exceeds its hard limit.
/// - [`ErrorCode::OperationNotPermitted`]: the hard limit in `limits` exceeds the current one.
pub fn vfs_setrlimit(resource: c_int, limits: rlimit) -> Result<(), ErrorCode> {
    if resource != RLIMIT_NOFILE || limits.rlim_cur > limits.rlim_max {
        return Err(ErrorCode::InvalidArgument);
    }
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.entry(current_pid()).or_insert_with(ProcessState::new);
    if limits.rlim_max > state.open_files_limits.rlim_max {
        return Err(ErrorCode::OperationNotPermitted);
    }
    state.open_files_limits = limits;
    Ok(())
}

/// Seeds the root process's standard console descriptors (`0`/`1`/`2`) and marks its state active.
///
/// The root process is the one process not born from a fork: the kernel spawns it directly, so it
/// never receives its standard streams through [`vfs_fork_clone`] the way every other process does.
/// This installs a [`ConsoleHandle`] for stdin, stdout, and stderr into `pid`'s descriptor table so
/// that vfsd becomes the authoritative bookkeeper of those slots and forks propagate them onward.
///
/// The console slots are inert routing tokens: vfsd serves no I/O on them, but it is the authority
/// that tells libposix to route console `read`/`write` to the kernel. They occupy descriptors
/// `0`/`1`/`2` in the flat table, so the lowest-free [`alloc_fd_with_flags`] hands the first `open`
/// descriptor `3`.
///
/// The call is idempotent and root-only. vfsd may invoke it both on regular syscall dispatch and
/// when a fork-clone notification names a parent; non-root pids are ignored without consuming the
/// one-shot latch, so a forked child whose first request races ahead of its clone remains an
/// overwritable placeholder. A child receives `0`/`1`/`2` only through [`vfs_fork_clone`].
pub fn vfs_seed_root_console(pid: ProcessIdentifier) {
    if pid != root_process_identifier() {
        return;
    }
    // One-shot: only the root's first call has any effect. Every later root call observes the flag
    // already set and returns immediately.
    if ROOT_CONSOLE_SEEDED.swap(true, Ordering::Relaxed) {
        return;
    }
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.entry(pid).or_insert_with(ProcessState::new);
    state.has_controlling_terminal = true;
    // The three standard streams share one terminal device, so they reference a single shared
    // terminal-state object. A `tcsetattr` through any of them is therefore visible through the
    // others, and the shared object flows down every `fork`/`dup` with the descriptor slots.
    let terminal: Arc<Mutex<LineDiscipline>> = console_device();
    for (fd, stream) in [
        (STDIN_FILENO, ConsoleStream::Stdin),
        (STDOUT_FILENO, ConsoleStream::Stdout),
        (STDERR_FILENO, ConsoleStream::Stderr),
    ] {
        let handle: VfsFileHandle =
            VfsFileHandle::Console(ConsoleHandle::with_terminal(stream, terminal.clone()));
        let file: OpenFile = Arc::new(Mutex::new(VfsEntry::new(handle, None, 0)));
        state.slots.insert(fd, Slot::new(file));
    }
    // The root is now a real, active process: its state must never be mistaken for an overwritable
    // placeholder. (The root is never the target of a fork-clone, but marking it keeps the
    // placeholder/active invariant uniform across every code path.)
    state.initialized = true;
    state.bump_generation();
}

/// Detaches a process from the system controlling terminal.
pub fn vfs_detach_controlling_terminal(pid: ProcessIdentifier) {
    if let Some(state) = PROCESSES.lock().get_mut(&pid) {
        state.has_controlling_terminal = false;
    }
}

/// Reclaims the per-process filesystem state of a terminated process.
///
/// Drops `pid`'s recorded state, releasing its references to the open file descriptions it held.
/// This keeps the last-reference accounting correct for surviving siblings that still share those
/// descriptions, and prevents the per-process table from growing without bound. Reclaiming an
/// unknown `pid` is a no-op.
///
/// Returns the resources the daemon must act on: the remote file descriptors of any host-backed
/// open file descriptions for which `pid` held the final reference (which it must close on hostfsd,
/// because the process is gone and can no longer close them itself), the `networkd` descriptors of
/// any socket slots for which `pid` held the final reference (which it must close on `networkd` for
/// the same reason), and the pipe ends whose reference count reached zero (so the daemon can fire
/// EOF/`EPIPE` wakeups for any suspended counterparts). Descriptions still shared with a surviving
/// process are not returned.
#[must_use = "the returned hostfs and socket fds must be closed and pipe closures must trigger \
              wakeups"]
pub fn vfs_process_exit(pid: ProcessIdentifier) -> ProcessExitReclaim {
    // Detach the process's state while holding the registry lock, but defer dropping it until the
    // lock is released. Dropping an open file description may run backend teardown; deferring keeps
    // the registry lock from ever nesting with backend locks, matching `vfs_close`.
    let removed: Option<ProcessState> = {
        let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
            PROCESSES.lock();
        procs.remove(&pid)
    };
    let Some(state) = removed else {
        return ProcessExitReclaim {
            orphaned_hostfs_fds: Vec::new(),
            orphaned_socket_fds: Vec::new(),
            pipe_closures: Vec::new(),
            pty_channels: Vec::new(),
        };
    };
    reclaim_detached_slots(state.slots.into_values().collect())
}

/// Applies close-on-exec to a process's descriptor table when it replaces its image.
///
/// Walks `pid`'s slot table and drops every descriptor whose per-descriptor flags carry
/// `FD_CLOEXEC`, leaving the surviving descriptors at their original numbers. Each dropped slot
/// runs the same last-reference accounting as [`vfs_process_exit`]: a host-backed description for
/// which `pid` held the final reference is surfaced for closing on hostfsd, a socket slot for which
/// `pid` held the final reference is surfaced for closing on `networkd`, and a pipe end whose
/// reference count reaches zero is surfaced so the daemon can fire the EOF/`EPIPE` wakeup for any
/// suspended counterpart. Descriptions still shared with a surviving descriptor — in this process
/// (for example a non-`FD_CLOEXEC` `dup` sibling) or another (a forked relative) — are not
/// reclaimed.
///
/// The table generation is bumped once when at least one descriptor is dropped, so the new image's
/// resolution cache (rebuilt after this returns) observes the post-close-on-exec table rather than
/// the pre-exec one. Unlike [`vfs_process_exit`], the process itself is retained: only its
/// close-on-exec descriptors are removed. Applying close-on-exec to an unknown `pid`, or to one
/// with no `FD_CLOEXEC` descriptor, is a no-op that reclaims nothing. As [`vfs_close`] does, this
/// reports the dropped descriptors of a process that locks records (see
/// [`record_lock::take_closed()`]).
///
/// The barrier in the process manager daemon guarantees this runs before the new image issues any
/// descriptor operation, so a descriptor flagged `FD_CLOEXEC` is provably gone before the new image
/// can observe it.
#[must_use = "the returned hostfs and socket fds must be closed and pipe closures must trigger \
              wakeups"]
pub fn vfs_exec_cloexec(pid: ProcessIdentifier) -> ProcessExitReclaim {
    // Detach the close-on-exec slots while holding the registry lock, but defer dropping the open
    // file descriptions they hold until the lock is released. Dropping a description may run
    // backend teardown; deferring keeps the registry lock from ever nesting with backend locks,
    // matching `vfs_close` and `vfs_process_exit`.
    let (removed_slots, record_locks): (Vec<(c_int, Slot)>, bool) = {
        let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
            PROCESSES.lock();
        let Some(state) = procs.get_mut(&pid) else {
            return ProcessExitReclaim {
                orphaned_hostfs_fds: Vec::new(),
                orphaned_socket_fds: Vec::new(),
                pipe_closures: Vec::new(),
                pty_channels: Vec::new(),
            };
        };
        // Identify the close-on-exec descriptors first, then remove them. Collecting the numbers up
        // front avoids mutating the map while iterating it.
        let cloexec_fds: Vec<c_int> = state
            .slots
            .iter()
            .filter(|(_, slot)| slot.fd_flags.close_on_exec())
            .map(|(fd, _)| *fd)
            .collect();
        if cloexec_fds.is_empty() {
            return ProcessExitReclaim {
                orphaned_hostfs_fds: Vec::new(),
                orphaned_socket_fds: Vec::new(),
                pipe_closures: Vec::new(),
                pty_channels: Vec::new(),
            };
        }
        let mut removed: Vec<(c_int, Slot)> = Vec::with_capacity(cloexec_fds.len());
        for fd in cloexec_fds {
            if let Some(slot) = state.slots.remove(&fd) {
                removed.push((fd, slot));
            }
        }
        // The removals are the only table mutation here, so bump the generation exactly once now
        // that at least one descriptor was dropped.
        state.bump_generation();
        (removed, state.record_locks)
    };
    if record_locks {
        // The internal descriptors of the C library give up no record lock of the process.
        for (fd, slot) in removed_slots.iter().filter(|(fd, _)| !is_internal_fd(*fd)) {
            record_lock::closed(pid, *fd, &slot.file);
        }
    }
    reclaim_detached_slots(removed_slots.into_iter().map(|(_, slot)| slot).collect())
}

/// Collects the resources to reclaim for slots detached from a process's descriptor table.
///
/// This is the last-reference accounting shared by [`vfs_process_exit`] and [`vfs_exec_cloexec`].
/// An open file description is reclaimed once, and only when the detached slots hold all of its
/// references: no surviving descriptor — in this or any other process — still shares it, so its
/// lock is uncontended. Each slot, and the description it holds, is dropped here, and dropping may
/// run backend teardown, so the caller must have released the registry lock.
///
/// # Parameters
///
/// - `removed_slots`: Slots detached from a process's descriptor table.
///
/// # Returns
///
/// The remote descriptors of host-backed descriptions to close on hostfsd, the `networkd`
/// descriptors of sockets to close on `networkd`, the pipe ends whose reference count reached
/// zero, and a wait channel of each pseudo-terminal pair that lost an end.
fn reclaim_detached_slots(removed_slots: Vec<Slot>) -> ProcessExitReclaim {
    let mut removed_ref_counts: BTreeMap<*const Mutex<VfsEntry>, usize> = BTreeMap::new();
    for slot in &removed_slots {
        let file_id: *const Mutex<VfsEntry> = Arc::as_ptr(&slot.file);
        *removed_ref_counts.entry(file_id).or_insert(0) += 1;
    }
    let mut orphaned: Vec<i32> = Vec::new();
    let mut orphaned_sockets: Vec<i32> = Vec::new();
    let mut seen_files: BTreeSet<*const Mutex<VfsEntry>> = BTreeSet::new();
    let mut pipe_closures: Vec<PipeClosure> = Vec::new();
    let mut pty_channels: Vec<u64> = Vec::new();
    for slot in removed_slots {
        let file_id: *const Mutex<VfsEntry> = Arc::as_ptr(&slot.file);
        let removed_refs: usize = *removed_ref_counts.get(&file_id).unwrap_or(&0);
        if !seen_files.insert(file_id) || Arc::strong_count(&slot.file) != removed_refs {
            continue;
        }
        match &slot.file.lock().handle {
            VfsFileHandle::HostFs(h) => orphaned.push(h.remote_fd()),
            VfsFileHandle::Pipe(end) => pipe_closures.push(PipeClosure {
                pipe_id: end.pipe_id(),
                was_write: end.is_write(),
            }),
            // The callers parked on the pair must observe that it lost an end.
            VfsFileHandle::Pty(end) => pty_channels.push(end.read_channel()),
            // A console token holds no external resource, so it contributes nothing to reclaim.
            VfsFileHandle::Console(_) => {},
            // A socket token holds the `networkd` descriptor: as the final reference, the endpoint
            // must be closed on `networkd` so it does not leak. This arm must stay distinct so a
            // socket is never mistaken for a hostfs or pipe handle.
            VfsFileHandle::Socket(h) => orphaned_sockets.push(h.remote_fd()),
            _ => {},
        }
        // `slot` — and the open file description it holds — is dropped here, after the registry lock
        // has been released; a pipe end's `Drop` decrements its reader/writer count as part of that.
    }
    ProcessExitReclaim {
        orphaned_hostfs_fds: orphaned,
        orphaned_socket_fds: orphaned_sockets,
        pipe_closures,
        pty_channels,
    }
}

/// Reports whether `fd` is the last descriptor referencing its open file description.
///
/// Returns `true` if closing `fd` in the current process would drop the final reference to the
/// underlying open file description (so a host-backed close must be forwarded to hostfsd), and
/// `false` if other descriptors — for example in a forked child — still share it, or if `fd` is
/// invalid. This does not modify the descriptor table.
pub fn vfs_hostfs_is_last_ref(fd: c_int) -> bool {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let Some(state) = procs.get(&current_pid()) else {
        return false;
    };
    match state.slots.get(&fd) {
        // The table holds exactly one reference, so a strong count of one means no other descriptor
        // shares this open file description.
        Some(slot) => Arc::strong_count(&slot.file) == 1,
        None => false,
    }
}

/// Reports whether closing `fd` would drop the final reference to a pipe end.
///
/// Returns `true` when `fd` refers to a pipe end and the current process holds the only descriptor
/// for that end's open file description, so closing it (or the owning process exiting) decrements
/// the pipe's reader/writer count to zero. Returns `false` when other descriptors still share the
/// end (for example in a forked child), when `fd` is not a pipe, or when `fd` is invalid. This does
/// not modify the descriptor table.
pub fn vfs_pipe_is_last_ref(fd: c_int) -> bool {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let Some(state) = procs.get(&current_pid()) else {
        return false;
    };
    match state.slots.get(&fd) {
        Some(slot) => {
            // Must be a pipe and the sole reference for closing to drive the count to zero.
            Arc::strong_count(&slot.file) == 1
                && matches!(&slot.file.lock().handle, VfsFileHandle::Pipe(_))
        },
        None => false,
    }
}

//==================================================================================================
// HostFs FD Helpers
//==================================================================================================

/// Allocates a VFS file descriptor for a host filesystem handle.
///
/// This is called by vfsd after receiving a successful OPEN response from hostfsd.
/// The returned FD is handed back to the user process.
///
/// `open_flags` are the flags the caller passed to `open`. The access mode, `O_APPEND`,
/// `O_NONBLOCK`, and advisory synchronization flags are recorded in the open file description, as
/// for a local open, so `F_GETFL` and duplicates of the descriptor observe the access the host file
/// was opened with, and vfsd sends the writes of an `O_APPEND` descriptor without an offset, for
/// hostfsd to append them. `O_CLOEXEC` and `O_CLOFORK` set `FD_CLOEXEC` and `FD_CLOFORK` on the new
/// descriptor as its slot is allocated, so no `fork` or `exec` can observe the descriptor without
/// them.
pub fn vfs_alloc_hostfs(
    remote_fd: i32,
    is_dir: bool,
    path: Option<String>,
    open_flags: c_int,
) -> Result<c_int, Fat32Error> {
    vfs_alloc_hostfs_with_id(remote_fd, is_dir, path, None, open_flags)
}

/// Allocates a VFS file descriptor for a host filesystem handle as [`vfs_alloc_hostfs()`] does, for
/// the host file that hostfsd identifies by `id`, if it could: the `flock()` locks know the file by
/// it (see [`crate::flock`]).
pub fn vfs_alloc_hostfs_with_id(
    remote_fd: i32,
    is_dir: bool,
    path: Option<String>,
    id: Option<HostFileId>,
    open_flags: c_int,
) -> Result<c_int, Fat32Error> {
    let handle: VfsFileHandle =
        VfsFileHandle::HostFs(HostFsHandle::new(remote_fd, is_dir, path, id));
    let status_flags: c_int = open_flags & OPEN_STATUS_FLAGS;
    alloc_fd_with_flags(handle, open_fd_flags(open_flags), status_flags)
}

/// Returns the remote FD for a HostFs file descriptor, or `None` if the FD
/// is not backed by hostfs.
pub fn vfs_hostfs_remote_fd(fd: c_int) -> Option<i32> {
    let file: OpenFile = entry_arc(fd).ok()?;
    let guard = file.lock();
    guard.handle.hostfs_remote_fd()
}

/// Returns `true` if the given FD is backed by the host filesystem.
pub fn is_hostfs_fd(fd: c_int) -> bool {
    vfs_hostfs_remote_fd(fd).is_some()
}

/// Returns the current directory iteration cursor for a hostfs directory FD.
///
/// Returns `None` if the FD is not a hostfs directory handle (including hostfs
/// regular files), so callers can use this to distinguish hostfs directories from
/// hostfs files.
pub fn vfs_hostfs_readdir_offset(fd: c_int) -> Option<u32> {
    let file: OpenFile = entry_arc(fd).ok()?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::HostFs(h) if h.is_dir() => Some(h.readdir_offset()),
        _ => None,
    }
}

/// Updates the directory iteration cursor for a hostfs directory FD.
///
/// Returns `true` if the FD is a hostfs directory handle and the cursor was updated.
/// The cursor is left untouched for non-directory hostfs handles (regular files).
pub fn vfs_hostfs_set_readdir_offset(fd: c_int, offset: u32) -> bool {
    let Ok(file) = entry_arc(fd) else {
        return false;
    };
    let mut guard = file.lock();
    match &mut guard.handle {
        VfsFileHandle::HostFs(h) if h.is_dir() => {
            h.set_readdir_offset(offset);
            true
        },
        _ => false,
    }
}

//==================================================================================================
// Socket FD Helpers
//==================================================================================================

/// Allocates a flat descriptor slot for a socket endpoint that `networkd` already created.
///
/// This is the second step of socket creation: once `networkd` returns the endpoint's remote
/// descriptor, libposix asks vfsd to bind it to a flat slot via this function. The returned
/// descriptor is the lowest free flat number — the same allocation every other object goes through
/// — and the slot holds a [`SocketHandle`] so vfsd owns the socket's per-descriptor flags and its
/// place in `fork`/`exec`/`close` accounting. Socket I/O still flows directly to `networkd`, keyed
/// off `remote_fd`.
pub fn vfs_register_socket(remote_fd: i32) -> Result<c_int, Fat32Error> {
    vfs_register_socket_with_flags(remote_fd, FdFlags::default(), 0)
}

/// Allocates a flat descriptor slot for a socket endpoint, with initial descriptor and status
/// flags.
///
/// This is [`vfs_register_socket`] for a socket whose creation requested flags: the slot is born
/// with the per-descriptor flags `fd_flags` (`FD_CLOEXEC`, `FD_CLOFORK`), and its open file
/// description with the status flags `status_flags` (`O_NONBLOCK`). Both are in place when the slot
/// is allocated, so no `fork` or `exec` can observe the descriptor without them. This is the
/// atomicity that `SOCK_CLOEXEC`, `SOCK_CLOFORK`, and `SOCK_NONBLOCK` require.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidArgument`] if `status_flags` has a bit other than `O_NONBLOCK` set,
/// and [`Fat32Error::TooManyOpenFiles`] if the descriptor table is full.
pub fn vfs_register_socket_with_flags(
    remote_fd: i32,
    fd_flags: FdFlags,
    status_flags: c_int,
) -> Result<c_int, Fat32Error> {
    if status_flags & !file_status_flags::O_NONBLOCK != 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    alloc_fd_with_flags(VfsFileHandle::Socket(SocketHandle::new(remote_fd)), fd_flags, status_flags)
}

/// Returns the `networkd` descriptor backing a socket file descriptor, or `None` if `fd` is not a
/// socket slot in the current process.
///
/// vfsd uses this to forward a last-reference socket close to `networkd`, the socket analogue of
/// [`vfs_hostfs_remote_fd`].
pub fn vfs_socket_remote_fd(fd: c_int) -> Option<i32> {
    let file: OpenFile = entry_arc(fd).ok()?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Socket(h) => Some(h.remote_fd()),
        _ => None,
    }
}

/// Reports whether closing `fd` would drop the final reference to a socket endpoint.
///
/// Returns `true` when `fd` refers to a socket slot and the current process holds the only
/// descriptor for that endpoint's open file description, so closing it (or the owning process
/// exiting) must close the `networkd` endpoint. Returns `false` when other descriptors still share
/// it (for example in a forked child), when `fd` is not a socket, or when `fd` is invalid. This
/// does not modify the descriptor table.
pub fn vfs_socket_is_last_ref(fd: c_int) -> bool {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let Some(state) = procs.get(&current_pid()) else {
        return false;
    };
    match state.slots.get(&fd) {
        Some(slot) => {
            // Must be a socket and the sole reference for closing to release the endpoint.
            Arc::strong_count(&slot.file) == 1
                && matches!(&slot.file.lock().handle, VfsFileHandle::Socket(_))
        },
        None => false,
    }
}

//==================================================================================================
// Pipe FD Helpers
//==================================================================================================

/// Re-exported pipe outcome types so the daemon can match on them without importing
/// [`crate::pipe`] directly.
pub use crate::pipe::{
    PipeReadOutcome,
    PipeWriteOutcome,
};

/// Creates a pipe and allocates its read and write file descriptors in the current process.
///
/// Returns `(read_fd, write_fd)`. The two descriptors share a single pipe buffer with the reader
/// and writer counts both initialized to one.
///
/// # Errors
///
/// Returns [`Fat32Error::TooManyOpenFiles`] when the descriptor table cannot accommodate both ends.
/// If only the read end could be allocated, it is released before returning so that no half-open
/// pipe is left behind.
pub fn vfs_pipe() -> Result<(c_int, c_int), Fat32Error> {
    vfs_pipe_with_flags(FdFlags::default(), 0)
}

/// Creates a pipe whose descriptors and open file descriptions have initial flags.
///
/// This is [`vfs_pipe`] for a pipe whose creation requested flags (`pipe2()`): both descriptors are
/// born with the per-descriptor flags `fd_flags` (`FD_CLOEXEC`, `FD_CLOFORK`), and both open file
/// descriptions with the status flags `status_flags` (`O_NONBLOCK`). Each descriptor has its flags
/// when its slot is allocated, under the lock that allocates it, so no `fork` or `exec` can observe
/// either descriptor without them.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidArgument`] if `status_flags` has a bit other than `O_NONBLOCK` set,
/// and [`Fat32Error::TooManyOpenFiles`] when the descriptor table cannot accommodate both ends. If
/// only the read end could be allocated, it is released before returning so that no half-open pipe
/// is left behind.
pub fn vfs_pipe_with_flags(
    fd_flags: FdFlags,
    status_flags: c_int,
) -> Result<(c_int, c_int), Fat32Error> {
    if status_flags & !file_status_flags::O_NONBLOCK != 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    let (read_end, write_end): (crate::pipe::PipeEnd, crate::pipe::PipeEnd) =
        crate::pipe::PipeEnd::new_pair();
    let read_fd: c_int =
        alloc_fd_with_flags(VfsFileHandle::Pipe(read_end), fd_flags, status_flags)?;
    match alloc_fd_with_flags(VfsFileHandle::Pipe(write_end), fd_flags, status_flags) {
        Ok(write_fd) => Ok((read_fd, write_fd)),
        Err(e) => {
            // Releasing the read end drops its `PipeEnd`, decrementing the reader count; the write
            // end was already dropped when `alloc_fd_with_flags` consumed and failed on it. No
            // half-open pipe survives.
            let _ = vfs_close(read_fd);
            Err(e)
        },
    }
}

/// Returns a pipe descriptor's identity and direction, or `None` if `fd` is not a pipe.
///
/// The returned tuple is `(pipe_id, is_write)`. vfsd uses `pipe_id` to key its blocked-request
/// queues and `is_write` to enforce I/O direction.
pub fn vfs_pipe_id(fd: c_int) -> Option<(u64, bool)> {
    let file: OpenFile = entry_arc(fd).ok()?;
    let guard = file.lock();
    let end: &crate::pipe::PipeEnd = guard.handle.pipe_end()?;
    Some((end.pipe_id(), end.is_write()))
}

/// Attempts a non-blocking read from a pipe read end.
///
/// On [`PipeReadOutcome::Read(n)`](PipeReadOutcome::Read), `n` bytes of space were freed, so vfsd
/// must try to revive a suspended writer.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] if `fd` is not a pipe or if it is the write end (reading the
/// write end is rejected, mirroring `EBADF`).
pub fn vfs_pipe_read(fd: c_int, buf: &mut [u8]) -> Result<PipeReadOutcome, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let guard = file.lock();
    let end: &crate::pipe::PipeEnd = guard.handle.pipe_end().ok_or(Fat32Error::InvalidFd)?;
    end.read(buf).map_err(|_| Fat32Error::InvalidFd)
}

/// Non-destructively copies bytes from a pipe read end, or from a pseudo-terminal, into `buf`.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] if `fd` is neither a pipe nor a pseudo-terminal, or if it is
/// the write end of a pipe, and the errors of [`PtyEnd::peek()`] on a pseudo-terminal.
pub fn vfs_pipe_peek(fd: c_int, buf: &mut [u8]) -> Result<PipeReadOutcome, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Pipe(end) => end.peek(buf).map_err(|_| Fat32Error::InvalidFd),
        VfsFileHandle::Pty(end) => end.peek(buf),
        _ => Err(Fat32Error::InvalidFd),
    }
}

/// Removes up to `count` bytes from the front of a pipe read end, or of the input that a read of a
/// pseudo-terminal takes. On the slave of a pseudo-terminal, removing zero bytes removes the
/// end-of-file that [`vfs_pipe_peek()`] reported, if any, which a `VEOF` on an empty line queued.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] if `fd` is neither a pipe nor a pseudo-terminal open for
/// reading, or if it is the write end of a pipe.
pub fn vfs_pipe_consume(fd: c_int, count: usize) -> Result<usize, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Pipe(end) => end.consume(count).map_err(|_| Fat32Error::InvalidFd),
        VfsFileHandle::Pty(end) => end.consume(count),
        _ => Err(Fat32Error::InvalidFd),
    }
}

/// Attempts a non-blocking write to a pipe write end, honoring `PIPE_BUF` atomicity, or to a
/// pseudo-terminal, which accepts the bytes that fit.
///
/// On [`PipeWriteOutcome::Wrote(n)`](PipeWriteOutcome::Wrote), `n` bytes became available, so vfsd
/// must try to revive a suspended reader.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] if `fd` is neither a pipe nor a pseudo-terminal, or if it is
/// the read end of a pipe (writing the read end is rejected, mirroring `EBADF`), and the errors of
/// [`PtyEnd::write()`] on a pseudo-terminal.
pub fn vfs_pipe_write(fd: c_int, buf: &[u8]) -> Result<PipeWriteOutcome, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Pipe(end) => end.write(buf).map_err(|_| Fat32Error::InvalidFd),
        VfsFileHandle::Pty(end) => end.write(buf),
        _ => Err(Fat32Error::InvalidFd),
    }
}

/// Returns the wait channels of a pseudo-terminal descriptor, or `None` if `fd` is not one.
///
/// The returned tuple is `(read_channel, write_channel)`: the channels of the queue that a read of
/// the descriptor takes from and of the queue that a write to it adds to (see [`crate::pty`]).
/// vfsd parks the readers and the writers of the descriptor on them, as it parks those of a pipe on
/// the identity of the pipe.
pub fn vfs_pty_channels(fd: c_int) -> Option<(u64, u64)> {
    let file: OpenFile = entry_arc(fd).ok()?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Pty(end) => Some((end.read_channel(), end.write_channel())),
        _ => None,
    }
}

/// Returns the open file status flags for `fd` (as reported by `fcntl(F_GETFL)`).
///
/// Returns `0` if `fd` is invalid, which is harmless: callers consult this only to decide whether
/// `O_NONBLOCK` is set, and a missing descriptor will fail the surrounding operation anyway.
pub fn vfs_get_status_flags(fd: c_int) -> c_int {
    match entry_arc(fd) {
        Ok(file) => file.lock().status_flags,
        Err(_) => 0,
    }
}

//==================================================================================================
// Per-Descriptor Flag Helpers
//==================================================================================================

/// Returns the per-descriptor flags (`FD_CLOEXEC`/`FD_CLOFORK`) recorded for `fd` in the current
/// process, or `None` if `fd` is invalid or refers to no open descriptor.
///
/// These are distinct from the open file status flags read by [`vfs_get_status_flags`]: they are
/// stored per descriptor, so descriptors that share one open file description through `dup` or
/// `fork` report them independently.
pub fn vfs_get_fd_flags(fd: c_int) -> Option<FdFlags> {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let state: &ProcessState = procs.get(&current_pid())?;
    Some(state.slots.get(&fd)?.fd_flags)
}

/// Sets the per-descriptor flags (`FD_CLOEXEC`/`FD_CLOFORK`) for `fd` in the current process.
///
/// Returns [`Fat32Error::InvalidFd`] if `fd` is invalid or refers to no open descriptor. Because the
/// flags are stored per descriptor, updating one descriptor does not affect another that shares the
/// same open file description.
pub fn vfs_set_fd_flags(fd: c_int, flags: FdFlags) -> Result<(), Fat32Error> {
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.get_mut(&current_pid()).ok_or(Fat32Error::InvalidFd)?;
    {
        let slot: &mut Slot = state.slots.get_mut(&fd).ok_or(Fat32Error::InvalidFd)?;
        slot.fd_flags = flags;
    }
    // Changing a descriptor's flags mutates the table; advance the coherence generation.
    state.bump_generation();
    Ok(())
}

//==================================================================================================
// Coherence Generation
//==================================================================================================

/// Returns the current descriptor-table generation of the process the VFS is operating on behalf of,
/// or `0` if it has no recorded state yet.
///
/// vfsd returns this value with descriptor-allocating responses (e.g. `openat`) so that libposix can
/// stamp each cache entry with the generation it was learned at. The counter is advanced by every
/// table-mutating operation, so a stale entry can later be recognized by comparing its stored
/// generation against this one.
pub fn vfs_current_generation() -> u64 {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    procs
        .get(&current_pid())
        .map(|state| state.generation)
        .unwrap_or(0)
}

//==================================================================================================
// Path Routing
//==================================================================================================

/// Returns `true` if the given path is handled by the VFS.
///
/// An empty path, or one that contains a NUL byte, is never handled. Otherwise, the VFS handles
/// every path of the synthetic device namespace, and every path that names an existing VFS entry or
/// whose parent does. An entry exists if the VFS can get its metadata, including the synthetic
/// metadata of device paths and of mount points. The parent is taken from the path as spelled,
/// before it is resolved: it is the prefix up to the last slash (`/` for a top-level path), or the
/// working directory if there is no slash. Hence `/mnt/new/` is handled only if `/mnt/new` exists,
/// and a missing top-level path such as `/new` only if a file system is mounted at `/`.
pub fn is_vfs_path(path: &str) -> bool {
    let path = match AnchoredPath::new(AT_FDCWD, String::from(path)) {
        Ok(path) => path,
        Err(_) => return false,
    };
    if devfs::owns(path.clone()).unwrap_or(false) || path_exists(path.clone()) {
        return true;
    }
    let parent: &str = match path.path().rfind('/') {
        Some(0) => "/",
        Some(pos) => &path.path()[..pos],
        None => ".",
    };
    AnchoredPath::new(path.dirfd(), String::from(parent)).is_ok_and(path_exists)
}

/// Returns whether an anchored path names an existing VFS entry, that is, whether the VFS can get
/// its metadata.
fn path_exists(path: AnchoredPath) -> bool {
    filesystem::VfsResolvedPath::new(path).is_ok_and(|path| filesystem::stat(&path).is_ok())
}

/// Resolves a flat descriptor to its backend route and the descriptor that backend expects.
///
/// This is the authoritative answer libposix consults on a resolution-cache miss once numbers stop
/// encoding their backend. The route follows the slot's handle: a console token reports
/// [`VfsRoute::Console`] and the stream number it stands for, a socket token reports
/// [`VfsRoute::Socket`] and its `networkd` descriptor, and every vfsd-served handle reports
/// [`VfsRoute::Vfs`] addressed by the raw descriptor. Returns `None` if the current process holds no
/// slot for `fd`.
pub fn vfs_resolve(fd: c_int) -> Option<(VfsRoute, c_int)> {
    // Clone the shared open file description out from under the registry lock, then inspect its
    // handle without nesting the registry lock under the per-entry lock.
    let file: OpenFile = {
        let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
            PROCESSES.lock();
        procs.get(&current_pid())?.slots.get(&fd)?.file.clone()
    };
    let guard = file.lock();
    let resolution: (VfsRoute, c_int) = match &guard.handle {
        VfsFileHandle::Console(h) => (
            VfsRoute::Console,
            match h.stream() {
                ConsoleStream::Stdin => STDIN_FILENO,
                ConsoleStream::Stdout => STDOUT_FILENO,
                ConsoleStream::Stderr => STDERR_FILENO,
            },
        ),
        VfsFileHandle::Socket(h) => (VfsRoute::Socket, h.remote_fd()),
        VfsFileHandle::Terminal(_) => (VfsRoute::Terminal, fd),
        VfsFileHandle::Pty(_) => (VfsRoute::Pty, fd),
        // Every other handle is served by vfsd, addressed by the raw descriptor.
        VfsFileHandle::Fat32(_)
        | VfsFileHandle::Fat32ReadOnly(_)
        | VfsFileHandle::DirectRead(_)
        | VfsFileHandle::Directory(_)
        | VfsFileHandle::HostFs(_)
        | VfsFileHandle::Null(_)
        | VfsFileHandle::Pipe(_)
        | VfsFileHandle::SharedMemory(_) => (VfsRoute::Vfs, fd),
    };
    Some(resolution)
}

/// Returns the events that can complete immediately on `fd` without performing I/O.
pub fn vfs_poll(fd: c_int, events: c_short) -> Result<c_short, Fat32Error> {
    const READ_EVENTS: c_short = POLLIN | POLLRDNORM;
    const WRITE_EVENTS: c_short = POLLOUT | POLLWRNORM;

    let file: OpenFile = entry_arc(fd)?;
    let (stream, terminal): (ConsoleStream, Arc<Mutex<LineDiscipline>>) = {
        let guard = file.lock();
        match &guard.handle {
            VfsFileHandle::Console(handle) => (handle.stream(), handle.terminal().clone()),
            VfsFileHandle::Fat32(_)
            | VfsFileHandle::Fat32ReadOnly(_)
            | VfsFileHandle::DirectRead(_)
            | VfsFileHandle::HostFs(_)
            | VfsFileHandle::SharedMemory(_) => return Ok(events & (READ_EVENTS | WRITE_EVENTS)),
            VfsFileHandle::Null(handle) => return Ok(handle.poll(events)),
            VfsFileHandle::Terminal(handle) => {
                let mut ready: c_short = 0;
                if handle.readable()
                    && events & READ_EVENTS != 0
                    && handle.terminal().lock().is_readable()
                {
                    ready |= events & READ_EVENTS;
                }
                if handle.writable() {
                    ready |= events & WRITE_EVENTS;
                }
                return Ok(ready);
            },
            VfsFileHandle::Directory(_) => return Ok(events & READ_EVENTS),
            VfsFileHandle::Pipe(end) => return Ok(end.poll(events)),
            VfsFileHandle::Pty(end) => return Ok(end.poll(events)),
            VfsFileHandle::Socket(_) => return Err(Fat32Error::NotSupported),
        }
    };

    let mut revents: c_short = 0;
    if stream == ConsoleStream::Stdin && events & READ_EVENTS != 0 && terminal.lock().is_readable()
    {
        revents |= events & READ_EVENTS;
    }
    if matches!(stream, ConsoleStream::Stdout | ConsoleStream::Stderr) {
        revents |= events & WRITE_EVENTS;
    }
    Ok(revents)
}

//==================================================================================================
// Standard Descriptor Aliases
//==================================================================================================

/// Returns the standard descriptor named by `path` if it is `/dev/stdin`, `/dev/stdout`, or
/// `/dev/stderr`.
fn descriptor_alias(path: &filesystem::VfsResolvedPath) -> Option<c_int> {
    match path.device() {
        Some(DevicePath::Alias(alias)) => Some(alias.fd()),
        _ => None,
    }
}

/// Maps a failed lookup of the descriptor named by an alias to the error the alias path reports.
///
/// A closed standard descriptor leaves its alias naming nothing, so the path reports
/// [`Fat32Error::NotFound`] (POSIX `ENOENT`) rather than `EBADF`.
fn alias_lookup_error(error: Fat32Error) -> Fat32Error {
    match error {
        Fat32Error::InvalidFd => Fat32Error::NotFound,
        error => error,
    }
}

/// Returns whether an open file description permits reads and writes, respectively.
pub(crate) fn description_access(entry: &VfsEntry) -> (bool, bool) {
    match &entry.handle {
        VfsFileHandle::Pipe(end) => (!end.is_write(), end.is_write()),
        VfsFileHandle::Console(handle) => {
            let readable: bool = handle.stream() == ConsoleStream::Stdin;
            (readable, !readable)
        },
        VfsFileHandle::Terminal(handle) => (handle.readable(), handle.writable()),
        VfsFileHandle::Pty(end) => (end.readable(), end.writable()),
        VfsFileHandle::Socket(_) => (true, true),
        VfsFileHandle::Fat32(_)
        | VfsFileHandle::Fat32ReadOnly(_)
        | VfsFileHandle::DirectRead(_)
        | VfsFileHandle::Directory(_)
        | VfsFileHandle::HostFs(_)
        | VfsFileHandle::Null(_)
        | VfsFileHandle::SharedMemory(_) => {
            match entry.status_flags & file_access_mode::O_ACCMODE {
                file_access_mode::O_EXEC => (false, false),
                file_access_mode::O_WRONLY => (false, true),
                file_access_mode::O_RDWR => (true, true),
                _ => (true, false),
            }
        },
    }
}

/// Rejects a read through the open file description `entry` unless it permits reads, with
/// [`Fat32Error::InvalidFd`] (POSIX `EBADF`), as POSIX requires of `read()` and `pread()` through a
/// descriptor that is not open for reading. It comes before anything else, so that the read fails
/// whatever the offset and the size of the file, and even if it is empty.
fn require_readable(entry: &VfsEntry) -> Result<(), Fat32Error> {
    match description_access(entry) {
        (true, _) => Ok(()),
        (false, _) => Err(Fat32Error::InvalidFd),
    }
}

/// Rejects a write through the open file description `entry` unless it permits writes, with
/// [`Fat32Error::InvalidFd`] (POSIX `EBADF`), as POSIX requires of `write()` and `pwrite()` through
/// a descriptor that is not open for writing, such as every descriptor of a file of a read-only
/// mount. As [`require_readable()`], it comes before anything else.
fn require_writable(entry: &VfsEntry) -> Result<(), Fat32Error> {
    match description_access(entry) {
        (_, true) => Ok(()),
        (_, false) => Err(Fat32Error::InvalidFd),
    }
}

/// Opens a standard-descriptor alias by duplicating the descriptor it names.
///
/// The new descriptor shares the named descriptor's open file description, as if by `dup`: both
/// share one file offset and one set of status flags, and redirecting the standard descriptor with
/// `dup2` redirects later alias opens as well. Because no open file description is created,
/// `O_TRUNC`, `O_APPEND`, and `O_NONBLOCK` have no effect and a plain `O_CREAT` is accepted.
/// `O_CLOEXEC` and `O_CLOFORK` set the new descriptor's flags.
///
/// # Errors
///
/// - [`Fat32Error::AlreadyExists`] for `O_CREAT | O_EXCL`, because the alias always exists.
/// - [`Fat32Error::PermissionDenied`] for `O_EXEC`/`O_SEARCH`, or if the requested access mode asks
///   for reads or writes that the named descriptor does not permit.
/// - [`Fat32Error::InvalidArgument`] for an invalid access mode.
/// - [`Fat32Error::NotFound`] if the named descriptor is not open.
/// - [`Fat32Error::NotADirectory`] if `require_directory` is set and the named descriptor does not
///   refer to a directory.
/// - [`Fat32Error::TooManyOpenFiles`] if no descriptor is free.
fn open_descriptor_alias(
    target: c_int,
    flags: c_int,
    require_directory: bool,
) -> Result<c_int, Fat32Error> {
    if flags & file_creation_flags::O_CREAT != 0 && flags & file_creation_flags::O_EXCL != 0 {
        return Err(Fat32Error::AlreadyExists);
    }
    if flags & file_access_mode::O_EXEC != 0 {
        return Err(Fat32Error::PermissionDenied);
    }
    let (read, write): (bool, bool) = match flags & file_access_mode::O_ACCMODE {
        file_access_mode::O_RDONLY => (true, false),
        file_access_mode::O_WRONLY => (false, true),
        file_access_mode::O_RDWR => (true, true),
        _ => return Err(Fat32Error::InvalidArgument),
    };
    // Inspect the named description without holding the registry lock, as `vfs_resolve` does.
    let file: OpenFile = entry_arc(target).map_err(alias_lookup_error)?;
    {
        let entry = file.lock();
        if require_directory && !entry.handle.is_dir() {
            return Err(Fat32Error::NotADirectory);
        }
        let (readable, writable): (bool, bool) = description_access(&entry);
        if (read && !readable) || (write && !writable) {
            return Err(Fat32Error::PermissionDenied);
        }
    }
    let fd_flags: FdFlags = open_fd_flags(flags);
    // `file` outlives the registry guard, so a reference that a concurrent close leaves last is
    // never dropped under the registry lock.
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.get_mut(&current_pid()).ok_or(Fat32Error::NotFound)?;
    install_duplicate(state, file.clone(), 0, fd_flags)
}

/// Reports the metadata of the descriptor named by a standard-descriptor alias.
fn stat_descriptor_alias(
    target: c_int,
    require_directory: bool,
    buf: &mut ::sysapi::sys_stat::stat,
) -> Result<(), Fat32Error> {
    vfs_fstat(target, buf).map_err(alias_lookup_error)?;
    if require_directory && buf.st_mode & file_type::S_IFMT != file_type::S_IFDIR {
        return Err(Fat32Error::NotADirectory);
    }
    Ok(())
}

/// Returns the hostfsd descriptor behind a standard-descriptor alias path.
///
/// Returns `Some` only if `path` names `/dev/stdin`, `/dev/stdout`, or `/dev/stderr` and the
/// descriptor it names is open on the host filesystem, whose metadata only hostfsd can supply. A
/// trailing separator additionally requires that descriptor to be a directory; otherwise `None` is
/// returned and the local path lookup reports the error.
pub fn vfs_descriptor_alias_hostfs_remote_fd(path: &ResolvedPath) -> Option<i32> {
    let anchored: AnchoredPath = AnchoredPath::new(AT_FDCWD, String::from(path.as_str())).ok()?;
    let path: filesystem::VfsResolvedPath = filesystem::VfsResolvedPath::new(anchored).ok()?;
    let file: OpenFile = entry_arc(descriptor_alias(&path)?).ok()?;
    let entry = file.lock();
    if path.has_trailing_separator() && !entry.handle.is_dir() {
        return None;
    }
    entry.handle.hostfs_remote_fd()
}

//==================================================================================================
// POSIX-Compatible Operations
//==================================================================================================

/// Opens a file through the VFS and allocates a system-wide FD.
pub fn vfs_open(path: &str, flags: c_int) -> Result<c_int, Fat32Error> {
    vfs_open_anchored(AnchoredPath::new(AT_FDCWD, String::from(path))?, flags)
}

/// Opens a path whose descriptor provenance has already been captured.
///
/// Translates the POSIX `open()` flags for the kind of file that the path names. `O_DIRECTORY` and
/// a trailing slash require that file to be a directory. A standard-descriptor alias duplicates the
/// descriptor that it names; if the open requires a directory, that descriptor must refer to one,
/// whatever its handle is. A successful open of any other directory gets a
/// [`VfsFileHandle::Directory`] handle; `/dev` cannot be opened for writing, truncated, or created
/// exclusively. A file of a permanent mount of a read-only filesystem that is opened with
/// `O_RDONLY`, and without `O_CREAT`, `O_EXCL`, or `O_TRUNC`, gets a zero-copy
/// [`VfsFileHandle::DirectRead`] handle if it is not empty and its data is contiguous, and otherwise
/// a [`VfsFileHandle::Fat32ReadOnly`] handle. Neither handle is counted as an open file, so only a
/// permanent mount, which is never unmounted, serves them. Any other open of a file of a local
/// mount gets a [`VfsFileHandle::Fat32`] handle, which follows the file through its node, and which
/// a mount that can be unmounted counts as open.
///
/// Whatever the file, `O_CLOEXEC` and `O_CLOFORK` set `FD_CLOEXEC` and `FD_CLOFORK` on the new
/// descriptor as its slot is allocated, so no `fork` or `exec` can observe the descriptor without
/// them.
///
/// The open of a path of a local mount takes the VFS lock once: the path is resolved, and what it
/// names is looked up and opened, in one critical section, see [`open_local_file()`]. The
/// descriptor is allocated once the lock is released.
///
/// # References
///
/// - [POSIX open()](https://pubs.opengroup.org/onlinepubs/9799919799/functions/open.html)
/// - [POSIX pathname resolution (trailing slash rule)](https://pubs.opengroup.org/onlinepubs/9799919799/basedefs/V1_chap04.html)
fn vfs_open_anchored(path: AnchoredPath, flags: c_int) -> Result<c_int, Fat32Error> {
    let access_mode: c_int = flags & file_access_mode::O_ACCMODE;
    match access_mode {
        file_access_mode::O_RDONLY
        | file_access_mode::O_WRONLY
        | file_access_mode::O_RDWR
        | file_access_mode::O_EXEC => {},
        _ => return Err(Fat32Error::InvalidArgument),
    }
    if flags & file_access_mode::O_EXEC != 0 && flags & file_creation_flags::O_TRUNC != 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    // Whether the open may create the file, and whether it must create it (`O_CREAT | O_EXCL`).
    let create_requested: bool = flags & file_creation_flags::O_CREAT != 0;
    let create_new: bool = create_requested && flags & file_creation_flags::O_EXCL != 0;
    let path: filesystem::NamespacePath = filesystem::NamespacePath::new(path)?;
    // O_DIRECTORY and trailing slashes require a directory.
    let require_directory: bool =
        flags & file_creation_flags::O_DIRECTORY != 0 || path.has_trailing_separator();
    let status_flags: c_int = flags & OPEN_STATUS_FLAGS;
    let fd_flags: FdFlags = open_fd_flags(flags);
    let Some(device) = path.device() else {
        // The descriptor table is not locked under the VFS lock, so the descriptor is allocated
        // once the critical section that opens the file is over.
        // The file gets its identity in the critical section that opens it, so that no rename or
        // removal comes in between.
        let (handle, file): (VfsFileHandle, FileIdentity) = crate::state::with_state(|state| {
            let path: filesystem::VfsResolvedPath = path.resolve_locked(state);
            let name: FileName = path.file_name(state);
            let handle: VfsFileHandle = open_local_file(state, path, flags, require_directory)?;
            Ok((handle, state.identities_mut().open(name)))
        })?;
        return alloc_named_fd_with_flags(handle, Some(file), fd_flags, status_flags);
    };

    // No mount serves a path of devfs, so resolving it takes no lock.
    let path: filesystem::VfsResolvedPath = path.resolve();
    if let Some(target) = descriptor_alias(&path) {
        return open_descriptor_alias(target, flags, require_directory);
    }
    if matches!(device, DevicePath::Directory | DevicePath::PtsDirectory) {
        if create_new {
            return Err(Fat32Error::AlreadyExists);
        }
        if !matches!(access_mode, file_access_mode::O_RDONLY | file_access_mode::O_SEARCH)
            || flags & file_creation_flags::O_TRUNC != 0
        {
            return Err(Fat32Error::NotAFile);
        }
    }

    // This is the only place that tells a directory of devfs from its other entries.
    let metadata: Result<filesystem::Stat, Fat32Error> = filesystem::stat(&path);
    if metadata.is_ok_and(|info| info.is_dir()) {
        let normalized: String = String::from(path.normalized()?);
        let handle: VfsFileHandle = VfsFileHandle::Directory(DirectoryHandle::new(normalized));
        return alloc_fd_with_flags(handle, fd_flags, status_flags);
    }
    if require_directory {
        metadata?;
        return Err(Fat32Error::NotADirectory);
    }

    match device {
        terminal @ (DevicePath::Tty | DevicePath::Console) => {
            if create_new {
                return Err(Fat32Error::AlreadyExists);
            }
            if flags & file_access_mode::O_EXEC != 0 {
                return Err(Fat32Error::PermissionDenied);
            }
            let device: TerminalDevice = if terminal == DevicePath::Tty {
                let processes: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
                    PROCESSES.lock();
                if !processes
                    .get(&current_pid())
                    .map(|state| state.has_controlling_terminal)
                    .unwrap_or(false)
                {
                    return Err(Fat32Error::NoDevice);
                }
                TerminalDevice::Tty
            } else {
                TerminalDevice::Console
            };
            let access_mode: AccessMode = device_access_mode(access_mode)?;
            let handle: VfsFileHandle =
                VfsFileHandle::Terminal(TerminalHandle::new(device, access_mode, console_device()));
            alloc_fd_with_flags(handle, fd_flags, status_flags)
        },
        DevicePath::Null => {
            if flags & file_access_mode::O_EXEC != 0 {
                return Err(Fat32Error::PermissionDenied);
            }
            if create_new {
                return Err(Fat32Error::AlreadyExists);
            }
            let access_mode: AccessMode = device_access_mode(access_mode)?;
            let handle: VfsFileHandle = VfsFileHandle::Null(NullHandle::new(access_mode));
            alloc_fd_with_flags(handle, fd_flags, status_flags)
        },
        DevicePath::Ptmx | DevicePath::Pts(_) => {
            if create_new {
                return Err(Fat32Error::AlreadyExists);
            }
            if flags & file_access_mode::O_EXEC != 0 {
                return Err(Fat32Error::PermissionDenied);
            }
            let access_mode: AccessMode = device_access_mode(access_mode)?;
            // The end is opened once a descriptor is free, so that a full table leaves the pair as
            // it was: dropping an end of a slave that could not get a descriptor would hang its
            // master up.
            let entry = || {
                let end: PtyEnd = match device {
                    DevicePath::Pts(index) => pty::open_slave(index, access_mode)?,
                    _ => pty::open_master(access_mode)?,
                };
                Ok(VfsEntry::new(VfsFileHandle::Pty(end), None, status_flags))
            };
            alloc_fd_for(Fat32Error::TooManyOpenFiles, entry, fd_flags)
        },
        DevicePath::Missing if create_requested => Err(Fat32Error::PermissionDenied),
        DevicePath::Missing => Err(Fat32Error::NotFound),
        // `/dev` and `/dev/pts` are directories, and descriptor aliases are opened above.
        DevicePath::Directory | DevicePath::PtsDirectory | DevicePath::Alias(_) => {
            Err(Fat32Error::NotAFile)
        },
    }
}

/// Opens what a path of a local mount names, for [`vfs_open_anchored()`].
///
/// It runs in the critical section that resolved the path, so that the whole open takes the VFS
/// lock once. It returns the handle of the new descriptor, which the caller allocates once it has
/// released the lock: the descriptor table is never locked under the VFS lock, and dropping the
/// handle of a file takes the VFS lock.
///
/// # Parameters
///
/// - `state`: The VFS state, whose lock the caller holds.
/// - `path`: The path, which the caller resolved in this critical section.
/// - `flags`: The POSIX `open()` flags, which the caller validated.
/// - `require_directory`: Whether the open requires a directory.
fn open_local_file(
    state: &mut VfsState,
    path: filesystem::VfsResolvedPath,
    flags: c_int,
    require_directory: bool,
) -> Result<VfsFileHandle, Fat32Error> {
    let access_mode: c_int = flags & file_access_mode::O_ACCMODE;
    let create_requested: bool = flags & file_creation_flags::O_CREAT != 0;
    let create_new: bool = create_requested && flags & file_creation_flags::O_EXCL != 0;

    // This is the only place that tells a directory of a local mount from its files.
    let metadata: Result<filesystem::Stat, Fat32Error> = filesystem::stat_locked(state, &path);
    if metadata.is_ok_and(|info| info.is_dir()) {
        // The directory keeps reporting its mount even if another mount covers its path later, and
        // its node follows it whatever becomes of its path.
        let mount_id: Result<MountId, Fat32Error> = path.mount_id();
        let node: Option<FatNode> = filesystem::node_locked(state, &path);
        let handle: DirectoryHandle = DirectoryHandle::new(path.into_normalized());
        let handle: DirectoryHandle = match mount_id {
            Ok(mount_id) => handle.on_mount(mount_id),
            Err(_) => handle,
        };
        let handle: DirectoryHandle = match node {
            Some(node) => handle.with_node(node),
            None => handle,
        };
        return Ok(VfsFileHandle::Directory(handle));
    }
    if require_directory {
        metadata?;
        return Err(Fat32Error::NotADirectory);
    }

    if access_mode == file_access_mode::O_EXEC {
        if create_requested {
            return match filesystem::open_locked(state, &path, true, false, false, true, false) {
                Ok(file) => Ok(VfsFileHandle::Fat32(file)),
                Err(Fat32Error::AlreadyExists) if !create_new => Err(Fat32Error::PermissionDenied),
                Err(error) => Err(error),
            };
        }
        metadata?;
        // FAT regular files expose no execute permission bits.
        return Err(Fat32Error::PermissionDenied);
    }

    let creation_flags: c_int =
        file_creation_flags::O_CREAT | file_creation_flags::O_TRUNC | file_creation_flags::O_EXCL;
    if access_mode == file_access_mode::O_RDONLY && (flags & creation_flags) == 0 {
        if let Some((data_ptr, size)) = filesystem::readonly_raw_region_locked(state, &path) {
            // SAFETY: The data lies in the image of a permanent mount, which is never freed, see
            // `filesystem::file_raw_region()`. The descriptor only reads the handle through
            // `VfsFileHandle::read()`, which holds the lock under which the VFS writes the image.
            let handle: DirectReadHandle = unsafe { DirectReadHandle::new(data_ptr, size) };
            // A path that has data to read in place is served by a mount.
            let handle: DirectReadHandle = match path.mount_id() {
                Ok(mount_id) => handle.on_mount(mount_id),
                Err(_) => handle,
            };
            let handle: DirectReadHandle = match metadata {
                Ok(info) => handle.with_metadata(info),
                Err(_) => handle,
            };
            return Ok(VfsFileHandle::DirectRead(handle));
        }

        // A file that cannot be read in place, such as an empty or a fragmented one, still does not
        // need a handle that can write, nor one that is counted as open, if its mount allows it.
        if let Some(file) = filesystem::open_readonly_locked(state, &path) {
            return Ok(VfsFileHandle::Fat32ReadOnly(file));
        }
    }

    let read: bool = access_mode != file_access_mode::O_WRONLY;
    let write: bool =
        access_mode == file_access_mode::O_WRONLY || access_mode == file_access_mode::O_RDWR;
    let create: bool = create_requested && !create_new;
    // A file that `O_CREAT | O_EXCL` opens is one that it creates, which is empty, so `O_TRUNC` has
    // nothing to truncate: POSIX allows the combination, which the file system takes without it.
    let truncate: bool = flags & file_creation_flags::O_TRUNC != 0 && !create_new;
    let file: filesystem::File =
        filesystem::open_locked(state, &path, read, write, create, create_new, truncate)?;
    Ok(VfsFileHandle::Fat32(file))
}

/// Returns the access that a POSIX access mode grants to the handle of a device.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidArgument`] for an access mode that neither reads nor writes.
fn device_access_mode(access_mode: c_int) -> Result<AccessMode, Fat32Error> {
    match access_mode {
        file_access_mode::O_RDONLY => Ok(AccessMode::ReadOnly),
        file_access_mode::O_WRONLY => Ok(AccessMode::WriteOnly),
        file_access_mode::O_RDWR => Ok(AccessMode::ReadWrite),
        _ => Err(Fat32Error::InvalidArgument),
    }
}

/// Opens a file relative to a directory file descriptor through the VFS.
///
/// The raw descriptor and path are kept together until local VFS resolution consumes them.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] (POSIX `EBADF`) if `dirfd` is not an open
/// descriptor, or [`Fat32Error::NotADirectory`] (POSIX `ENOTDIR`) if it is not a
/// directory. An empty `path` returns [`Fat32Error::NotFound`] (POSIX `ENOENT`).
pub fn vfs_openat(dirfd: c_int, path: &str, flags: c_int) -> Result<c_int, Fat32Error> {
    vfs_open_anchored(AnchoredPath::new(dirfd, String::from(path))?, flags)
}

/// Opens an already-resolved path and allocates a system-wide FD.
///
/// Skips path anchoring: the caller already supplied an absolute path.
pub fn vfs_open_resolved(path: ResolvedPath, flags: c_int) -> Result<c_int, Fat32Error> {
    vfs_open_anchored(AnchoredPath::new(AT_FDCWD, path.into_string())?, flags)
}

/// Reads from a VFS file descriptor.
///
/// Uses the virtual position tracker. If the position is at or past EOF,
/// returns 0 (POSIX EOF semantics). Otherwise syncs the handle, reads,
/// and advances the virtual position.
///
/// A descriptor that is not open for reading fails with [`Fat32Error::InvalidFd`] (POSIX `EBADF`)
/// right away, wherever its position is.
pub fn vfs_read(fd: c_int, buf: &mut [u8]) -> Result<c_size_t, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;
    require_readable(entry)?;

    if let VfsFileHandle::Null(handle) = &entry.handle {
        return handle.read().map(|count| count as c_size_t);
    }

    if entry.handle.is_dir() {
        return Err(Fat32Error::NotAFile);
    }

    let size: u64 = entry.handle.size()?;
    if entry.virtual_pos as u64 >= size {
        return Ok(0);
    }

    // Sync handle to virtual position, read, advance.
    entry.handle.seek(entry.virtual_pos, file_seek::SEEK_SET)?;
    let n: usize = entry.handle.read(buf)?;
    entry.virtual_pos += n as off_t;
    Ok(n as c_size_t)
}

/// Writes to a VFS file descriptor.
///
/// Uses the virtual position tracker. If the position is past EOF, extends
/// the file with zeros first, then writes and advances the virtual position.
/// A descriptor whose open file description has `O_APPEND` writes at the end
/// of the file instead, so that each write appends, whatever the position
/// was: vfsd serves one request at a time, so no write of another descriptor
/// comes in between. The position moves only once the write succeeds: a write
/// that fails leaves it where it was, as POSIX requires.
///
/// A descriptor that is not open for writing, such as every descriptor of a file of a read-only
/// mount, fails with [`Fat32Error::InvalidFd`] (POSIX `EBADF`) right away, whatever the position
/// is, and so does a handle that can only read, with [`Fat32Error::ReadOnly`], since it has nothing
/// to extend.
pub fn vfs_write(fd: c_int, buf: &[u8]) -> Result<c_size_t, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;
    require_writable(entry)?;

    if let VfsFileHandle::Null(handle) = &entry.handle {
        return handle.write(buf).map(|count| count as c_size_t);
    }

    // A handle that can only read has no gap to fill, and nothing to write.
    if entry.handle.is_read_only() {
        return Err(Fat32Error::ReadOnly);
    }

    let size: u64 = entry.handle.size()?;
    let position: off_t = if entry.status_flags & file_status_flags::O_APPEND != 0 {
        off_t::try_from(size).map_err(|_| Fat32Error::FileTooLarge)?
    } else {
        entry.virtual_pos
    };
    if (position as u64) > size {
        // Extend file with zeros up to the position.
        entry.handle.seek(0, file_seek::SEEK_END)?;
        let gap: usize = (position as u64 - size) as usize;
        let zeros: [u8; 512] = [0u8; 512];
        let mut remaining: usize = gap;
        while remaining > 0 {
            let chunk: usize = core::cmp::min(remaining, zeros.len());
            let written: usize = entry.handle.write(&zeros[..chunk])?;
            if written == 0 {
                return Err(Fat32Error::NoSpace);
            }
            remaining -= written;
        }
    }

    // Sync handle to the position, write, then advance the virtual position.
    entry.handle.seek(position, file_seek::SEEK_SET)?;
    let n: usize = entry.handle.write(buf)?;
    entry.virtual_pos = position + n as off_t;
    Ok(n as c_size_t)
}

/// Seeks a VFS file descriptor.
///
/// Computes the new position according to POSIX semantics (past-EOF seeks
/// are allowed) and stores it in the entry's virtual position tracker. The
/// underlying backend handle is only synced when the position is within the
/// file bounds.
///
/// Seeking a directory to offset zero with `SEEK_SET` also rewinds it, as on Linux: the next
/// `getdents` lists the directory from its first entry and reflects its current contents. This is
/// how `rewinddir()` resets a directory stream. Other seeks of a directory move only its virtual
/// position.
///
/// A seek whose new position would not fit in an [`off_t`] fails with
/// [`Fat32Error::ValueOverflow`], and one whose new position would be negative fails with
/// [`Fat32Error::InvalidSeek`]. Either leaves the position unchanged.
pub fn vfs_lseek(fd: c_int, offset: off_t, whence: c_int) -> Result<off_t, Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;

    if let VfsFileHandle::Null(handle) = &entry.handle {
        return handle.seek(whence);
    }

    let size: i64 = entry.handle.size()? as i64;
    let base: i64 = match whence {
        file_seek::SEEK_SET => 0,
        file_seek::SEEK_CUR => entry.virtual_pos,
        file_seek::SEEK_END => size,
        _ => return Err(Fat32Error::InvalidArgument),
    };
    // The caller chooses the offset, so the new position may overflow.
    let new_pos: i64 = base.checked_add(offset).ok_or(Fat32Error::ValueOverflow)?;
    if new_pos < 0 {
        return Err(Fat32Error::InvalidSeek);
    }

    entry.virtual_pos = new_pos;

    // Seeking a directory to its start rewinds its listing.
    if whence == file_seek::SEEK_SET && offset == 0 {
        entry.handle.rewind_directory();
    }

    // Sync the underlying handle when within file bounds.
    if new_pos <= size {
        let _ = entry.handle.seek(new_pos, file_seek::SEEK_SET);
    }

    Ok(new_pos)
}

/// Updates a POSIX stat buffer from VFS metadata.
trait StatExt {
    fn update_from_vfs(&mut self, info: &filesystem::Stat);
    fn update_from_hostfs(&mut self, info: &filesystem::Stat);
    fn update_from_synthetic(&mut self, info: &filesystem::Stat, device: dev_t, inode: ino_t);
}

impl StatExt for ::sysapi::sys_stat::stat {
    fn update_from_vfs(&mut self, info: &filesystem::Stat) {
        self.update_from_synthetic(
            info,
            FilesystemDeviceId::Vfs.into(),
            info.ino().unwrap_or(VfsInodeId::Fallback.into()),
        );
    }

    fn update_from_hostfs(&mut self, info: &filesystem::Stat) {
        self.update_from_synthetic(
            info,
            FilesystemDeviceId::HostFs.into(),
            HostFsInodeId::Fallback.into(),
        );
    }

    fn update_from_synthetic(&mut self, info: &filesystem::Stat, device: dev_t, inode: ino_t) {
        self.st_size = info.size() as off_t;
        self.st_nlink = if info.is_dir() { 2 } else { 1 };
        self.st_dev = device;
        self.st_ino = inode;
        self.st_mode = if info.is_dir() {
            file_type::S_IFDIR | file_mode::S_IRWXU
        } else {
            file_type::S_IFREG | file_mode::S_IRUSR | file_mode::S_IWUSR
        };
        self.st_blksize = STAT_BLOCK_SIZE;
        self.st_blocks = info.size().div_ceil(STAT_SECTOR_SIZE) as off_t;
        self.st_atim = timespec {
            tv_sec: info.atime(),
            tv_nsec: 0,
        };
        self.st_mtim = timespec {
            tv_sec: info.mtime(),
            tv_nsec: 0,
        };
        self.st_ctim = timespec {
            tv_sec: info.ctime(),
            tv_nsec: 0,
        };
    }
}

/// Populates stat fields for a pipe (FIFO) descriptor.
///
/// A pipe has no name, size, or on-disk blocks: `st_mode` carries `S_IFIFO` with owner read/write
/// permissions and `st_size` is `0`, matching POSIX expectations for an unnamed pipe. `st_ino`
/// carries the pipe's unique identity, and `st_dev` a synthetic pipefs device distinct from the
/// VFS file device, so distinct pipes report distinct `(st_dev, st_ino)` pairs that never collide
/// with regular files — mirroring how a real pipefs assigns one inode per pipe.
fn populate_pipe_stat_fields(buf: &mut ::sysapi::sys_stat::stat, pipe_id: u64, created: i64) {
    buf.st_size = 0;
    buf.st_nlink = 1;
    buf.st_dev = FilesystemDeviceId::PipeFs.into();
    buf.st_ino = pipe_id;
    buf.st_mode = file_type::S_IFIFO | file_mode::S_IRUSR | file_mode::S_IWUSR;
    buf.st_blksize = STAT_BLOCK_SIZE;
    buf.st_blocks = 0;
    // A pipe's times are all its creation instant: never modified on disk, no atime tracking.
    buf.st_atim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
    buf.st_mtim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
    buf.st_ctim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
}

/// Populates stat fields for a console-backed descriptor (a character device).
///
/// A console stream reports as a character device (`S_IFCHR`) with a stable identity: a synthetic
/// console `st_dev` distinct from other filesystems, and an `st_ino` derived from the stream so the
/// three standard streams have distinct, stable inodes. Because the
/// inode follows the stream rather than the slot, a `dup`'d console descriptor reports the same
/// `(st_dev, st_ino)` as its source, matching POSIX shared-identity expectations. A console carries
/// no size or on-disk blocks, so both are zero.
fn populate_console_stat_fields(
    buf: &mut ::sysapi::sys_stat::stat,
    stream: ConsoleStream,
    created: i64,
) {
    // Stable per-stream inode: stdin/stdout/stderr get distinct values that a duplicate inherits.
    let inode: ino_t = match stream {
        ConsoleStream::Stdin => ConsoleInodeId::Stdin.into(),
        ConsoleStream::Stdout => ConsoleInodeId::Stdout.into(),
        ConsoleStream::Stderr => ConsoleInodeId::Stderr.into(),
    };
    buf.st_size = 0;
    buf.st_nlink = 1;
    buf.st_dev = FilesystemDeviceId::Console.into();
    buf.st_ino = inode;
    buf.st_mode = file_type::S_IFCHR | file_mode::S_IRUSR | file_mode::S_IWUSR;
    buf.st_blksize = STAT_BLOCK_SIZE;
    buf.st_blocks = 0;
    // The console has no on-disk metadata; report its creation instant for all three times.
    buf.st_atim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
    buf.st_mtim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
    buf.st_ctim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
}

/// Populates stat fields for a socket descriptor.
///
/// A socket has no name, size, or on-disk blocks: `st_mode` carries `S_IFSOCK` with every
/// permission bit set, as Linux reports for its socket inodes, and `st_size` is `0`. `st_ino`
/// carries the identity allocated when the socket was registered, and `st_dev` a synthetic sockfs
/// device distinct from every other filesystem, so distinct live sockets report distinct
/// `(st_dev, st_ino)` pairs. The identity is deliberately not the `networkd` descriptor, which
/// `networkd` reuses once a socket is closed. Because the identity and creation time live in the
/// open socket description, a duplicated or fork-inherited descriptor reports the same values as
/// its source.
fn populate_socket_stat_fields(buf: &mut ::sysapi::sys_stat::stat, socket_id: u64, created: i64) {
    buf.st_size = 0;
    buf.st_nlink = 1;
    buf.st_dev = FilesystemDeviceId::SockFs.into();
    buf.st_ino = socket_id;
    buf.st_mode =
        file_type::S_IFSOCK | file_mode::S_IRWXU | file_mode::S_IRWXG | file_mode::S_IRWXO;
    buf.st_blksize = STAT_BLOCK_SIZE;
    buf.st_blocks = 0;
    // A socket has no on-disk metadata; report its creation instant for all three times.
    buf.st_atim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
    buf.st_mtim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
    buf.st_ctim = timespec {
        tv_sec: created,
        tv_nsec: 0,
    };
}

/// Populates stat fields for a shared-memory descriptor.
///
/// A shared-memory object reports `S_IFSHM` with its permission bits, so that `S_TYPEISSHM()`
/// recognizes it, its size, and one link while its name is linked. `st_ino` carries the identifier
/// of the object, which no other object has had, and `st_dev` a synthetic shmfs device, so distinct
/// objects report distinct `(st_dev, st_ino)` pairs. Its times are those of its creation, and of the
/// last changes of its size and of its status.
fn populate_shared_memory_stat_fields(
    buf: &mut ::sysapi::sys_stat::stat,
    status: &SharedMemoryStatus,
) {
    buf.st_size = status.size as off_t;
    buf.st_nlink = if status.linked { 1 } else { 0 };
    buf.st_dev = FilesystemDeviceId::ShmFs.into();
    buf.st_ino = status.id;
    buf.st_mode = file_type::S_IFSHM | status.mode;
    buf.st_blksize = STAT_BLOCK_SIZE;
    buf.st_blocks = status.size.div_ceil(STAT_SECTOR_SIZE) as off_t;
    buf.st_atim = timespec {
        tv_sec: status.created,
        tv_nsec: 0,
    };
    buf.st_mtim = timespec {
        tv_sec: status.modified,
        tv_nsec: 0,
    };
    buf.st_ctim = timespec {
        tv_sec: status.changed,
        tv_nsec: 0,
    };
}

/// Gets file status for a VFS file descriptor.
pub fn vfs_fstat(fd: c_int, buf: &mut ::sysapi::sys_stat::stat) -> Result<(), Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;

    // Zero-initialize the stat buffer.
    unsafe {
        ::core::ptr::write_bytes(buf as *mut ::sysapi::sys_stat::stat, 0, 1);
    }

    match &mut entry.handle {
        VfsFileHandle::Directory(directory) => {
            if let (Some(mount_id), Some(node)) = (directory.mount_id(), directory.node()) {
                // A directory of a mount reports the metadata that its node keeps, whatever has
                // become of its path, and only its number once it is removed.
                let info: filesystem::Stat = filesystem::stat_node(mount_id, node).unwrap_or(
                    filesystem::Stat::new(0, true, FAT_EPOCH_SECS, FAT_EPOCH_SECS, FAT_EPOCH_SECS)
                        .with_ino(node.number()),
                );
                buf.update_from_vfs(&info);
            } else {
                let path = AnchoredPath::new(AT_FDCWD, String::from(directory.path()))?;
                if let Some(device) = devfs::resolve_anchored(path)? {
                    *buf = devfs::posix_stat(device)?;
                } else {
                    let info: filesystem::Stat = filesystem::Stat::new(
                        0,
                        true,
                        FAT_EPOCH_SECS,
                        FAT_EPOCH_SECS,
                        FAT_EPOCH_SECS,
                    );
                    buf.update_from_vfs(&info);
                }
            }
        },
        // A file reports the metadata that its node keeps, whatever has become of its path.
        VfsFileHandle::Fat32(file) => buf.update_from_vfs(&file.stat()?),
        VfsFileHandle::Fat32ReadOnly(file) => buf.update_from_vfs(&file.stat()?),
        VfsFileHandle::DirectRead(handle) => {
            let size: u64 = handle.size() as u64;
            let info: filesystem::Stat = handle.metadata().unwrap_or(filesystem::Stat::new(
                size,
                false,
                FAT_EPOCH_SECS,
                FAT_EPOCH_SECS,
                FAT_EPOCH_SECS,
            ));
            buf.update_from_vfs(&info);
        },
        VfsFileHandle::HostFs(handle) => {
            let info: filesystem::Stat = filesystem::Stat::new(
                0,
                handle.is_dir(),
                FAT_EPOCH_SECS,
                FAT_EPOCH_SECS,
                FAT_EPOCH_SECS,
            );
            buf.update_from_hostfs(&info);
        },
        VfsFileHandle::Null(_) => {
            *buf = devfs::null_posix_stat();
        },
        VfsFileHandle::Pipe(end) => {
            populate_pipe_stat_fields(buf, end.pipe_id(), end.created());
        },
        VfsFileHandle::Console(handle) => {
            populate_console_stat_fields(buf, handle.stream(), handle.created());
        },
        VfsFileHandle::Terminal(handle) => match handle.device() {
            TerminalDevice::Tty => *buf = devfs::tty_posix_stat(),
            TerminalDevice::Console => *buf = devfs::console_posix_stat(),
        },
        VfsFileHandle::Pty(end) => {
            *buf = devfs::posix_stat(match end.side() {
                PtySide::Master => DevicePath::Ptmx,
                PtySide::Slave => DevicePath::Pts(end.index()),
            })?;
        },
        VfsFileHandle::Socket(handle) => {
            populate_socket_stat_fields(buf, handle.socket_id(), handle.created());
        },
        VfsFileHandle::SharedMemory(handle) => {
            let status: SharedMemoryStatus =
                crate::shm::status(handle.id()).ok_or(Fat32Error::InvalidFd)?;
            populate_shared_memory_stat_fields(buf, &status);
        },
    }
    set_root_ownership(buf);

    Ok(())
}

/// Closes a descriptor held in the process's flat slot table.
///
/// In the flat namespace any descriptor present in the process's slot table can be closed by its
/// raw number, including a low console slot — freeing it for the lowest-free allocator to reuse.
/// The descriptor is reported if the process locks records (see [`record_lock::take_closed()`]), as
/// is the descriptor that [`vfs_dup2`] replaces, unless it is an internal descriptor of the C
/// library (see [`vfs_dup_internal`]).
pub fn vfs_close(fd: c_int) -> Result<(), Fat32Error> {
    close_slot(fd, true)
}

/// Closes descriptor `fd`, which the C library holds for its own use, such as the duplicate of the
/// descriptor of an asynchronous I/O request, as [`vfs_close`] does, but without reporting it: the
/// program closed no descriptor of the file, so its process keeps its record locks on the file.
pub fn vfs_close_internal(fd: c_int) -> Result<(), Fat32Error> {
    close_slot(fd, false)
}

/// Closes descriptor `fd`, which is reported if `report` is set and the process locks records.
fn close_slot(fd: c_int, report: bool) -> Result<(), Fat32Error> {
    let pid: ProcessIdentifier = current_pid();
    // Detach the descriptor while holding the registry lock, but defer dropping the open file
    // description until the lock is released. Its drop may run backend teardown (e.g. `File::drop`,
    // which takes a global VFS lock); deferring keeps the registry lock from ever nesting with
    // backend locks.
    let removed: Option<(Slot, bool)> = {
        let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
            PROCESSES.lock();
        let state: &mut ProcessState = procs.get_mut(&pid).ok_or(Fat32Error::InvalidFd)?;
        let removed: Option<Slot> = state.slots.remove(&fd);
        // Removing a descriptor mutates the table; advance the coherence generation.
        if removed.is_some() {
            state.bump_generation();
        }
        removed.map(|slot| (slot, state.record_locks))
    };
    match removed {
        // The slot — and the open file description it holds — is dropped here, after the registry
        // lock has been released.
        Some((slot, record_locks)) => {
            if record_locks && report && !is_internal_fd(fd) {
                record_lock::closed(pid, fd, &slot.file);
            }
            Ok(())
        },
        None => Err(Fat32Error::InvalidFd),
    }
}

/// Removes descriptor `fd` of the current process as [`vfs_close()`] does, but without reporting it
/// to the record-lock table: the process never learned of the descriptor, so it closed none that
/// would give its record locks up (see [`crate::shm::withdraw()`]).
pub(crate) fn vfs_discard(fd: c_int) -> Result<(), Fat32Error> {
    let pid: ProcessIdentifier = current_pid();
    // The open file description is dropped once the registry lock is released, as in `vfs_close()`.
    let removed: Option<Slot> = {
        let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
            PROCESSES.lock();
        let state: &mut ProcessState = procs.get_mut(&pid).ok_or(Fat32Error::InvalidFd)?;
        let removed: Option<Slot> = state.slots.remove(&fd);
        if removed.is_some() {
            state.bump_generation();
        }
        removed
    };
    removed.map(drop).ok_or(Fat32Error::InvalidFd)
}

/// Duplicates a descriptor into the lowest free slot at or above `min_fd`.
///
/// The new descriptor refers to the *same* open file description as `oldfd` — the shared [`Arc`] is
/// cloned, so the two descriptors share one file offset and status flags, exactly as POSIX `dup`
/// and `fcntl(F_DUPFD)` require. The duplicate carries its own per-descriptor flags with
/// `FD_CLOEXEC` cleared, because POSIX mandates that a duplicate start with close-on-exec off; the
/// source descriptor's flags are untouched. Allocation is lowest-free within the flat namespace, so
/// the returned number is the smallest free one that is at least `min_fd`.
///
/// This is the single primitive behind both `dup` (`min_fd == 0`) and `fcntl(F_DUPFD, arg)`
/// (`min_fd == arg`).
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`] if `oldfd` refers to no open descriptor in the current process.
/// - [`Fat32Error::InvalidArgument`] if `min_fd` is negative, or at or above the soft limit on open
///   files of the current process.
/// - [`Fat32Error::TooManyOpenFiles`] if no free descriptor at or above `min_fd` exists below that
///   limit.
pub fn vfs_dup_from(oldfd: c_int, min_fd: c_int) -> Result<c_int, Fat32Error> {
    if min_fd < 0 {
        return Err(Fat32Error::InvalidArgument);
    }

    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.get_mut(&current_pid()).ok_or(Fat32Error::InvalidFd)?;
    // Clone the source's shared open file description; the duplicate aliases it (shared offset).
    let file: OpenFile = state
        .slots
        .get(&oldfd)
        .map(|slot| slot.file.clone())
        .ok_or(Fat32Error::InvalidFd)?;
    if min_fd >= state.descriptor_bound() {
        return Err(Fat32Error::InvalidArgument);
    }
    // Default (empty) per-descriptor flags clear `FD_CLOEXEC` on the duplicate while the source
    // slot's flags are left untouched.
    install_duplicate(state, file, min_fd, FdFlags::default())
}

/// Duplicates `oldfd` into the lowest free internal descriptor, which only the C library takes, for
/// the descriptors that it holds for its own use: from `MAX_OPEN_FDS` up, past the descriptors of
/// programs, which cannot make one a duplicate with `dup2()` or `dup3()`, and regardless of the
/// soft limit on open files. The duplicate shares the open file description of `oldfd` and carries
/// `fd_flags` as its per-descriptor flags. Closing it, also on `exec()`, gives up no record lock of
/// the process, as the program closes no descriptor of the file.
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`] if `oldfd` refers to no open descriptor in the current process.
/// - [`Fat32Error::TooManyOpenFiles`] if no internal descriptor is free.
pub fn vfs_dup_internal(oldfd: c_int, fd_flags: FdFlags) -> Result<c_int, Fat32Error> {
    let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
        PROCESSES.lock();
    let state: &mut ProcessState = procs.get_mut(&current_pid()).ok_or(Fat32Error::InvalidFd)?;
    let file: OpenFile = state
        .slots
        .get(&oldfd)
        .map(|slot| slot.file.clone())
        .ok_or(Fat32Error::InvalidFd)?;
    install_in(state, file, INTERNAL_FDS, fd_flags)
}

/// Returns whether `fd` is an internal descriptor of the C library (see [`vfs_dup_internal`]).
pub fn is_internal_fd(fd: c_int) -> bool {
    INTERNAL_FDS.contains(&fd)
}

/// Installs `file` in the lowest free descriptor of `state` at or above `min_fd`.
///
/// The new slot shares `file` — and therefore its offset and status flags — with every other
/// descriptor that refers to it, and carries `fd_flags` as its own per-descriptor flags.
fn install_duplicate(
    state: &mut ProcessState,
    file: OpenFile,
    min_fd: c_int,
    fd_flags: FdFlags,
) -> Result<c_int, Fat32Error> {
    // Lowest free descriptor at or above `min_fd`, below the soft limit on open files.
    let bound: c_int = state.descriptor_bound();
    install_in(state, file, min_fd..bound, fd_flags)
}

/// Installs `file` in the lowest free descriptor of `state` in `range`, as [`install_duplicate`]
/// does.
fn install_in(
    state: &mut ProcessState,
    file: OpenFile,
    range: Range<c_int>,
    fd_flags: FdFlags,
) -> Result<c_int, Fat32Error> {
    let fd: c_int = range
        .into_iter()
        .find(|candidate| !state.slots.contains_key(candidate))
        .ok_or(Fat32Error::TooManyOpenFiles)?;
    state.slots.insert(fd, Slot::with_fd_flags(file, fd_flags));
    // Duplicating a descriptor graduates a lazily-inserted placeholder into an active state and
    // mutates the table; advance the coherence generation.
    state.initialized = true;
    state.bump_generation();
    Ok(fd)
}

/// Duplicates `oldfd` into the lowest free descriptor (POSIX `dup`).
///
/// Equivalent to [`vfs_dup_from`] with a minimum of `0`: the new descriptor is the lowest free
/// number in the flat namespace and aliases `oldfd`'s open file description with `FD_CLOEXEC`
/// cleared. Under a soft limit on open files of zero, no descriptor is free.
pub fn vfs_dup(oldfd: c_int) -> Result<c_int, Fat32Error> {
    vfs_dup_from(oldfd, 0).map_err(|error| match error {
        Fat32Error::InvalidArgument => Fat32Error::TooManyOpenFiles,
        error => error,
    })
}

/// Reports whether `fd` and `other` share an open file description, as a descriptor and a duplicate
/// of it do, so that [`vfs_dup2`] of one onto the other leaves the latter its description.
///
/// Returns `false` if either descriptor is invalid. This does not modify the descriptor table.
pub fn vfs_same_description(fd: c_int, other: c_int) -> bool {
    match (entry_arc(fd), entry_arc(other)) {
        (Ok(file), Ok(other_file)) => Arc::ptr_eq(&file, &other_file),
        _ => false,
    }
}

/// Re-points `newfd` at `oldfd`'s open file description (POSIX `dup2`).
///
/// After a successful call `newfd` aliases the same open file description as `oldfd` — sharing its
/// offset and status flags — and carries its own per-descriptor flags with `FD_CLOEXEC` cleared.
/// `dup2(fd, fd)` is a no-op that returns `fd`, provided `fd` is open. When `newfd` was already
/// open, its previous slot is dropped here, but the caller must first capture any last-reference
/// reclaim it owes (a host-backed remote close, or a pipe EOF/`EPIPE` wakeup) exactly as it would
/// for [`vfs_close`]; this routine performs only the table mutation.
///
/// The displaced open file description is dropped *after* the registry lock is released, mirroring
/// [`vfs_close`], so backend teardown never nests under the registry lock.
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`] if `oldfd` refers to no open descriptor, or if `newfd` is not
///   `oldfd` and is negative or at or above the soft limit on open files of the current process.
pub fn vfs_dup2(oldfd: c_int, newfd: c_int) -> Result<c_int, Fat32Error> {
    vfs_dup2_with_flags(oldfd, newfd, FdFlags::default())
}

/// Re-points `newfd` at `oldfd`'s open file description, with initial per-descriptor flags (POSIX
/// `dup3`).
///
/// This is [`vfs_dup2`] for a duplicate whose creation requested flags: `newfd` gets the
/// per-descriptor flags `fd_flags` (`FD_CLOEXEC`, `FD_CLOFORK`) instead of cleared ones. They are
/// set on the slot as it is re-pointed, under the same lock, so no `fork` or `exec` can observe
/// `newfd` without them. When `oldfd` equals `newfd`, nothing changes, as for `dup2`: `dup3` fails
/// on equal descriptors before it reaches here.
///
/// # Errors
///
/// - [`Fat32Error::InvalidFd`] if `oldfd` refers to no open descriptor, or if `newfd` is not
///   `oldfd` and is negative or at or above the soft limit on open files of the current process.
pub fn vfs_dup2_with_flags(
    oldfd: c_int,
    newfd: c_int,
    fd_flags: FdFlags,
) -> Result<c_int, Fat32Error> {
    let pid: ProcessIdentifier = current_pid();
    // Re-point the slot while holding the registry lock, but defer dropping the displaced open file
    // description until the lock is released: its drop may run backend teardown (e.g. `File::drop`,
    // which takes a global VFS lock), and deferring keeps the registry lock from nesting with
    // backend locks — the same discipline as `vfs_close`.
    let (displaced, record_locks): (Option<Slot>, bool) = {
        let mut procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> =
            PROCESSES.lock();
        let state: &mut ProcessState = procs.get_mut(&pid).ok_or(Fat32Error::InvalidFd)?;
        // `oldfd` must be open.
        let file: OpenFile = state
            .slots
            .get(&oldfd)
            .map(|slot| slot.file.clone())
            .ok_or(Fat32Error::InvalidFd)?;
        // `dup2(fd, fd)` returns `fd` without disturbing the slot or the generation, even if `fd`
        // is at or above the soft limit on open files, as on Linux.
        if oldfd == newfd {
            return Ok(newfd);
        }
        // `newfd` must be a descriptor that the process may allocate.
        if !(0..state.descriptor_bound()).contains(&newfd) {
            return Err(Fat32Error::InvalidFd);
        }
        // Re-point `newfd` at `oldfd`'s description with the requested per-descriptor flags; the
        // previous occupant, if any, is returned for deferred drop.
        let displaced: Option<Slot> = state
            .slots
            .insert(newfd, Slot::with_fd_flags(file, fd_flags));
        state.initialized = true;
        state.bump_generation();
        (displaced, state.record_locks)
    };
    if let (Some(slot), true) = (&displaced, record_locks) {
        record_lock::closed(pid, newfd, &slot.file);
    }
    // The displaced slot — and the open file description it held — is dropped here, after the
    // registry lock has been released.
    drop(displaced);
    Ok(newfd)
}

/// Gets file status for a path through the VFS.
pub fn vfs_stat(path: &str, buf: &mut ::sysapi::sys_stat::stat) -> Result<(), Fat32Error> {
    vfs_stat_anchored(AnchoredPath::new(AT_FDCWD, String::from(path))?, buf)
}

/// Gets file status for a path whose descriptor provenance has already been captured.
fn vfs_stat_anchored(
    path: AnchoredPath,
    buf: &mut ::sysapi::sys_stat::stat,
) -> Result<(), Fat32Error> {
    let path = filesystem::VfsResolvedPath::new(path)?;
    if let Some(target) = descriptor_alias(&path) {
        return stat_descriptor_alias(target, path.has_trailing_separator(), buf);
    }
    let info = filesystem::stat(&path)?;
    if let Some(device) = path.device() {
        *buf = devfs::posix_stat(device)?;
        return Ok(());
    }

    // Zero-initialize the stat buffer.
    unsafe {
        ::core::ptr::write_bytes(buf as *mut ::sysapi::sys_stat::stat, 0, 1);
    }
    buf.update_from_vfs(&info);
    set_root_ownership(buf);

    Ok(())
}

/// Gets file status for a path relative to a directory file descriptor through the VFS.
///
/// The raw descriptor and path are kept together until local VFS resolution consumes them.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] (POSIX `EBADF`) if `dirfd` is not an open
/// descriptor, or [`Fat32Error::NotADirectory`] (POSIX `ENOTDIR`) if it is not a
/// directory. An empty `path` returns [`Fat32Error::NotFound`] (POSIX `ENOENT`).
pub fn vfs_fstatat(
    dirfd: c_int,
    path: &str,
    buf: &mut ::sysapi::sys_stat::stat,
) -> Result<(), Fat32Error> {
    vfs_stat_anchored(AnchoredPath::new(dirfd, String::from(path))?, buf)
}

/// Gets file status for an already-resolved path.
pub fn vfs_stat_resolved(
    path: ResolvedPath,
    buf: &mut ::sysapi::sys_stat::stat,
) -> Result<(), Fat32Error> {
    vfs_stat_anchored(AnchoredPath::new(AT_FDCWD, path.into_string())?, buf)
}

/// Renames a file or directory through the VFS.
///
/// Both paths must be on the same VFS mount.
pub fn vfs_rename(old_path: &str, new_path: &str) -> Result<(), Fat32Error> {
    filesystem::rename(
        AnchoredPath::new(AT_FDCWD, String::from(old_path))?,
        AnchoredPath::new(AT_FDCWD, String::from(new_path))?,
    )
}

/// Deletes a file through the VFS.
pub fn vfs_unlink(path: &str) -> Result<(), Fat32Error> {
    filesystem::unlink(AnchoredPath::new(AT_FDCWD, String::from(path))?)
}

/// Creates a directory through the VFS.
pub fn vfs_mkdir(path: &str) -> Result<(), Fat32Error> {
    filesystem::mkdir(AnchoredPath::new(AT_FDCWD, String::from(path))?)
}

/// Creates a directory relative to a directory file descriptor through the VFS.
///
/// The raw descriptor and path are kept together until local VFS resolution consumes them.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] (POSIX `EBADF`) if `dirfd` is not an open
/// descriptor, or [`Fat32Error::NotADirectory`] (POSIX `ENOTDIR`) if it is not a
/// directory. An empty `path` returns [`Fat32Error::NotFound`] (POSIX `ENOENT`).
pub fn vfs_mkdirat(dirfd: c_int, path: &str) -> Result<(), Fat32Error> {
    filesystem::mkdir(AnchoredPath::new(dirfd, String::from(path))?)
}

/// Creates a directory at an already-resolved path.
pub fn vfs_mkdir_resolved(path: ResolvedPath) -> Result<(), Fat32Error> {
    filesystem::mkdir(AnchoredPath::new(AT_FDCWD, path.into_string())?)
}

/// Removes an empty directory through the VFS.
pub fn vfs_rmdir(path: &str) -> Result<(), Fat32Error> {
    filesystem::rmdir(AnchoredPath::new(AT_FDCWD, String::from(path))?)
}

/// Changes the VFS current working directory.
pub fn vfs_chdir(path: &str) -> Result<(), Fat32Error> {
    let path = AnchoredPath::new(AT_FDCWD, String::from(path))?;
    let normalized = filesystem::change_directory(path)?;
    set_current_cwd(normalized);
    Ok(())
}

/// Commits the current working directory to a hostfs path, bypassing local
/// mount-table validation.
///
/// Unlike [`vfs_chdir`], this performs NO existence/type check: vfsd uses it to
/// finalize a chdir onto a hostfs path after hostfsd has confirmed the target is
/// a directory (hostfs paths live outside the local FAT mount table, so
/// [`vfs_chdir`] would reject them). Taking a [`ResolvedPath`] guarantees an absolute guest path.
/// Preserve its spelling: collapsing `symlink/..` here can select a different directory from the
/// one hostfsd validated. Later relative operations must leave those components for the host.
///
/// Hostfs `getcwd` returns this preserved guest spelling, not a physically canonicalized path;
/// the host's directory check does not return a canonical path over the existing protocol.
pub fn vfs_set_cwd(path: ResolvedPath) {
    set_current_cwd(path.into_string());
}

/// Changes the current working directory to the local directory referenced by a VFS FD.
///
/// Only works on local directory handles: the working directory of a hostfs directory is its
/// current path, which only hostfsd knows (see [`vfs_hostfs_search_directory`]). Returns an error
/// for other handles.
pub fn vfs_fchdir(fd: c_int) -> Result<(), Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    // Extract the directory path and release the file lock before calling `chdir`, which acquires
    // its own locks during path resolution.
    let path: String = {
        let guard = file.lock();
        match &guard.handle {
            VfsFileHandle::Directory(dir) => String::from(dir.path()),
            _ => return Err(Fat32Error::NotADirectory),
        }
    };
    vfs_chdir(&path)
}

/// Returns the remote descriptor of a hostfs directory that `fchdir()` can make the working
/// directory, or `None` for other descriptors.
///
/// Hostfs requires `O_SEARCH`, which validates search permission at open time. The directory
/// follows renames, so vfsd asks hostfsd for its current path and commits that path with
/// [`vfs_set_cwd`].
pub fn vfs_hostfs_search_directory(fd: c_int) -> Option<i32> {
    let file: OpenFile = entry_arc(fd).ok()?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::HostFs(dir)
            if dir.is_dir() && guard.status_flags & file_access_mode::O_SEARCH != 0 =>
        {
            Some(dir.remote_fd())
        },
        _ => None,
    }
}

/// Gets the VFS current working directory.
///
/// Hostfs paths retain the guest spelling committed by [`vfs_set_cwd`], including symlinks and
/// dot components. Local paths are normalized by [`vfs_chdir`].
pub fn vfs_getcwd() -> Result<alloc::string::String, Fat32Error> {
    if !crate::state::is_initialized() {
        return Err(Fat32Error::NotInitialized);
    }
    Ok(current_cwd())
}

/// Lists directory contents through the VFS.
///
/// Returns a vector of directory entries.
pub fn vfs_readdir(path: &str) -> Result<alloc::vec::Vec<filesystem::DirEntry>, Fat32Error> {
    let path = AnchoredPath::new(AT_FDCWD, String::from(path))?;
    filesystem::read_dir(path)
}

/// Truncates a VFS file descriptor to the given length.
///
/// POSIX requires that `ftruncate()` does not change the file offset.
/// The current offset is saved before truncation and restored afterwards.
///
/// A negative length fails with [`Fat32Error::InvalidArgument`], and a length past
/// [`MAX_FILE_SIZE`] fails with [`Fat32Error::FileTooLarge`] if the file is a FAT file. The largest
/// size of the files of other file systems, such as the host file system, is not checked here.
/// Either error leaves the file unchanged.
pub fn vfs_ftruncate(fd: c_int, length: off_t) -> Result<(), Fat32Error> {
    let open_file: OpenFile = entry_arc(fd)?;
    let mut guard = open_file.lock();
    let entry: &mut VfsEntry = &mut guard;
    entry.require_data_access()?;
    if length < 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    let target: u64 = length as u64;
    match &mut entry.handle {
        // A FAT file cannot grow past `MAX_FILE_SIZE` bytes.
        VfsFileHandle::Fat32(_)
        | VfsFileHandle::Fat32ReadOnly(_)
        | VfsFileHandle::DirectRead(_)
            if target > MAX_FILE_SIZE =>
        {
            Err(Fat32Error::FileTooLarge)
        },
        VfsFileHandle::Fat32(file) => {
            let current_size: u64 = file.size()?;

            // Save the current offset so we can restore it after truncation.
            let saved: u64 = file.seek(file_seek::SEEK_CUR, 0)?;

            if target <= current_size {
                // Shrink: seek to target and truncate.
                let result: Result<(), Fat32Error> = (|| {
                    file.seek(file_seek::SEEK_SET, length)?;
                    file.truncate()?;
                    Ok(())
                })();
                let _ = file.seek(file_seek::SEEK_SET, saved as off_t);
                result
            } else {
                // Extend: write zeros from current EOF to target size. The target size is at most
                // `MAX_FILE_SIZE`, so what remains to write fits in a `usize`.
                file.seek(file_seek::SEEK_END, 0)?;
                let mut remaining: usize = (target - current_size) as usize;
                let zeros: [u8; 512] = [0u8; 512];
                while remaining > 0 {
                    let chunk: usize = core::cmp::min(remaining, zeros.len());
                    let written: usize = file.write(&zeros[..chunk])?;
                    if written == 0 {
                        let _ = file.seek(file_seek::SEEK_SET, saved as off_t);
                        return Err(Fat32Error::NoSpace);
                    }
                    remaining -= written;
                }
                let _ = file.seek(file_seek::SEEK_SET, saved as off_t);
                Ok(())
            }
        },
        VfsFileHandle::Fat32ReadOnly(_) | VfsFileHandle::DirectRead(_) => Err(Fat32Error::ReadOnly),
        VfsFileHandle::Null(_) | VfsFileHandle::Terminal(_) | VfsFileHandle::Pty(_) => {
            Err(Fat32Error::InvalidArgument)
        },
        // vfsd resizes a shared-memory object through its memory object (see `crate::shm`).
        VfsFileHandle::Directory(_)
        | VfsFileHandle::HostFs(_)
        | VfsFileHandle::Pipe(_)
        | VfsFileHandle::Console(_)
        | VfsFileHandle::Socket(_)
        | VfsFileHandle::SharedMemory(_) => Err(Fat32Error::NotSupported),
    }
}

/// Ensures a VFS file is at least `offset + len` bytes.
///
/// If the file is smaller than the target size, it is extended by writing
/// zero bytes. The file offset is preserved.
///
/// A range with a negative offset or a length that is not positive fails with
/// [`Fat32Error::InvalidArgument`]. A range fails with [`Fat32Error::FileTooLarge`] if its end does
/// not fit in an [`off_t`], whatever the file, or if it ends past [`MAX_FILE_SIZE`] and the file is
/// a FAT file. The largest size of the files of other file systems, such as the host file system,
/// is not checked here. Either error leaves the file unchanged.
pub fn vfs_fallocate(fd: c_int, offset: off_t, len: off_t) -> Result<(), Fat32Error> {
    let open_file: OpenFile = entry_arc(fd)?;
    let mut guard = open_file.lock();
    let entry: &mut VfsEntry = &mut guard;
    entry.require_data_access()?;
    if offset < 0 || len <= 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    // The caller chooses the range, so its end may overflow.
    let end: off_t = offset.checked_add(len).ok_or(Fat32Error::FileTooLarge)?;
    let target_size: u64 = end as u64;
    match &mut entry.handle {
        // A FAT file cannot grow past `MAX_FILE_SIZE` bytes.
        VfsFileHandle::Fat32(_)
        | VfsFileHandle::Fat32ReadOnly(_)
        | VfsFileHandle::DirectRead(_)
            if target_size > MAX_FILE_SIZE =>
        {
            Err(Fat32Error::FileTooLarge)
        },
        VfsFileHandle::Fat32(file) => {
            let current_size: u64 = file.size()?;
            if current_size >= target_size {
                return Ok(());
            }

            // Save the current offset.
            let saved: u64 = file.seek(file_seek::SEEK_CUR, 0)?;

            // Seek to end and write zeros in a loop, 512 bytes at a time. The target size is
            // at most `MAX_FILE_SIZE`, so what remains to write fits in a `usize`.
            file.seek(file_seek::SEEK_END, 0)?;
            let mut remaining: usize = (target_size - current_size) as usize;
            let zeros: [u8; 512] = [0u8; 512];
            while remaining > 0 {
                let chunk: usize = core::cmp::min(remaining, zeros.len());
                let written: usize = file.write(&zeros[..chunk])?;
                if written == 0 {
                    let _ = file.seek(file_seek::SEEK_SET, saved as off_t);
                    return Err(Fat32Error::NoSpace);
                }
                remaining -= written;
            }

            // Restore the original offset.
            let _ = file.seek(file_seek::SEEK_SET, saved as off_t);
            Ok(())
        },
        // The size of a file that can only read never changes, so the request can only hold if the
        // file is already large enough.
        VfsFileHandle::Fat32ReadOnly(file) => {
            if file.size()? >= target_size {
                Ok(())
            } else {
                Err(Fat32Error::ReadOnly)
            }
        },
        VfsFileHandle::DirectRead(_) => Err(Fat32Error::ReadOnly),
        VfsFileHandle::Directory(_)
        | VfsFileHandle::HostFs(_)
        | VfsFileHandle::Null(_)
        | VfsFileHandle::Pipe(_)
        | VfsFileHandle::Console(_)
        | VfsFileHandle::Terminal(_)
        | VfsFileHandle::Pty(_)
        | VfsFileHandle::Socket(_)
        | VfsFileHandle::SharedMemory(_) => Err(Fat32Error::NotSupported),
    }
}

/// Syncs a VFS file descriptor (flush buffered data).
///
/// FAT files write through to their in-memory image, so there is nothing to flush for them.
pub fn vfs_fsync(fd: c_int) -> Result<(), Fat32Error> {
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;
    entry.require_data_access()?;
    match &mut entry.handle {
        VfsFileHandle::Fat32(file) => file.flush(),
        VfsFileHandle::Null(_) | VfsFileHandle::Terminal(_) | VfsFileHandle::Pty(_) => {
            Err(Fat32Error::InvalidArgument)
        },
        VfsFileHandle::Fat32ReadOnly(_)
        | VfsFileHandle::DirectRead(_)
        | VfsFileHandle::Directory(_)
        | VfsFileHandle::HostFs(_)
        | VfsFileHandle::Pipe(_)
        | VfsFileHandle::Console(_)
        | VfsFileHandle::Socket(_)
        | VfsFileHandle::SharedMemory(_) => Ok(()),
    }
}

/// Returns the shared terminal device state of a seeded console or opened named terminal.
///
/// The shared [`Arc`] is cloned out from under the registry lock and the per-entry lock is released
/// before it is returned, so the caller may lock the terminal without nesting registry or entry
/// locks. A descriptor with no slot yields [`TtyError::BadFd`]; a non-terminal descriptor yields
/// [`TtyError::NotTty`].
fn terminal_handle(fd: c_int) -> Result<TerminalState, TtyError> {
    let file: OpenFile = terminal_file(fd)?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Console(handle) => {
            let stream: ConsoleStream = handle.stream();
            Ok(TerminalState {
                stream: Some(stream),
                terminal: handle.terminal().clone(),
                readable: stream == ConsoleStream::Stdin,
                writable: matches!(stream, ConsoleStream::Stdout | ConsoleStream::Stderr),
            })
        },
        VfsFileHandle::Terminal(handle) => Ok(TerminalState {
            stream: None,
            terminal: handle.terminal().clone(),
            readable: handle.readable(),
            writable: handle.writable(),
        }),
        _ => Err(TtyError::NotTty),
    }
}

/// Returns the open file description of `fd` in the current process, for a terminal-control
/// request, or [`TtyError::BadFd`] if `fd` has no slot.
fn terminal_file(fd: c_int) -> Result<OpenFile, TtyError> {
    let procs: spin::MutexGuard<'_, BTreeMap<ProcessIdentifier, ProcessState>> = PROCESSES.lock();
    let file: OpenFile = procs
        .get(&current_pid())
        .ok_or(TtyError::BadFd)?
        .slots
        .get(&fd)
        .ok_or(TtyError::BadFd)?
        .file
        .clone();
    Ok(file)
}

/// Calls `operation` on the line discipline that the terminal-control requests of `fd` reach, and
/// returns what it returns: that of the console for a console or named terminal descriptor, and
/// that of the slave for either end of a pseudo-terminal pair.
///
/// The shared console discipline is locked once the per-entry lock is released, as in
/// [`terminal_handle()`].
fn with_line_discipline<R>(
    fd: c_int,
    operation: impl FnOnce(&mut LineDiscipline) -> R,
) -> Result<R, TtyError> {
    let file: OpenFile = terminal_file(fd)?;
    let terminal: Arc<Mutex<LineDiscipline>> = {
        let guard = file.lock();
        match &guard.handle {
            VfsFileHandle::Pty(end) => return Ok(end.with_discipline(operation)),
            VfsFileHandle::Console(handle) => handle.terminal().clone(),
            VfsFileHandle::Terminal(handle) => handle.terminal().clone(),
            _ => return Err(TtyError::NotTty),
        }
    };
    let result: R = operation(&mut terminal.lock());
    Ok(result)
}

/// Calls `operation` on the pseudo-terminal master of `fd`, and returns what it returns, or
/// [`TtyError::NotTty`] if `fd` is not a pseudo-terminal master.
fn with_pty_master<R>(fd: c_int, operation: impl FnOnce(&PtyEnd) -> R) -> Result<R, TtyError> {
    let file: OpenFile = terminal_file(fd)?;
    let guard = file.lock();
    match &guard.handle {
        VfsFileHandle::Pty(end) if end.side() == PtySide::Master => Ok(operation(end)),
        _ => Err(TtyError::NotTty),
    }
}

/// Returns the console stream represented by descriptor `fd`.
pub fn vfs_console_stream(fd: c_int) -> Result<ConsoleStream, TtyError> {
    terminal_handle(fd).and_then(|state| state.stream.ok_or(TtyError::NotTty))
}

/// Returns the read and write access permitted by a terminal descriptor.
pub fn vfs_terminal_access(fd: c_int) -> Result<(bool, bool), TtyError> {
    terminal_handle(fd).map(|state| (state.readable, state.writable))
}

fn console_terminal(fd: c_int) -> Result<Arc<Mutex<LineDiscipline>>, TtyError> {
    terminal_handle(fd).map(|state| state.terminal)
}

/// Reads the terminal attributes of the terminal descriptor `fd` (`TCGETS`/`tcgetattr`).
///
/// Both ends of a pseudo-terminal pair report those of the slave.
pub fn vfs_tty_get_termios(fd: c_int) -> Result<Termios, TtyError> {
    with_line_discipline(fd, |terminal| terminal.termios)
}

/// Replaces the terminal attributes of the terminal descriptor `fd` (`TCSETS`/`tcsetattr`).
///
/// The new attributes are stored on the shared terminal object, so the change is observed by every
/// descriptor that references it, including descriptors in forked children. Both ends of a
/// pseudo-terminal pair replace those of the slave.
pub fn vfs_tty_set_termios(fd: c_int, termios: Termios) -> Result<(), TtyError> {
    with_line_discipline(fd, |terminal| terminal.set_termios(termios))
}

/// Reads the window size of the terminal descriptor `fd` (`TIOCGWINSZ`).
///
/// Both ends of a pseudo-terminal pair report that of the slave.
pub fn vfs_tty_get_winsize(fd: c_int) -> Result<Winsize, TtyError> {
    with_line_discipline(fd, |terminal| terminal.winsize)
}

/// Replaces the window size of the terminal descriptor `fd` (`TIOCSWINSZ`).
///
/// Both ends of a pseudo-terminal pair replace that of the slave.
pub fn vfs_tty_set_winsize(fd: c_int, winsize: Winsize) -> Result<(), TtyError> {
    with_line_discipline(fd, |terminal| terminal.winsize = winsize)
}

/// Returns the index of the pseudo-terminal pair of the master `fd`, which names its slave
/// `/dev/pts/<index>` (`TIOCGPTN`).
///
/// # Errors
///
/// Returns [`TtyError::BadFd`] if `fd` has no slot, and [`TtyError::NotTty`] if it is not a
/// pseudo-terminal master.
pub fn vfs_pty_index(fd: c_int) -> Result<u32, TtyError> {
    with_pty_master(fd, PtyEnd::index)
}

/// Locks (`true`) or unlocks (`false`) the slave of the pseudo-terminal pair of the master `fd`
/// against opening (`TIOCSPTLCK`).
///
/// # Errors
///
/// Returns [`TtyError::BadFd`] if `fd` has no slot, and [`TtyError::NotTty`] if it is not a
/// pseudo-terminal master.
pub fn vfs_pty_set_locked(fd: c_int, locked: bool) -> Result<(), TtyError> {
    with_pty_master(fd, |end| end.set_locked(locked))
}

/// Feeds raw input bytes into the console line discipline and returns bytes to echo.
pub fn vfs_console_push_input(fd: c_int, input: &[u8]) -> Result<Vec<u8>, TtyError> {
    let terminal: Arc<Mutex<LineDiscipline>> = console_terminal(fd)?;
    let echo: Vec<u8> = terminal.lock().push_input(input);
    Ok(echo)
}

/// Feeds raw bytes directly into the shared console device.
pub fn vfs_console_device_push_input(input: &[u8]) -> Vec<u8> {
    console_device().lock().push_input(input)
}

/// Drains the terminal-generated signals (`^C`/`^\`/`^Z`) recognized by the console line discipline
/// since the last drain.
///
/// Called right after [`vfs_console_push_input`] so the console daemon can forward each recognized
/// signal to the foreground process group. The returned vector is empty when no signal character was
/// seen in the fed input.
pub fn vfs_console_take_signals(fd: c_int) -> Result<Vec<TerminalSignal>, TtyError> {
    let terminal: Arc<Mutex<LineDiscipline>> = console_terminal(fd)?;
    let signals: Vec<TerminalSignal> = terminal.lock().take_signals();
    Ok(signals)
}

/// Drains terminal-generated signals directly from the shared console device.
pub fn vfs_console_device_take_signals() -> Vec<TerminalSignal> {
    console_device().lock().take_signals()
}

/// Signals end-of-input on the raw console stream.
pub fn vfs_console_push_eof(fd: c_int) -> Result<(), TtyError> {
    let terminal: Arc<Mutex<LineDiscipline>> = console_terminal(fd)?;
    terminal.lock().push_eof();
    Ok(())
}

/// Signals hard end-of-input directly on the shared console device.
pub fn vfs_console_device_push_eof() {
    console_device().lock().push_eof();
}

/// Makes the shared console device behave as a pipe instead of as a terminal (see
/// [`LineDiscipline::set_pipe_mode()`]), as for a guest whose host console is not a terminal.
pub fn vfs_console_device_set_pipe_mode() {
    console_device().lock().set_pipe_mode();
}

/// Attempts a non-blocking read from the console line discipline.
pub fn vfs_console_read(fd: c_int, buf: &mut [u8]) -> Result<ConsoleReadOutcome, TtyError> {
    let terminal: Arc<Mutex<LineDiscipline>> = console_terminal(fd)?;
    let outcome: ConsoleReadOutcome = terminal.lock().read(buf);
    Ok(outcome)
}

/// Peeks at an immediate console read without consuming line-discipline state.
pub fn vfs_console_peek(fd: c_int, buf: &mut [u8]) -> Result<ConsoleReadOutcome, TtyError> {
    let terminal: Arc<Mutex<LineDiscipline>> = console_terminal(fd)?;
    let outcome: ConsoleReadOutcome = terminal.lock().peek(buf);
    Ok(outcome)
}

/// Reads from a VFS file descriptor at a given offset without changing position.
///
/// POSIX semantics: reading past EOF returns 0 bytes (not an error), and a read returns fewer bytes
/// than requested only at EOF, even though the FAT backend stops each of its reads at a cluster
/// boundary. An error after some bytes were read returns those bytes. A descriptor that is not open
/// for reading fails with [`Fat32Error::InvalidFd`] (POSIX `EBADF`) right away, also past EOF.
pub fn vfs_pread(fd: c_int, buf: &mut [u8], offset: off_t) -> Result<c_size_t, Fat32Error> {
    if offset < 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;
    require_readable(entry)?;

    if let VfsFileHandle::Null(handle) = &entry.handle {
        return handle.read().map(|count| count as c_size_t);
    }

    // If the offset is at or past EOF, return 0 (POSIX EOF semantics).
    let size: u64 = entry.handle.size()?;
    if offset as u64 >= size {
        return Ok(0);
    }

    // Save current position, seek to offset, read, then restore.
    let saved: off_t = entry.handle.seek(0, file_seek::SEEK_CUR)?;
    entry.handle.seek(offset, file_seek::SEEK_SET)?;
    let mut n: usize = 0;
    let result: Result<(), Fat32Error> = loop {
        if n == buf.len() {
            break Ok(());
        }
        match entry.handle.read(&mut buf[n..]) {
            Ok(0) => break Ok(()),
            Ok(count) => n += count,
            Err(error) => break Err(error),
        }
    };
    // Always restore position, even if read failed.
    let _ = entry.handle.seek(saved, file_seek::SEEK_SET);
    match result {
        Err(error) if n == 0 => Err(error),
        _ => Ok(n as c_size_t),
    }
}

/// Writes to a VFS file descriptor at a given offset without changing position.
///
/// POSIX semantics: writing past EOF extends the file with zeros up to the offset.
///
/// A descriptor that is not open for writing fails with [`Fat32Error::InvalidFd`] (POSIX `EBADF`),
/// and a handle that can only read with [`Fat32Error::ReadOnly`], right away, as [`vfs_write`]
/// does.
pub fn vfs_pwrite(fd: c_int, buf: &[u8], offset: off_t) -> Result<c_size_t, Fat32Error> {
    if offset < 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;
    require_writable(entry)?;

    if let VfsFileHandle::Null(handle) = &entry.handle {
        return handle.write(buf).map(|count| count as c_size_t);
    }

    // A handle that can only read has no gap to fill, and nothing to write.
    if entry.handle.is_read_only() {
        return Err(Fat32Error::ReadOnly);
    }

    // Save current handle position.
    let saved: off_t = entry.handle.seek(0, file_seek::SEEK_CUR)?;

    // If offset is past EOF, extend the file with zeros to fill the gap.
    let size: u64 = entry.handle.size()?;
    if (offset as u64) > size {
        entry.handle.seek(0, file_seek::SEEK_END)?;
        let gap: usize = (offset as u64 - size) as usize;
        let zeros: [u8; 512] = [0u8; 512];
        let mut remaining: usize = gap;
        while remaining > 0 {
            let chunk: usize = core::cmp::min(remaining, zeros.len());
            let written: usize = entry.handle.write(&zeros[..chunk])?;
            if written == 0 {
                let _ = entry.handle.seek(saved, file_seek::SEEK_SET);
                return Err(Fat32Error::NoSpace);
            }
            remaining -= written;
        }
    }

    // Seek to offset and write.
    entry.handle.seek(offset, file_seek::SEEK_SET)?;
    let result: Result<usize, Fat32Error> = entry.handle.write(buf);
    // Always restore handle position, even if write failed.
    let _ = entry.handle.seek(saved, file_seek::SEEK_SET);
    let n: usize = result?;
    Ok(n as c_size_t)
}

/// Checks file accessibility through the VFS.
///
/// Returns `Ok(())` if the path exists, `Err` otherwise.
/// FAT32 does not have UNIX permissions, so only existence is checked.
pub fn vfs_access(path: &str) -> Result<(), Fat32Error> {
    vfs_access_anchored(AnchoredPath::new(AT_FDCWD, String::from(path))?)
}

/// Checks a path whose descriptor provenance has already been captured.
///
/// A standard-descriptor alias exists while the descriptor it names is open.
fn vfs_access_anchored(path: AnchoredPath) -> Result<(), Fat32Error> {
    let path = filesystem::VfsResolvedPath::new(path)?;
    if let Some(target) = descriptor_alias(&path) {
        let file: OpenFile = entry_arc(target).map_err(alias_lookup_error)?;
        if path.has_trailing_separator() && !file.lock().handle.is_dir() {
            return Err(Fat32Error::NotADirectory);
        }
        return Ok(());
    }
    filesystem::stat(&path).map(|_| ())
}

/// Checks the accessibility of a file relative to a directory file descriptor.
///
/// The raw descriptor and path are kept together until local VFS resolution consumes them.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] (POSIX `EBADF`) if `dirfd` is not an open
/// descriptor, or [`Fat32Error::NotADirectory`] (POSIX `ENOTDIR`) if it is not a
/// directory. An empty `path` returns [`Fat32Error::NotFound`] (POSIX `ENOENT`).
pub fn vfs_accessat(dirfd: c_int, path: &str) -> Result<(), Fat32Error> {
    vfs_access_anchored(AnchoredPath::new(dirfd, String::from(path))?)
}

/// File control operation on a VFS file descriptor.
///
/// Serves the per-descriptor flag commands and the open-file status-flag commands directly from the
/// state vfsd owns:
///
/// - `F_GETFD`/`F_SETFD` read and write the per-descriptor flags (`FD_CLOEXEC`, `FD_CLOFORK`) stored
///   on the slot. Because these flags live per descriptor, setting them on one descriptor never
///   affects another that shares the same open file description through `dup` or `fork`.
/// - `F_GETFL`/`F_SETFL` read and write the open-file status flags. `F_SETFL` stores only the
///   mutable subset (`O_APPEND` and `O_NONBLOCK`); the access-mode and creation bits are not
///   changeable per POSIX.
///
/// The duplication command `F_DUPFD` is *not* handled here: it is a slot-table allocation that the
/// daemon routes to [`vfs_dup_from`]. Any other command returns [`Fat32Error::NotSupported`].
pub fn vfs_fcntl(fd: c_int, cmd: c_int, arg: c_int) -> Result<c_int, Fat32Error> {
    match cmd {
        // Per-descriptor flags live on the slot, so duplicates keep independent close-on-exec /
        // close-on-fork settings.
        file_control_request::F_GETFD => {
            Ok(vfs_get_fd_flags(fd).ok_or(Fat32Error::InvalidFd)?.bits())
        },
        file_control_request::F_SETFD => {
            vfs_set_fd_flags(fd, FdFlags::try_from_bits(arg)?)?;
            Ok(0)
        },
        file_control_request::F_GETFL => Ok(entry_arc(fd)?.lock().status_flags),
        file_control_request::F_SETFL => {
            // Persist only the mutable status-flag subset. The remaining bits (access mode,
            // synchronization flags) are not changeable via `F_SETFL` per POSIX.
            let file: OpenFile = entry_arc(fd)?;
            let mut entry = file.lock();
            entry.status_flags =
                (entry.status_flags & !SETTABLE_STATUS_FLAGS) | (arg & SETTABLE_STATUS_FLAGS);
            Ok(0)
        },
        _ => Err(Fat32Error::NotSupported), // Other commands not supported.
    }
}

/// Reads directory entries from a VFS directory file descriptor.
///
/// Returns entries as `posix_dent` structs suitable for the `getdents` syscall.
pub fn vfs_getdents(
    fd: c_int,
    count: usize,
) -> Result<Vec<::sysapi::dirent::posix_dent>, Fat32Error> {
    use ::sysapi::{
        dirent::{
            dirent_file_type,
            posix_dent,
        },
        limits::NAME_MAX,
    };

    let file: OpenFile = entry_arc(fd)?;
    let mut guard = file.lock();
    let entry: &mut VfsEntry = &mut guard;
    entry.require_data_access()?;

    let dir_handle: &mut DirectoryHandle = match &mut entry.handle {
        VfsFileHandle::Directory(dh) => dh,
        _ => return Err(Fat32Error::InvalidArgument),
    };

    let entries: Vec<filesystem::DirEntry> = dir_handle.read_entries(count)?;

    let mut result: Vec<posix_dent> = Vec::new();
    for de in &entries {
        let mut dent: posix_dent = posix_dent {
            d_ino: de.inode(),
            d_reclen: core::mem::size_of::<posix_dent>() as u16,
            d_type: if de.is_descriptor_alias() {
                // An alias takes the type of whatever its descriptor names at lookup time.
                dirent_file_type::DT_UNKNOWN
            } else if de.is_dir() {
                dirent_file_type::DT_DIR
            } else if de.is_character_device() {
                dirent_file_type::DT_CHR
            } else {
                dirent_file_type::DT_REG
            },
            ..posix_dent::default()
        };
        let name_bytes: &[u8] = de.name().as_bytes();
        let copy_len: usize = name_bytes.len().min(NAME_MAX);
        dent.d_name[..copy_len].copy_from_slice(&name_bytes[..copy_len]);
        dent.d_name[copy_len] = 0;
        result.push(dent);
    }

    Ok(result)
}

/// Renames a file or directory relative to directory file descriptors through the VFS.
///
/// Both paths must resolve to the same VFS mount. Relative paths are resolved from their respective
/// directory descriptors; `AT_FDCWD` selects the process working directory, while absolute paths
/// ignore the corresponding descriptor.
///
/// # Parameters
///
/// - `olddirfd`: Directory descriptor used when `oldpath` is relative.
/// - `oldpath`: Current path of the file or directory.
/// - `newdirfd`: Directory descriptor used when `newpath` is relative.
/// - `newpath`: New path for the file or directory.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] (POSIX `EBADF`) if a dirfd is not an open
/// descriptor, or [`Fat32Error::NotADirectory`] (POSIX `ENOTDIR`) if it is not a
/// directory. An empty path returns [`Fat32Error::NotFound`] (POSIX `ENOENT`).
/// Returns a [`Fat32Error`] if the paths are on different mounts, the old path does not exist,
/// or the new path already exists.
pub fn vfs_renameat(
    olddirfd: c_int,
    oldpath: &str,
    newdirfd: c_int,
    newpath: &str,
) -> Result<(), Fat32Error> {
    filesystem::rename(
        AnchoredPath::new(olddirfd, String::from(oldpath))?,
        AnchoredPath::new(newdirfd, String::from(newpath))?,
    )
}

/// Renames between two already-resolved paths.
pub fn vfs_rename_resolved(
    old_path: ResolvedPath,
    new_path: ResolvedPath,
) -> Result<(), Fat32Error> {
    filesystem::rename(
        AnchoredPath::new(AT_FDCWD, old_path.into_string())?,
        AnchoredPath::new(AT_FDCWD, new_path.into_string())?,
    )
}

/// Unlinks a file or removes a directory relative to a directory file descriptor through the VFS.
///
/// When `AT_REMOVEDIR` is set in `flags`, the operation behaves like `rmdir()` and removes an
/// empty directory. Otherwise, it behaves like `unlink()` and removes a regular file.
///
/// # Parameters
///
/// - `dirfd`: Directory descriptor used when `path` is relative; `AT_FDCWD` selects the process
///   working directory, while an absolute `path` ignores it.
/// - `path`: Path of the file or directory to remove.
/// - `flags`: If `AT_REMOVEDIR` (0x8) is set, remove a directory; otherwise remove a file.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidFd`] (POSIX `EBADF`) if `dirfd` is not an open
/// descriptor, or [`Fat32Error::NotADirectory`] (POSIX `ENOTDIR`) if it is not a
/// directory. An empty `path` returns [`Fat32Error::NotFound`] (POSIX `ENOENT`).
/// Returns a [`Fat32Error`] if the path does not exist, the directory is not empty (when removing
/// a directory), or the path refers to a directory but `AT_REMOVEDIR` is not set.
pub fn vfs_unlinkat(dirfd: c_int, path: &str, flags: c_int) -> Result<(), Fat32Error> {
    vfs_unlink_anchored(AnchoredPath::new(dirfd, String::from(path))?, flags)
}

/// Unlinks a file or removes a directory at an already-resolved path.
pub fn vfs_unlink_resolved(path: ResolvedPath, flags: c_int) -> Result<(), Fat32Error> {
    vfs_unlink_anchored(AnchoredPath::new(AT_FDCWD, path.into_string())?, flags)
}

/// Applies unlink semantics to a path whose descriptor provenance has already been captured.
fn vfs_unlink_anchored(path: AnchoredPath, flags: c_int) -> Result<(), Fat32Error> {
    use ::sysapi::fcntl::atflags::AT_REMOVEDIR;
    if flags & AT_REMOVEDIR != 0 {
        filesystem::rmdir(path)
    } else {
        filesystem::unlink(path)
    }
}

/// Changes the mode of a file relative to a directory file descriptor through the VFS.
///
/// FAT32 does not support POSIX permission bits. This function validates
/// its arguments and returns success without modifying any permissions.
///
/// # Parameters
///
/// - `dirfd`: Directory file descriptor for relative path resolution.
/// - `path`: Path to the target file.
/// - `_mode`: File mode bits (ignored on FAT32).
/// - `_flag`: Flags (ignored on FAT32).
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidArgument`] if the path cannot be resolved.
/// Returns [`Fat32Error::FileNotFound`] if the resolved path does not exist.
pub fn vfs_fchmodat(
    dirfd: c_int,
    path: &str,
    _mode: ::sysapi::sys_types::mode_t,
    _flag: c_int,
) -> Result<(), Fat32Error> {
    // Verify that the target exists using the VFS-level stat for consistent semantics.
    vfs_access_anchored(AnchoredPath::new(dirfd, String::from(path))?)
}

/// Changes the owner and group of a file relative to a directory file descriptor through the VFS.
///
/// FAT32 does not support POSIX ownership. This function validates
/// its arguments and returns success without modifying any ownership.
///
/// # Parameters
///
/// - `dirfd`: Directory file descriptor for relative path resolution.
/// - `path`: Path to the target file.
/// - `_owner`: Owner of the file (ignored on FAT32).
/// - `_group`: Group of the file (ignored on FAT32).
/// - `_flag`: Flags (ignored on FAT32).
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidArgument`] if the path cannot be resolved.
/// Returns [`Fat32Error::FileNotFound`] if the resolved path does not exist.
pub fn vfs_fchownat(
    dirfd: c_int,
    path: &str,
    _owner: uid_t,
    _group: gid_t,
    _flag: c_int,
) -> Result<(), Fat32Error> {
    // Verify that the target exists using the VFS-level stat for consistent semantics.
    vfs_access_anchored(AnchoredPath::new(dirfd, String::from(path))?)
}

/// Sets file access and modification times through the VFS.
///
/// POSIX timestamp rules:
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/utimensat.html>.
///
/// Resolves `UTIME_NOW` against the wall clock and honors `UTIME_OMIT`, then
/// applies the result to the backing file. FAT stores access as a date only, so
/// sub-day access precision is dropped.
///
/// # Parameters
///
/// - `dirfd`: Directory file descriptor for relative path resolution.
/// - `pathname`: Path to the target file.
/// - `times`: Access (`[0]`) and modification (`[1]`) times.
/// - `flags`: Accepts `AT_SYMLINK_NOFOLLOW`; other flags are rejected.
///
/// # Errors
///
/// Returns [`Fat32Error::InvalidArgument`] if the path cannot be resolved or a
/// timestamp has an invalid nanosecond value or is outside the FAT range.
/// Returns [`Fat32Error::FileNotFound`] if the resolved path does not exist.
pub fn vfs_utimensat(
    dirfd: c_int,
    pathname: &str,
    times: &[timespec; 2],
    flags: c_int,
) -> Result<(), Fat32Error> {
    if flags & !AT_SYMLINK_NOFOLLOW != 0 {
        return Err(Fat32Error::InvalidArgument);
    }
    // FAT has no symlinks, so no-follow is equivalent to ordinary lookup.
    // POSIX requires no ownership or permission checks when both fields are omitted.
    if times.iter().all(|ts| ts.tv_nsec == UTIME_OMIT) {
        return Ok(());
    }
    let path = filesystem::VfsResolvedPath::new(AnchoredPath::new(dirfd, String::from(pathname))?)?;

    // POSIX permission check (owner / write access / privilege) is not enforced:
    // Nanvix is single-user so it always passes. Tracked for the multiuser model.

    // POSIX rejects non-special nanoseconds outside [0, 1000 million).
    let resolve = |ts: &timespec, now: i64| -> Result<Option<i64>, Fat32Error> {
        match ts.tv_nsec {
            n if n == UTIME_OMIT => Ok(None),
            n if n == UTIME_NOW => Ok(Some(now)),
            0..1_000_000_000 if (FAT_EPOCH_SECS..=MAX_FAT_TIMESTAMP).contains(&ts.tv_sec) => {
                Ok(Some(ts.tv_sec))
            },
            _ => Err(Fat32Error::InvalidArgument),
        }
    };
    let now: i64 = crate::time::wall_clock_secs();
    let atime: Option<i64> = resolve(&times[0], now)?;
    let mtime: Option<i64> = resolve(&times[1], now)?;

    filesystem::set_times(&path, atime, mtime)
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
