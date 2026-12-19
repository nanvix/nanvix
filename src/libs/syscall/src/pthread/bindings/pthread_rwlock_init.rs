// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::mem::align_of;
use ::sys::error::ErrorCode;
use ::sysapi::{
    ffi::c_int,
    pthread::PTHREAD_RWLOCK_INITIALIZER,
    sys_types::{
        pthread_rwlock_t,
        pthread_rwlockattr_t,
    },
};
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Initializes a read-write lock.
///
/// # Parameters
///
/// - `rwlock`: Read-write lock object.
/// - `attr`: Read-write lock attributes. If null, the default attributes are used.
///
/// # Return Value
///
/// If successful, this function returns zero. Otherwise, it returns a non-zero error code.
///
/// # Safety
///
/// This function is unsafe because it may dereference raw pointers.
///
/// It is safe to call this function if the following conditions are met:
///
/// - `rwlock` points to memory that is valid for writes of a `pthread_rwlock_t` object, which may
///   be uninitialized.
/// - `attr` is null or points to a valid `pthread_rwlockattr_t` object.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub unsafe extern "C" fn pthread_rwlock_init(
    rwlock: *mut pthread_rwlock_t,
    attr: *const pthread_rwlockattr_t,
) -> c_int {
    // Check if `rwlock` is invalid.
    if rwlock.is_null() {
        ::syslog::warn!(
            "pthread_rwlock_init(): invalid read-write lock (rwlock={rwlock:p}, attr={attr:p})"
        );
        return ErrorCode::InvalidArgument.get();
    }

    // Check if `rwlock` is unaligned.
    if !(rwlock as usize).is_multiple_of(align_of::<pthread_rwlock_t>()) {
        ::syslog::warn!(
            "pthread_rwlock_init(): unaligned read-write lock (rwlock={rwlock:p}, attr={attr:p})"
        );
        return ErrorCode::InvalidArgument.get();
    }

    // Use default attributes if none were passed in.
    let attr: pthread_rwlockattr_t = if attr.is_null() {
        pthread_rwlockattr_t::default()
    } else {
        // Check if `attr` is unaligned.
        if !(attr as usize).is_multiple_of(align_of::<pthread_rwlockattr_t>()) {
            ::syslog::warn!(
                "pthread_rwlock_init(): unaligned read-write lock attribute (rwlock={rwlock:p}, \
                 attr={attr:p})"
            );
            return ErrorCode::InvalidArgument.get();
        }

        *attr
    };

    // The read-write lock may be uninitialized, so store the value of the static initializer, to
    // which this call is equivalent, before forming a reference to it. Read-write locks are
    // identified by their address and their value is never read, so this only initializes the
    // memory that later calls form references over, and changes no state if this call fails.
    ::core::ptr::write(rwlock, PTHREAD_RWLOCK_INITIALIZER);

    // Attempt to initialize read-write lock and check for errors.
    if let Err(error) = crate::pthread::pthread_rwlock_init(&mut *rwlock, &attr) {
        ::syslog::warn!("pthread_rwlock_init(): {error:?} (rwlock={rwlock:p}, attr={attr:?})");
        return error.code.get();
    }

    0
}
