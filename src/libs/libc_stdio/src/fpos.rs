// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};

//==================================================================================================
// Structures
//==================================================================================================

/// Position of a stream, which `fgetpos()` saves and `fsetpos()` restores.
///
/// As on glibc and musl, a position is an opaque object of 16 bytes. It holds the position of the
/// stream, as `ftello()` reports it, and leaves room for state that a later version of the library
/// may have to save with it, such as the multibyte conversion state of a stream, without changing
/// its size.
#[repr(C)]
#[derive(Clone, Copy, Default)]
#[allow(non_camel_case_types)]
pub struct fpos_t {
    /// Offset of the stream from the start of the file.
    pos: off_t,
    /// Reserved for later use.
    reserved: [c_int; 2],
}

//==================================================================================================
// Implementations
//==================================================================================================

impl fpos_t {
    ///
    /// # Description
    ///
    /// Creates the position of a stream that is `offset` bytes away from the start of its file.
    ///
    /// # Parameters
    ///
    /// - `offset`: Offset of the stream from the start of the file.
    ///
    /// # Returns
    ///
    /// The new position, whose reserved room is zero.
    ///
    pub(crate) fn new(offset: off_t) -> Self {
        Self {
            pos: offset,
            ..Self::default()
        }
    }

    ///
    /// # Description
    ///
    /// Returns the offset of the stream from the start of its file.
    ///
    /// # Returns
    ///
    /// The offset of the stream from the start of its file.
    ///
    pub(crate) const fn offset(&self) -> off_t {
        self.pos
    }
}
