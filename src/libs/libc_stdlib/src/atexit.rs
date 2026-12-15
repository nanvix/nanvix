// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::fork_lock::lock_masked;
use ::spin::Mutex;
use ::sysapi::ffi::{
    c_int,
    c_void,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Maximum number of process-exit handlers that can be registered.
const MAX_ATEXIT_HANDLERS: usize = 32;

//==================================================================================================
// Structures
//==================================================================================================

/// Registered process-exit handler.
#[derive(Clone, Copy)]
enum AtExitHandler {
    /// Handler registered through `atexit()`.
    Plain(unsafe extern "C" fn()),
    /// Handler registered through `__cxa_atexit()`.
    Cxa {
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        dso_handle: *mut c_void,
    },
}

// SAFETY: C++ ABI arguments and DSO handles are opaque pointer values. The registry only stores
// them and passes each argument back to its handler; it never dereferences either pointer.
unsafe impl Send for AtExitHandler {}

impl AtExitHandler {
    /// Invokes this handler.
    unsafe fn call(self) {
        match self {
            Self::Plain(func) => unsafe { func() },
            Self::Cxa {
                func,
                arg,
                dso_handle: _,
            } => unsafe { func(arg) },
        }
    }
}

/// Registry of process-exit handlers in registration order.
struct AtExitRegistry {
    handlers: [Option<AtExitHandler>; MAX_ATEXIT_HANDLERS],
    count: usize,
}

impl AtExitRegistry {
    /// Creates an empty process-exit handler registry.
    const fn new() -> Self {
        Self {
            handlers: [None; MAX_ATEXIT_HANDLERS],
            count: 0,
        }
    }

    /// Appends `handler` to the registry.
    fn push(&mut self, handler: AtExitHandler) -> bool {
        if self.count >= MAX_ATEXIT_HANDLERS {
            return false;
        }

        self.handlers[self.count] = Some(handler);
        self.count += 1;
        true
    }

    /// Removes and returns the most recently registered handler.
    fn pop(&mut self) -> Option<AtExitHandler> {
        if self.count == 0 {
            return None;
        }

        self.count -= 1;
        self.handlers[self.count].take()
    }

    /// Removes and returns the most recently registered C++ ABI handler for `dso_handle`.
    fn pop_cxa(&mut self, dso_handle: *mut c_void) -> Option<AtExitHandler> {
        let mut index: usize = self.count;

        while index > 0 {
            index -= 1;

            let matches: bool = match self.handlers[index] {
                Some(AtExitHandler::Cxa {
                    dso_handle: registered_dso,
                    ..
                }) => dso_handle.is_null() || registered_dso == dso_handle,
                _ => false,
            };

            if matches {
                return self.remove(index);
            }
        }

        None
    }

    /// Removes and returns the handler at `index`, preserving registration order.
    fn remove(&mut self, index: usize) -> Option<AtExitHandler> {
        let handler: Option<AtExitHandler> = self.handlers[index];
        let mut current: usize = index;

        while current + 1 < self.count {
            self.handlers[current] = self.handlers[current + 1];
            current += 1;
        }

        self.count -= 1;
        self.handlers[self.count] = None;
        handler
    }
}

//==================================================================================================
// Global State
//==================================================================================================

/// Registry of process-exit handlers. `fork()` takes the lock, so its holders block the signals
/// that they could catch (see [`lock_masked()`]).
static ATEXIT_REGISTRY: Mutex<AtExitRegistry> = Mutex::new(AtExitRegistry::new());

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Takes the lock of the registry of process-exit handlers. This is the `prepare` fork handler of
/// the registry.
///
pub fn lock_atexit_for_fork() {
    ::core::mem::forget(ATEXIT_REGISTRY.lock());
}

///
/// # Description
///
/// Releases the lock of the registry of process-exit handlers that [`lock_atexit_for_fork()`]
/// took. This is the `parent` and `child` fork handler of the registry.
///
/// # Safety
///
/// [`lock_atexit_for_fork()`] must have taken the lock in the calling process, or in its parent.
///
pub unsafe fn unlock_atexit_after_fork() {
    // SAFETY: the caller guarantees that `lock_atexit_for_fork()` took the lock and forgot its
    // guard.
    unsafe { ATEXIT_REGISTRY.force_unlock() };
}

///
/// # Description
///
/// Registers a function to be called at normal process termination.
///
/// # Parameters
///
/// - `func`: Function to be called at exit.
///
/// # Returns
///
/// `0` on success, or `-1` if the handler table is full or `func` is `None`.
///
/// # Safety
///
/// The caller must ensure that `func` remains valid until it is called at process exit.
///
/// # References
///
/// - https://pubs.opengroup.org/onlinepubs/9799919799/functions/atexit.html
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn atexit(func: Option<unsafe extern "C" fn()>) -> c_int {
    let func: unsafe extern "C" fn() = match func {
        Some(func) => func,
        None => return -1,
    };

    if lock_masked(&ATEXIT_REGISTRY).push(AtExitHandler::Plain(func)) {
        0
    } else {
        -1
    }
}

///
/// # Description
///
/// Registers a C++ ABI destructor to run at process exit or when its shared object is finalized.
///
/// # Parameters
///
/// - `func`: Destructor function to register.
/// - `arg`: Opaque argument passed to `func` when it is invoked.
/// - `dso_handle`: Shared-object handle associated with this registration.
///
/// # Returns
///
/// `0` on success, or `-1` if the handler table is full or `func` is `None`.
///
/// # Safety
///
/// The caller must ensure that `func`, `arg`, and `dso_handle` remain valid until the handler is
/// finalized.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn __cxa_atexit(
    func: Option<unsafe extern "C" fn(*mut c_void)>,
    arg: *mut c_void,
    dso_handle: *mut c_void,
) -> c_int {
    let func: unsafe extern "C" fn(*mut c_void) = match func {
        Some(func) => func,
        None => return -1,
    };

    let handler: AtExitHandler = AtExitHandler::Cxa {
        func,
        arg,
        dso_handle,
    };

    if lock_masked(&ATEXIT_REGISTRY).push(handler) {
        0
    } else {
        -1
    }
}

///
/// # Description
///
/// Invokes registered C++ ABI destructors in reverse registration order. A null `dso_handle`
/// selects every C++ ABI destructor; otherwise, only destructors registered with the matching
/// handle are selected. Each registration is removed before its destructor is called.
///
/// # Parameters
///
/// - `dso_handle`: Shared-object handle to finalize, or null to finalize all shared objects.
///
/// # Safety
///
/// The registered destructors must still be valid and uphold their individual safety contracts.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn __cxa_finalize(dso_handle: *mut c_void) {
    loop {
        let handler: Option<AtExitHandler> = lock_masked(&ATEXIT_REGISTRY).pop_cxa(dso_handle);

        match handler {
            Some(handler) => unsafe { handler.call() },
            None => break,
        }
    }
}

///
/// # Description
///
/// Invokes all registered process-exit handlers in reverse registration order. Each registration
/// is removed before its handler is called.
///
/// # Safety
///
/// The registered handlers must still be valid and uphold their individual safety contracts.
///
pub unsafe fn call_atexit_handlers() {
    loop {
        let handler: Option<AtExitHandler> = lock_masked(&ATEXIT_REGISTRY).pop();

        match handler {
            Some(handler) => unsafe { handler.call() },
            None => break,
        }
    }
}

#[cfg(all(test, feature = "std"))]
mod tests;
