// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::ffi::c_int;
use ::syslog::trace_libcall;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Registers fork handlers, which `fork()` runs in the calling process:
///
/// - `prepare` runs before `fork()` duplicates the process, in the reverse order of registration;
/// - `parent` runs in the parent once `fork()` completed, in the order of registration;
/// - `child` runs in the child once `fork()` completed, in the order of registration.
///
/// Typically, `prepare` takes the locks of an application or library, and `parent` and `child`
/// release them, so that a child does not inherit a lock that another thread of the parent holds.
/// `fork()` takes the locks of this library only after the `prepare` handlers ran, and releases
/// them before the `parent` and `child` handlers run, so handlers may call any function of the
/// library, except `fork()`. Handlers that a handler registers do not run in the same `fork()`.
/// Handlers cannot be unregistered, so `dlclose()` never unloads a library that contains one.
///
/// # Parameters
///
/// - `prepare`: Handler to run before the process is duplicated, or null.
/// - `parent`: Handler to run in the parent, or null.
/// - `child`: Handler to run in the child, or null.
///
/// # Returns
///
/// If successful, zero is returned. Otherwise, an error code is returned instead.
///
/// # Errors
///
/// - `ENOMEM`: Too many fork handlers are registered, or there is not enough memory to keep a
///   library that contains one loaded.
///
#[unsafe(no_mangle)]
#[trace_libcall]
pub extern "C" fn pthread_atfork(
    prepare: Option<extern "C" fn()>,
    parent: Option<extern "C" fn()>,
    child: Option<extern "C" fn()>,
) -> c_int {
    match crate::fork_handlers::register_atfork(prepare, parent, child) {
        Ok(()) => 0,
        Err(error) => error.code.get(),
    }
}
