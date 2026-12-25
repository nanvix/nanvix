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
