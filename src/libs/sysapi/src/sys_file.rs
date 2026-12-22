// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::ffi::c_int;

//==================================================================================================
// Constants
//==================================================================================================

/// Operation of `flock()` that takes a shared lock.
pub const LOCK_SH: c_int = 1;

/// Operation of `flock()` that takes an exclusive lock.
pub const LOCK_EX: c_int = 2;

/// Flag of `flock()` that fails a lock that conflicts with another one instead of waiting for it.
pub const LOCK_NB: c_int = 4;

/// Operation of `flock()` that removes a lock.
pub const LOCK_UN: c_int = 8;
