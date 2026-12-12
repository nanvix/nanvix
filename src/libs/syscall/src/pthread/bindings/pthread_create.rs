// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    sys_types::{
        pthread_attr_t,
        pthread_t,
    },
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Creates a new thread.
///
/// # Parameters
///
/// - `thread`: Thread identifier.
/// - `attr`: Thread attributes.
/// - `start_routine`: Thread function.
/// - `arg`: Argument passed to the thread function.
///
/// # Returns
///
/// If successful, zero is returned. Otherwise, an error code is returned instead.
///
/// # Errors
///
/// - [`ErrorCode::InvalidArgument`] if `thread` is null.
/// - [`ErrorCode::InvalidArgument`] if `attr` is non-null and misaligned or points to an
///   uninitialized thread attributes object.
///
/// # Notes
///
/// - The thread gets an inaccessible guard area below its stack, of the guard size of `attr`
///   rounded up to whole pages. If `attr` provides a stack, the guard size is ignored, as POSIX
///   requires.
///
/// # Safety
///
/// This function is unsafe because it dereferences raw pointers.
///
/// It is call to safe this function if the following conditions are met:
///
/// - `thread` points to a valid `pthread_t` structure.
/// - If `attr` is not null, it points to a valid `pthread_attr_t` structure.
/// - `start_routine` is a valid function pointer.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn pthread_create(
    thread: *mut pthread_t,
    attr: *const pthread_attr_t,
    start_routine: extern "C" fn(usize) -> usize,
    arg: usize,
) -> c_int {
    // Check if `thread` is not valid.
    if thread.is_null() {
        ::syslog::warn!("pthread_create(): invalid thread pointer");
        return ErrorCode::InvalidArgument.get();
    }

    // A null `attr` selects the default attributes.
    let default_attr: pthread_attr_t = pthread_attr_t::default();
    let attr: &pthread_attr_t = if attr.is_null() {
        &default_attr
    } else {
        // Check if `attr` is misaligned.
        if !(attr as usize).is_multiple_of(core::mem::align_of::<pthread_attr_t>()) {
            ::syslog::warn!("pthread_create(): misaligned attribute pointer");
            return ErrorCode::InvalidArgument.get();
        }

        // Check if `attr` was initialized.
        if (*attr).is_initialized == 0 {
            ::syslog::warn!("pthread_create(): attribute object was not initialized");
            return ErrorCode::InvalidArgument.get();
        }

        &*attr
    };

    // POSIX ignores the guard size if the caller provides the stack, which gives the attributes
    // another stack address than the default one.
    let guard_size: usize = if attr.stackaddr == default_attr.stackaddr {
        attr.guardsize as usize
    } else {
        0
    };

    match crate::pthread::pthread_create_with_guard(
        start_routine,
        arg,
        attr.stacksize as usize,
        guard_size,
    ) {
        Ok(tid) => {
            *thread = tid;
            0
        },
        Err(error) => error.code.get(),
    }
}
