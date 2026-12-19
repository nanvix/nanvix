// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//===================================================================================================

use super::dynlib::DlHandle;
use crate::{
    dlfcn::syscall::{
        dynlib::DynamicLibrary,
        DYNAMIC_LIBRARY_REGISTRY,
    },
    fork_handlers::lock_masked,
};
use ::spin::MutexGuard;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::VirtualAddress,
};

//===================================================================================================
// dlsym()
//==================================================================================================

pub fn dlsym(handle: &DlHandle, symbol: &str) -> Result<VirtualAddress, Error> {
    ::syslog::trace!("dlsym(): handle={:?}, symbol={}", handle, symbol);

    // Handle the global scope sentinel (returned by dlopen(NULL)).
    if *handle == DlHandle::GLOBAL {
        return match super::global_symbol_lookup(symbol) {
            Some(addr) => Ok(VirtualAddress::from_raw_value(addr)),
            None => {
                let reason: &str = "symbol not found in global scope";
                ::syslog::warn!("dlsym(): {}", reason);
                Err(Error::new(ErrorCode::NoSuchEntry, reason))
            },
        };
    }

    // Get dynamic file.
    match lock_masked(&DYNAMIC_LIBRARY_REGISTRY).get_mut(handle) {
        Some(dlfile) => {
            let dlfile: MutexGuard<'_, DynamicLibrary> = dlfile.lock();

            // POSIX: `dlsym(handle, name)` searches only the object's load
            // group (self + DT_NEEDED dependencies), never the global scope.
            // Global-scope lookups are reserved for the RTLD_DEFAULT /
            // dlopen(NULL) handle, which is serviced by the DlHandle::GLOBAL
            // branch above.
            match dlfile.lookup_load_group(symbol)? {
                Some((base, offset)) => Ok(VirtualAddress::from_raw_value(
                    DynamicLibrary::symbol_address(base, offset)?,
                )),
                None => {
                    let reason: &str = "symbol not found";
                    ::syslog::warn!("dlsym(): {}", reason);
                    Err(Error::new(ErrorCode::NoSuchEntry, reason))
                },
            }
        },
        None => {
            let reason: &str = "dynamic library file not open";
            ::syslog::warn!("dlinfo(): {}", reason);
            Err(Error::new(ErrorCode::BadFile, reason))
        },
    }
}
