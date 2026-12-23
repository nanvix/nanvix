// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Per-process descriptor and working-directory state.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    descriptor::{
        FdFlags,
        VfsFileHandle,
    },
    flock::LockTarget,
    identity::FileIdentity,
};
use ::alloc::{
    collections::BTreeMap,
    string::String,
    sync::Arc,
};
use ::config::fds::MAX_OPEN_FDS;
use ::core::sync::atomic::{
    AtomicBool,
    AtomicI32,
    Ordering,
};
use ::fat32::Fat32Error;
use ::spin::Mutex;
use ::sys::pm::ProcessIdentifier;
use ::sysapi::{
    fcntl::file_access_mode::O_EXEC,
    ffi::c_int,
    sys_resource::{
        rlim_t,
        rlimit,
    },
    sys_types::{
        mode_t,
        off_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Working directory assigned to a process that has no recorded directory of its own.
pub(crate) const DEFAULT_CWD: &str = "/";

/// Limits on open files of a process that has not changed them, which leave every descriptor of
/// the flat namespace within reach.
pub(crate) const DEFAULT_OPEN_FILES_LIMITS: rlimit = rlimit {
    rlim_cur: MAX_OPEN_FDS as rlim_t,
    rlim_max: MAX_OPEN_FDS as rlim_t,
};

//==================================================================================================
// Structures
//==================================================================================================

/// An open file description managed by the VFS.
pub(crate) struct VfsEntry {
    /// The file handle from any backend.
    pub(crate) handle: VfsFileHandle,
    /// POSIX-compliant virtual file position.
    pub(crate) virtual_pos: off_t,
    /// File access mode and open file status flags.
    pub(crate) status_flags: c_int,
    /// Identity of the named file that the description refers to, if it refers to one.
    pub(crate) file: Option<FileIdentity>,
    /// File and identifier by which the `flock()` locks know the description, once it is locked.
    pub(crate) lock_target: Option<LockTarget>,
}

impl VfsEntry {
    /// Creates an open file description at the start of its file.
    pub(crate) fn new(
        handle: VfsFileHandle,
        file: Option<FileIdentity>,
        status_flags: c_int,
    ) -> Self {
        Self {
            handle,
            virtual_pos: 0,
            status_flags,
            file,
            lock_target: None,
        }
    }

    /// Rejects data operations on execute/search-only descriptions, including empty I/O.
    pub(crate) fn require_data_access(&self) -> Result<(), Fat32Error> {
        if self.status_flags & O_EXEC != 0 {
            return Err(Fat32Error::InvalidFd);
        }
        Ok(())
    }
}

impl Drop for VfsEntry {
    fn drop(&mut self) {
        // The last descriptor of the description is gone, and so are its `flock()` locks.
        if let Some(target) = self.lock_target {
            crate::flock::release(target);
        }
    }
}

// SAFETY: `VfsEntry` is private and every shared instance is accessed through its `spin::Mutex`.
// The `FatFile` behind the `Fat32` variant and the `ReadOnlyFatFile` of `Fat32ReadOnly` are not
// `Send`; all operations on them, including destruction, acquire the global storage lock also used
// for mount-level FAT operations. The `DirectRead` variant points into the image of a permanent
// mount, which is never freed, so its pointer stays valid on any thread, and it dereferences the
// pointer only while holding that same lock. Thus no filesystem object or backing image is accessed
// concurrently, or after it is freed, when an entry crosses threads.
unsafe impl Send for VfsEntry {}

/// Shared open file description.
pub(crate) type OpenFile = Arc<Mutex<VfsEntry>>;

/// A single file-descriptor slot.
#[derive(Clone)]
pub(crate) struct Slot {
    /// Shared open file description.
    pub(crate) file: OpenFile,
    /// Per-descriptor flags.
    pub(crate) fd_flags: FdFlags,
}

impl Slot {
    /// Creates a slot with default descriptor flags.
    pub(crate) fn new(file: OpenFile) -> Self {
        Self {
            file,
            fd_flags: FdFlags::default(),
        }
    }

    /// Creates a slot with the given descriptor flags.
    pub(crate) fn with_fd_flags(file: OpenFile, fd_flags: FdFlags) -> Self {
        Self { file, fd_flags }
    }
}

/// Per-process descriptor and working-directory state.
pub(crate) struct ProcessState {
    /// File descriptor slots keyed by descriptor number.
    pub(crate) slots: BTreeMap<c_int, Slot>,
    /// Current working directory.
    pub(crate) cwd: String,
    /// Explicit file mode creation mask, or `None` for the default mask.
    pub(crate) file_creation_mask: Option<mode_t>,
    /// Soft and hard limits on open files (`RLIMIT_NOFILE`): the process allocates descriptors only
    /// below the soft limit, which never exceeds the hard limit.
    pub(crate) open_files_limits: rlimit,
    /// Whether the process has the system console as its controlling terminal.
    pub(crate) has_controlling_terminal: bool,
    /// Whether this state is active rather than a lazy placeholder.
    pub(crate) initialized: bool,
    /// Descriptor-table coherence generation.
    pub(crate) generation: u64,
    /// Whether the process locks records, so that the descriptors that it closes are reported (see
    /// [`crate::record_lock::take_closed()`]).
    pub(crate) record_locks: bool,
}

impl ProcessState {
    /// Creates an uninitialized placeholder state.
    pub(crate) fn new() -> Self {
        Self {
            slots: BTreeMap::new(),
            cwd: String::from(DEFAULT_CWD),
            file_creation_mask: None,
            open_files_limits: DEFAULT_OPEN_FILES_LIMITS,
            has_controlling_terminal: false,
            initialized: false,
            generation: 0,
            record_locks: false,
        }
    }

    /// Creates the state inherited by a freshly forked child, which holds no record locks.
    pub(crate) fn fork(&self) -> Self {
        Self {
            slots: self.slots.clone(),
            cwd: self.cwd.clone(),
            file_creation_mask: self.file_creation_mask,
            open_files_limits: self.open_files_limits,
            has_controlling_terminal: self.has_controlling_terminal,
            initialized: true,
            generation: self.generation,
            record_locks: false,
        }
    }

    /// Returns the bound (exclusive) of the descriptors that the process may allocate: its soft
    /// limit on open files, which never exceeds `MAX_OPEN_FDS`.
    pub(crate) fn descriptor_bound(&self) -> c_int {
        c_int::try_from(self.open_files_limits.rlim_cur)
            .map_or(MAX_OPEN_FDS, |soft_limit| soft_limit.min(MAX_OPEN_FDS))
    }

    /// Advances the descriptor-table coherence generation.
    pub(crate) fn bump_generation(&mut self) {
        self.generation = self.generation.saturating_add(1);
    }
}

//==================================================================================================
// Global State
//==================================================================================================

/// Registry of per-process VFS state.
pub(crate) static PROCESSES: Mutex<BTreeMap<ProcessIdentifier, ProcessState>> =
    Mutex::new(BTreeMap::new());

/// Process on whose behalf the VFS is currently operating.
pub(crate) static CURRENT_PID: AtomicI32 = AtomicI32::new(0);

/// Tracks whether the root process's console descriptors have been seeded.
pub(crate) static ROOT_CONSOLE_SEEDED: AtomicBool = AtomicBool::new(false);

//==================================================================================================
// Functions
//==================================================================================================

/// Returns the selected process identifier.
#[inline]
pub(crate) fn current_pid() -> ProcessIdentifier {
    ProcessIdentifier::from(CURRENT_PID.load(Ordering::Relaxed))
}

/// Returns the root/init process identifier.
pub(crate) fn root_process_identifier() -> ProcessIdentifier {
    ProcessIdentifier::INIT
}

/// Selects the process on whose behalf subsequent VFS operations are performed.
pub fn set_current_process(pid: ProcessIdentifier) {
    {
        let mut processes = PROCESSES.lock();
        processes.entry(pid).or_insert_with(ProcessState::new);
    }
    CURRENT_PID.store(i32::from(pid), Ordering::Relaxed);
}

/// Returns the selected process's current working directory.
pub(crate) fn current_cwd() -> String {
    let processes = PROCESSES.lock();
    processes
        .get(&current_pid())
        .map(|state| state.cwd.clone())
        .unwrap_or_else(|| String::from(DEFAULT_CWD))
}

/// Records the selected process's current working directory.
pub(crate) fn set_current_cwd(cwd: String) {
    let mut processes = PROCESSES.lock();
    processes
        .entry(current_pid())
        .or_insert_with(ProcessState::new)
        .cwd = cwd;
}
