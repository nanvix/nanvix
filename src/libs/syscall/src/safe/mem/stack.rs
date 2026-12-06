// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::arch::mem::PAGE_ALIGNMENT;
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
/// regardless of how long-lived heap allocations are laid out.
pub struct Stack {
    /// Base address of the stack.
    base: VirtualAddress,
    /// Size of the stack.
    size: usize,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl Stack {
    ///
    /// # Description
    ///
    /// Creates a new user stack of at least the specified size. The size is rounded up to a whole
    /// number of pages, and the stack is page-aligned. All pages of the stack are mapped upfront.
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
        ::syslog::trace!("new(): size={size:?}");

        // Round the size up to whole pages, which is the granularity of mappings.
        let size: usize = match mm::align_up(size, PAGE_ALIGNMENT) {
            Some(size) if size != 0 => size,
            _ => {
                let reason: &str = "invalid user stack size";
                ::syslog::warn!("new(): {reason:?} (size={size:?})");
                return Err(Error::new(ErrorCode::InvalidArgument, reason));
            },
        };

        // TODO (#2932): Reserve an inaccessible guard area below the stack, so that a stack overflow
        // faults instead of corrupting the range below.
        let base: VirtualAddress = ::sysalloc::vaddr::reserve(size)?;

        // TODO (#1699): Map the pages of the stack on demand, instead of committing them upfront.
        if let Err(error) = map(base, size) {
            ::syslog::warn!("new(): failed to map user stack (base={base:?}, size={size:?})");
            // Nothing is mapped, because the kernel rolls back a mapping that fails part-way.
            if let Err(_error) = ::sysalloc::vaddr::release(base, size) {
                ::syslog::warn!("new(): failed to release user stack range (error={_error:?})");
            }
            return Err(error);
        }

        Ok(Self { base, size })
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
}

impl Drop for Stack {
    fn drop(&mut self) {
        ::syslog::trace!("drop(): base={:#x}, size={:?}", self.base.into_raw_value(), self.size);

        // Unmap the pages of the stack, and release its range only if all of them were unmapped: a
        // page that is still mapped must not be handed out again.
        match unmap(self.base, self.size) {
            Ok(()) => {
                if let Err(_error) = ::sysalloc::vaddr::release(self.base, self.size) {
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
/// Unmaps the pages of a range of the calling process.
///
/// # Parameters
///
/// - `base`: Base address of the range.
/// - `size`: Size of the range in bytes.
///
/// # Return Value
///
/// On success, empty is returned. On failure, an error that contains the reason for the failure is
/// returned instead, and some pages of the range may still be mapped.
///
fn unmap(base: VirtualAddress, size: usize) -> Result<(), Error> {
    let pid: ProcessIdentifier = kcall::pm::getpid()?;
    ::sysalloc::unmap_range(pid, base, VirtualAddress::new(base.into_raw_value() + size))
}
