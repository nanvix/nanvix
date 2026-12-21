// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use crate::buffer::MODE_UNSET;
use ::core::ptr;
use ::spin::{
    Mutex,
    MutexGuard,
};
use ::sysapi::ffi::c_int;

//==================================================================================================
// Types
//==================================================================================================

/// Stream: a file descriptor, its status indicators, and its buffer, which holds either output that
/// was not written yet or input that was read ahead, never both. Streams are single-threaded: a
/// stream must not be used by several threads at once.
#[repr(C)]
pub struct FILE {
    /// File descriptor.
    pub fd: c_int,
    /// End-of-file indicator (0 = not EOF).
    pub eof: c_int,
    /// Error indicator (0 = no error).
    pub error: c_int,
    /// One-character push-back buffer for [`ungetc`](`crate::ungetc::ungetc`) (-1 = empty).
    pub ungetc_buf: c_int,
    /// Stream orientation (0 = unoriented, >0 = wide, <0 = byte).
    pub orientation: c_int,
    /// Buffering mode (`_IOFBF`, `_IOLBF`, or `_IONBF`), or [`MODE_UNSET`] until the first read or
    /// write picks the default mode.
    pub(crate) mode: c_int,
    /// Whether the library allocated `buf`, and must release it.
    pub(crate) owns_buf: c_int,
    /// Whether the stream was opened for reading only, which makes every write fail.
    pub(crate) no_writes: c_int,
    /// Buffer, or null if none is allocated yet.
    pub(crate) buf: *mut u8,
    /// Capacity of `buf`, or the size of the buffer to allocate if `buf` is null (0 = default).
    pub(crate) buf_size: usize,
    /// Length of the output that is buffered and not written to `fd` yet.
    pub(crate) wlen: usize,
    /// Position in `buf` of the next byte of input to read.
    pub(crate) rpos: usize,
    /// End in `buf` of the input that was read ahead from `fd`. The bytes from `rpos` to `rend`
    /// were read from `fd`, but not from the stream yet.
    pub(crate) rend: usize,
    /// Next stream in the list of open streams.
    pub(crate) next: *mut FILE,
}

/// List of the open streams other than the standard streams, linked through [`FILE::next`].
pub(crate) struct OpenStreams {
    /// First stream of the list, or null.
    head: *mut FILE,
}

// SAFETY: the list only links streams, and the lock that wraps it serializes every access to the
// links.
unsafe impl Send for OpenStreams {}

//==================================================================================================
// Implementations
//==================================================================================================

impl FILE {
    ///
    /// # Description
    ///
    /// Creates a stream for the file descriptor `fd`, with clear status indicators and no buffer.
    /// Its first read or write picks its buffering mode.
    ///
    /// # Parameters
    ///
    /// - `fd`: File descriptor.
    ///
    /// # Returns
    ///
    /// The new stream.
    ///
    // Inlined, so that a crate that only builds a stream (such as the unit tests of another crate)
    // does not link the code of this crate, which calls the I/O functions of the C runtime.
    #[inline]
    pub const fn new(fd: c_int) -> Self {
        Self {
            fd,
            eof: 0,
            error: 0,
            ungetc_buf: -1,
            orientation: 0,
            mode: MODE_UNSET,
            owns_buf: 0,
            no_writes: 0,
            buf: ptr::null_mut(),
            buf_size: 0,
            wlen: 0,
            rpos: 0,
            rend: 0,
            next: ptr::null_mut(),
        }
    }
}

impl OpenStreams {
    /// Calls `f` on every stream of the list.
    ///
    /// # Safety
    ///
    /// Every stream of the list must be valid, and `f` must not close any of them.
    pub(crate) unsafe fn for_each(&self, mut f: impl FnMut(*mut FILE)) {
        let mut stream: *mut FILE = self.head;
        while !stream.is_null() {
            f(stream);
            stream = unsafe { (*stream).next };
        }
    }
}

//==================================================================================================
// Static Data
//==================================================================================================

/// Standard input stream, which is read-only, as on glibc, unless `freopen()` changes its mode.
static mut STDIN_FILE: FILE = FILE {
    no_writes: 1,
    ..FILE::new(0)
};
/// Standard output stream.
static mut STDOUT_FILE: FILE = FILE::new(1);
/// Standard error stream.
static mut STDERR_FILE: FILE = FILE::new(2);

/// Streams that `fopen()` and `fdopen()` opened and that are not closed yet.
pub(crate) static OPEN_STREAMS: Mutex<OpenStreams> = Mutex::new(OpenStreams {
    head: ptr::null_mut(),
});

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Returns a pointer to the standard input stream.
///
/// # Returns
///
/// A mutable pointer to the standard input [`FILE`].
///
/// # Safety
///
/// The caller must ensure that no data races occur when accessing the returned pointer.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn stdin() -> *mut FILE {
    &raw mut STDIN_FILE
}

///
/// # Description
///
/// Returns a pointer to the standard output stream.
///
/// # Returns
///
/// A mutable pointer to the standard output [`FILE`].
///
/// # Safety
///
/// The caller must ensure that no data races occur when accessing the returned pointer.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn stdout() -> *mut FILE {
    &raw mut STDOUT_FILE
}

///
/// # Description
///
/// Returns a pointer to the standard error stream.
///
/// # Returns
///
/// A mutable pointer to the standard error [`FILE`].
///
/// # Safety
///
/// The caller must ensure that no data races occur when accessing the returned pointer.
///
#[cfg_attr(not(feature = "std"), unsafe(no_mangle))]
pub unsafe extern "C" fn stderr() -> *mut FILE {
    &raw mut STDERR_FILE
}

/// Tells whether `stream` is one of the standard streams, whose static storage is never freed.
pub(crate) fn is_standard(stream: *mut FILE) -> bool {
    // Identify the standard streams by pointer identity rather than by descriptor value, because a
    // regular stream may legitimately own descriptor 0, 1, or 2 if a standard descriptor was closed.
    // SAFETY: the accessors only return the addresses of the static standard streams.
    unsafe { ptr::eq(stream, stdin()) || ptr::eq(stream, stdout()) || ptr::eq(stream, stderr()) }
}

/// Adds `stream` to the list of open streams, so that `fflush(NULL)` and `exit()` flush it.
///
/// # Safety
///
/// `stream` must be a valid stream that is not in the list, and must stay valid until
/// [`unregister()`] removes it.
pub(crate) unsafe fn register(stream: *mut FILE) {
    let mut streams: MutexGuard<'_, OpenStreams> = OPEN_STREAMS.lock();
    unsafe { (*stream).next = streams.head };
    streams.head = stream;
}

/// Removes `stream` from the list of open streams, if it is there.
///
/// # Safety
///
/// `stream` must be a valid stream.
pub(crate) unsafe fn unregister(stream: *mut FILE) {
    let mut streams: MutexGuard<'_, OpenStreams> = OPEN_STREAMS.lock();
    let list: &mut OpenStreams = &mut streams;
    let mut link: *mut *mut FILE = &raw mut list.head;
    // SAFETY: every link points to the head of the list or to the `next` field of a valid stream.
    unsafe {
        while !(*link).is_null() {
            if ptr::eq(*link, stream) {
                *link = (*stream).next;
                (*stream).next = ptr::null_mut();
                return;
            }
            link = &raw mut (**link).next;
        }
    }
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod test;
