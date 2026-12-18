// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Mode strings of `fopen()` and `freopen()`.

//==================================================================================================
// Imports
//==================================================================================================

use ::core::ffi::CStr;
use ::sysapi::{
    fcntl::{
        file_access_mode::{
            O_RDONLY,
            O_RDWR,
            O_WRONLY,
        },
        file_creation_flags::{
            O_CLOEXEC,
            O_CREAT,
            O_EXCL,
            O_TRUNC,
        },
        file_status_flags::O_APPEND,
    },
    ffi::{
        c_char,
        c_int,
    },
};

//==================================================================================================
// Structures
//==================================================================================================

/// How a mode string of `fopen()` or `freopen()` opens a file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OpenMode {
    /// Flags of the `open()` call that opens the file.
    flags: c_int,
    /// Whether the stream is for reading only.
    read_only: bool,
}

//==================================================================================================
// Implementations
//==================================================================================================

impl OpenMode {
    /// Parses the mode string `mode`.
    ///
    /// The first character selects the mode: `r` opens for reading, `w` truncates or creates for
    /// writing, and `a` opens or creates for appending. The others, in any order, refine it: `+`
    /// opens for update (reading and writing), `e` opens with `O_CLOEXEC`, and `x` opens with
    /// `O_EXCL` if the mode starts with `w` or `a` (POSIX leaves it implementation-defined with `r`,
    /// where it has no effect). `b` and the other characters have no effect.
    ///
    /// Returns `None` if `mode` does not start with `r`, `w`, or `a`.
    pub(crate) fn parse(mode: &[u8]) -> Option<Self> {
        let (&first, rest): (&u8, &[u8]) = mode.split_first()?;
        let update: bool = rest.contains(&b'+');
        let mut flags: c_int = match (first, update) {
            (b'r', false) => O_RDONLY,
            (b'r', true) => O_RDWR,
            (b'w', false) => O_WRONLY | O_CREAT | O_TRUNC,
            (b'w', true) => O_RDWR | O_CREAT | O_TRUNC,
            (b'a', false) => O_WRONLY | O_CREAT | O_APPEND,
            (b'a', true) => O_RDWR | O_CREAT | O_APPEND,
            _ => return None,
        };
        if rest.contains(&b'e') {
            flags |= O_CLOEXEC;
        }
        if first != b'r' && rest.contains(&b'x') {
            flags |= O_EXCL;
        }
        Some(Self {
            flags,
            read_only: first == b'r' && !update,
        })
    }

    /// Parses the null-terminated mode string that `mode` points to.
    ///
    /// # Safety
    ///
    /// `mode` must point to a valid, null-terminated string.
    pub(crate) unsafe fn from_ptr(mode: *const c_char) -> Option<Self> {
        Self::parse(unsafe { CStr::from_ptr(mode) }.to_bytes())
    }

    /// Returns the flags of the `open()` call that opens the file.
    pub(crate) fn flags(&self) -> c_int {
        self.flags
    }

    /// Returns whether the stream is for reading only.
    pub(crate) fn read_only(&self) -> bool {
        self.read_only
    }

    /// Returns whether the descriptor of the stream is close-on-exec (`e`).
    pub(crate) fn close_on_exec(&self) -> bool {
        self.flags & O_CLOEXEC != 0
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod tests;
