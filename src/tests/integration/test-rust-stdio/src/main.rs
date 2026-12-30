// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Standard Streams Test Program
//!
//! Program that echoes its standard input to its standard output, until its end, and then writes
//! the number of bytes that it echoed to its standard error, so that a test tells the streams
//! apart. It reads its console as it is, without configuring it: a console that is not a terminal
//! passes the input as it is, and a terminal also echoes it.

#![no_std]
#![no_main]

//==================================================================================================
// Imports
//==================================================================================================

extern crate alloc;
extern crate libc_string;
extern crate nvx;
extern crate nvx_crt0;

use ::alloc::{
    format,
    string::String,
};
use ::sys::error::Error;
use ::sysapi::unistd::{
    STDERR_FILENO,
    STDIN_FILENO,
    STDOUT_FILENO,
};
use ::syscall::unistd;

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the buffer into which the program reads its standard input.
const BUFFER_SIZE: usize = 4096;

//==================================================================================================
// Standalone Functions
//==================================================================================================

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    let mut buffer: [u8; BUFFER_SIZE] = [0; BUFFER_SIZE];
    let mut echoed: usize = 0;
    loop {
        let count: usize = match unistd::read(STDIN_FILENO, &mut buffer)? {
            0 => break,
            count => count as usize,
        };
        unistd::write(STDOUT_FILENO, &buffer[..count])?;
        echoed += count;
    }

    let report: String = format!("echoed {echoed} bytes\n");
    unistd::write(STDERR_FILENO, report.as_bytes())?;

    Ok(())
}
