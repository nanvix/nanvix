// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::hal::{
    io::{
        IoMemoryRegion,
        MmioTag,
    },
    mem::{
        AccessPermission,
        Address,
        PageAligned,
        VirtualAddress,
    },
};
use ::arch::mem::PAGE_SIZE;
use ::core::fmt;

//==================================================================================================
// Structures
//==================================================================================================

///
/// # Description
///
/// A memory-mapped I/O region that is attached to a process, and the address where the region is
/// mapped in the MMIO window of the process. Dropping it returns the region to the allocator, so
/// the region must be unmapped first.
///
pub struct AttachedMmio {
    /// Region.
    region: IoMemoryRegion,
    /// Address of the first page of the region in the MMIO window of the process.
    vaddr: PageAligned<VirtualAddress>,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl AttachedMmio {
    ///
    /// # Description
    ///
    /// Creates the record of a memory-mapped I/O region that is mapped at `vaddr` in the MMIO
    /// window of a process.
    ///
    /// # Parameters
    ///
    /// - `region`: Region.
    /// - `vaddr`: Address of the first page of the region in the MMIO window.
    ///
    /// # Returns
    ///
    /// The new record.
    ///
    pub fn new(region: IoMemoryRegion, vaddr: PageAligned<VirtualAddress>) -> Self {
        Self { region, vaddr }
    }

    /// Returns the region.
    pub fn region(&self) -> &IoMemoryRegion {
        &self.region
    }

    /// Returns the tag of the region.
    pub fn tag(&self) -> MmioTag {
        self.region.tag()
    }

    /// Returns the address of the first page of the region in the MMIO window.
    pub fn vaddr(&self) -> PageAligned<VirtualAddress> {
        self.vaddr
    }

    /// Returns the size of the region in bytes.
    pub fn size(&self) -> usize {
        self.region.size()
    }

    /// Returns the number of pages of the region.
    pub fn npages(&self) -> usize {
        self.region.size() / PAGE_SIZE
    }

    /// Returns the access permissions of the region.
    pub fn perm(&self) -> AccessPermission {
        self.region.perm()
    }

    /// Returns the address that follows the last page of the region in the MMIO window.
    pub fn end(&self) -> usize {
        // The region lies in the window, so this cannot overflow.
        self.vaddr.into_raw_value() + self.region.size()
    }
}

impl fmt::Debug for AttachedMmio {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{:?} at {:?}", self.region, self.vaddr)
    }
}
