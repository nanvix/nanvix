// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    rpc::SignalMaskGuard,
    safe::mem::segment::MemorySegment,
    sys::mman::segments::Segment,
};
use ::alloc::collections::BTreeMap;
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
    mm::{
        Address,
        VirtualAddress,
    },
};

//==================================================================================================
// Modules
//==================================================================================================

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

/// Map of memory segments that are currently mapped, keyed by base address. Segments do not
/// overlap, and each page that `mmap()` or `mremap()` mapped and that is not unmapped yet is owned
/// by exactly one segment. Lock it with [`lock_segments()`].
static MMAP_SEGMENTS: Lazy<Mutex<BTreeMap<VirtualAddress, MemorySegment>>> =
    Lazy::new(|| Mutex::new(BTreeMap::new()));

//==================================================================================================
// Structures
//==================================================================================================

/// Map of memory segments that the calling thread locked, which keeps the signals that the thread
/// could catch blocked until the map is unlocked.
struct LockedSegments {
    /// Guard of the map. It is declared first so that it is dropped first: the map is unlocked
    /// before the signal mask is restored.
    segments: MutexGuard<'static, BTreeMap<VirtualAddress, MemorySegment>>,
    /// Guard of the signal mask of the calling thread.
    _signal_mask: SignalMaskGuard,
}

/// Holds the lock of the map of memory segments across a process duplication.
pub(crate) struct MmapSegmentsForkGuard {
    _private: (),
}

//==================================================================================================
// Implementations
//==================================================================================================

impl MmapSegmentsForkGuard {
    /// Locks the map of memory segments before duplicating the calling process.
    ///
    /// # Safety
    ///
    /// Signal delivery must be blocked, and the caller must not map, unmap, or change the
    /// protection of memory until this guard is dropped in both the parent and child.
    pub(crate) unsafe fn acquire() -> Self {
        // Complete the initialization of the map first, so that no initialization is in progress
        // when the process is duplicated.
        let segments: &Mutex<BTreeMap<VirtualAddress, MemorySegment>> = Lazy::force(&MMAP_SEGMENTS);
        let guard: MutexGuard<'_, BTreeMap<VirtualAddress, MemorySegment>> = segments.lock();
        ::core::mem::forget(guard);
        Self { _private: () }
    }
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Deref for LockedSegments {
    type Target = BTreeMap<VirtualAddress, MemorySegment>;

    fn deref(&self) -> &Self::Target {
        &self.segments
    }
}

impl DerefMut for LockedSegments {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.segments
    }
}

impl Drop for MmapSegmentsForkGuard {
    fn drop(&mut self) {
        // SAFETY: `acquire()` forgot the unique guard that locked this process's copy. After fork,
        // the parent and child each unlock their own private copy exactly once.
        unsafe {
            MMAP_SEGMENTS.force_unlock();
        }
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
    // The calling thread holds none of the locks that the fork guards take.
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
