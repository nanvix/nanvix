// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::sys::error::Error;
use ::sysapi::unistd::STDOUT_FILENO;
use ::syscall::unistd;

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Writes a greeting to the standard output, which `ctr run` and the stdio endpoints of a `NEW`
/// request show, unlike the kernel console, which goes wherever `-console-file` sends it.
///
#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let msg: &str = "Hello, world from Rust!\n";
    unistd::write(STDOUT_FILENO, msg.as_bytes())?;

    Ok(())
}
