// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::error::ErrorCode;

/// Tests if [`FrameNumber::from_raw_value()`] successfully constructs frame zero.
#[test]
fn test_frame_number_from_raw_value_zero() {
    let raw_value: usize = 0;
    let frame_number: FrameNumber = FrameNumber::from_raw_value(raw_value).unwrap();
    assert_eq!(frame_number.into_raw_value(), raw_value);
}

/// Tests if [`FrameNumber::from_raw_value()`] successfully constructs the maximum frame number.
#[test]
fn test_frame_number_from_raw_value_max() {
    let raw_value: usize = FrameNumber::MAX;
    let frame_number: FrameNumber = FrameNumber::from_raw_value(raw_value).unwrap();
    assert_eq!(frame_number.into_raw_value(), raw_value);
}

/// Regression test: the frame that contains the top-of-space address must be representable as a
/// [`FrameNumber`]. With an off-by-one [`FrameNumber::MAX`], converting such an address panicked.
#[test]
fn test_frame_number_top_of_space_is_representable() {
    // Frame number of the highest addressable byte.
    let top_frame: usize = mem::MAX_ADDRESS / mem::FRAME_SIZE;
    assert_eq!(FrameNumber::MAX, top_frame);
    assert!(FrameNumber::from_raw_value(top_frame).is_some());
}

/// Tests if converting the last frame of physical memory into a [`PhysicalAddress`] yields the base
/// address of that frame.
#[test]
fn test_physical_address_try_from_frame_number_in_memory() {
    let raw_frame: usize = ::config::kernel::MEMORY_SIZE / mem::FRAME_SIZE - 1;
    let frame_number: FrameNumber = FrameNumber::from_raw_value(raw_frame).unwrap();
    let phys_addr: PhysicalAddress = PhysicalAddress::try_from(frame_number).unwrap();
    assert_eq!(phys_addr.into_raw_value(), raw_frame * mem::FRAME_SIZE);
}

/// Tests if converting a frame that lies above physical memory into a [`PhysicalAddress`] fails.
#[test]
fn test_physical_address_try_from_frame_number_above_memory() {
    let raw_frame: usize = ::config::kernel::MEMORY_SIZE.div_ceil(mem::FRAME_SIZE);
    let frame_number: FrameNumber = FrameNumber::from_raw_value(raw_frame).unwrap();
    let error: Error = PhysicalAddress::try_from(frame_number).unwrap_err();
    assert_eq!(error.code, ErrorCode::BadAddress);
}

/// Tests if [`FrameNumber::into_physical_address_unchecked()`] converts a frame that lies above
/// physical memory, as page-table entries that map memory-mapped I/O frames require.
#[test]
fn test_frame_number_into_physical_address_unchecked_above_memory() {
    let raw_frame: usize = ::config::kernel::MEMORY_SIZE.div_ceil(mem::FRAME_SIZE);
    let frame_number: FrameNumber = FrameNumber::from_raw_value(raw_frame).unwrap();
    // SAFETY: the resulting address is only inspected, never dereferenced.
    let phys_addr: PhysicalAddress = unsafe { frame_number.into_physical_address_unchecked() };
    assert_eq!(phys_addr.into_raw_value(), raw_frame * mem::FRAME_SIZE);
}
