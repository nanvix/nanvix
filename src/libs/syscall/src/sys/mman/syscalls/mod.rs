// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

#[cfg(feature = "dlfcn")]
use crate::sys::mman::segments::push_pieces;
use crate::{
    rpc::SignalMaskGuard,
    safe::mem::segment::MemorySegment,
    sys::mman::{
        file::FileMapping,
        segments::{
            merge_adjacent,
            remove_range,
            unmap_remaining_pages,
            Segment,
        },
    },
};
use ::alloc::{
    collections::BTreeMap,
    vec::Vec,
};
use ::core::ops::{
    Deref,
    DerefMut,
};
use ::spin::{
    Lazy,
    Mutex,
    MutexGuard,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::mm::__kcall_munmap,
    mm::{
        Address,
        VirtualAddress,
    },
    pm::ProcessIdentifier,
};
use ::sysalloc::vaddr;

//==================================================================================================
// Modules
//==================================================================================================

pub mod file;
pub mod madvise;
pub mod mlock;
pub mod mmap;
pub mod mprotect;
pub mod mremap;
pub mod msync;
pub mod munlock;
pub mod munmap;

//==================================================================================================
// Re-exports
//==================================================================================================

/// Re-export the unified virtual address space reservation from `sysalloc`.
pub use ::sysalloc::vaddr::reserve as mmap_reserve;

//==================================================================================================
// Global Variables
//==================================================================================================

/// Memory segments that are mapped, runs of shared mappings of files, and ranges in flight. Lock
/// them with [`lock_segments()`].
static MMAP_SEGMENTS: Lazy<Mutex<Segments>> = Lazy::new(|| {
    Mutex::new(Segments {
        mapped: BTreeMap::new(),
        files: BTreeMap::new(),
        in_flight: Vec::new(),
    })
});

//==================================================================================================
// Structures
//==================================================================================================

/// Memory segments that are mapped, runs of shared mappings of files, and ranges in flight.
struct Segments {
    /// Map of memory segments that are currently mapped, keyed by base address. Segments do not
    /// overlap, and each page that `mmap()` or `mremap()` mapped and that is not unmapped yet is
    /// owned by exactly one segment.
    mapped: BTreeMap<VirtualAddress, MemorySegment>,
    /// Map of the runs of the shared mappings of files, keyed by base address. Each page of a run
    /// is also owned by a segment of `mapped`, and the pages of a range are removed from both maps
    /// at once (see [`remove_pages()`]), so that no run holds a page of a range in flight.
    files: BTreeMap<VirtualAddress, FileMapping>,
    /// Base address and size of the ranges in flight: the ranges of the mmap region that a thread
    /// maps or unmaps with the map unlocked, and that no segment of the map owns. They are the range
    /// that `mmap()` reserved for a segment that it maps, the ranges of the segments that `munmap()`
    /// and `mremap()` removed from the map, and the ranges of the libraries that `dlclose()`
    /// unloads. The pages of such a range that are mapped, if any, are its highest ones. Each range
    /// stays reserved until its record is removed, under the lock, so that the child of a `fork()`
    /// that duplicates the process meanwhile can finish the operation (see
    /// [`unlock_segments_in_child()`]).
    in_flight: Vec<(VirtualAddress, usize)>,
}

/// Map of memory segments that the calling thread locked, which keeps the signals that the thread
/// could catch blocked until the map is unlocked (see also [`unlock_and_discard()`]).
struct LockedSegments {
    /// Guard of the map. It is declared first so that it is dropped first: the map is unlocked
    /// before the signal mask is restored.
    segments: MutexGuard<'static, Segments>,
    /// Guard of the signal mask of the calling thread.
    _signal_mask: SignalMaskGuard,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Segments {
    ///
    /// # Description
    ///
    /// Records a range as in flight.
    ///
    /// # Parameters
    ///
    /// - `base`: Base address of the range.
    /// - `size`: Size of the range in bytes.
    ///
    /// # Returns
    ///
    /// On success, empty is returned. On failure, an error is returned instead, and the range is not
    /// recorded.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OutOfMemory`]: The record cannot be allocated.
    ///
    fn record_in_flight(&mut self, base: VirtualAddress, size: usize) -> Result<(), Error> {
        if self.in_flight.try_reserve(1).is_err() {
            let reason: &str = "cannot record range in flight";
            ::syslog::warn!("record_in_flight(): {reason} (base={base:?}, size={size})");
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }
        self.in_flight.push((base, size));
        Ok(())
    }

    ///
    /// # Description
    ///
    /// Removes the records of the ranges in flight that start in a range.
    ///
    /// # Parameters
    ///
    /// - `base`: Base address of the range.
    /// - `size`: Size of the range in bytes.
    ///
    fn forget_in_flight(&mut self, base: VirtualAddress, size: usize) {
        let start: usize = base.into_raw_value();
        let end: usize = start.saturating_add(size);
        self.in_flight
            .retain(|(record, _)| !(start..end).contains(&record.into_raw_value()));
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Deref for LockedSegments {
    type Target = BTreeMap<VirtualAddress, MemorySegment>;

    fn deref(&self) -> &Self::Target {
        &self.segments.mapped
    }
}

impl DerefMut for LockedSegments {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.segments.mapped
    }
}

impl Segment for MemorySegment {
    fn base(&self) -> VirtualAddress {
        MemorySegment::base(self)
    }

    fn capacity(&self) -> usize {
        MemorySegment::capacity(self)
    }

    fn split_off(&mut self, at: VirtualAddress) -> Result<Self, Error> {
        MemorySegment::split_off(self, at)
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Locks the map of memory segments before the calling process is duplicated. This is the
/// `prepare` fork handler of the map.
///
/// # Safety
///
/// Signal delivery must be blocked, and the caller must not map, unmap, or change the protection of
/// memory until [`unlock_segments_after_fork()`] runs in the parent, and
/// [`unlock_segments_in_child()`] in the child.
///
pub(crate) unsafe fn lock_segments_for_fork() {
    // Complete the initialization of the map first, so that no initialization is in progress when
    // the process is duplicated.
    let segments: &Mutex<Segments> = Lazy::force(&MMAP_SEGMENTS);
    ::core::mem::forget(segments.lock());
}

///
/// # Description
///
/// Unlocks the map of memory segments that [`lock_segments_for_fork()`] locked. This is the
/// `parent` fork handler of the map.
///
/// # Safety
///
/// [`lock_segments_for_fork()`] must have locked the map of the calling process.
///
pub(crate) unsafe fn unlock_segments_after_fork() {
    // SAFETY: `lock_segments_for_fork()` forgot the unique guard that locked this process's copy.
    unsafe {
        MMAP_SEGMENTS.force_unlock();
    }
}

///
/// # Description
///
/// Finishes, in the child, the operations that threads of the parent were running on ranges in
/// flight when the process was duplicated, and then unlocks the map of memory segments that
/// [`lock_segments_for_fork()`] locked. These threads do not exist in the child, whose map does not
/// track these ranges, so nothing else would unmap or release them. The pages of each range that
/// are still mapped are unmapped, and the range is released to the virtual address allocator,
/// unless one of its pages could not be unmapped. Adjacent ranges, such as the pieces of the range
/// of a library, are released at once, as their owner would have released them: a range that is
/// adjacent to no free range takes an entry of the free list of the allocator, which may be full.
/// The shared mappings of files are reset first (see [`file::reset_in_child()`]). This is the
/// `child` fork handler of the map.
///
/// # Safety
///
/// [`lock_segments_for_fork()`] must have locked the map in the parent of the calling process,
/// which has a single thread. The `child` fork handlers of the virtual address allocator and of the
/// heap must have run already.
///
pub(crate) unsafe fn unlock_segments_in_child() {
    // SAFETY: `lock_segments_for_fork()` forgot the unique guard that locked the map of the parent,
    // and no other thread exists in the child to hold the copy of the child.
    unsafe {
        MMAP_SEGMENTS.force_unlock();
    }
    let mut segments: MutexGuard<'static, Segments> = MMAP_SEGMENTS.lock();
    file::reset_in_child(&mut segments);
    let mut in_flight: Vec<(VirtualAddress, usize)> = ::core::mem::take(&mut segments.in_flight);
    if in_flight.is_empty() {
        return;
    }

    // The cached getpid() is correct in a child, because every fork path invalidates it.
    let pid: ProcessIdentifier = match ::sys::kcall::pm::getpid() {
        Ok(pid) => pid,
        Err(_error) => {
            ::syslog::warn!(
                "unlock_segments_in_child(): failed to get pid, leaking ranges (count={}, \
                 error={_error:?})",
                in_flight.len()
            );
            return;
        },
    };
    in_flight.sort_unstable_by_key(|(base, _)| *base);
    in_flight.retain(|&(base, size)| {
        let unmapped: bool = unmap_remaining_pages(base, size, |page| __kcall_munmap(pid, page));
        if !unmapped {
            ::syslog::warn!(
                "unlock_segments_in_child(): failed to unmap range, leaking it (base={base:?}, \
                 size={size})"
            );
        }
        unmapped
    });
    for (base, size) in merge_adjacent(in_flight.iter().copied()) {
        if let Err(_error) = vaddr::release(base, size) {
            ::syslog::warn!(
                "unlock_segments_in_child(): failed to release range (base={base:?}, size={size}, \
                 error={_error:?})"
            );
        }
    }
    drop(segments);
}

///
/// # Description
///
/// Locks the map of memory segments.
///
/// The lock is held across kernel calls, for example one per page in `mprotect()`, so the signals
/// that the calling thread could catch stay blocked until the map is unlocked: a handler may call
/// `fork()`, which takes the lock. The calling thread also waits for pending forks before it takes
/// the lock, so that a fork does not starve behind threads that take the lock back to back.
///
/// # Returns
///
/// On success, the locked map is returned. On failure, an error is returned instead.
///
fn lock_segments() -> Result<LockedSegments, Error> {
    // The calling thread holds none of the locks that `fork()` takes.
    crate::fork_gate::wait();
    let signal_mask: SignalMaskGuard = match SignalMaskGuard::block_all() {
        Ok(signal_mask) => signal_mask,
        Err(error) => {
            ::syslog::warn!("lock_segments(): failed to block signals (error={error:?})");
            return Err(error);
        },
    };
    Ok(LockedSegments {
        segments: MMAP_SEGMENTS.lock(),
        _signal_mask: signal_mask,
    })
}

///
/// # Description
///
/// Locks the map of memory segments again, for a thread that unlocked it and kept the signals that
/// it could catch blocked since. Like [`lock_segments()`], it waits for pending forks first.
///
/// # Returns
///
/// The guard of the map.
///
fn relock_segments() -> MutexGuard<'static, Segments> {
    // The calling thread holds none of the locks that `fork()` takes.
    crate::fork_gate::wait();
    MMAP_SEGMENTS.lock()
}

///
/// # Description
///
/// Unlocks the map of memory segments, then unmaps memory segments that are no longer in it, and
/// releases the range of each of them to the virtual address allocator once all of its pages are
/// unmapped. The range of a segment with a page that could not be unmapped stays reserved: the
/// allocator must not hand out a page that is still mapped, because the next owner of the page
/// expects to map it.
///
/// The pages are unmapped with the map unlocked, so that other threads do not wait for the whole
/// unmapping. The ranges are recorded as in flight before the map is unlocked. Once the pages of
/// every segment are unmapped, the map is locked again, and the records are removed, and the ranges
/// released, in a single critical section. So `fork()`, which locks the map, duplicates the process
/// either before both, and the child finishes the unmapping (see [`unlock_segments_in_child()`]), or
/// after both.
///
/// The signals that the calling thread could catch stay blocked until the segments are discarded:
/// discarding them frees heap memory, and the holders of the heap do not block signals, so a
/// handler that interrupted the thread while it holds the heap, and called `fork()`, would wait for
/// the heap forever. Nor can a handler of the thread call `fork()` while the ranges are recorded,
/// so the unmapping never resumes in a child.
///
/// # Parameters
///
/// - `segments`: Locked map of memory segments.
/// - `removed`: Segments to unmap, which are no longer in the map, and whose ranges are reserved.
/// - `files`: Runs of shared mappings of files that were removed with the segments. Dropping them
///   closes the descriptors that no run uses anymore (see `SharedFile`).
///
fn unlock_and_discard(
    segments: LockedSegments,
    removed: Vec<MemorySegment>,
    files: Vec<FileMapping>,
) {
    let LockedSegments {
        segments,
        _signal_mask: signal_mask,
    } = segments;
    // Every value that owns heap memory, or a descriptor, is dropped in discard(), which unlocks
    // the map, or here, before the signal mask is restored.
    discard(segments, removed);
    drop(files);
    drop(signal_mask);
}

///
/// # Description
///
/// Removes the pages of a range from the map of memory segments, and from the map of the runs of
/// shared mappings of files, splitting the segments and the runs that lie partly in the range (see
/// [`remove_range()`]).
///
/// # Parameters
///
/// - `segments`: Locked map of memory segments.
/// - `start`: Page-aligned start address of the range.
/// - `end`: Page-aligned end address of the range (exclusive).
///
/// # Returns
///
/// On success, the removed segments and runs are returned. On failure, an error is returned
/// instead, and no page is removed.
///
fn remove_pages(
    segments: &mut LockedSegments,
    start: VirtualAddress,
    end: VirtualAddress,
) -> Result<(Vec<MemorySegment>, Vec<FileMapping>), Error> {
    let files: Vec<FileMapping> = remove_range(&mut segments.segments.files, start, end)?;
    match remove_range(&mut segments.segments.mapped, start, end) {
        Ok(removed) => Ok((removed, files)),
        Err(error) => {
            // Put the runs back, as their pages stay mapped.
            for file in files {
                segments.segments.files.insert(file.base(), file);
            }
            Err(error)
        },
    }
}

///
/// # Description
///
/// Discards memory segments for [`unlock_and_discard()`], which keeps the signals that the calling
/// thread could catch blocked meanwhile.
///
/// # Parameters
///
/// - `segments`: Locked map of memory segments. It is unlocked while the pages are unmapped.
/// - `removed`: Segments to unmap, which are no longer in the map, and whose ranges are reserved.
///
fn discard(mut segments: MutexGuard<'static, Segments>, removed: Vec<MemorySegment>) {
    if removed.is_empty() {
        return;
    }

    // Range of each segment, and whether all of its pages are unmapped.
    let mut outcomes: Vec<(VirtualAddress, usize, bool)> = Vec::new();
    if outcomes.try_reserve_exact(removed.len()).is_err()
        || segments.in_flight.try_reserve(removed.len()).is_err()
    {
        // Without a record, the child of a fork() could not find the ranges, so they are unmapped
        // before the map is unlocked, which keeps fork() from duplicating the process meanwhile.
        ::syslog::warn!("discard(): cannot record ranges, unmapping them with the map locked");
        removed.into_iter().for_each(unmap_and_release);
        return;
    }
    segments.in_flight.extend(
        removed
            .iter()
            .map(|segment| (segment.base(), segment.capacity())),
    );
    drop(segments);

    for segment in removed {
        let base: VirtualAddress = segment.base();
        let size: usize = segment.capacity();
        let unmapped: bool = match segment.unmap() {
            Ok(()) => true,
            Err(_error) => {
                ::syslog::warn!(
                    "discard(): failed to unmap segment, leaking its range (base={base:?}, \
                     size={size}, error={_error:?})"
                );
                false
            },
        };
        outcomes.push((base, size, unmapped));
    }

    // The signals are still blocked, so only the map is locked again.
    let mut segments: MutexGuard<'static, Segments> = relock_segments();
    outcomes.sort_unstable_by_key(|(base, ..)| *base);
    segments.in_flight.retain(|(base, _)| {
        outcomes
            .binary_search_by_key(base, |(key, ..)| *key)
            .is_err()
    });
    for (base, size, unmapped) in outcomes {
        if !unmapped {
            continue;
        }
        if let Err(_error) = vaddr::release(base, size) {
            ::syslog::warn!(
                "discard(): failed to release range (base={base:?}, size={size}, error={_error:?})"
            );
        }
    }
}

///
/// # Description
///
/// Unmaps a memory segment that is not in the map of memory segments, and releases its range to the
/// virtual address allocator once all of its pages are unmapped. The range of a segment with a page
/// that could not be unmapped stays reserved: the allocator must not hand out a page that is still
/// mapped, because the next owner of the page expects to map it. Unlike [`unlock_and_discard()`],
/// it records nothing for the child of a `fork()`.
///
/// # Parameters
///
/// - `segment`: Segment to unmap, whose range is reserved.
///
fn unmap_and_release(segment: MemorySegment) {
    let base: VirtualAddress = segment.base();
    let size: usize = segment.capacity();
    if let Err(_error) = segment.unmap() {
        ::syslog::warn!(
            "unmap_and_release(): failed to unmap segment, leaking its range (base={base:?}, \
             size={size}, error={_error:?})"
        );
    } else if let Err(_error) = vaddr::release(base, size) {
        ::syslog::warn!(
            "unmap_and_release(): failed to release range (base={base:?}, size={size}, \
             error={_error:?})"
        );
    }
}

///
/// # Description
///
/// Records a range whose pages the calling thread is about to unmap with the map unlocked, such as
/// the range of a library that `dlclose()` unloads, as in flight. So the child of a `fork()` that
/// duplicates the process before [`release_unmapped()`] releases the range unmaps its pages that
/// are still mapped, and releases it (see [`unlock_segments_in_child()`]). The range is recorded in
/// pieces (see [`push_pieces()`]), so that the pages of each piece that are still mapped are its
/// highest ones while each run of mapped pages of the range is unmapped from its lowest page up.
///
/// The caller holds the registry of libraries, which `fork()` takes before the map, and before it
/// announces itself, so the map is locked without waiting for pending forks, and the child of a
/// `fork()` finds the range either owned by a library or in flight. The signals that the calling
/// thread could catch must stay blocked until it calls [`release_unmapped()`]: a handler that
/// forked meanwhile would have the child both finish the unmapping and resume it.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `size`: Size of the range in bytes.
/// - `runs`: Base address and size of the runs of mapped pages of the range, in ascending address
///   order.
///
/// # Returns
///
/// On success, empty is returned. On failure, an error is returned instead, and nothing is
/// recorded.
///
/// # Errors
///
/// - [`ErrorCode::OutOfMemory`]: The records cannot be allocated.
///
#[cfg(feature = "dlfcn")]
pub(crate) fn record_unmapping(
    base: VirtualAddress,
    size: usize,
    runs: impl ExactSizeIterator<Item = (VirtualAddress, usize)>,
) -> Result<(), Error> {
    let mut segments: MutexGuard<'static, Segments> = MMAP_SEGMENTS.lock();
    if segments
        .in_flight
        .try_reserve(runs.len().saturating_add(1))
        .is_err()
    {
        let reason: &str = "cannot record range in flight";
        ::syslog::warn!("record_unmapping(): {reason} (base={base:?}, size={size})");
        return Err(Error::new(ErrorCode::OutOfMemory, reason));
    }
    push_pieces(&mut segments.in_flight, base, size, runs);
    Ok(())
}

///
/// # Description
///
/// Removes the records of a range that [`record_unmapping()`] recorded, once the calling thread
/// unmapped its pages, and releases the range to the virtual address allocator in the same critical
/// section. So `fork()`, which locks the map, duplicates the process either before both, and the
/// child finishes the unmapping (see [`unlock_segments_in_child()`]), or after both. The range stays
/// reserved if one of its pages could not be unmapped: the allocator must not hand out a page that
/// is still mapped, because the next owner of the page expects to map it.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `size`: Size of the range in bytes.
/// - `unmapped`: Whether every page of the range is unmapped.
///
#[cfg(feature = "dlfcn")]
pub(crate) fn release_unmapped(base: VirtualAddress, size: usize, unmapped: bool) {
    // The signals are still blocked since the range was recorded, so only the map is locked again.
    let mut segments: MutexGuard<'static, Segments> = relock_segments();
    segments.forget_in_flight(base, size);
    if !unmapped {
        return;
    }
    if let Err(_error) = vaddr::release(base, size) {
        ::syslog::warn!(
            "release_unmapped(): failed to release range (base={base:?}, size={size}, \
             error={_error:?})"
        );
    }
}

fn validate_mapped_lock_range(
    name: &'static str,
    addr: VirtualAddress,
    length: usize,
) -> Result<(), Error> {
    let segments: LockedSegments = lock_segments()?;
    let mapped: bool = crate::sys::mman::bindings::is_lock_range_mapped(
        addr.into_raw_value(),
        length,
        segments
            .iter()
            .map(|(segment_base, segment)| (segment_base.into_raw_value(), segment.capacity())),
    );

    if mapped {
        Ok(())
    } else {
        let reason: &'static str = "memory range is not mapped";
        ::syslog::warn!("{name}(): {reason} (addr={addr:?}, length={length})");
        Err(Error::new(ErrorCode::OutOfMemory, reason))
    }
}
