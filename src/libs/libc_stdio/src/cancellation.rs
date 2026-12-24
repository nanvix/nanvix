// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//!
//! # Sections Without Cancellation
//!
//! A thread that acts upon a cancellation request at a cancellation point, such as `write()`, exits
//! without unwinding: it releases neither the locks nor the memory that the functions that it runs
//! hold, and leaves the state that they update half done. The stdio functions are thus not
//! cancellation points, as in musl: they call `read()`, `write()`, `open()` and `close()` with
//! cancellation disabled, which POSIX allows, as it does for `syslog()`.
//!

//==================================================================================================
// Imports
//==================================================================================================

use ::core::marker::PhantomData;
use ::sysapi::{
    ffi::c_int,
    pthread::PTHREAD_CANCEL_DISABLE,
};

//==================================================================================================
// External Functions
//==================================================================================================

#[cfg(not(feature = "std"))]
extern "C" {
    fn pthread_setcancelstate(state: c_int, oldstate: *mut c_int) -> c_int;
}

//==================================================================================================
// Structures
//==================================================================================================

/// Keeps cancellation disabled for the calling thread until it is dropped, which restores the
/// previous cancellation state of the thread. See [`disable()`]. The guard stays on that thread: it
/// is neither `Send` nor `Sync`.
pub struct CancellationDisabled {
    /// Cancellation state to restore, or `None` if cancellation could not be disabled.
    previous: Option<c_int>,
    /// Makes the guard neither `Send` nor `Sync`, as raw pointers are not.
    _thread: PhantomData<*const ()>,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Disables cancellation for the calling thread. The guard must be dropped after the locks that the
/// thread takes meanwhile are released.
///
/// # Return Value
///
/// A guard that restores the previous cancellation state of the thread once it is dropped.
///
pub fn disable() -> CancellationDisabled {
    CancellationDisabled {
        previous: set_state(PTHREAD_CANCEL_DISABLE),
        _thread: PhantomData,
    }
}

///
/// # Description
///
/// Sets the cancellation state of the calling thread.
///
/// # Parameters
///
/// - `state`: New cancellation state.
///
/// # Return Value
///
/// The previous cancellation state of the thread, or `None` if it could not be set.
///
#[cfg(not(feature = "std"))]
fn set_state(state: c_int) -> Option<c_int> {
    let mut previous: c_int = state;
    // SAFETY: `previous` is a valid `c_int`.
    (unsafe { pthread_setcancelstate(state, &mut previous) } == 0).then_some(previous)
}

///
/// # Description
///
/// Leaves the cancellation state of the calling thread alone: the host builds of the library, for
/// its unit tests, have no cancellation.
///
/// # Parameters
///
/// - `_state`: New cancellation state.
///
/// # Return Value
///
/// `None`, as the state is not set.
///
#[cfg(feature = "std")]
fn set_state(_state: c_int) -> Option<c_int> {
    None
}

//==================================================================================================
// Trait Implementations
//==================================================================================================

impl Drop for CancellationDisabled {
    fn drop(&mut self) {
        if let Some(previous) = self.previous {
            // A thread that enables cancellation with the asynchronous type acts upon its pending
            // request here.
            let _previous: Option<c_int> = set_state(previous);
        }
    }
}
