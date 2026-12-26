// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Global filesystem state management.
//!
//! This module manages the global VFS state and provides mount/unmount
//! operations for FAT filesystems. The guest application must call [`init()`]
//! before using any filesystem operations, then use [`mount_image()`] or
//! [`create_mount()`] to add FAT filesystems.
//!
//! # Mount Lifetime
//!
//! A mount that [`mount_image()`] adds is permanent: it can never be unmounted. A mount that
//! [`create_mount()`] adds can be unmounted by [`unmount()`], which refuses to do it while files
//! that were opened from the mount are still open. Only the files of the latter are counted, as
//! the files of a permanent mount cannot outlive it. Conversely, the handles that are never
//! counted, which read a file in place or cannot write, are only handed out for the files of
//! permanent mounts, see [`crate::filesystem::file_raw_region()`] and
//! [`crate::filesystem::open_readonly_locked()`].
//!
//! # Thread Safety
//!
//! A single lock, [`VFS_STATE`], guards the whole [`VfsState`]: the mount table, the memory of the
//! mounts that [`create_mount()`] adds, the number of open files of each of those mounts, and the
//! files of the mounts that are open, which their open file descriptions share. Each change that
//! involves more than one of them is made in one critical section:
//!
//! - Opening a file counts it as open, see [`crate::filesystem::File`], and closing it stops
//!   counting it, see [`close_file()`].
//! - Opening a file gives it its identity, and renaming or removing a file carries its identity
//!   over or detaches it, see [`crate::identity`].
//! - [`create_mount()`] adds a mount and records its memory.
//! - [`unmount()`] checks that a mount has no open files, removes it, and takes back its memory.
//!
//! So [`unmount()`] can never remove a mount while a file is being opened from it.
//!
//! An operation that resolves a path in one critical section and dispatches it in another names the
//! mount by the identifier that the mount table assigned to it, which is never reused, see
//! [`crate::mount::MountId`]. So a change of the mount table in between never redirects the
//! operation to another mount: the operation fails with [`Fat32Error::NotFound`] if the mount was
//! removed. Opening a path of a local mount with [`crate::fd::vfs_open()`] takes the lock only
//! once: it resolves the path and opens what the path names in one critical section, and it
//! allocates the descriptor once the lock is released.
//!
//! The same lock serializes all FAT filesystem and open-file-handle access. Nanvix guests may
//! create kernel threads, so [`crate::filesystem::File`] operations use this same lock after a
//! handle escapes the mount table. The FAT filesystems live in memory, so the lock is never held
//! across blocking I/O, and this crate never holds it across IPC: the VFS daemon forwards the
//! operations of the host filesystem itself.
//!
//! # Lock Ordering
//!
//! [`VFS_STATE`] is the innermost lock of the crate: no other lock of the crate is taken while it is
//! held. A thread may take it while it holds the lock of an open file description, as descriptor
//! I/O does, but never while it holds the process registry lock, as the descriptor table only drops
//! the files that it closes after releasing that lock. Paths are anchored, which may read the
//! process registry and the descriptor table, before the lock is taken.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    filesystem::{
        OpenFileId,
        OpenFiles,
    },
    identity::FileIdentities,
    mount::{
        Mount,
        MountId,
        Vfs,
    },
};
use ::alloc::{
    boxed::Box,
    string::String,
    vec::Vec,
};
use ::fat32::{
    Fat,
    Fat32Error,
    FatFile,
    FatResolvedPath,
    RawMemoryStorage,
};
use ::spin::{
    Mutex,
    MutexGuard,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Minimum FAT image size (64KB for FAT12).
pub const MIN_FAT_SIZE: usize = 64 * 1024;

/// Maximum FAT image size (128MB to prevent excessive memory use).
pub const MAX_FAT_SIZE: usize = 128 * 1024 * 1024;

//==================================================================================================
// Global State
//==================================================================================================

/// Global VFS state, and the lock that serializes FAT filesystem access.
///
/// See the module documentation for what the lock guards, and for the lock ordering.
static VFS_STATE: Mutex<Option<VfsState>> = Mutex::new(None);

//==================================================================================================
// Supporting Types
//==================================================================================================

/// Global VFS state, guarded by [`VFS_STATE`].
pub(crate) struct VfsState {
    /// Mount table and path resolution.
    vfs: Vfs,
    /// Mounts that [`create_mount()`] added, for unmount permission checks and memory
    /// deallocation.
    guest_mounts: Vec<GuestMountInfo>,
    /// Number of open files of each mount that can be unmounted.
    open_file_counts: Vec<OpenFileCount>,
    /// Identities of the named files that are open, which follow the renames and removals that the
    /// VFS makes in the critical sections that make them.
    identities: FileIdentities,
    /// Files of the mounts that are open, which their open file descriptions share.
    open_files: OpenFiles,
}

/// Information about a guest-created mount.
struct GuestMountInfo {
    /// Mount path (e.g., "/scratch").
    path: String,
    /// Pointer to the allocated memory (for deallocation).
    memory_ptr: *mut u8,
    /// Size of the allocated memory.
    memory_size: usize,
}

// SAFETY: GuestMountInfo is only accessed through the VFS_STATE Mutex,
// which ensures exclusive access, until unmount() takes it out of the
// state to free its memory. The raw pointer represents owned heap
// memory that is only accessed by this module.
unsafe impl Send for GuestMountInfo {}

/// Tracks the number of open files for a mount.
struct OpenFileCount {
    /// Mount path that this counter is associated with.
    mount_path: String,
    /// Number of currently open file handles on this mount.
    count: usize,
}

/// Scope guard that frees a heap allocation on drop unless disarmed.
///
/// Used in [`create_mount()`] to ensure the allocated FAT image memory
/// is freed if any step after allocation fails, without duplicating
/// the cleanup logic at every error site.
struct MemoryGuard {
    /// Pointer to the allocated memory.
    ptr: *mut u8,
    /// Size of the allocated memory.
    size: usize,
    /// Whether the guard is still armed (will free on drop).
    armed: bool,
}

impl MemoryGuard {
    /// Creates a new armed guard.
    fn new(ptr: *mut u8, size: usize) -> Self {
        Self {
            ptr,
            size,
            armed: true,
        }
    }

    /// Disarms the guard so the memory will not be freed on drop.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for MemoryGuard {
    fn drop(&mut self) {
        if self.armed {
            // SAFETY: ptr was created from Box::into_raw in create_mount().
            unsafe {
                let _ = Box::from_raw(core::ptr::slice_from_raw_parts_mut(self.ptr, self.size));
            }
        }
    }
}

impl VfsState {
    /// Creates the state of a VFS that has no mounts.
    fn new() -> Self {
        Self {
            vfs: Vfs::new(),
            guest_mounts: Vec::new(),
            open_file_counts: Vec::new(),
            identities: FileIdentities::new(),
            open_files: OpenFiles::new(),
        }
    }

    /// Returns the mount table.
    pub(crate) fn vfs(&self) -> &Vfs {
        &self.vfs
    }

    /// Returns the mount table, for an operation that may change it or the caches that it keeps.
    pub(crate) fn vfs_mut(&mut self) -> &mut Vfs {
        &mut self.vfs
    }

    /// Returns the identities of the named files that are open.
    pub(crate) fn identities_mut(&mut self) -> &mut FileIdentities {
        &mut self.identities
    }

    /// Returns the mount table and the table of the open files, for an operation that changes the
    /// files of a mount that may be open.
    pub(crate) fn mounts_and_open_files(&mut self) -> (&mut Vfs, &mut OpenFiles) {
        (&mut self.vfs, &mut self.open_files)
    }

    /// Returns the table of the open files.
    pub(crate) fn open_files_mut(&mut self) -> &mut OpenFiles {
        &mut self.open_files
    }

    /// Adds a file that was just opened to the table of the open files, see [`OpenFiles::insert()`],
    /// and counts it as open on its mount if the mount can be unmounted.
    pub(crate) fn add_open_file(
        &mut self,
        inner: FatFile<'static>,
        mount_id: MountId,
        path: FatResolvedPath,
        writable: bool,
        tracked_mount: Option<String>,
    ) -> OpenFileId {
        if let Some(mount_path) = &tracked_mount {
            self.increment_open_count(mount_path);
        }
        self.open_files
            .insert(inner, mount_id, path, writable, tracked_mount)
    }

    /// Counts a file as open on a mount that can be unmounted.
    ///
    /// Called in the critical section that opens the file, see [`crate::filesystem::File`], so that
    /// [`unmount()`] never finds the file open but not counted.
    ///
    /// # Parameters
    ///
    /// - `mount_path`: The path of the mount that the file is opened from.
    pub(crate) fn increment_open_count(&mut self, mount_path: &str) {
        for entry in self.open_file_counts.iter_mut() {
            if entry.mount_path == mount_path {
                entry.count += 1;
                return;
            }
        }
        self.open_file_counts.push(OpenFileCount {
            mount_path: String::from(mount_path),
            count: 1,
        });
    }

    /// Stops counting a file that [`VfsState::increment_open_count()`] counted as open.
    ///
    /// Called in the critical section that closes the file, see [`close_file()`].
    ///
    /// # Parameters
    ///
    /// - `mount_path`: The path of the mount that the file was opened from.
    fn decrement_open_count(&mut self, mount_path: &str) {
        for entry in self.open_file_counts.iter_mut() {
            if entry.mount_path == mount_path {
                entry.count = entry.count.saturating_sub(1);
                return;
            }
        }
    }

    /// Returns the number of open files that are counted for the given mount.
    pub(crate) fn open_file_count(&self, mount_path: &str) -> usize {
        self.open_file_counts
            .iter()
            .find(|entry| entry.mount_path == mount_path)
            .map_or(0, |entry| entry.count)
    }

    /// Adds a mount that [`create_mount()`] created, and records its memory.
    ///
    /// # Errors
    ///
    /// Returns [`Fat32Error::AlreadyExists`] if a mount already exists at the same path. The mount
    /// is then dropped, and its memory is not recorded.
    fn add_guest_mount(&mut self, mount: Mount, info: GuestMountInfo) -> Result<(), Fat32Error> {
        self.vfs.add_mount(mount)?;
        self.guest_mounts.push(info);
        Ok(())
    }

    /// Removes a mount that [`create_mount()`] added, unless files that were opened from it are
    /// still open.
    ///
    /// A file is counted as open in the critical section that opens it, so checking the count and
    /// removing the mount in this one keeps a file from being opened from the mount while it is
    /// removed. The removed mount is dropped before this returns, while its memory is still
    /// allocated, because unmounting a FAT filesystem writes its clean-shutdown flag back to the
    /// image.
    ///
    /// # Parameters
    ///
    /// - `mount_path`: The path of the mount to remove.
    ///
    /// # Returns
    ///
    /// The information about the removed mount, whose memory the caller must free.
    ///
    /// # Errors
    ///
    /// - [`Fat32Error::NotFound`] if no mount exists at this path.
    /// - [`Fat32Error::PermissionDenied`] if the mount was not created by [`create_mount()`].
    /// - [`Fat32Error::FileLocked`] if files are still open on this mount.
    fn remove_guest_mount(&mut self, mount_path: &str) -> Result<GuestMountInfo, Fat32Error> {
        let Some(index) = self.guest_mounts.iter().position(|m| m.path == mount_path) else {
            let mount_exists: bool = self.vfs.mounts().any(|m| m.path() == mount_path);
            return Err(if mount_exists {
                Fat32Error::PermissionDenied
            } else {
                Fat32Error::NotFound
            });
        };
        if self.open_file_count(mount_path) > 0 {
            return Err(Fat32Error::FileLocked);
        }

        self.vfs.remove_mount(mount_path).map(drop)?;
        // No file of the removed mount is open, so a mount that is later created at the same path
        // starts with a fresh count.
        self.open_file_counts
            .retain(|entry| entry.mount_path != mount_path);
        Ok(self.guest_mounts.remove(index))
    }
}

//==================================================================================================
// Public Functions
//==================================================================================================

/// Initializes the filesystem with an empty VFS.
///
/// Must be called before any other filesystem operations.
///
/// # Errors
///
/// Returns [`Fat32Error::NotSupported`] if the filesystem is already
/// initialized.
pub fn init() -> Result<(), Fat32Error> {
    let mut state = lock_state();
    if state.is_some() {
        return Err(Fat32Error::NotSupported);
    }

    *state = Some(VfsState::new());
    Ok(())
}

/// Returns true if the filesystem is initialized.
#[must_use]
pub fn is_initialized() -> bool {
    lock_state().is_some()
}

///
/// # Description
///
/// Mounts an existing FAT image from a memory region.
///
/// The mount is permanent: it can never be unmounted, see [`Mount::into_permanent()`]. The files
/// that are opened from it are not counted, because they cannot outlive it.
///
/// # Parameters
///
/// - `mount_path`: Absolute path where the mount will be accessible
///   (e.g., "/data"). Must start with "/".
/// - `ptr`: Pointer to the FAT image in memory.
/// - `size`: Size of the memory region in bytes.
/// - `readonly`: If `true`, the mount is marked read-only.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if `init()` has not been called.
/// - [`Fat32Error::InvalidPath`] if `mount_path` doesn't start with "/".
/// - [`Fat32Error::InvalidArgument`] if `ptr` is null or `size` is zero.
/// - [`Fat32Error::AlreadyExists`] if a mount already exists at this path.
/// - [`Fat32Error::IoError`] if the FAT image is invalid or corrupted.
///
/// # Safety
///
/// The caller must ensure:
/// - `ptr` points to valid memory containing a FAT filesystem image.
/// - The memory remains valid for the lifetime of the mount.
/// - The memory region is at least `size` bytes.
/// - Nothing else modifies the memory region while it is mounted, because a mount only tracks the
///   modifications that it makes itself (see [`Fat::epoch()`]), which the VFS uses to validate the
///   metadata that it caches. In particular, the region must not be mounted twice, unless both
///   mounts are read-only, as a mount does not see what the other one does.
pub unsafe fn mount_image(
    mount_path: &str,
    ptr: *mut u8,
    size: usize,
    readonly: bool,
) -> Result<(), Fat32Error> {
    if !mount_path.starts_with('/') {
        return Err(Fat32Error::InvalidPath);
    }

    // SAFETY: Caller guarantees memory region validity, and that nothing else modifies it.
    let fat: Fat = if readonly {
        unsafe { Fat::from_memory_readonly(ptr as *const u8, size)? }
    } else {
        unsafe { Fat::from_memory(ptr, size)? }
    };
    let mount: Mount = Mount::new(String::from(mount_path), fat, readonly)?.into_permanent();

    with_state(|state| state.vfs_mut().add_mount(mount))
}

/// Creates a new in-memory FAT filesystem and mounts it.
///
/// Allocates memory from the guest heap, formats it as FAT, and registers
/// it in the VFS at the given mount path.
///
/// # Parameters
///
/// - `mount_path`: Absolute path where the mount will be accessible.
///   Must start with "/" and not conflict with existing mounts.
/// - `size`: Size in bytes for the FAT image. Must be between
///   [`MIN_FAT_SIZE`] and [`MAX_FAT_SIZE`].
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if `init()` has not been called.
/// - [`Fat32Error::InvalidPath`] if `mount_path` doesn't start with "/".
/// - [`Fat32Error::InvalidArgument`] if `size` is out of range.
/// - [`Fat32Error::AlreadyExists`] if a mount already exists at this path.
/// - [`Fat32Error::IoError`] if formatting fails.
pub fn create_mount(mount_path: &str, size: usize) -> Result<(), Fat32Error> {
    if !mount_path.starts_with('/') {
        return Err(Fat32Error::InvalidPath);
    }

    if size < MIN_FAT_SIZE {
        return Err(Fat32Error::InvalidArgument);
    }
    if size > MAX_FAT_SIZE {
        return Err(Fat32Error::InvalidArgument);
    }

    // Check VFS is initialized (brief lock).
    {
        let state = lock_state();
        if state.is_none() {
            return Err(Fat32Error::NotInitialized);
        }
    }

    // Allocate memory for the FAT image (no lock held — allocation may be slow).
    let memory: Box<[u8]> = alloc::vec![0u8; size].into_boxed_slice();
    let memory_ptr: *mut u8 = Box::into_raw(memory) as *mut u8;

    // Guard ensures the heap allocation is freed on any error path.
    let mut guard: MemoryGuard = MemoryGuard::new(memory_ptr, size);

    // Format the memory as FAT.
    // SAFETY: memory_ptr points to valid, zeroed memory of `size` bytes.
    unsafe { format_fat_in_memory(memory_ptr, size)? };

    // Create Fat from the formatted memory.
    // SAFETY: memory_ptr points to valid FAT image of `size` bytes, which this function allocated
    // and shares with nothing but the mount, so nothing else modifies it.
    let fat: Fat = unsafe { Fat::from_memory(memory_ptr, size)? };

    let mount: Mount = Mount::new(String::from(mount_path), fat, false)?;
    let info: GuestMountInfo = GuestMountInfo {
        path: String::from(mount_path),
        memory_ptr,
        memory_size: size,
    };

    // Add the mount to the VFS and track it as a guest-created mount in one critical section, so
    // that `unmount()` finds the memory of every mount that it can remove.
    with_state(|state| state.add_guest_mount(mount, info))?;

    // Mount succeeded — disarm the guard so memory is not freed.
    guard.disarm();

    Ok(())
}

/// Unmounts a guest-created FAT mount and frees its memory.
///
/// Only mounts created via [`create_mount()`] can be unmounted. The mounts that [`mount_image()`]
/// adds are permanent, so attempting to unmount one fails with [`Fat32Error::PermissionDenied`].
///
/// # Parameters
///
/// - `mount_path`: The path of the mount to remove.
///
/// # Errors
///
/// - [`Fat32Error::NotInitialized`] if `init()` has not been called.
/// - [`Fat32Error::NotFound`] if no mount exists at this path.
/// - [`Fat32Error::PermissionDenied`] if mount was not created by
///   [`create_mount()`].
/// - [`Fat32Error::FileLocked`] if files are still open on this mount.
pub fn unmount(mount_path: &str) -> Result<(), Fat32Error> {
    // Check that the mount can be unmounted and remove it in one critical section, so that no file
    // can be opened from the mount in between. The removed mount is dropped before its memory is
    // freed below.
    let info: GuestMountInfo = with_state(|state| state.remove_guest_mount(mount_path))?;

    // Free the memory.
    // SAFETY: info.memory_ptr was created from Box::into_raw in
    // create_mount().
    unsafe {
        let _ =
            Box::from_raw(core::ptr::slice_from_raw_parts_mut(info.memory_ptr, info.memory_size));
    }

    Ok(())
}

//==================================================================================================
// Internal Functions
//==================================================================================================

/// Takes the lock of the VFS state.
///
/// Every operation takes [`VFS_STATE`] through this function, so that the unit tests can count how
/// many times an operation takes the lock.
fn lock_state() -> MutexGuard<'static, Option<VfsState>> {
    #[cfg(test)]
    crate::tests::count_state_lock();
    VFS_STATE.lock()
}

/// Executes a closure while holding the lock that serializes access to FAT storage.
///
/// Unlike [`with_state()`], this helper does not require the VFS to be initialized because an open
/// file handle already proves that its backing filesystem was initialized. It is used when the
/// handle itself, rather than the mount table, is sufficient to perform an operation.
pub(crate) fn with_storage_lock<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let _state = lock_state();
    f()
}

/// Executes a closure with exclusive access to the VFS state.
///
/// Locks the global VFS state, verifies it is initialized, and passes it to the closure. The lock
/// is released when the closure returns, so everything that the closure does happens in one
/// critical section.
///
/// # Errors
///
/// Returns [`Fat32Error::NotInitialized`] if `init()` has not been called.
pub(crate) fn with_state<F, R>(f: F) -> Result<R, Fat32Error>
where
    F: FnOnce(&mut VfsState) -> Result<R, Fat32Error>,
{
    let mut state = lock_state();
    let state: &mut VfsState = state.as_mut().ok_or(Fat32Error::NotInitialized)?;
    f(state)
}

/// Executes a closure on the FAT file of an open file, in one critical section.
///
/// # Parameters
///
/// - `id`: The open file, see [`OpenFiles`].
/// - `f`: The operation on the FAT file.
///
/// # Errors
///
/// Returns [`Fat32Error::IoError`] if the FAT file could not follow its directory entry after a
/// rename, see [`OpenFiles::renamed()`], and the error of `f` otherwise.
pub(crate) fn with_open_file<F, R>(id: OpenFileId, f: F) -> Result<R, Fat32Error>
where
    F: FnOnce(&mut FatFile<'static>) -> Result<R, Fat32Error>,
{
    let mut state = lock_state();
    let state: &mut VfsState = state.as_mut().ok_or(Fat32Error::NotInitialized)?;
    let file: &mut FatFile<'static> = state.open_files.get_mut(id).ok_or(Fat32Error::IoError)?;
    f(file)
}

/// Closes a handle of an open file.
///
/// Once the last handle of the file is closed, it drops the FAT file, removes the file if it was
/// unlinked while it was open, and stops counting it as open on its mount, in one critical section,
/// so that [`unmount()`] never finds the file counted once it is closed.
///
/// # Parameters
///
/// - `id`: The open file, see [`OpenFiles`].
pub(crate) fn close_file(id: OpenFileId) {
    let mut guard = lock_state();
    let Some(state) = guard.as_mut() else {
        return;
    };
    let Some(closed) = state.open_files.release(id) else {
        return;
    };
    if let Some(path) = closed.unlinked_path {
        if let Some(mount) = state.vfs.get_mount_by_id(closed.mount_id) {
            // The file left the namespace when it was unlinked, so a failure here only leaves its
            // data under its hidden name, which no listing shows.
            let _ = mount.fat().unlink(&path);
        }
    }
    if let Some(mount_path) = closed.tracked_mount {
        state.decrement_open_count(&mount_path);
    }
}

/// Formats a memory region as a FAT filesystem.
///
/// # Safety
///
/// The caller must ensure:
/// - `ptr` points to valid, writable memory of at least `size` bytes.
/// - The memory is not accessed by other code during formatting.
unsafe fn format_fat_in_memory(ptr: *mut u8, size: usize) -> Result<(), Fat32Error> {
    // SAFETY: Caller guarantees ptr/size validity.
    let mut storage: RawMemoryStorage = unsafe { RawMemoryStorage::new(ptr, size)? };

    let options = ::fatfs::FormatVolumeOptions::new();
    ::fatfs::format_volume(&mut storage, options).map_err(|_| Fat32Error::IoError)?;

    Ok(())
}

//==================================================================================================
// Unit Tests
//==================================================================================================

#[cfg(test)]
#[allow(clippy::expect_used)]
mod tests;
