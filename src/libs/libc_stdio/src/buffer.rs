// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//! Stream I/O: every function that reads from a stream goes through [`read_byte()`] or
//! [`read_bytes()`], every function that writes to a stream goes through [`write_bytes()`] or
//! [`write_text()`], and every function that moves or reports the position of a stream goes through
//! [`seek()`].
//!
//! The first read or write of a stream picks its buffering mode, unless `setvbuf()` picked one
//! before: standard error is unbuffered, a stream on a terminal is line buffered, and any other
//! stream is fully buffered. The buffer of a stream holds either output that was not written yet,
//! or input that was read ahead from the descriptor, never both:
//!
//! - Reading serves the input read ahead first. Once that runs out, the stream writes its pending
//!   output, and refills its buffer with a single `read()` of its capacity, which returns the bytes
//!   that are available on a pipe or a terminal, rather than wait for more. A request at least as
//!   large as the buffer, or one to an unbuffered stream, reads straight into the memory of the
//!   caller instead.
//! - Writing discards the input read ahead, after it gives it back to a descriptor that can seek,
//!   by moving the descriptor offset back to the position of the stream.
//! - The position of a stream is the offset of its descriptor, minus the input read ahead and the
//!   pushed-back byte, which were read from the descriptor but not from the stream.
//!
//! The descriptor offset of a stream that reads is thus ahead of its position. A program that
//! switches from the stream to its descriptor, or to another stream or process that shares the
//! descriptor, must first give back that input with `fflush()`, `fseek()`, or `fclose()`, as POSIX
//! requires, which a descriptor that cannot seek does not allow.
//!
//! Streams are single-threaded: a program that uses a stream in several threads must serialize
//! those uses itself. Standard input and output count as one stream here, as reading the former
//! writes the latter.

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    cancellation::{
        self,
        CancellationDisabled,
    },
    streams::{
        stderr,
        stdin,
        stdout,
        FILE,
    },
    _IOFBF,
    _IOLBF,
    _IONBF,
    BUFSIZ,
    EOF,
    SEEK_CUR,
};
use ::core::ptr;
use ::sysapi::{
    errno::{
        __errno_location,
        EBADF,
        EINVAL,
    },
    ffi::{
        c_int,
        c_void,
    },
    sys_types::{
        c_size_t,
        c_ssize_t,
        off_t,
    },
};

//==================================================================================================
// Constants
//==================================================================================================

/// Buffering mode of a stream whose first read or write did not pick one yet.
pub(crate) const MODE_UNSET: c_int = -1;

/// Size of the buffers that the library allocates.
const DEFAULT_BUFFER_SIZE: usize = BUFSIZ as usize;

//==================================================================================================
// External Functions
//==================================================================================================

extern "C" {
    fn malloc(size: c_size_t) -> *mut c_void;
    fn free(ptr: *mut c_void);
    #[cfg_attr(target_os = "windows", link_name = "_isatty")]
    fn isatty(fd: c_int) -> c_int;
    #[cfg_attr(target_os = "windows", link_name = "_lseeki64")]
    fn lseek(fd: c_int, offset: off_t, whence: c_int) -> off_t;
    #[cfg_attr(target_os = "windows", link_name = "_read")]
    fn read(fd: c_int, buf: *mut c_void, count: c_size_t) -> c_ssize_t;
    #[cfg_attr(target_os = "windows", link_name = "_write")]
    fn write(fd: c_int, buf: *const c_void, count: c_size_t) -> c_ssize_t;
}

//==================================================================================================
// Buffer Management
//==================================================================================================

/// Picks the default buffering mode of `stream`. ISO C requires standard error not to be fully
/// buffered, and standard input and output to be fully buffered only if they do not refer to an
/// interactive device. As on glibc, the latter rule applies to every other stream.
///
/// # Safety
///
/// `stream` must be a valid stream.
unsafe fn default_mode(stream: *mut FILE) -> c_int {
    if ptr::eq(stream, unsafe { stderr() }) {
        return _IONBF;
    }
    // `isatty()` sets `errno` for a descriptor that is not a terminal, which is no error here.
    let saved_errno: c_int = unsafe { *__errno_location() };
    let interactive: bool = unsafe { isatty((*stream).fd) } == 1;
    unsafe { *__errno_location() = saved_errno };
    if interactive {
        _IOLBF
    } else {
        _IOFBF
    }
}

/// Picks the buffering mode of `stream` and allocates its buffer, unless this was done already. A
/// stream whose buffer cannot be allocated becomes unbuffered. Returns the buffer and its
/// capacity, or `None` if the stream is unbuffered.
///
/// # Safety
///
/// `stream` must be a valid stream.
unsafe fn prepare(stream: *mut FILE) -> Option<(*mut u8, usize)> {
    unsafe {
        if (*stream).mode == MODE_UNSET {
            (*stream).mode = default_mode(stream);
        }
        if (*stream).mode == _IONBF {
            return None;
        }
        if (*stream).buf.is_null() {
            let size: usize = match (*stream).buf_size {
                0 => DEFAULT_BUFFER_SIZE,
                size => size,
            };
            let buf: *mut u8 = malloc(size as c_size_t).cast::<u8>();
            if buf.is_null() {
                (*stream).mode = _IONBF;
                return None;
            }
            (*stream).buf = buf;
            (*stream).buf_size = size;
            (*stream).owns_buf = 1;
        }
        match (*stream).buf_size {
            0 => None,
            size => Some(((*stream).buf, size)),
        }
    }
}

/// Releases the buffer of `stream`, if the library allocated it, and discards its content.
///
/// # Safety
///
/// `stream` must be a valid stream. Its pending output and the input that it read ahead are lost,
/// so callers write out the former and give back the latter first.
pub(crate) unsafe fn release(stream: *mut FILE) {
    unsafe {
        if (*stream).owns_buf != 0 && !(*stream).buf.is_null() {
            free((*stream).buf.cast::<c_void>());
        }
        (*stream).buf = ptr::null_mut();
        (*stream).buf_size = 0;
        (*stream).owns_buf = 0;
        (*stream).wlen = 0;
        (*stream).rpos = 0;
        (*stream).rend = 0;
    }
}

//==================================================================================================
// Output
//==================================================================================================

///
/// # Description
///
/// Writes `len` bytes at `data` to the descriptor of `stream`, and retries after short writes. A
/// write error sets the error indicator of the stream.
///
/// # Returns
///
/// The number of bytes written, which is less than `len` only on error.
///
/// # Safety
///
/// `stream` must be a valid stream, and `data` must be valid for reads of `len` bytes.
///
unsafe fn write_fd(stream: *mut FILE, data: *const u8, len: usize) -> usize {
    // A thread that acted upon a cancellation request after a short write would leave the bytes
    // that it wrote pending, and the memory of its caller allocated (see `cancellation`).
    let _cancellation: CancellationDisabled = cancellation::disable();
    let mut written: usize = 0;
    while written < len {
        let remaining: usize = len - written;
        let ret: c_ssize_t = unsafe {
            write((*stream).fd, data.add(written).cast::<c_void>(), remaining as c_size_t)
        };
        // A negative result is an error, and a zero result makes no progress: either way, report
        // an error rather than loop forever.
        if ret <= 0 {
            unsafe { (*stream).error = 1 };
            break;
        }
        written += (ret as usize).min(remaining);
    }
    written
}

/// Writes the pending output of `stream` to its descriptor. Returns `false` on error, with the
/// error indicator set and the bytes that were not written left in the buffer.
///
/// # Safety
///
/// `stream` must be a valid stream.
pub(crate) unsafe fn flush_output(stream: *mut FILE) -> bool {
    unsafe {
        let buf: *mut u8 = (*stream).buf;
        let len: usize = (*stream).wlen.min((*stream).buf_size);
        if buf.is_null() || len == 0 {
            (*stream).wlen = 0;
            return true;
        }
        let written: usize = write_fd(stream, buf, len);
        if written < len {
            ptr::copy(buf.add(written), buf, len - written);
            (*stream).wlen = len - written;
            return false;
        }
        (*stream).wlen = 0;
        true
    }
}

/// Appends the `len` bytes at `data` to the pending output of `stream`, whose buffer is `buf`, of
/// `size` bytes. The pending output is written first if they do not fit, and they are written
/// directly if they do not fit in the buffer at all. On error, returns the number of these bytes
/// that were buffered or written.
///
/// # Safety
///
/// `stream` must be a valid stream whose buffer is `buf`, of `size` bytes, and `data` must be valid
/// for reads of `len` bytes.
unsafe fn put(
    stream: *mut FILE,
    buf: *mut u8,
    size: usize,
    data: *const u8,
    len: usize,
) -> Result<(), usize> {
    unsafe {
        let mut pending: usize = (*stream).wlen.min(size);
        if len > size - pending {
            if !flush_output(stream) {
                return Err(0);
            }
            pending = 0;
            if len >= size {
                let written: usize = write_fd(stream, data, len);
                return if written == len { Ok(()) } else { Err(written) };
            }
        }
        ptr::copy_nonoverlapping(data, buf.add(pending), len);
        (*stream).wlen = pending + len;
        Ok(())
    }
}

///
/// # Description
///
/// Writes the `len` bytes at `data` to `stream`. The bytes are opaque: they are written, but never
/// read, as they may include uninitialized padding, such as those of the objects that `fwrite()`
/// writes.
///
/// The bytes go through the buffer of the stream, unless it is unbuffered, and a line-buffered
/// stream, which cannot look for the ends of lines in them, writes them at once. A stream opened
/// for reading only fails, with `errno` set to `EBADF`. Any other stream first discards the input
/// that it read ahead and its pushed-back byte, after it gives them back to a descriptor that can
/// seek, so that the bytes land at the position of the stream.
///
/// # Returns
///
/// `Ok(())` if all of the bytes were written to the stream. On error, the error indicator of the
/// stream is set, and `Err` carries the number of bytes that were written to it.
///
/// # Safety
///
/// `stream` must be a valid stream, and `data` must be valid for reads of `len` bytes.
///
pub(crate) unsafe fn write_bytes(
    stream: *mut FILE,
    data: *const u8,
    len: usize,
) -> Result<(), usize> {
    unsafe { write_lines(stream, data, len, len) }
}

///
/// # Description
///
/// Writes `text` to `stream`, as [`write_bytes()`] does. Unlike those of [`write_bytes()`], the
/// bytes of `text` are initialized, such as those of a string, so that the stream may read them: a
/// line-buffered stream writes the complete lines of `text` at once, and keeps the rest.
///
/// # Returns
///
/// As for [`write_bytes()`].
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn write_text(stream: *mut FILE, text: &[u8]) -> Result<(), usize> {
    let lines: usize = text
        .iter()
        .rposition(|&byte| byte == b'\n')
        .map_or(0, |index| index + 1);
    unsafe { write_lines(stream, text.as_ptr(), text.len(), lines) }
}

/// Writes the `len` bytes at `data` to `stream`, as [`write_bytes()`] does, except that a
/// line-buffered stream writes only the first `lines` of them at once.
///
/// # Safety
///
/// `stream` must be a valid stream, and `data` must be valid for reads of `len` bytes.
unsafe fn write_lines(
    stream: *mut FILE,
    data: *const u8,
    len: usize,
    lines: usize,
) -> Result<(), usize> {
    if len == 0 {
        return Ok(());
    }
    unsafe {
        // Fail before buffering anything, as the error would otherwise show up at the next flush.
        if (*stream).no_writes != 0 {
            (*stream).error = 1;
            *__errno_location() = EBADF;
            return Err(0);
        }
        // A descriptor that cannot seek, such as a terminal, still loses the input read ahead, as
        // on musl: the buffer holds either input or output.
        if !give_back(stream) {
            discard_input(stream);
        }
        let Some((buf, size)) = prepare(stream) else {
            let written: usize = write_fd(stream, data, len);
            return if written == len { Ok(()) } else { Err(written) };
        };
        let head: usize = if (*stream).mode == _IOLBF { lines } else { 0 };
        if head > 0 {
            put(stream, buf, size, data, head)?;
            if !flush_output(stream) {
                return Err(head);
            }
        }
        put(stream, buf, size, data.add(head), len - head).map_err(|written| head + written)
    }
}

//==================================================================================================
// Input
//==================================================================================================

/// Readies `stream` for reading from its descriptor, by writing its pending output. If `stream` is
/// standard input, it also writes the pending output of line-buffered standard output, as glibc
/// does, so that a prompt shows up before the program waits for its answer. Returns `false` if
/// writing the output of `stream` failed.
///
/// # Safety
///
/// `stream` must be a valid stream.
unsafe fn begin_input(stream: *mut FILE) -> bool {
    unsafe {
        if (*stream).wlen > 0 && !flush_output(stream) {
            return false;
        }
        let output: *mut FILE = stdout();
        if ptr::eq(stream, stdin()) && (*output).mode == _IOLBF && (*output).wlen > 0 {
            let _ = flush_output(output);
        }
        true
    }
}

/// Reads up to `len` bytes from the descriptor of `stream` to `dst`, with a single `read()`. End
/// of file sets the end-of-file indicator of the stream, and an error its error indicator. Returns
/// the number of bytes read, which is zero in both cases.
///
/// # Safety
///
/// `stream` must be a valid stream, and `dst` must be valid for writes of `len` bytes.
unsafe fn read_fd(stream: *mut FILE, dst: *mut u8, len: usize) -> usize {
    // The stdio functions are not cancellation points (see `cancellation`).
    let _cancellation: CancellationDisabled = cancellation::disable();
    let ret: c_ssize_t = unsafe { read((*stream).fd, dst.cast::<c_void>(), len as c_size_t) };
    if ret < 0 {
        unsafe { (*stream).error = 1 };
        0
    } else if ret == 0 {
        unsafe { (*stream).eof = 1 };
        0
    } else {
        (ret as usize).min(len)
    }
}

/// Moves up to `len` bytes of the input that `stream` read ahead to `dst`. Returns the number of
/// bytes moved.
///
/// # Safety
///
/// `stream` must be a valid stream, and `dst` must be valid for writes of `len` bytes.
unsafe fn take(stream: *mut FILE, dst: *mut u8, len: usize) -> usize {
    unsafe {
        let count: usize = read_ahead(stream).min(len);
        if count > 0 {
            ptr::copy_nonoverlapping((*stream).buf.add((*stream).rpos), dst, count);
            (*stream).rpos += count;
        }
        count
    }
}

/// Returns the number of bytes of input that `stream` read ahead and that were not read from it.
///
/// # Safety
///
/// `stream` must be a valid stream.
pub(crate) unsafe fn read_ahead(stream: *mut FILE) -> usize {
    unsafe { (*stream).rend.saturating_sub((*stream).rpos) }
}

/// Returns the number of bytes that `stream` holds for its next reads: the input that it read
/// ahead, and its pushed-back byte.
///
/// # Safety
///
/// `stream` must be a valid stream.
pub(crate) unsafe fn unread(stream: *mut FILE) -> usize {
    unsafe { read_ahead(stream) + usize::from((*stream).ungetc_buf != EOF) }
}

/// Discards the input that `stream` read ahead and its pushed-back byte.
///
/// # Safety
///
/// `stream` must be a valid stream.
pub(crate) unsafe fn discard_input(stream: *mut FILE) {
    unsafe {
        (*stream).rpos = 0;
        (*stream).rend = 0;
        (*stream).ungetc_buf = EOF;
    }
}

/// Gives back the input that `stream` read ahead and its pushed-back byte, by moving the descriptor
/// offset back to the position of the stream, and discards them, unless the descriptor cannot seek,
/// such as a pipe or a terminal. Leaves `errno` unchanged. Returns `false` if the stream still
/// holds such input.
///
/// # Safety
///
/// `stream` must be a valid stream.
unsafe fn give_back(stream: *mut FILE) -> bool {
    unsafe {
        let count: usize = unread(stream);
        if count > 0 {
            let saved_errno: c_int = *__errno_location();
            let moved: bool = lseek((*stream).fd, -(count as off_t), SEEK_CUR) >= 0;
            *__errno_location() = saved_errno;
            if !moved {
                return false;
            }
        }
        discard_input(stream);
        true
    }
}

///
/// # Description
///
/// Reads the next byte of `stream`, after its pushed-back byte, which the caller returns first:
/// from the input that the stream read ahead, or else from its descriptor, as [`read_bytes()`]
/// does.
///
/// # Returns
///
/// The byte, as an `unsigned char` converted to `c_int`, or `EOF` at end of file or on error, which
/// set the end-of-file or the error indicator of the stream.
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn read_byte(stream: *mut FILE) -> c_int {
    unsafe {
        if (*stream).rpos < (*stream).rend {
            let byte: u8 = (*stream).buf.add((*stream).rpos).read();
            (*stream).rpos += 1;
            return c_int::from(byte);
        }
        let mut byte: u8 = 0;
        if read_bytes(stream, &raw mut byte, 1) == 1 {
            c_int::from(byte)
        } else {
            EOF
        }
    }
}

///
/// # Description
///
/// Reads `len` bytes of `stream` to `dst`, after its pushed-back byte, which the caller reads
/// first: the input that the stream read ahead, and then more from its descriptor, once it wrote
/// its pending output. A buffered stream refills its buffer with a single `read()` of its capacity,
/// so that it does not wait for more input than is available on a pipe or a terminal, unless the
/// rest of the request is at least as large as the buffer: that part, like any read of an
/// unbuffered stream, goes straight to `dst`.
///
/// # Returns
///
/// The number of bytes read, which is less than `len` only at end of file or on error, which set
/// the end-of-file or the error indicator of the stream.
///
/// # Safety
///
/// `stream` must be a valid stream, and `dst` must be valid for writes of `len` bytes, which may be
/// uninitialized: they are written, but never read.
///
pub(crate) unsafe fn read_bytes(stream: *mut FILE, dst: *mut u8, len: usize) -> usize {
    unsafe {
        let mut done: usize = take(stream, dst, len);
        while done < len {
            if !begin_input(stream) {
                break;
            }
            let remaining: usize = len - done;
            let count: usize = match prepare(stream) {
                Some((buf, size)) if remaining < size => {
                    (*stream).rpos = 0;
                    (*stream).rend = read_fd(stream, buf, size);
                    take(stream, dst.add(done), remaining)
                },
                _ => read_fd(stream, dst.add(done), remaining),
            };
            if count == 0 {
                break;
            }
            done += count;
        }
        done
    }
}

//==================================================================================================
// Positioning
//==================================================================================================

///
/// # Description
///
/// Moves the descriptor offset of `stream`, after writing its pending output.
///
/// # Parameters
///
/// - `stream`: Stream whose descriptor to move.
/// - `offset`: Offset, as for `lseek()`.
/// - `whence`: Origin of `offset`, as for `lseek()`.
///
/// # Returns
///
/// The new offset, or `-1` on error, with the error indicator of the stream set.
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn seek(stream: *mut FILE, offset: off_t, whence: c_int) -> off_t {
    if unsafe { (*stream).wlen } > 0 && !unsafe { flush_output(stream) } {
        return -1;
    }
    let ret: off_t = unsafe { lseek((*stream).fd, offset, whence) };
    if ret < 0 {
        unsafe { (*stream).error = 1 };
    }
    ret
}

///
/// # Description
///
/// Returns the position of `stream`: the offset of its descriptor, minus the input that it read
/// ahead and its pushed-back byte, which were read from the descriptor, but not from the stream.
///
/// # Parameters
///
/// - `stream`: Stream whose position to return.
///
/// # Returns
///
/// The position of the stream, or `-1` on error, with the error indicator of the stream set.
///
/// # Safety
///
/// `stream` must be a valid stream.
///
pub(crate) unsafe fn position(stream: *mut FILE) -> off_t {
    // A descriptor that cannot seek, such as a pipe, fails before the stream writes its pending
    // output, which could block.
    if unsafe { (*stream).wlen > 0 && lseek((*stream).fd, 0, SEEK_CUR) < 0 } {
        unsafe { (*stream).error = 1 };
        return -1;
    }
    let offset: off_t = unsafe { seek(stream, 0, SEEK_CUR) };
    if offset < 0 {
        return -1;
    }
    let position: off_t = offset - unsafe { unread(stream) } as off_t;
    // As on glibc, a negative position fails with `EINVAL`: it is unspecified once a byte is pushed
    // back at the start of a file, and lost if the descriptor moved behind the back of the stream.
    if position < 0 {
        unsafe {
            (*stream).error = 1;
            *__errno_location() = EINVAL;
        }
        return -1;
    }
    position
}

/// Synchronizes `stream` with its descriptor, as `fflush()` does: writes its pending output, and
/// gives back the input that it read ahead and its pushed-back byte, so that the descriptor offset
/// is the position of the stream. A descriptor that cannot seek, such as a pipe or a terminal,
/// cannot take that input back, which the stream then keeps, as glibc does. Returns `EOF` if
/// writing the pending output failed.
///
/// # Safety
///
/// `stream` must be a valid stream.
pub(crate) unsafe fn sync(stream: *mut FILE) -> c_int {
    unsafe {
        if (*stream).wlen > 0 && !flush_output(stream) {
            return EOF;
        }
        let _ = give_back(stream);
        0
    }
}
