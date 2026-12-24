// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Lint Configuration
//==================================================================================================

// C-interop formatting requires reinterpret casts between signed and unsigned integer types
// (e.g., c_char (i8) to u8, negative values to their unsigned bit-pattern).
#![allow(clippy::cast_sign_loss)]

//==================================================================================================
// Imports
//==================================================================================================

use crate::{
    buffer,
    streams::FILE,
};
use ::sysapi::ffi::{
    c_char,
    c_int,
};

//==================================================================================================
// Constants
//==================================================================================================

/// Size of the staging area of a [`StreamWriter`], in bytes.
const STREAM_STAGE_SIZE: usize = 128;

//==================================================================================================
// Types
//==================================================================================================

/// Flags parsed from a printf format specifier.
pub(crate) struct FormatFlags {
    /// Left-align the output within the field width (`-`).
    pub(crate) left_align: bool,
    /// Always print a sign character (`+`).
    pub(crate) force_sign: bool,
    /// Print a space before positive numbers (` `).
    pub(crate) space_sign: bool,
    /// Pad with zeros instead of spaces (`0`).
    pub(crate) zero_pad: bool,
    /// Use alternate form (`#`).
    pub(crate) alternate: bool,
}

/// Length modifier for printf format specifiers.
#[derive(Clone, Copy)]
enum LengthMod {
    /// No length modifier.
    None,
    /// `l` — long.
    Long,
    /// `ll` — long long.
    LongLong,
    /// `z` — size_t.
    SizeT,
}

//==================================================================================================
// Traits
//==================================================================================================

/// A write target for formatted output.
pub(crate) trait WriteTarget {
    /// Writes a single byte to the target. Returns `Ok(())` on success.
    fn write_byte(&mut self, b: u8) -> Result<(), ()>;

    /// Writes a slice of bytes to the target.
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ()> {
        for &b in bytes {
            self.write_byte(b)?;
        }
        Ok(())
    }

    /// Returns the total number of characters written (or that would have been written,
    /// ignoring any buffer bounds).
    fn total(&self) -> usize;
}

/// An argument source that provides typed values for format specifiers.
pub(crate) trait ArgSource {
    /// Fetches the next `c_int` argument.
    fn next_int(&mut self) -> c_int;
    /// Fetches the next `u32` argument.
    fn next_uint(&mut self) -> u32;
    /// Fetches the next `i32` (long) argument.
    fn next_long(&mut self) -> i32;
    /// Fetches the next `u32` (unsigned long) argument.
    fn next_ulong(&mut self) -> u32;
    /// Fetches the next `i64` (long long) argument.
    fn next_longlong(&mut self) -> i64;
    /// Fetches the next `u64` (unsigned long long) argument.
    fn next_ulonglong(&mut self) -> u64;
    /// Fetches the next `usize` (size_t) argument.
    fn next_size(&mut self) -> usize;
    /// Fetches the next pointer argument as `usize`.
    fn next_ptr(&mut self) -> usize;
    /// Fetches the next `*const c_char` string argument.
    fn next_str(&mut self) -> *const c_char;
    /// Fetches the next `f64` (double) argument. A `float` is promoted to `double` when passed
    /// through an ellipsis, so this also serves the `float` case.
    fn next_double(&mut self) -> f64;
}

//==================================================================================================
// Write Targets
//==================================================================================================

/// Writes formatted output into a bounded buffer (for snprintf/vsnprintf).
pub(crate) struct BufWriter {
    buf: *mut u8,
    /// Maximum buffer size (including space for null terminator).
    size: usize,
    /// Current write position in the buffer.
    pos: usize,
    /// Total characters that would be written (ignoring buffer bounds).
    total: usize,
}

impl BufWriter {
    /// Creates a new [`BufWriter`] targeting the given buffer.
    pub(crate) fn new(buf: *mut u8, size: usize) -> Self {
        Self {
            buf,
            size,
            pos: 0,
            total: 0,
        }
    }

    /// Writes a null terminator at the current position (or at end of buffer).
    pub(crate) fn null_terminate(&mut self) {
        if self.size > 0 {
            let idx: usize = if self.pos < self.size {
                self.pos
            } else {
                self.size - 1
            };
            // SAFETY: idx < self.size, so the write is within buffer bounds.
            unsafe {
                *self.buf.add(idx) = 0;
            }
        }
    }
}

impl WriteTarget for BufWriter {
    fn write_byte(&mut self, b: u8) -> Result<(), ()> {
        if self.pos < self.size.saturating_sub(1) {
            // SAFETY: pos < size - 1, so the write is within buffer bounds.
            unsafe {
                *self.buf.add(self.pos) = b;
            }
            self.pos += 1;
        }
        self.total += 1;
        Ok(())
    }

    fn total(&self) -> usize {
        self.total
    }
}

/// Writes formatted output to a file descriptor (for dprintf/vdprintf).
pub(crate) struct FdWriter {
    fd: c_int,
    written: usize,
    error: bool,
}

impl FdWriter {
    /// Creates a new [`FdWriter`] for the given file descriptor.
    pub(crate) fn new(fd: c_int) -> Self {
        Self {
            fd,
            written: 0,
            error: false,
        }
    }

    /// Returns the total number of bytes successfully written, or `-1` on error.
    pub(crate) fn result(&self) -> c_int {
        if self.error {
            -1
        } else {
            self.written as c_int
        }
    }
}

impl WriteTarget for FdWriter {
    fn write_byte(&mut self, b: u8) -> Result<(), ()> {
        if self.error {
            return Err(());
        }
        let buf: [u8; 1] = [b];
        // SAFETY: buf is a valid 1-byte buffer on the stack.
        let ret: isize = unsafe { write_fd(self.fd, buf.as_ptr(), 1) };
        // write() may legally return 0 (no progress) or a negative value (error); only a
        // return of exactly 1 means the byte was written.
        if ret != 1 {
            self.error = true;
            return Err(());
        }
        self.written += 1;
        Ok(())
    }

    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ()> {
        if self.error {
            return Err(());
        }
        if bytes.is_empty() {
            return Ok(());
        }
        // write() may perform a short write, so loop until the whole buffer is flushed. A
        // return of 0 (no progress) or a negative value (error) stops the loop and marks
        // the stream as failed.
        let mut off: usize = 0;
        while off < bytes.len() {
            // SAFETY: bytes[off..] is a valid, non-empty slice.
            let ret: isize =
                unsafe { write_fd(self.fd, bytes.as_ptr().add(off), bytes.len() - off) };
            if ret <= 0 {
                self.error = true;
                return Err(());
            }
            off += ret as usize;
            self.written += ret as usize;
        }
        Ok(())
    }

    fn total(&self) -> usize {
        self.written
    }
}

/// Writes formatted output to a stream (for fprintf/vfprintf). The output is staged in a small
/// array, so that it reaches an unbuffered stream in a few writes rather than byte by byte.
pub(crate) struct StreamWriter {
    stream: *mut FILE,
    /// Output that was not moved to the stream yet.
    stage: [u8; STREAM_STAGE_SIZE],
    /// Number of staged bytes.
    len: usize,
    /// Total number of bytes written to the writer.
    total: usize,
    /// Whether moving output to the stream failed.
    failed: bool,
}

impl StreamWriter {
    /// Creates a new [`StreamWriter`] for the given stream, which must stay valid while the writer
    /// is used.
    pub(crate) fn new(stream: *mut FILE) -> Self {
        Self {
            stream,
            stage: [0; STREAM_STAGE_SIZE],
            len: 0,
            total: 0,
            failed: false,
        }
    }

    /// Moves the staged output to the stream.
    fn drain(&mut self) -> Result<(), ()> {
        let staged: &[u8] = &self.stage[..self.len];
        self.len = 0;
        // SAFETY: the stream is valid while the writer is used.
        if unsafe { buffer::write_text(self.stream, staged) }.is_err() {
            self.failed = true;
            return Err(());
        }
        Ok(())
    }

    /// Moves the remaining staged output to the stream, and returns the number of bytes written,
    /// or `-1` on error.
    pub(crate) fn finish(mut self) -> c_int {
        if !self.failed && self.len > 0 {
            let _ = self.drain();
        }
        if self.failed {
            -1
        } else {
            self.total as c_int
        }
    }
}

impl WriteTarget for StreamWriter {
    fn write_byte(&mut self, b: u8) -> Result<(), ()> {
        if self.failed {
            return Err(());
        }
        if self.len == STREAM_STAGE_SIZE {
            self.drain()?;
        }
        if let Some(slot) = self.stage.get_mut(self.len) {
            *slot = b;
            self.len += 1;
        }
        self.total += 1;
        Ok(())
    }

    /// Stages `bytes` if they fit. Otherwise, moves the staged output to the stream first, and then
    /// `bytes` too if they would fill the staging area on their own, so that a long string reaches
    /// the stream in one write rather than in pieces of the size of the staging area.
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ()> {
        if self.failed {
            return Err(());
        }
        if bytes.len() > STREAM_STAGE_SIZE - self.len {
            if self.len > 0 {
                self.drain()?;
            }
            if bytes.len() >= STREAM_STAGE_SIZE {
                // SAFETY: the stream is valid while the writer is used.
                if unsafe { buffer::write_text(self.stream, bytes) }.is_err() {
                    self.failed = true;
                    return Err(());
                }
                self.total += bytes.len();
                return Ok(());
            }
        }
        if let Some(slots) = self.stage.get_mut(self.len..self.len + bytes.len()) {
            slots.copy_from_slice(bytes);
            self.len += bytes.len();
        }
        self.total += bytes.len();
        Ok(())
    }

    fn total(&self) -> usize {
        self.total
    }
}

/// Writes formatted output to an unbounded buffer (for sprintf/vsprintf).
pub(crate) struct UnboundedBufWriter {
    buf: *mut u8,
    /// Current write position in the buffer.
    pos: usize,
}

impl UnboundedBufWriter {
    /// Creates a new [`UnboundedBufWriter`] targeting the given buffer.
    pub(crate) fn new(buf: *mut u8) -> Self {
        Self { buf, pos: 0 }
    }

    /// Writes a null terminator at the current position.
    pub(crate) fn null_terminate(&mut self) {
        // SAFETY: caller guarantees the buffer is large enough.
        unsafe {
            *self.buf.add(self.pos) = 0;
        }
    }
}

impl WriteTarget for UnboundedBufWriter {
    fn write_byte(&mut self, b: u8) -> Result<(), ()> {
        // SAFETY: caller guarantees the buffer is large enough.
        unsafe {
            *self.buf.add(self.pos) = b;
        }
        self.pos += 1;
        Ok(())
    }

    fn total(&self) -> usize {
        self.pos
    }
}

/// Writes formatted output into a fallibly growing byte vector.
pub(crate) struct VecWriter {
    buf: ::alloc::vec::Vec<u8>,
    failed: bool,
}

impl VecWriter {
    /// Creates an empty fallible output buffer.
    pub(crate) fn new() -> Self {
        Self {
            buf: ::alloc::vec::Vec::new(),
            failed: false,
        }
    }

    /// Indicates whether an output allocation failed.
    pub(crate) fn failed(&self) -> bool {
        self.failed
    }

    /// Returns the formatted bytes.
    pub(crate) fn into_inner(self) -> ::alloc::vec::Vec<u8> {
        self.buf
    }
}

impl WriteTarget for VecWriter {
    fn write_byte(&mut self, byte: u8) -> Result<(), ()> {
        if self.buf.try_reserve(1).is_err() {
            self.failed = true;
            return Err(());
        }
        self.buf.push(byte);
        Ok(())
    }

    fn total(&self) -> usize {
        self.buf.len()
    }
}

//==================================================================================================
// Private Functions
//==================================================================================================

/// Platform write wrapper.
///
/// # Safety
///
/// `buf` must point to at least `len` valid bytes.
unsafe fn write_fd(fd: c_int, buf: *const u8, len: usize) -> isize {
    extern "C" {
        fn write(
            fd: c_int,
            buf: *const ::sysapi::ffi::c_void,
            count: ::sysapi::sys_types::c_size_t,
        ) -> ::sysapi::sys_types::c_ssize_t;
    }
    // The stdio functions are not cancellation points (see `cancellation`).
    let _cancellation: crate::cancellation::CancellationDisabled = crate::cancellation::disable();
    // SAFETY: caller guarantees buf/len validity.
    unsafe {
        write(fd, buf.cast::<::sysapi::ffi::c_void>(), len as ::sysapi::sys_types::c_size_t)
            as isize
    }
}

/// Reads a byte from a `*const c_char` pointer at the given offset.
///
/// # Safety
///
/// The caller must ensure that `fmt.add(pos)` points to a valid, readable byte.
unsafe fn read_byte(fmt: *const c_char, pos: usize) -> u8 {
    // SAFETY: caller guarantees pointer validity.
    unsafe { *fmt.add(pos) as u8 }
}

/// Parses format flags from the format string starting at `pos`.
/// Returns the parsed flags and the updated position.
fn parse_flags(fmt: *const c_char, start: usize) -> (FormatFlags, usize) {
    let mut flags: FormatFlags = FormatFlags {
        left_align: false,
        force_sign: false,
        space_sign: false,
        zero_pad: false,
        alternate: false,
    };
    let mut pos: usize = start;
    loop {
        // SAFETY: pos is within the format string (we stop at null terminator).
        let b: u8 = unsafe { read_byte(fmt, pos) };
        match b {
            b'-' => flags.left_align = true,
            b'+' => flags.force_sign = true,
            b' ' => flags.space_sign = true,
            b'0' => flags.zero_pad = true,
            b'#' => flags.alternate = true,
            _ => break,
        }
        pos += 1;
    }
    (flags, pos)
}

/// Parses a decimal integer from the format string starting at `pos`.
/// Returns the parsed value and the updated position.
fn parse_decimal(fmt: *const c_char, start: usize) -> (usize, usize) {
    let mut val: usize = 0;
    let mut pos: usize = start;
    loop {
        // SAFETY: pos is within the format string.
        let b: u8 = unsafe { read_byte(fmt, pos) };
        if b.is_ascii_digit() {
            val = val.wrapping_mul(10).wrapping_add((b - b'0') as usize);
            pos += 1;
        } else {
            break;
        }
    }
    (val, pos)
}

/// Parses the width field from the format string. Supports `*` (from args).
fn parse_width<A: ArgSource>(
    fmt: *const c_char,
    start: usize,
    args: &mut A,
) -> (usize, bool, usize) {
    // SAFETY: start is within the format string.
    let b: u8 = unsafe { read_byte(fmt, start) };
    if b == b'*' {
        let w: c_int = args.next_int();
        if w < 0 {
            // Negative width means left-align with absolute width.
            ((-w) as usize, true, start + 1)
        } else {
            (w as usize, false, start + 1)
        }
    } else if b.is_ascii_digit() {
        let (val, pos) = parse_decimal(fmt, start);
        (val, false, pos)
    } else {
        (0, false, start)
    }
}

/// Parses the precision field from the format string. Supports `*` (from args).
/// Returns (has_precision, precision_value, new_position).
fn parse_precision<A: ArgSource>(
    fmt: *const c_char,
    start: usize,
    args: &mut A,
) -> (bool, usize, usize) {
    // SAFETY: start is within the format string.
    let b: u8 = unsafe { read_byte(fmt, start) };
    if b != b'.' {
        return (false, 0, start);
    }
    let pos: usize = start + 1;
    // SAFETY: pos is within the format string.
    let b2: u8 = unsafe { read_byte(fmt, pos) };
    if b2 == b'*' {
        let p: c_int = args.next_int();
        if p < 0 {
            (false, 0, pos + 1)
        } else {
            (true, p as usize, pos + 1)
        }
    } else {
        let (val, new_pos) = parse_decimal(fmt, pos);
        (true, val, new_pos)
    }
}

/// Parses the length modifier from the format string.
fn parse_length(fmt: *const c_char, start: usize) -> (LengthMod, usize) {
    // SAFETY: start is within the format string.
    let b: u8 = unsafe { read_byte(fmt, start) };
    match b {
        b'l' => {
            // SAFETY: start + 1 is within the format string.
            let b2: u8 = unsafe { read_byte(fmt, start + 1) };
            if b2 == b'l' {
                (LengthMod::LongLong, start + 2)
            } else {
                (LengthMod::Long, start + 1)
            }
        },
        b'z' => (LengthMod::SizeT, start + 1),
        b'h' => {
            // Skip 'h' or 'hh' — treat as default (promoted to int).
            // SAFETY: start + 1 is within the format string.
            let b2: u8 = unsafe { read_byte(fmt, start + 1) };
            if b2 == b'h' {
                (LengthMod::None, start + 2)
            } else {
                (LengthMod::None, start + 1)
            }
        },
        _ => (LengthMod::None, start),
    }
}

/// Writes padding characters to the writer.
pub(crate) fn write_padding<W: WriteTarget>(
    writer: &mut W,
    ch: u8,
    count: usize,
) -> Result<(), ()> {
    // Emit padding in fixed-size chunks so that file-descriptor-backed writers do not incur
    // one syscall per padding byte for large widths/precisions.
    const CHUNK: usize = 64;
    let chunk: [u8; CHUNK] = [ch; CHUNK];
    let mut remaining: usize = count;
    while remaining > 0 {
        let n: usize = if remaining < CHUNK { remaining } else { CHUNK };
        writer.write_bytes(&chunk[..n])?;
        remaining -= n;
    }
    Ok(())
}

/// Formats an unsigned 64-bit integer into a stack buffer.
/// Returns the starting index and the number of digits in `buf`.
fn format_unsigned(value: u64, base: u64, uppercase: bool, buf: &mut [u8; 32]) -> (usize, usize) {
    let digits: &[u8; 16] = if uppercase {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    if value == 0 {
        buf[31] = b'0';
        return (31, 1);
    }
    let mut pos: usize = 32;
    let mut v: u64 = value;
    while v > 0 {
        pos -= 1;
        buf[pos] = digits[(v % base) as usize];
        v /= base;
    }
    (pos, 32 - pos)
}

/// Formats a signed integer specifier (%d / %i) and writes to the target.
fn format_signed<W: WriteTarget>(
    writer: &mut W,
    value: i64,
    flags: &FormatFlags,
    width: usize,
    has_precision: bool,
    precision: usize,
) -> Result<(), ()> {
    let negative: bool = value < 0;
    let abs_val: u64 = if negative {
        // Handle i64::MIN correctly: -(i64::MIN) overflows, use wrapping.
        (value.wrapping_neg()) as u64
    } else {
        value as u64
    };

    let mut buf: [u8; 32] = [0u8; 32];
    let (digit_start, digit_len) = format_unsigned(abs_val, 10, false, &mut buf);

    // Determine sign character.
    let sign: Option<u8> = if negative {
        Some(b'-')
    } else if flags.force_sign {
        Some(b'+')
    } else if flags.space_sign {
        Some(b' ')
    } else {
        Option::None
    };
    let sign_len: usize = if sign.is_some() { 1 } else { 0 };

    // Apply precision: minimum number of digits.
    let effective_digits: usize = if has_precision && precision > digit_len {
        precision
    } else {
        digit_len
    };
    let zero_prefix: usize = effective_digits - digit_len;

    let content_len: usize = sign_len + effective_digits;

    // Determine padding.
    let pad_len: usize = width.saturating_sub(content_len);

    // Zero-pad only when no precision is given and not left-aligned.
    let use_zero_pad: bool = flags.zero_pad && !flags.left_align && !has_precision;

    if flags.left_align {
        // Sign, zero-prefix, digits, then space padding.
        if let Some(s) = sign {
            writer.write_byte(s)?;
        }
        write_padding(writer, b'0', zero_prefix)?;
        writer.write_bytes(&buf[digit_start..digit_start + digit_len])?;
        write_padding(writer, b' ', pad_len)?;
    } else if use_zero_pad {
        // Sign, then zero padding, then digits.
        if let Some(s) = sign {
            writer.write_byte(s)?;
        }
        write_padding(writer, b'0', pad_len + zero_prefix)?;
        writer.write_bytes(&buf[digit_start..digit_start + digit_len])?;
    } else {
        // Space padding, sign, zero-prefix, digits.
        write_padding(writer, b' ', pad_len)?;
        if let Some(s) = sign {
            writer.write_byte(s)?;
        }
        write_padding(writer, b'0', zero_prefix)?;
        writer.write_bytes(&buf[digit_start..digit_start + digit_len])?;
    }

    Ok(())
}

/// Parameters for formatting an unsigned integer specifier.
struct UnsignedFmtParams<'a> {
    base: u64,
    uppercase: bool,
    flags: &'a FormatFlags,
    width: usize,
    has_precision: bool,
    precision: usize,
}

/// Formats an unsigned integer specifier (%u / %x / %X / %o) and writes to the target.
fn format_unsigned_spec<W: WriteTarget>(
    writer: &mut W,
    value: u64,
    params: &UnsignedFmtParams<'_>,
) -> Result<(), ()> {
    let mut buf: [u8; 32] = [0u8; 32];
    let (digit_start, digit_len) = format_unsigned(value, params.base, params.uppercase, &mut buf);

    // Alternate form prefix.
    let prefix: &[u8] = if params.flags.alternate && value != 0 {
        match params.base {
            16 => {
                if params.uppercase {
                    b"0X"
                } else {
                    b"0x"
                }
            },
            8 => b"0",
            _ => b"",
        }
    } else {
        b""
    };

    // Apply precision.
    let effective_digits: usize = if params.has_precision && params.precision > digit_len {
        params.precision
    } else if params.has_precision && params.precision == 0 && value == 0 {
        0
    } else {
        digit_len
    };
    let zero_prefix: usize = effective_digits.saturating_sub(digit_len);

    let content_len: usize = prefix.len() + effective_digits;
    let pad_len: usize = params.width.saturating_sub(content_len);

    let use_zero_pad: bool =
        params.flags.zero_pad && !params.flags.left_align && !params.has_precision;

    if params.flags.left_align {
        writer.write_bytes(prefix)?;
        write_padding(writer, b'0', zero_prefix)?;
        if effective_digits > 0 {
            writer.write_bytes(&buf[digit_start..digit_start + digit_len])?;
        }
        write_padding(writer, b' ', pad_len)?;
    } else if use_zero_pad {
        writer.write_bytes(prefix)?;
        write_padding(writer, b'0', pad_len + zero_prefix)?;
        if effective_digits > 0 {
            writer.write_bytes(&buf[digit_start..digit_start + digit_len])?;
        }
    } else {
        write_padding(writer, b' ', pad_len)?;
        writer.write_bytes(prefix)?;
        write_padding(writer, b'0', zero_prefix)?;
        if effective_digits > 0 {
            writer.write_bytes(&buf[digit_start..digit_start + digit_len])?;
        }
    }

    Ok(())
}

/// Formats a string specifier (%s) and writes to the target.
fn format_string<W: WriteTarget>(
    writer: &mut W,
    s: *const c_char,
    flags: &FormatFlags,
    width: usize,
    has_precision: bool,
    precision: usize,
) -> Result<(), ()> {
    let null_str: &[u8; 6] = b"(null)";

    // Compute string length.
    let (ptr, slen): (*const u8, usize) = if s.is_null() {
        (null_str.as_ptr(), null_str.len())
    } else {
        let mut len: usize = 0;
        // SAFETY: s is non-null; we walk until the null terminator.
        unsafe {
            while *s.add(len) != 0 {
                len += 1;
            }
        }
        (s.cast::<u8>(), len)
    };

    // Apply precision as maximum length.
    let print_len: usize = if has_precision && precision < slen {
        precision
    } else {
        slen
    };

    let pad_len: usize = width.saturating_sub(print_len);

    if flags.left_align {
        // SAFETY: ptr is valid for print_len bytes.
        let slice: &[u8] = unsafe { core::slice::from_raw_parts(ptr, print_len) };
        writer.write_bytes(slice)?;
        write_padding(writer, b' ', pad_len)?;
    } else {
        write_padding(writer, b' ', pad_len)?;
        // SAFETY: ptr is valid for print_len bytes.
        let slice: &[u8] = unsafe { core::slice::from_raw_parts(ptr, print_len) };
        writer.write_bytes(slice)?;
    }

    Ok(())
}

/// Formats a wide-string specifier (`%ls`) and writes to the target.
///
/// The argument is a pointer to an array of wide characters (`wchar_t`, i.e. `i32`). In the
/// single-byte C/POSIX locale each wide character maps to one output byte, so a wide character
/// outside `0..=0xff` is not representable and terminates the conversion.
fn format_wide_string<W: WriteTarget>(
    writer: &mut W,
    ws: *const i32,
    flags: &FormatFlags,
    width: usize,
    has_precision: bool,
    precision: usize,
) -> Result<(), ()> {
    // A null pointer is rendered exactly like the narrow `%s` conversion.
    if ws.is_null() {
        return format_string(writer, core::ptr::null(), flags, width, has_precision, precision);
    }

    // Count the leading representable wide characters, honoring any precision cap.
    let mut slen: usize = 0;
    loop {
        if has_precision && slen >= precision {
            break;
        }
        // SAFETY: ws is non-null and NUL-terminated, so `slen` stays within the string.
        let wc: i32 = unsafe { *ws.add(slen) };
        if wc == 0 || (wc as u32) > 0xff {
            break;
        }
        slen += 1;
    }

    let pad_len: usize = width.saturating_sub(slen);

    if !flags.left_align {
        write_padding(writer, b' ', pad_len)?;
    }
    for i in 0..slen {
        // SAFETY: `i < slen`, so the wide character is within the string and representable.
        let wc: i32 = unsafe { *ws.add(i) };
        writer.write_byte((wc as u32 & 0xff) as u8)?;
    }
    if flags.left_align {
        write_padding(writer, b' ', pad_len)?;
    }

    Ok(())
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

///
/// # Description
///
/// Core formatting engine for printf-family functions. Parses the format string `fmt`, fetches
/// arguments from `args`, and writes formatted output to `writer`.
///
/// # Parameters
///
/// - `writer`: The output target implementing [`WriteTarget`].
/// - `fmt`: Pointer to a null-terminated printf format string.
/// - `args`: An argument source implementing [`ArgSource`].
///
/// # Returns
///
/// The total number of characters written (or that would have been written) as a [`c_int`].
/// Returns `-1` if `fmt` is null.
///
/// # Safety
///
/// The caller must ensure that `fmt` points to a valid, null-terminated format string and that
/// `args` provides arguments matching the format specifiers in `fmt`.
///
pub(crate) fn format_core<W: WriteTarget, A: ArgSource>(
    writer: &mut W,
    fmt: *const c_char,
    args: &mut A,
) -> c_int {
    if fmt.is_null() {
        return -1;
    }

    let mut pos: usize = 0;

    loop {
        // SAFETY: pos is within the format string.
        let b: u8 = unsafe { read_byte(fmt, pos) };

        if b == 0 {
            break;
        }

        if b != b'%' {
            let _ = writer.write_byte(b);
            pos += 1;
            continue;
        }

        // Skip the '%'.
        pos += 1;

        // Parse flags.
        let (mut flags, new_pos) = parse_flags(fmt, pos);
        pos = new_pos;

        // Parse width.
        let (width, width_neg, new_pos) = parse_width(fmt, pos, args);
        pos = new_pos;
        if width_neg {
            flags.left_align = true;
        }

        // Parse precision.
        let (has_precision, precision, new_pos) = parse_precision(fmt, pos, args);
        pos = new_pos;

        // Parse length modifier.
        let (length, new_pos) = parse_length(fmt, pos);
        pos = new_pos;

        // Parse conversion specifier.
        // SAFETY: pos is within the format string.
        let spec: u8 = unsafe { read_byte(fmt, pos) };
        if spec == 0 {
            break;
        }
        pos += 1;

        match spec {
            b'd' | b'i' => {
                let val: i64 = match length {
                    LengthMod::None => args.next_int() as i64,
                    LengthMod::Long => args.next_long() as i64,
                    LengthMod::LongLong => args.next_longlong(),
                    LengthMod::SizeT => args.next_size() as i64,
                };
                let _ = format_signed(writer, val, &flags, width, has_precision, precision);
            },
            b'u' => {
                let val: u64 = match length {
                    LengthMod::None => args.next_uint() as u64,
                    LengthMod::Long => args.next_ulong() as u64,
                    LengthMod::LongLong => args.next_ulonglong(),
                    LengthMod::SizeT => args.next_size() as u64,
                };
                let params: UnsignedFmtParams<'_> = UnsignedFmtParams {
                    base: 10,
                    uppercase: false,
                    flags: &flags,
                    width,
                    has_precision,
                    precision,
                };
                let _ = format_unsigned_spec(writer, val, &params);
            },
            b'x' | b'X' => {
                let upper: bool = spec == b'X';
                let val: u64 = match length {
                    LengthMod::None => args.next_uint() as u64,
                    LengthMod::Long => args.next_ulong() as u64,
                    LengthMod::LongLong => args.next_ulonglong(),
                    LengthMod::SizeT => args.next_size() as u64,
                };
                let params: UnsignedFmtParams<'_> = UnsignedFmtParams {
                    base: 16,
                    uppercase: upper,
                    flags: &flags,
                    width,
                    has_precision,
                    precision,
                };
                let _ = format_unsigned_spec(writer, val, &params);
            },
            b'o' => {
                let val: u64 = match length {
                    LengthMod::None => args.next_uint() as u64,
                    LengthMod::Long => args.next_ulong() as u64,
                    LengthMod::LongLong => args.next_ulonglong(),
                    LengthMod::SizeT => args.next_size() as u64,
                };
                let params: UnsignedFmtParams<'_> = UnsignedFmtParams {
                    base: 8,
                    uppercase: false,
                    flags: &flags,
                    width,
                    has_precision,
                    precision,
                };
                let _ = format_unsigned_spec(writer, val, &params);
            },
            b's' => {
                if matches!(length, LengthMod::Long) {
                    // `%ls` consumes a `wchar_t *`; render it as bytes for the C/POSIX locale.
                    let ws: *const i32 = args.next_str().cast::<i32>();
                    let _ = format_wide_string(writer, ws, &flags, width, has_precision, precision);
                } else {
                    let s: *const c_char = args.next_str();
                    let _ = format_string(writer, s, &flags, width, has_precision, precision);
                }
            },
            b'c' => {
                // `%lc` consumes a `wint_t`; a wide character outside `0..=0xff` is not
                // representable in the single-byte C/POSIX locale and yields no output byte.
                // Plain `%c` truncates its `int` argument to a byte as usual.
                let raw: c_int = args.next_int();
                let byte: Option<u8> = if matches!(length, LengthMod::Long) && (raw as u32) > 0xff {
                    Option::None
                } else {
                    Some(raw as u8)
                };
                let out_len: usize = if byte.is_some() { 1 } else { 0 };
                let pad_len: usize = width.saturating_sub(out_len);
                if !flags.left_align {
                    let _ = write_padding(writer, b' ', pad_len);
                }
                if let Some(b) = byte {
                    let _ = writer.write_byte(b);
                }
                if flags.left_align {
                    let _ = write_padding(writer, b' ', pad_len);
                }
            },
            b'p' => {
                let ptr: usize = args.next_ptr();
                let _ = writer.write_bytes(b"0x");
                let mut buf: [u8; 32] = [0u8; 32];
                let (start, len) = format_unsigned(ptr as u64, 16, false, &mut buf);
                let _ = writer.write_bytes(&buf[start..start + len]);
            },
            b'f' | b'F' | b'e' | b'E' | b'g' | b'G' => {
                let value: f64 = args.next_double();
                let _ = crate::float_fmt::format_float(
                    writer,
                    value,
                    spec,
                    &flags,
                    width,
                    has_precision,
                    precision,
                );
            },
            b'%' => {
                let _ = writer.write_byte(b'%');
            },
            b'n' => {
                // %n is intentionally not supported (security risk).
            },
            _ => {
                // Unknown specifier — write it literally.
                let _ = writer.write_byte(b'%');
                let _ = writer.write_byte(spec);
            },
        }
    }

    // Return the total number of characters written (or that would have been written).
    writer.total() as c_int
}

//==================================================================================================
// Tests
//==================================================================================================

#[cfg(all(test, feature = "std"))]
mod test;
