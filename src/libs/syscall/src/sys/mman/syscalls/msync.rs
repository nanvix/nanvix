// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::sys::mman::syscalls::{
    file::write_back,
    validate_mapped_lock_range,
};
use ::sys::{
    error::Error,
    mm::{
        Address,
        VirtualAddress,
    },
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Synchronizes a mapped address range with its backing store: the changes of the pages of shared
/// mappings of files in the range are written back to their files. Other mappings are anonymous
/// memory, which has no backing store.
///
/// # Parameters
///
/// - `addr`: Page-aligned base address of the range to synchronize.
/// - `length`: Page-rounded length of the range to synchronize.
///
/// # Returns
///
/// Upon successful completion, empty is returned. Upon failure, an error is returned instead: an
/// error of the validation of the range, or the first error of writing back the changes.
///
pub fn msync(addr: VirtualAddress, length: usize) -> Result<(), Error> {
    validate_mapped_lock_range("msync", addr, length)?;
    write_back(addr, VirtualAddress::from_raw_value(addr.into_raw_value() + length))
}
