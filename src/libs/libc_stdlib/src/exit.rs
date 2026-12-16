// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::spin::Once;
use ::sysapi::ffi::c_int;

//==================================================================================================
// External Declarations
//==================================================================================================

extern "C" {
    fn _exit(status: c_int) -> !;
}

//==================================================================================================
// Global State
//==================================================================================================

/// Function that flushes the standard I/O streams at process exit, if one was registered.
static STDIO_EXIT_HOOK: Once<unsafe fn()> = Once::new();

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Registers the function that [`exit()`] calls to flush the standard I/O streams, once the
/// `atexit` handlers ran. This library does not depend on the standard I/O library, which guests
/// that do not use streams do not link, so the C runtime registers this function when it starts a
/// process that links both. Only the first registration takes effect.
///
/// # Parameters
///
/// - `hook`: Function that flushes the standard I/O streams.
///
pub fn set_stdio_exit_hook(hook: unsafe fn()) {
    STDIO_EXIT_HOOK.call_once(|| hook);
}

///
/// # Description
///
/// Terminates the calling process. Registered `atexit` handlers are called in reverse order, then
/// all open streams are flushed, as `fclose()` would (their output is written, and the input that
/// they read ahead is given back to a seekable descriptor), through the hook that the C runtime
/// registered with [`set_stdio_exit_hook()`], before the process exits.
///
/// # Parameters
///
/// - `status`: Exit status code.
///
/// # Safety
///
/// This function is unsafe because it terminates the process and calls registered handlers.
///
/// # References
///
/// - https://pubs.opengroup.org/onlinepubs/9799919799/functions/exit.html
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn exit(status: c_int) -> ! {
    crate::atexit::call_atexit_handlers();
    if let Some(flush_streams) = STDIO_EXIT_HOOK.get() {
        flush_streams();
    }
    _exit(status)
}

///
/// # Description
///
/// Terminates the calling process without calling `atexit()` handlers or flushing streams.
///
/// # Parameters
///
/// - `status`: Exit status code.
///
/// # Safety
///
/// This function is unsafe because it terminates the process.
///
/// # References
///
/// - https://pubs.opengroup.org/onlinepubs/9799919799/functions/_Exit.html
///
#[allow(non_snake_case)]
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn _Exit(status: c_int) -> ! {
    _exit(status)
}
