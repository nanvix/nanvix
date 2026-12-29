// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::std::{
    vec,
    vec::Vec,
};

/// Creates an image over a buffer.
fn image(buf: &mut [u8], writable: bool) -> Image {
    // SAFETY: The buffer outlives the image in every test, and only the image accesses it.
    unsafe { Image::new(buf.as_mut_ptr(), buf.len(), writable) }.expect("image should be created")
}

/// Tests that an image needs a memory region.
#[test]
fn rejects_null_and_empty_regions() {
    let mut buf: Vec<u8> = vec![0; 16];
    // SAFETY: Neither image is created.
    let null: Result<Image, Fat32Error> = unsafe { Image::new(::core::ptr::null_mut(), 16, true) };
    let empty: Result<Image, Fat32Error> = unsafe { Image::new(buf.as_mut_ptr(), 0, true) };
    assert_eq!(null.err(), Some(Fat32Error::InvalidArgument), "null region");
    assert_eq!(empty.err(), Some(Fat32Error::InvalidArgument), "empty region");
}

/// Tests that reads and writes reach the bytes that they name, in little-endian order.
#[test]
fn reads_and_writes_in_place() {
    let mut buf: Vec<u8> = vec![0; 16];
    let image: Image = image(&mut buf, true);
    image.write(2, &[1, 2, 3]).expect("write");
    image.write_u16(6, 0x0A0B).expect("write u16");
    image.write_u32(12, 0x0102_0304).expect("write u32");
    image.fill(8, 2, 0xEE).expect("fill");
    assert_eq!(image.read_array::<3>(2).expect("read"), [1, 2, 3]);
    assert_eq!(image.read_u16(6).expect("read u16"), 0x0A0B);
    assert_eq!(image.read_u32(12).expect("read u32"), 0x0102_0304);
    assert_eq!(image.len(), 16);
    assert_eq!(buf, [0, 0, 1, 2, 3, 0, 0x0B, 0x0A, 0xEE, 0xEE, 0, 0, 4, 3, 2, 1]);
}

/// Tests that accesses that do not lie entirely in the image fail and touch nothing.
#[test]
fn rejects_accesses_out_of_bounds() {
    let mut buf: Vec<u8> = vec![0; 16];
    let image: Image = image(&mut buf, true);
    let mut out: [u8; 4] = [0; 4];
    assert_eq!(image.read(13, &mut out), Err(Fat32Error::IoError), "read past the end");
    assert_eq!(image.read(usize::MAX, &mut out), Err(Fat32Error::IoError), "overflowing read");
    assert_eq!(image.write(15, &[1, 2]), Err(Fat32Error::IoError), "write past the end");
    assert_eq!(image.fill(10, 7, 1), Err(Fat32Error::IoError), "fill past the end");
    assert_eq!(image.as_ptr(17, 0).err(), Some(Fat32Error::IoError), "range past the end");
    assert!(image.as_ptr(16, 0).is_ok(), "empty range at the end");
    assert!(buf.iter().all(|&byte: &u8| byte == 0), "failed writes should change nothing");
}

/// Tests that a read-only image can be read but not written.
#[test]
fn read_only_image_rejects_writes() {
    let mut buf: Vec<u8> = vec![7; 8];
    let image: Image = image(&mut buf, false);
    assert!(!image.is_writable());
    assert_eq!(image.read_u16(0), Ok(0x0707));
    assert_eq!(image.write(0, &[1]), Err(Fat32Error::ReadOnly), "write");
    assert_eq!(image.fill(0, 1, 1), Err(Fat32Error::ReadOnly), "fill");
    assert_eq!(buf, [7; 8], "a read-only image should not change");
}
