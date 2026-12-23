// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! # Standard Streams Test Program
//!
//! Program that echoes its standard input to its standard output, until its end, and then writes
//! the number of bytes that it echoed to its standard error, so that a test tells the streams
//! apart. It first makes its console a byte stream without echo, so that its standard output gets
//! its input once, as it is.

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
use ::sysapi::{
    ffi::{
        c_int,
        c_void,
    },
    sys_ioctl::{
        TCGETS,
        TCSETS,
    },
    termios::{
        ECHO,
        ECHOE,
        ECHOK,
        ICANON,
        ICRNL,
        IEXTEN,
        ISIG,
        IXON,
        ONLCR,
        OPOST,
        Termios,
        VMIN,
        VTIME,
    },
    unistd::{
        STDERR_FILENO,
        STDIN_FILENO,
        STDOUT_FILENO,
    },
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

/// Makes the console a byte stream without echo, if the standard input is one.
fn configure_raw_terminal(fd: c_int) -> Result<(), Error> {
    let mut termios: Termios = Termios::console_default();

    // SAFETY: the argument points to a valid, writable `Termios` for the duration of the call.
    if unsafe { ::syscall::sys::ioctl::ioctl(fd, TCGETS, (&raw mut termios).cast::<c_void>()) }
        .is_err()
    {
        return Ok(());
    }

    termios.c_iflag &= !(ICRNL | IXON);
    termios.c_oflag &= !(OPOST | ONLCR);
    termios.c_lflag &= !(ISIG | ICANON | ECHO | ECHOE | ECHOK | IEXTEN);
    termios.c_cc[VMIN] = 1;
    termios.c_cc[VTIME] = 0;

    // SAFETY: the argument points to a valid, readable `Termios` for the duration of the call.
    unsafe { ::syscall::sys::ioctl::ioctl(fd, TCSETS, (&raw mut termios).cast::<c_void>()) }?;

    Ok(())
}

#[unsafe(no_mangle)]
pub fn main() -> Result<(), Error> {
    configure_raw_terminal(STDIN_FILENO)?;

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
