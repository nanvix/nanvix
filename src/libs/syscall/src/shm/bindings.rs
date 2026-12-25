// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    errno::__errno_location,
    semaphore::bindings::{
        name_from,
        to_status,
    },
};
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::{
        c_char,
        c_int,
    },
    sys_types::mode_t,
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens the shared-memory object `name`, creating it if `oflag` has `O_CREAT`, and returns a file
/// descriptor of it, which `ftruncate()`, `fstat()`, `mmap()`, and `close()` take. Names that differ
/// only in their leading slashes name the same object.
///
/// # Parameters
///
/// - `name`: Name of the object, which holds no slash past its leading ones.
/// - `oflag`: `O_RDONLY` or `O_RDWR`, and `O_CREAT` to create the object if it does not exist,
///   `O_EXCL` with `O_CREAT` to fail if it exists, and `O_TRUNC` to empty an object opened with
///   `O_RDWR`. Other flags are ignored.
/// - `mode`: Permission bits of an object that is created, without those of the file mode creation
///   mask of the process. Nanvix has a single user, so they are not enforced.
///
/// # Returns
///
/// Upon successful completion, the lowest free file descriptor is returned, with `FD_CLOEXEC` set.
/// Otherwise, `-1` is returned and `errno` is set to indicate the error:
/// - `EINVAL`: The access mode is neither `O_RDONLY` nor `O_RDWR`, or the name is invalid.
/// - `ENAMETOOLONG`: The name has more than `NAME_MAX` bytes.
/// - `EEXIST`: `O_CREAT` and `O_EXCL` are set, and the object exists.
/// - `ENOENT`: `O_CREAT` is not set, and the object does not exist.
/// - `EMFILE`: The process has no free descriptor.
/// - `ENFILE`: Too many shared-memory objects exist.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `name` points to a valid null-terminated C string.
///
/// # Known Limitations (Nanvix)
///
/// - Seeking, and reading or writing at least a byte, fail with `ENOTSUP` (such a write fails with
///   `EBADF` if the descriptor is open for reading only): the object is accessed by mapping it.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn shm_open(name: *const c_char, oflag: c_int, mode: mode_t) -> c_int {
    let result: Result<c_int, ErrorCode> = name_from(name)
        .and_then(|name| crate::shm::shm_open(name, oflag, mode).map_err(|error| error.code));
    result.unwrap_or_else(|code| {
        ::syslog::warn!("shm_open(): {code:?} (oflag={oflag:#x})");
        *__errno_location() = code.get();
        -1
    })
}

///
/// # Description
///
/// Removes the name `name` of a shared-memory object. The object lives on until no descriptor of
/// it is left, and the mappings of its memory outlive it.
///
/// # Parameters
///
/// - `name`: Name of the object.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error:
/// - `ENOENT`: No object has this name.
/// - `EINVAL`, `ENAMETOOLONG`: The name is invalid, as for `shm_open()`.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `name` points to a valid null-terminated C string.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn shm_unlink(name: *const c_char) -> c_int {
    let result: Result<(), ErrorCode> =
        name_from(name).and_then(|name| crate::shm::shm_unlink(name).map_err(|error| error.code));
    to_status("shm_unlink", result)
}
