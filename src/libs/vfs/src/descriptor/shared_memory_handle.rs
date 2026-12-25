// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Shared-memory descriptor handle.

//==================================================================================================
// Structures
//==================================================================================================

/// Open file description of a POSIX shared-memory object (see [`crate::shm`]).
///
/// The handle counts as a description of its object from its creation until it is dropped, with
/// the last descriptor of the description. Dropping it destroys the object if its name is unlinked
/// and no other description refers to it.
pub struct SharedMemoryHandle {
    /// Identifier of the object in the namespace of shared-memory objects.
    id: u64,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl SharedMemoryHandle {
    /// Creates the handle of a description of object `id`, which the namespace counted.
    pub(crate) fn new(id: u64) -> Self {
        Self { id }
    }

    /// Returns the identifier of the object in the namespace of shared-memory objects.
    pub fn id(&self) -> u64 {
        self.id
    }
}

impl Drop for SharedMemoryHandle {
    fn drop(&mut self) {
        crate::shm::release(self.id);
    }
}
