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

use crate::hal::mem::{
    Address,
    VirtualAddress,
};
use ::alloc::vec::Vec;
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
/// it faults, or when a signal frame is built on it. No other page is mapped this way, so that an
/// access to the guard area below a stack still faults.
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
}
