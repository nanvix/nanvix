// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::errno::__errno_location;
use ::core::ffi::{
    CStr,
    VaList,
};
use ::sys::error::ErrorCode;
use ::sysapi::{
    fcntl::file_creation_flags::O_CREAT,
    ffi::{
        c_char,
        c_int,
        c_uint,
    },
    semaphore::SEM_FAILED,
    sys_types::{
        mode_t,
        sem_t,
    },
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Opens the named semaphore `name`, creating it if `oflag` has `O_CREAT`. Names that differ only
/// in their leading slashes name the same semaphore.
///
/// # Parameters
///
/// - `name`: Name of the semaphore.
/// - `oflag`: `O_CREAT` to create the semaphore if it does not exist, and `O_EXCL` with `O_CREAT`
///   to fail if it exists. Other flags are ignored.
/// - `args`: If `oflag` has `O_CREAT`, the permissions (`mode_t`) and the initial value
///   (`unsigned int`) of a semaphore that is created. Nanvix has a single user, so the permissions
///   are ignored, and so is the value if the semaphore exists.
///
/// # Returns
///
/// Upon successful completion, the address of the semaphore is returned. Otherwise, `SEM_FAILED`
/// is returned and `errno` is set to indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer and reads a variadic argument
/// list.
///
/// It is safe to call this function if `name` points to a valid null-terminated C string, and the
/// call passes the permissions and the initial value if `oflag` has `O_CREAT`.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn sem_open(name: *const c_char, oflag: c_int, args: ...) -> *mut sem_t {
    let mut ap: VaList<'_> = args;
    let value: c_uint = if (oflag & O_CREAT) != 0 {
        let _mode: mode_t = ap.next_arg::<mode_t>();
        ap.next_arg::<c_uint>()
    } else {
        0
    };

    let result: Result<*mut sem_t, ErrorCode> = match name_from(name) {
        Ok(name) => crate::semaphore::sem_open(name, oflag, value).map_err(|error| error.code),
        Err(code) => Err(code),
    };
    result.unwrap_or_else(|code| {
        ::syslog::warn!("sem_open(): {code:?} (oflag={oflag:#x})");
        *__errno_location() = code.get();
        SEM_FAILED
    })
}

///
/// # Description
///
/// Closes the named semaphore `sem`. The process no longer has the semaphore open once it closed
/// each of its opens of the semaphore.
///
/// # Parameters
///
/// - `sem`: Named semaphore to close.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `sem` points to a valid `sem_t` structure.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn sem_close(sem: *mut sem_t) -> c_int {
    let result: Result<(), ErrorCode> = if sem.is_null() {
        Err(ErrorCode::InvalidArgument)
    } else {
        crate::semaphore::sem_close(sem).map_err(|error| error.code)
    };
    to_status("sem_close", result)
}

///
/// # Description
///
/// Removes the name of the named semaphore `name`. The semaphore is destroyed once no process has
/// it open, and the processes that have it open keep using it until then.
///
/// # Parameters
///
/// - `name`: Name of the semaphore.
///
/// # Returns
///
/// Upon successful completion, `0` is returned. Otherwise, `-1` is returned and `errno` is set to
/// indicate the error.
///
/// # Safety
///
/// This function is unsafe because it dereferences a raw pointer.
///
/// It is safe to call this function if `name` points to a valid null-terminated C string.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn sem_unlink(name: *const c_char) -> c_int {
    let result: Result<(), ErrorCode> = name_from(name)
        .and_then(|name| crate::semaphore::sem_unlink(name).map_err(|error| error.code));
    to_status("sem_unlink", result)
}

/// Converts the C string `name` into a string slice.
///
/// # Safety
///
/// `name` must be null or point to a valid null-terminated C string.
pub(crate) unsafe fn name_from<'a>(name: *const c_char) -> Result<&'a str, ErrorCode> {
    if name.is_null() {
        return Err(ErrorCode::InvalidArgument);
    }
    CStr::from_ptr(name)
        .to_str()
        .map_err(|_| ErrorCode::InvalidArgument)
}

/// Converts the result of `function` into its C return value, and sets `errno` on failure.
pub(crate) fn to_status(function: &str, result: Result<(), ErrorCode>) -> c_int {
    match result {
        Ok(()) => 0,
        Err(code) => {
            ::syslog::warn!("{function}(): {code:?}");
            // SAFETY: `__errno_location()` returns a valid pointer to the `errno` of the caller.
            unsafe { *__errno_location() = code.get() };
            -1
        },
    }
}
