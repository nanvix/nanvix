// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::{
    PAGE_ALIGNMENT,
    PAGE_SIZE,
};
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    kcall,
    mm::{
        self,
        Address,
        VirtualAddress,
    },
    pm::ProcessIdentifier,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Represents a user stack.
///
/// The stack occupies a range of the unified mmap region of its own, outside of the heap, so that
/// dropping it returns its pages to the kernel and its range to the virtual address allocator,
/// regardless of how long-lived heap allocations are laid out. The range may start with a guard
/// area right below the stack, whose pages are never mapped, so that a stack overflow faults
/// instead of corrupting the range below.
///
/// Only the top page of the stack, which a thread touches first, is mapped when the stack is
/// created, so that the thread does not start with a page fault. Once the stack is the stack of a
/// thread (see `create_thread()`), the kernel maps the other pages on demand, as the thread touches
/// them, until the thread exits. So, when the stack is dropped, only its top page and the pages
/// that the thread touched are mapped.
pub struct Stack {
    /// Base address of the stack.
    base: VirtualAddress,
    /// Size of the stack.
    size: usize,
    /// Size of the guard area below the stack.
    guard_size: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Stack {
    ///
    /// # Description
    ///
    /// Creates a new user stack of at least the specified size, with no guard area. The size is
    /// rounded up to a whole number of pages, and the stack is page-aligned. Only the top page of
    /// the stack is mapped: the kernel maps the others on demand once the stack is the stack of a
    /// thread.
    ///
    /// # Parameters
    ///
    /// - `size`: Minimum size of the stack to be created.
    ///
    /// # Return Value
    ///
    /// On successful completion, this function returns the newly created stack. On failure, this
    /// function returns an error that contains the reason for the failure.
    ///
    /// # Errors
    ///
    /// This function fails with the following errors codes:
    /// - [`ErrorCode::InvalidArgument`]: `size` is zero, or too large to be rounded up to pages.
    /// - [`ErrorCode::OutOfMemory`]: The stack cannot be allocated due to insufficient memory or
    ///   virtual address space.
    ///
    pub fn new(size: usize) -> Result<Self, Error> {
        Self::with_guard(size, 0)
    }

    ///
    /// # Description
    ///
    /// Creates a new user stack of at least the specified size, right above an inaccessible guard
    /// area of at least the specified size. Both sizes are rounded up to whole numbers of pages,
    /// and the stack is page-aligned. Only the top page of the stack is mapped: the kernel maps the
    /// others on demand once the stack is the stack of a thread. The pages of the guard area are
    /// never mapped, so that an access to them faults.
    ///
    /// # Parameters
    ///
    /// - `size`: Minimum size of the stack to be created.
    /// - `guard_size`: Minimum size of the guard area. If zero, the stack has no guard area.
    ///
    /// # Return Value
    ///
    /// On successful completion, this function returns the newly created stack. On failure, this
    /// function returns an error that contains the reason for the failure.
    ///
    /// # Errors
    ///
    /// This function fails with the following errors codes:
    /// - [`ErrorCode::InvalidArgument`]: `size` is zero, or the sizes are too large to be rounded
    ///   up to pages and added.
    /// - [`ErrorCode::OutOfMemory`]: The stack cannot be allocated due to insufficient memory or
    ///   virtual address space.
    ///
    pub fn with_guard(size: usize, guard_size: usize) -> Result<Self, Error> {
        ::syslog::trace!("with_guard(): size={size:?}, guard_size={guard_size:?}");

        // The sum does not overflow, as `layout()` checks.
        let (size, guard_size): (usize, usize) = layout(size, guard_size)?;
        let range_size: usize = guard_size + size;

        // Reserve the guard area together with the stack, so that no other range is placed there.
        let guard_base: VirtualAddress = ::sysalloc::vaddr::reserve(range_size)?;
        let base: VirtualAddress = VirtualAddress::new(guard_base.into_raw_value() + guard_size);

        // Map the top page of the stack, which a thread touches as soon as it starts, as a fault on
        // it would cost more than mapping it here. The size of the stack is a nonzero whole number
        // of pages, as `layout()` checks.
        let top: VirtualAddress = VirtualAddress::new(base.into_raw_value() + size - PAGE_SIZE);
        if let Err(error) = map(top, PAGE_SIZE) {
            ::syslog::warn!(
                "with_guard(): failed to map user stack (base={base:?}, size={size:?})"
            );
            if let Err(_error) = ::sysalloc::vaddr::release(guard_base, range_size) {
                ::syslog::warn!(
                    "with_guard(): failed to release user stack range (error={_error:?})"
                );
            }
            return Err(error);
        }

        Ok(Self {
            base,
            size,
            guard_size,
        })
    }

    ///
    /// # Description
    ///
    /// Returns the base address of the stack.
    ///
    /// # Return Value
    ///
    /// The base address of the stack as a `VirtualAddress`.
    ///
    pub fn base(&self) -> VirtualAddress {
        self.base
    }

    ///
    /// # Description
    ///
    /// Returns the size of the stack.
    ///
    /// # Return Value
    ///
    /// The size of the stack in bytes as a `usize`.
    ///
    pub fn size(&self) -> usize {
        self.size
    }

    ///
    /// # Description
    ///
    /// Returns the size of the guard area below the stack.
    ///
    /// # Return Value
    ///
    /// The size of the guard area in bytes as a `usize`, which is zero if the stack has none.
    ///
    pub fn guard_size(&self) -> usize {
        self.guard_size
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        ::syslog::trace!(
            "drop(): base={:#x}, size={:?}, guard_size={:?}",
            self.base.into_raw_value(),
            self.size,
            self.guard_size
        );

        // Unmap the pages of the stack, and release its range, guard area included, only if all of
        // them were unmapped: a page that is still mapped must not be handed out again.
        match unmap(self.base, self.size) {
            Ok(()) => {
                let guard_base: VirtualAddress =
                    VirtualAddress::new(self.base.into_raw_value() - self.guard_size);
                let range_size: usize = self.guard_size + self.size;
                if let Err(_error) = ::sysalloc::vaddr::release(guard_base, range_size) {
                    ::syslog::warn!("drop(): failed to release user stack range ({_error:?})");
                }
            },
            Err(_error) => {
                ::syslog::warn!("drop(): failed to unmap user stack, leaking it ({_error:?})");
            },
        }
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Rounds the sizes of a user stack and of its guard area up to whole pages, which is the
/// granularity of mappings.
///
/// # Parameters
///
/// - `size`: Minimum size of the stack.
/// - `guard_size`: Minimum size of the guard area.
///
/// # Return Value
///
/// On success, the rounded sizes of the stack and of its guard area are returned, and their sum
/// does not overflow. On failure, an error that contains the reason for the failure is returned
/// instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`]: `size` is zero, or the sizes are too large to be rounded up
///   to pages and added.
///
fn layout(size: usize, guard_size: usize) -> Result<(usize, usize), Error> {
    match (mm::align_up(size, PAGE_ALIGNMENT), mm::align_up(guard_size, PAGE_ALIGNMENT)) {
        (Some(rounded_size), Some(rounded_guard_size))
            if rounded_size != 0 && rounded_size.checked_add(rounded_guard_size).is_some() =>
        {
            Ok((rounded_size, rounded_guard_size))
        },
        _ => {
            let reason: &str = "invalid user stack or guard area size";
            ::syslog::warn!("layout(): {reason:?} (size={size:?}, guard_size={guard_size:?})");
            Err(Error::new(ErrorCode::InvalidArgument, reason))
        },
    }
}

///
/// # Description
///
/// Maps the pages of a range of the calling process.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `size`: Size of the range in bytes.
///
/// # Return Value
///
/// On success, empty is returned. On failure, an error that contains the reason for the failure is
/// returned instead.
///
fn map(base: VirtualAddress, size: usize) -> Result<(), Error> {
    // The kernel only maps pages for the calling process. The cached getpid() is correct in a forked
    // child too, because every fork path invalidates it.
    let pid: ProcessIdentifier = kcall::pm::getpid()?;
    ::sysalloc::map_range(pid, base, VirtualAddress::new(base.into_raw_value() + size))
}

///
/// # Description
///
/// Unmaps the pages of a stack of the calling process, with one kernel call. The pages that the
/// thread of the stack never touched are not mapped, which is no failure.
///
/// # Parameters
///
/// - `base`: Base address of the stack.
/// - `size`: Size of the stack in bytes, a nonzero whole number of pages.
///
/// # Return Value
///
/// On success, empty is returned, and no page of the stack is mapped. On failure, an error that
/// contains the reason for the failure is returned instead, and some pages of the stack may still
/// be mapped.
///
fn unmap(base: VirtualAddress, size: usize) -> Result<(), Error> {
    // The kernel only unmaps pages of another process with a capability. The cached getpid() is
    // correct in a forked child too, because every fork path invalidates it.
    let pid: ProcessIdentifier = kcall::pm::getpid()?;
    // The kernel skips the pages that are not mapped, and reports them once it unmapped the others.
    match kcall::mm::__kcall_munmap_range(pid, base, size / PAGE_SIZE) {
        Err(error) if error.code != ErrorCode::NoSuchEntry => Err(error),
        _ => Ok(()),
    }
}
