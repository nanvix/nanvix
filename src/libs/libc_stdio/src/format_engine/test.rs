// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::vec::Vec;

/// Test write target that collects output into a Vec.
struct VecWriter {
    data: Vec<u8>,
}

impl VecWriter {
    fn new() -> Self {
        Self { data: Vec::new() }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.data).expect("valid utf8")
    }
}

impl WriteTarget for VecWriter {
    fn write_byte(&mut self, b: u8) -> Result<(), ()> {
        self.data.push(b);
        Ok(())
    }

    fn total(&self) -> usize {
        self.data.len()
    }
}

/// Test argument source backed by slices.
struct TestArgs {
    ints: Vec<c_int>,
    uints: Vec<u32>,
    longs: Vec<i32>,
    ulongs: Vec<u32>,
    longlongs: Vec<i64>,
    ulonglongs: Vec<u64>,
    sizes: Vec<usize>,
    ptrs: Vec<usize>,
    strs: Vec<*const c_char>,
    doubles: Vec<f64>,
    int_idx: usize,
    uint_idx: usize,
    long_idx: usize,
    ulong_idx: usize,
    longlong_idx: usize,
    ulonglong_idx: usize,
    size_idx: usize,
    ptr_idx: usize,
    str_idx: usize,
    double_idx: usize,
}

impl TestArgs {
    fn new() -> Self {
        Self {
            ints: Vec::new(),
            uints: Vec::new(),
            longs: Vec::new(),
            ulongs: Vec::new(),
            longlongs: Vec::new(),
            ulonglongs: Vec::new(),
            sizes: Vec::new(),
            ptrs: Vec::new(),
            strs: Vec::new(),
            doubles: Vec::new(),
            int_idx: 0,
            uint_idx: 0,
            long_idx: 0,
            ulong_idx: 0,
            longlong_idx: 0,
            ulonglong_idx: 0,
            size_idx: 0,
            ptr_idx: 0,
            str_idx: 0,
            double_idx: 0,
        }
    }
}

impl ArgSource for TestArgs {
    fn next_int(&mut self) -> c_int {
        let v: c_int = self.ints[self.int_idx];
        self.int_idx += 1;
        v
    }
    fn next_uint(&mut self) -> u32 {
        let v: u32 = self.uints[self.uint_idx];
        self.uint_idx += 1;
        v
    }
    fn next_long(&mut self) -> i32 {
        let v: i32 = self.longs[self.long_idx];
        self.long_idx += 1;
        v
    }
    fn next_ulong(&mut self) -> u32 {
        let v: u32 = self.ulongs[self.ulong_idx];
        self.ulong_idx += 1;
        v
    }
    fn next_longlong(&mut self) -> i64 {
        let v: i64 = self.longlongs[self.longlong_idx];
        self.longlong_idx += 1;
        v
    }
    fn next_ulonglong(&mut self) -> u64 {
        let v: u64 = self.ulonglongs[self.ulonglong_idx];
        self.ulonglong_idx += 1;
        v
    }
    fn next_size(&mut self) -> usize {
        let v: usize = self.sizes[self.size_idx];
        self.size_idx += 1;
        v
    }
    fn next_ptr(&mut self) -> usize {
        let v: usize = self.ptrs[self.ptr_idx];
        self.ptr_idx += 1;
        v
    }
    fn next_str(&mut self) -> *const c_char {
        let v: *const c_char = self.strs[self.str_idx];
        self.str_idx += 1;
        v
    }
    fn next_double(&mut self) -> f64 {
        let v: f64 = self.doubles[self.double_idx];
        self.double_idx += 1;
        v
    }
}

/// Helper: format with test args and return the output string.
fn fmt(format: &[u8], args: &mut TestArgs) -> String {
    let mut writer: VecWriter = VecWriter::new();
    format_core(&mut writer, format.as_ptr().cast::<c_char>(), args);
    writer.as_str().to_string()
}

#[test]
fn test_plain_string() {
    let mut args: TestArgs = TestArgs::new();
    assert_eq!(fmt(b"hello\0", &mut args), "hello");
}

#[test]
fn test_percent_d() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(42);
    assert_eq!(fmt(b"%d\0", &mut args), "42");
}

#[test]
fn test_percent_d_negative() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(-7);
    assert_eq!(fmt(b"%d\0", &mut args), "-7");
}

#[test]
fn test_percent_u() {
    let mut args: TestArgs = TestArgs::new();
    args.uints.push(123);
    assert_eq!(fmt(b"%u\0", &mut args), "123");
}

#[test]
fn test_percent_x() {
    let mut args: TestArgs = TestArgs::new();
    args.uints.push(255);
    assert_eq!(fmt(b"%x\0", &mut args), "ff");
}

#[test]
fn test_percent_upper_x() {
    let mut args: TestArgs = TestArgs::new();
    args.uints.push(255);
    assert_eq!(fmt(b"%X\0", &mut args), "FF");
}

#[test]
fn test_percent_o() {
    let mut args: TestArgs = TestArgs::new();
    args.uints.push(8);
    assert_eq!(fmt(b"%o\0", &mut args), "10");
}

#[test]
fn test_percent_s() {
    let mut args: TestArgs = TestArgs::new();
    let s: &[u8] = b"world\0";
    args.strs.push(s.as_ptr().cast::<c_char>());
    assert_eq!(fmt(b"hello %s\0", &mut args), "hello world");
}

#[test]
fn test_percent_s_null() {
    let mut args: TestArgs = TestArgs::new();
    args.strs.push(core::ptr::null());
    assert_eq!(fmt(b"%s\0", &mut args), "(null)");
}

#[test]
fn test_percent_c() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(b'A' as c_int);
    assert_eq!(fmt(b"%c\0", &mut args), "A");
}

#[test]
fn test_percent_ls() {
    let mut args: TestArgs = TestArgs::new();
    // A wide string is an array of wchar_t (i32); %ls renders it as bytes in the C locale.
    let ws: [i32; 6] = [
        b'w' as i32,
        b'o' as i32,
        b'r' as i32,
        b'l' as i32,
        b'd' as i32,
        0,
    ];
    args.strs.push(ws.as_ptr().cast::<c_char>());
    assert_eq!(fmt(b"hi %ls\0", &mut args), "hi world");
}

#[test]
fn test_percent_ls_null() {
    let mut args: TestArgs = TestArgs::new();
    args.strs.push(core::ptr::null());
    assert_eq!(fmt(b"%ls\0", &mut args), "(null)");
}

#[test]
fn test_percent_ls_precision() {
    let mut args: TestArgs = TestArgs::new();
    let ws: [i32; 6] = [
        b'w' as i32,
        b'o' as i32,
        b'r' as i32,
        b'l' as i32,
        b'd' as i32,
        0,
    ];
    args.strs.push(ws.as_ptr().cast::<c_char>());
    assert_eq!(fmt(b"%.3ls\0", &mut args), "wor");
}

#[test]
fn test_percent_lc() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(b'A' as c_int);
    assert_eq!(fmt(b"%lc\0", &mut args), "A");
}

#[test]
fn test_percent_percent() {
    let mut args: TestArgs = TestArgs::new();
    assert_eq!(fmt(b"100%%\0", &mut args), "100%");
}

#[test]
fn test_width_right_align() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(42);
    assert_eq!(fmt(b"%10d\0", &mut args), "        42");
}

#[test]
fn test_width_left_align() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(42);
    assert_eq!(fmt(b"%-10d\0", &mut args), "42        ");
}

#[test]
fn test_zero_pad() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(42);
    assert_eq!(fmt(b"%05d\0", &mut args), "00042");
}

#[test]
fn test_plus_flag() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(42);
    assert_eq!(fmt(b"%+d\0", &mut args), "+42");
}

#[test]
fn test_space_flag() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(42);
    assert_eq!(fmt(b"% d\0", &mut args), " 42");
}

#[test]
fn test_alternate_hex() {
    let mut args: TestArgs = TestArgs::new();
    args.uints.push(255);
    assert_eq!(fmt(b"%#x\0", &mut args), "0xff");
}

#[test]
fn test_string_precision() {
    let mut args: TestArgs = TestArgs::new();
    let s: &[u8] = b"hello world\0";
    args.strs.push(s.as_ptr().cast::<c_char>());
    assert_eq!(fmt(b"%.5s\0", &mut args), "hello");
}

#[test]
fn test_string_width_right() {
    let mut args: TestArgs = TestArgs::new();
    let s: &[u8] = b"hi\0";
    args.strs.push(s.as_ptr().cast::<c_char>());
    assert_eq!(fmt(b"%10s\0", &mut args), "        hi");
}

#[test]
fn test_long_long_d() {
    let mut args: TestArgs = TestArgs::new();
    args.longlongs.push(1234567890123_i64);
    assert_eq!(fmt(b"%lld\0", &mut args), "1234567890123");
}

#[test]
fn test_pointer() {
    let mut args: TestArgs = TestArgs::new();
    args.ptrs.push(0xDEAD);
    assert_eq!(fmt(b"%p\0", &mut args), "0xdead");
}

#[test]
fn test_zero_value_d() {
    let mut args: TestArgs = TestArgs::new();
    args.ints.push(0);
    assert_eq!(fmt(b"%d\0", &mut args), "0");
}

#[test]
fn test_null_format() {
    let mut args: TestArgs = TestArgs::new();
    let mut writer: VecWriter = VecWriter::new();
    let ret: c_int = format_core(&mut writer, core::ptr::null(), &mut args);
    assert_eq!(ret, -1);
}

#[test]
fn test_buf_writer_truncation() {
    let mut buf: [u8; 6] = [0xFF; 6];
    let mut writer: BufWriter = BufWriter::new(buf.as_mut_ptr(), 6);
    // Write "hello world" — should truncate to "hello".
    let data: &[u8] = b"hello world";
    for &b in data {
        let _ = writer.write_byte(b);
    }
    writer.null_terminate();
    assert_eq!(writer.total(), 11);
    assert_eq!(&buf, b"hello\0");
}

extern "C" {
    #[cfg_attr(target_os = "windows", link_name = "_close")]
    fn close(fd: c_int) -> c_int;
}

/// Turns `file` into a descriptor of the C library of the host, which then owns it.
#[cfg(unix)]
fn into_fd(file: ::std::fs::File) -> c_int {
    ::std::os::fd::IntoRawFd::into_raw_fd(file)
}

/// Turns `file` into a descriptor of the C library of the host, which then owns it.
#[cfg(windows)]
fn into_fd(file: ::std::fs::File) -> c_int {
    extern "C" {
        fn _open_osfhandle(handle: isize, flags: c_int) -> c_int;
    }
    let handle: ::std::os::windows::io::RawHandle =
        ::std::os::windows::io::IntoRawHandle::into_raw_handle(file);
    // SAFETY: `handle` is an open file handle. Without `_O_TEXT`, the descriptor is in binary mode,
    // so that it writes bytes unchanged.
    unsafe { _open_osfhandle(handle as isize, 0) }
}

/// Runs `write` on a [`StreamWriter`] to an unbuffered stream on a new file, which the stream can
/// write if `writable` is set. Returns the result of the writer, the error indicator of the stream,
/// and the content of the file.
fn run_stream_writer(
    name: &str,
    writable: bool,
    write: impl FnOnce(&mut StreamWriter),
) -> (c_int, c_int, Vec<u8>) {
    let path: ::std::path::PathBuf = ::std::env::temp_dir()
        .join(format!("libc_stdio-stream-writer-{}-{name}", ::std::process::id()));
    ::std::fs::write(&path, b"").expect("cannot create the file");
    let file: ::std::fs::File = ::std::fs::OpenOptions::new()
        .read(!writable)
        .write(writable)
        .open(&path)
        .expect("cannot open the file");
    let fd: c_int = into_fd(file);
    let mut stream: FILE = FILE::new(fd);
    let null: *mut c_char = ::core::ptr::null_mut();
    // SAFETY: `stream` is a valid stream.
    let ret: c_int = unsafe { crate::setbuf::setvbuf(&raw mut stream, null, crate::_IONBF, 0) };
    assert_eq!(ret, 0, "cannot make the stream unbuffered");
    let mut writer: StreamWriter = StreamWriter::new(&raw mut stream);
    write(&mut writer);
    let ret: c_int = writer.finish();
    // SAFETY: `fd` is open, and the stream does not use it anymore.
    assert_eq!(unsafe { close(fd) }, 0, "cannot close the file");
    let content: Vec<u8> = ::std::fs::read(&path).expect("cannot read the file");
    ::std::fs::remove_file(&path).expect("cannot remove the file");
    (ret, stream.error, content)
}

#[test]
fn test_stream_writer_moves_output_at_the_staging_boundary() {
    let sizes: [usize; 4] = [
        STREAM_STAGE_SIZE - 1,
        STREAM_STAGE_SIZE,
        STREAM_STAGE_SIZE + 1,
        2 * STREAM_STAGE_SIZE + 1,
    ];
    for size in sizes {
        let data: Vec<u8> = (0..size).map(|i| b'a' + (i % 26) as u8).collect();
        let (ret, error, content) = run_stream_writer(&format!("bytes-{size}"), true, |writer| {
            for &byte in &data {
                assert!(writer.write_byte(byte).is_ok(), "writing a byte failed");
            }
        });
        assert_eq!((ret, error), (size as c_int, 0), "the writer counts every byte");
        assert_eq!(content, data, "the file holds every byte, in order");
    }
}

#[test]
fn test_stream_writer_keeps_staged_and_long_output_in_order() {
    let long: Vec<u8> = ::std::vec![b'l'; 3 * STREAM_STAGE_SIZE];
    let most: Vec<u8> = ::std::vec![b'm'; STREAM_STAGE_SIZE - 8];
    let some: Vec<u8> = ::std::vec![b's'; 16];
    let chunks: [&[u8]; 5] = [b"ab", &long, &most, &some, b"e"];
    let (ret, error, content) = run_stream_writer("slices", true, |writer| {
        for chunk in chunks {
            assert!(writer.write_bytes(chunk).is_ok(), "writing a slice failed");
        }
    });
    let expected: Vec<u8> = chunks.concat();
    assert_eq!((ret, error), (expected.len() as c_int, 0), "the writer counts every byte");
    assert_eq!(content, expected, "the file holds every slice, in order");
}

#[test]
fn test_stream_writer_fails_when_it_moves_a_full_staging_area() {
    let (ret, error, _) = run_stream_writer("full", false, |writer| {
        for _ in 0..STREAM_STAGE_SIZE {
            assert!(writer.write_byte(b'x').is_ok(), "staging a byte failed");
        }
        assert!(writer.write_byte(b'y').is_err(), "moving the staging area succeeded");
        assert!(writer.write_bytes(b"z").is_err(), "a failed writer took more output");
    });
    assert_eq!((ret, error), (-1, 1), "the failure reaches the result and the stream");
}

#[test]
fn test_stream_writer_fails_when_it_finishes() {
    let (ret, error, _) = run_stream_writer("finish", false, |writer| {
        assert!(writer.write_bytes(b"abc").is_ok(), "staging a slice failed");
    });
    assert_eq!((ret, error), (-1, 1), "the failure reaches the result and the stream");
}
