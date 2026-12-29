// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    hal::mem::{
        AccessPermission,
        PageAligned,
        UserAddress,
        VirtualAddress,
    },
    kcall::KcallResult,
    mm::{
        MemoryObjectTable,
        VirtMemoryManager,
    },
    pm::{
        self,
        ProcessManager,
    },
};
use ::core::mem::size_of;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        Address,
        MemoryObjectIdentifier,
        MemoryObjectMapArgs,
        MEMORY_MAP_SHARED,
    },
    pm::ProcessIdentifier,
};

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Converts the result of an operation on a memory object into the result of its kernel call.
fn kcall_result(result: Result<(), Error>) -> KcallResult {
    match result {
        Ok(()) => KcallResult::ok(),
        Err(error) => KcallResult::Error(error.code.into()),
    }
}

/// Returns the table of memory objects.
fn objects<'a>() -> &'a mut MemoryObjectTable {
    // SAFETY: the virtual memory manager is initialized and access is synchronized.
    unsafe { VirtMemoryManager::get_mut() }.memory_objects_mut()
}

///
/// # Description
///
/// Kernel call handler for creating a memory object, which the calling process `pid` owns (see
/// [`MemoryObjectTable::create()`]).
///
/// # Returns
///
/// A [`KcallResult`] holding the identifier of the new object on success, or the error code.
///
pub fn memory_object_create(pid: ProcessIdentifier) -> KcallResult {
    match objects().create(pid) {
        Ok(id) => KcallResult::Success(id.raw().into()),
        Err(error) => KcallResult::Error(error.code.into()),
    }
}

///
/// # Description
///
/// Kernel call handler for resizing a memory object that the calling process `pid` owns (see
/// [`MemoryObjectTable::resize()`]): `arg0` is the identifier of the object, and `arg1` its new
/// size, in bytes.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn memory_object_resize(pid: ProcessIdentifier, arg0: u32, arg1: u32) -> KcallResult {
    kcall_result(objects().resize(pid, MemoryObjectIdentifier::new(arg0), arg1 as usize))
}

///
/// # Description
///
/// Kernel call handler for granting a process the right to map a memory object that the calling
/// process `caller` owns (see [`MemoryObjectTable::grant()`]): `arg0` is the identifier of the
/// object, `arg1` that of the process, and `arg2` the access permissions of the grant.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn memory_object_grant(
    caller: ProcessIdentifier,
    arg0: u32,
    arg1: u32,
    arg2: u32,
) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    // SAFETY: the virtual memory manager is initialized and access is synchronized.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };
    let granted: Result<(), Error> = ProcessIdentifier::try_from(arg1).and_then(|pid| {
        let access: AccessPermission = AccessPermission::try_from(arg2)?;
        pm.grant_memory_object(mm, caller, MemoryObjectIdentifier::new(arg0), pid, access)
    });
    if let Err(error) = &granted {
        error!("failed to grant memory object (pid={arg1}, access={arg2:#x}, error={error:?})");
    }
    kcall_result(granted)
}

///
/// # Description
///
/// Kernel call handler for mapping pages of a memory object in the address space of the calling
/// process `pid` (see [`MemoryObjectTable::map()`]): `arg0` points to a [`MemoryObjectMapArgs`] in
/// user space.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn memory_object_map(pid: ProcessIdentifier, arg0: u32) -> KcallResult {
    // SAFETY: the process manager is initialized and access is synchronized.
    let pm: &mut ProcessManager = unsafe { ProcessManager::get_mut() };
    // SAFETY: the virtual memory manager is initialized and access is synchronized.
    let mm: &mut VirtMemoryManager = unsafe { VirtMemoryManager::get_mut() };

    let unsafe_args: VirtualAddress = VirtualAddress::from_raw_value(arg0 as usize);
    if UserAddress::from_region(unsafe_args, size_of::<MemoryObjectMapArgs>()).is_err() {
        error!("arguments do not lie in user space (args={unsafe_args:?})");
        return KcallResult::Error(ErrorCode::BadAddress.into());
    }
    let mut args: MemoryObjectMapArgs = MemoryObjectMapArgs::default();
    let src: *const MemoryObjectMapArgs =
        unsafe_args.into_raw_value() as *const MemoryObjectMapArgs;
    if let Err(error) = pm::copy_from_user(pm, pid, &mut args, src) {
        error!("failed to copy arguments from user space (error={error:?})");
        return KcallResult::Error(error.code.into());
    }

    // The shared flag lies above the access permissions, which reject any other bit.
    let decoded: Result<(PageAligned<VirtualAddress>, AccessPermission), Error> =
        PageAligned::from_raw_value(args.vaddr as usize).and_then(|vaddr| {
            Ok((vaddr, AccessPermission::try_from(args.access & !MEMORY_MAP_SHARED)?))
        });
    let (vaddr, access): (PageAligned<VirtualAddress>, AccessPermission) = match decoded {
        Ok(decoded) => decoded,
        Err(error) => {
            error!("invalid arguments (args={args:?}, error={error:?})");
            return KcallResult::Error(error.code.into());
        },
    };
    kcall_result(pm.map_memory_object(
        mm,
        pid,
        MemoryObjectIdentifier::new(args.object),
        args.offset as usize,
        args.npages as usize,
        vaddr,
        access,
        (args.access & MEMORY_MAP_SHARED) != 0,
    ))
}

///
/// # Description
///
/// Kernel call handler for destroying a memory object that the calling process `pid` owns (see
/// [`MemoryObjectTable::destroy()`]): `arg0` is the identifier of the object.
///
/// # Returns
///
/// A [`KcallResult`] indicating success or the error code.
///
pub fn memory_object_destroy(pid: ProcessIdentifier, arg0: u32) -> KcallResult {
    kcall_result(objects().destroy(pid, MemoryObjectIdentifier::new(arg0)))
}
