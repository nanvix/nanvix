// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    pthread::PTHREAD_MUTEX_INITIALIZER,
    sys_types::{
        pthread_mutex_t,
        pthread_mutexattr_t,
    },
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Initializes a mutex.
///
/// # Parameters
///
/// - `mutex`: Mutex object.
/// - `attr`: Mutex attributes.
///
/// # Returns
///
/// If successful, zero is returned. Otherwise, an error code is returned instead.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
///
/// - `mutex` points to memory that is valid for writes of a `pthread_mutex_t` structure, which may
///   be uninitialized.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn pthread_mutex_init(
    mutex: *mut pthread_mutex_t,
    attr: *const pthread_mutexattr_t,
) -> c_int {
    // Check if `mutex` is not valid.
    if mutex.is_null() {
        ::syslog::warn!("pthread_mutex_init(): invalid mutex pointer");
        return ErrorCode::InvalidArgument.get();
    }

    // Check if we should use custom attributes.
    if !attr.is_null() {
        ::syslog::warn!("pthread_mutex_init(): custom attributes not supported, ignoring");
    }

    // TODO: once we support custom attributes, dereference that pointer.
    let attr: pthread_mutexattr_t = pthread_mutexattr_t::default();

    // The mutex may be uninitialized, so store the value of the static initializer, to which this
    // call is equivalent, before forming a reference to it. Mutexes are identified by their address
    // and their value is never read, so this only initializes the memory that later calls form
    // references over.
    ::core::ptr::write(mutex, PTHREAD_MUTEX_INITIALIZER);

    if let Err(error) = crate::pthread::pthread_mutex_init(&mut *mutex, &attr) {
        return error.code.get();
    }

    0
}
