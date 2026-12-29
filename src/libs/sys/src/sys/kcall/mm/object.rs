// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    error::{
        Error,
        ErrorCode,
    },
    kcall::{
        address_argument,
        size_argument,
    },
    kcall0,
    kcall1,
    kcall2,
    kcall3,
    mm::{
        AccessPermission,
        Address,
        MemoryObjectIdentifier,
        MemoryObjectMapArgs,
        VirtualAddress,
        MEMORY_MAP_SHARED,
    },
    number::KcallNumber,
    pm::ProcessIdentifier,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Converts the result of a memory-object kernel call that returns nothing on success.
fn check(result: i64, reason: &'static str) -> Result<(), Error> {
    match result {
        0 => Ok(()),
        _ => Err(Error::new(ErrorCode::try_from(result)?, reason)),
    }
}

///
/// # Description
///
/// Creates an empty memory object, which the calling process owns until it destroys it or exits.
/// A memory object holds the frames of a range of memory that several processes may map: its owner,
/// and the processes to which it grants the right with [`__kcall_memory_object_grant()`].
///
/// # Returns
///
/// Upon success, the identifier of the object is returned. Upon failure, an error is returned
/// instead.
///
/// # Errors
///
/// - [`ErrorCode::FileTableOVerflow`]: The kernel holds as many memory objects as it may.
///
pub fn __kcall_memory_object_create() -> Result<MemoryObjectIdentifier, Error> {
    let result: i64 = kcall0!(KcallNumber::MemoryObjectCreate.into());
    if result < 0 {
        return Err(Error::new(ErrorCode::try_from(result)?, "failed to create memory object"));
    }
    u32::try_from(result)
        .map(MemoryObjectIdentifier::new)
        .map_err(|_| Error::new(ErrorCode::ValueOutOfRange, "invalid memory object identifier"))
}

///
/// # Description
///
/// Sets the size of a memory object that the calling process owns, in bytes. The object reads as
/// zeros past its size: the frames of its pages wholly past the new size leave it, and the bytes of
/// its last page past the smaller of its old and new sizes are zeroed. The processes that map the
/// frames that leave the object keep them. The object gets the frames of new pages when they are
/// first mapped.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchEntry`]: No memory object has the identifier `object`.
/// - [`ErrorCode::OperationNotPermitted`]: The calling process does not own the object.
/// - [`ErrorCode::FileTooLarge`]: `size` exceeds the size of the region where processes map
///   memory.
///
pub fn __kcall_memory_object_resize(
    object: MemoryObjectIdentifier,
    size: usize,
) -> Result<(), Error> {
    let size: u32 = u32::try_from(size)
        .map_err(|_| Error::new(ErrorCode::FileTooLarge, "size exceeds the kernel-call ABI"))?;
    let result: i64 = kcall2!(KcallNumber::MemoryObjectResize.into(), object.raw(), size);
    check(result, "failed to resize memory object")
}

///
/// # Description
///
/// Grants process `pid`, which may be the caller, the right to map a memory object that the
/// calling process owns, with [`__kcall_memory_object_map()`]: shared and writable if `access` is
/// writable, and read-only or private otherwise. A process that holds a grant for the object
/// already keeps the broader of the two. The grant lasts until the object is destroyed or the
/// process exits.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchEntry`]: No memory object has the identifier `object`.
/// - [`ErrorCode::OperationNotPermitted`]: The calling process does not own the object.
/// - [`ErrorCode::NoSuchProcess`]: No process has the identifier `pid`.
/// - [`ErrorCode::InvalidArgument`]: `access` is not readable.
///
pub fn __kcall_memory_object_grant(
    object: MemoryObjectIdentifier,
    pid: ProcessIdentifier,
    access: AccessPermission,
) -> Result<(), Error> {
    let result: i64 = kcall3!(
        KcallNumber::MemoryObjectGrant.into(),
        object.raw(),
        pid.try_into()?,
        access.into()
    );
    check(result, "failed to grant memory object")
}

///
/// # Description
///
/// Maps `npages` pages of a memory object, from page `offset` on, at `vaddr` in the calling
/// process, which must own the object or hold a grant for it. A shared mapping writes the frames of
/// the object, so every process that maps them shared sees its writes at once, and it may be
/// writable only for the owner or with a writable grant. Any other mapping copies the frames on
/// write, so its writes never reach the object. A mapped page keeps its frame until it is
/// unmapped, also if the object is destroyed meanwhile.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead, and no page is
/// mapped.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchEntry`]: No memory object has the identifier `object`.
/// - [`ErrorCode::OperationNotPermitted`]: The calling process neither owns the object nor holds a
///   grant for it.
/// - [`ErrorCode::PermissionDenied`]: The mapping is shared and writable, and the grant of the
///   calling process is read-only.
/// - [`ErrorCode::InvalidArgument`]: `npages` is zero.
/// - [`ErrorCode::NoSuchDeviceOrAddress`]: The pages extend past the last page of the object.
/// - [`ErrorCode::BadAddress`]: The pages do not lie in user space, outside the MMIO window, or
///   `vaddr` is not page-aligned.
/// - [`ErrorCode::ResourceBusy`]: A page is already mapped at one of the addresses.
/// - [`ErrorCode::OutOfMemory`]: Memory is short, or a frame of the object is mapped so many times
///   that it can take no reference more.
///
pub fn __kcall_memory_object_map(
    object: MemoryObjectIdentifier,
    offset: usize,
    npages: usize,
    vaddr: VirtualAddress,
    access: AccessPermission,
    shared: bool,
) -> Result<(), Error> {
    let args: MemoryObjectMapArgs = MemoryObjectMapArgs {
        object: object.raw(),
        offset: size_argument(offset)?,
        npages: size_argument(npages)?,
        vaddr: address_argument(vaddr.into_raw_value())?,
        access: u32::from(access) | if shared { MEMORY_MAP_SHARED } else { 0 },
    };
    let args_raw: u32 = address_argument(&args as *const MemoryObjectMapArgs as usize)?;
    let result: i64 = kcall1!(KcallNumber::MemoryObjectMap.into(), args_raw);
    check(result, "failed to map memory object")
}

///
/// # Description
///
/// Destroys a memory object that the calling process owns. The object releases its frames, which
/// the pages that map them keep, and the grants for it end.
///
/// # Returns
///
/// Upon success, empty is returned. Upon failure, an error is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::NoSuchEntry`]: No memory object has the identifier `object`.
/// - [`ErrorCode::OperationNotPermitted`]: The calling process does not own the object.
///
pub fn __kcall_memory_object_destroy(object: MemoryObjectIdentifier) -> Result<(), Error> {
    let result: i64 = kcall1!(KcallNumber::MemoryObjectDestroy.into(), object.raw());
    check(result, "failed to destroy memory object")
}
