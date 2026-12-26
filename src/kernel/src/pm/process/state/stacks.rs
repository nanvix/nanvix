// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Modules
//==================================================================================================

#[cfg(feature = "test")]
pub(super) mod test;

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::mem::{
        AccessPermission,
        Address,
        PageAligned,
        VirtualAddress,
    },
    mm::{
        VirtMemoryManager,
        Vmem,
    },
};
use ::alloc::vec::Vec;
use ::arch::mem::PAGE_SIZE;
use ::config::memory_layout::{
    USER_STACK_SIZE,
    USER_STACK_TOP_RAW,
};
use ::core::{
    iter,
    ops::Range,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    pm::ThreadIdentifier,
};

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// Stack range of a thread.
///
#[derive(Clone, Copy)]
struct ThreadStack {
    /// Thread that runs on the stack.
    tid: ThreadIdentifier,
    /// Lowest address of the stack.
    start: usize,
    /// Address past the highest one of the stack.
    end: usize,
}

///
/// # Description
///
/// Stacks of the threads of a process, whose pages the kernel maps on demand: the stack region of
/// the main thread, and the stack range that each thread that `create_thread()` or `duplicate()`
/// created got, until the thread exits. A page of a stack is mapped, zeroed, when a user access to
/// it faults, when a signal frame is built on it, or when a kernel call copies data to or from it.
/// No other page is mapped this way, so that an access to the guard area below a stack still
/// faults.
///
pub struct ThreadStacks {
    /// Stack ranges of the threads.
    ranges: Vec<ThreadStack>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl ThreadStacks {
    ///
    /// # Description
    ///
    /// Creates the stacks of a process whose threads have no stack range yet.
    ///
    /// # Returns
    ///
    /// The stacks of the process.
    ///
    pub const fn new() -> Self {
        Self { ranges: Vec::new() }
    }

    ///
    /// # Description
    ///
    /// Makes room for the stack range of a thread, so that [`Self::insert`] does not allocate.
    ///
    /// # Returns
    ///
    /// Upon success, empty is returned. Upon failure, an error is returned instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OutOfMemory`]: There is not enough memory to record the range.
    ///
    pub fn try_reserve(&mut self) -> Result<(), Error> {
        self.ranges.try_reserve(1).map_err(|_| {
            let reason: &str = "cannot record the stack of a thread";
            error!("{reason} (ranges={})", self.ranges.len());
            Error::new(ErrorCode::OutOfMemory, reason)
        })
    }

    ///
    /// # Description
    ///
    /// Records the stack range of a thread, for which [`Self::try_reserve`] made room.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread that runs on the stack.
    /// - `base`: Lowest address of the stack.
    /// - `size`: Size of the stack in bytes.
    ///
    pub fn insert(&mut self, tid: ThreadIdentifier, base: VirtualAddress, size: usize) {
        let start: usize = base.into_raw_value();
        self.ranges.push(ThreadStack {
            tid,
            start,
            end: start.saturating_add(size),
        });
    }

    ///
    /// # Description
    ///
    /// Forgets the stack ranges of a thread that exits.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread that exits.
    ///
    pub fn remove(&mut self, tid: ThreadIdentifier) {
        self.ranges.retain(|range: &ThreadStack| range.tid != tid);
    }

    ///
    /// # Description
    ///
    /// Forgets the stack ranges of every thread, as replacing the image of the process does.
    ///
    pub fn clear(&mut self) {
        self.ranges.clear();
    }

    ///
    /// # Description
    ///
    /// Returns the stacks of a child that a thread of the process duplicates. The only thread of the
    /// child starts on the stack that it is given, and then resumes on its copy of the stack of the
    /// thread that duplicated the process, so it gets both ranges. A range is recorded once, as
    /// successive generations of children start on the same stack.
    ///
    /// # Parameters
    ///
    /// - `tid`: Thread that duplicates the process.
    /// - `child_tid`: Thread of the child.
    /// - `base`: Lowest address of the stack that the thread of the child starts on.
    /// - `size`: Size of that stack in bytes.
    ///
    /// # Returns
    ///
    /// Upon success, the stacks of the child are returned. Upon failure, an error is returned
    /// instead.
    ///
    /// # Errors
    ///
    /// - [`ErrorCode::OutOfMemory`]: There is not enough memory to record the ranges.
    ///
    pub fn try_duplicate(
        &self,
        tid: ThreadIdentifier,
        child_tid: ThreadIdentifier,
        base: VirtualAddress,
        size: usize,
    ) -> Result<Self, Error> {
        let inherited: usize = self
            .ranges
            .iter()
            .filter(|range: &&ThreadStack| range.tid == tid)
            .count();
        let mut child: Self = Self::new();
        if child.ranges.try_reserve_exact(inherited + 1).is_err() {
            let reason: &str = "cannot record the stacks of the child";
            error!("{reason} (tid={tid:?}, child_tid={child_tid:?})");
            return Err(Error::new(ErrorCode::OutOfMemory, reason));
        }
        child.insert(child_tid, base, size);
        for range in self
            .ranges
            .iter()
            .filter(|range: &&ThreadStack| range.tid == tid)
        {
            if !child.ranges.iter().any(|recorded: &ThreadStack| {
                recorded.start == range.start && recorded.end == range.end
            }) {
                child.ranges.push(ThreadStack {
                    tid: child_tid,
                    ..*range
                });
            }
        }
        Ok(child)
    }

    ///
    /// # Description
    ///
    /// Checks whether an address lies on a stack.
    ///
    /// # Parameters
    ///
    /// - `address`: Address to check.
    ///
    /// # Returns
    ///
    /// `true` if the address lies on a stack, `false` otherwise.
    ///
    pub fn contains(&self, address: usize) -> bool {
        self.spans()
            .any(|stack: Range<usize>| stack.contains(&address))
    }

    ///
    /// # Description
    ///
    /// Maps, zeroed, the pages of a user region that lie on a stack but are not mapped yet. Only the
    /// parts of the region that lie on a stack are scanned. This is best effort: a page that cannot
    /// be mapped is logged and ends the scan, and the caller's check of the region then fails.
    ///
    /// # Parameters
    ///
    /// - `vmem`: Address space of the process.
    /// - `start`: Start address of the region.
    /// - `size`: Size of the region in bytes.
    ///
    /// # Returns
    ///
    /// `true` if a page was mapped, `false` otherwise.
    ///
    pub fn back(&self, vmem: &mut Vmem, start: VirtualAddress, size: usize) -> bool {
        let start: usize = start.into_raw_value();
        let end: usize = match start.checked_add(size) {
            Some(end) => end,
            None => return false,
        };

        let mut backed: bool = false;
        for stack in self.spans() {
            let first: usize = start.max(stack.start);
            let last: usize = end.min(stack.end);
            if first >= last {
                continue;
            }
            let mut page: usize = first & !(PAGE_SIZE - 1);
            while page < last {
                match Self::back_page(vmem, page) {
                    Ok(mapped) => backed |= mapped,
                    Err(error) => {
                        error!("failed to map stack page (page={page:#x}, error={error:?})");
                        return backed;
                    },
                }
                page = match page.checked_add(PAGE_SIZE) {
                    Some(next) => next,
                    None => break,
                };
            }
        }

        backed
    }

    ///
    /// # Description
    ///
    /// Returns the address ranges of the stacks: the stack region of the main thread first, and
    /// then the stack ranges of the threads.
    ///
    /// # Returns
    ///
    /// An iterator over the address ranges of the stacks.
    ///
    fn spans(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        const MAIN_STACK: Range<usize> = USER_STACK_TOP_RAW..USER_STACK_TOP_RAW + USER_STACK_SIZE;
        iter::once(MAIN_STACK).chain(
            self.ranges
                .iter()
                .map(|range: &ThreadStack| range.start..range.end),
        )
    }

    ///
    /// # Description
    ///
    /// Maps a zeroed page, unless the page is mapped already.
    ///
    /// # Parameters
    ///
    /// - `vmem`: Address space of the process.
    /// - `page`: Address of the page.
    ///
    /// # Returns
    ///
    /// Upon success, `true` is returned if the page was mapped, and `false` if it was mapped
    /// already. Upon failure, an error is returned instead.
    ///
    fn back_page(vmem: &mut Vmem, page: usize) -> Result<bool, Error> {
        let vaddr: PageAligned<VirtualAddress> = PageAligned::from_raw_value(page)?;
        if vmem.try_find_user_pte(vaddr)?.is_some() {
            return Ok(false);
        }
        // A caller may hold the memory manager, so the page is allocated without a reference to it.
        VirtMemoryManager::alloc_upages_in(vmem, vaddr, AccessPermission::RDWR, true, 1)?;
        Ok(true)
    }
}
