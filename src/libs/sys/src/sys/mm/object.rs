// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Structures
//==================================================================================================

/// Identifier of a memory object, which holds the frames of a range of memory that several
/// processes may map, such as a POSIX shared-memory object.
#[repr(transparent)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryObjectIdentifier(u32);

impl MemoryObjectIdentifier {
    /// Creates a memory-object identifier from its raw value.
    pub const fn new(raw: u32) -> Self {
        Self(raw)
    }

    /// Returns the raw value of the target memory-object identifier.
    pub const fn raw(self) -> u32 {
        self.0
    }
}

///
/// # Description
///
/// Arguments of the kernel call that maps pages of a memory object in the address space of the
/// calling process, in the form that the kernel copies from user space. Every field is a `u32`, so
/// every bit pattern is valid, and the kernel validates the values.
///
#[repr(C)]
#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
pub struct MemoryObjectMapArgs {
    /// Raw identifier of the memory object.
    pub object: u32,
    /// Index of the first page of the object to map.
    pub offset: u32,
    /// Number of pages to map.
    pub npages: u32,
    /// Page-aligned virtual address of the first page of the mapping.
    pub vaddr: u32,
    /// Encoded access permissions of the pages, with
    /// [`MEMORY_MAP_SHARED`](crate::mm::MEMORY_MAP_SHARED) set for a shared mapping.
    pub access: u32,
}
