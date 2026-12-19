// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

//==================================================================================================
// Imports
//==================================================================================================

use super::*;
use ::core::ops::Range;

//==================================================================================================
// Constants
//==================================================================================================

/// Thread that issues the requests of the tests.
const TID: i32 = 7;

/// File descriptor that the requests of the tests write to.
const FD: i32 = 3;

/// Offset that the requests of the tests write to.
const OFFSET: off_t = 4096;

/// Tag of the record that the tests write.
const TAG: u8 = 0x5a;

/// Value of the record that the tests write.
const VALUE: u32 = 0x0102_0304;

//==================================================================================================
// Structures
//==================================================================================================

/// A C structure with padding between its members, which a C caller may leave uninitialized.
#[repr(C)]
struct Record {
    tag: u8,
    value: u32,
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

/// Builds a request of the tests to write the `count` bytes at `buffer`.
///
/// # Safety
///
/// `buffer` must be valid for reads of `count` bytes.
unsafe fn build_raw(buffer: *const u8, count: usize) -> Result<MaybeUninit<Message>, Error> {
    // SAFETY: the caller guarantees that `buffer` is valid for reads of `count` bytes.
    unsafe {
        PartialWriteRequest::build_raw(
            ThreadIdentifier::from(TID),
            FD,
            OFFSET,
            buffer,
            count,
            ProcessIdentifier::VFSD,
            MessageType::Ipc,
        )
    }
}

//==================================================================================================
// Tests
//==================================================================================================

/// Tests that a request built from raw bytes carries them, uninitialized padding included, as a
/// request built from an array does.
#[test]
fn build_raw_copies_uninitialized_bytes() {
    // Assign the members of the record, leaving its padding uninitialized.
    let mut record: MaybeUninit<Record> = MaybeUninit::uninit();
    // SAFETY: the members are written through raw pointers, without reading the record.
    unsafe {
        (&raw mut (*record.as_mut_ptr()).tag).write(TAG);
        (&raw mut (*record.as_mut_ptr()).value).write(VALUE);
    }
    let padding: Range<usize> =
        mem::offset_of!(Record, tag) + mem::size_of::<u8>()..mem::offset_of!(Record, value);
    assert!(!padding.is_empty(), "the record should have padding");

    // SAFETY: `record` is valid for reads of its size.
    let mut request: MaybeUninit<Message> =
        unsafe { build_raw(record.as_ptr().cast::<u8>(), mem::size_of::<Record>()) }
            .expect("a record should fit in a request");

    // Overwrite the padding of the record in the request, the only bytes of the request that may be
    // uninitialized, so that the request can be compared with one built from an array.
    let data: *mut u8 = request.as_mut_ptr().cast::<u8>();
    // SAFETY: the padding of the record lies within the buffer of the request.
    unsafe {
        let start: usize = PartialWriteRequest::MESSAGE_BUFFER_OFFSET + padding.start;
        ptr::write_bytes(data.add(start), 0, padding.len());
    }
    // SAFETY: every byte of the request is initialized now.
    let request: Message = unsafe { request.assume_init() };

    let mut buffer: [u8; PartialWriteRequest::BUFFER_SIZE] = [0; PartialWriteRequest::BUFFER_SIZE];
    buffer[mem::offset_of!(Record, tag)] = TAG;
    buffer[mem::offset_of!(Record, value)..][..mem::size_of::<u32>()]
        .copy_from_slice(&VALUE.to_ne_bytes());
    let expected: Message = PartialWriteRequest::build(
        ThreadIdentifier::from(TID),
        FD,
        mem::size_of::<Record>() as c_size_t,
        OFFSET,
        buffer,
        ProcessIdentifier::VFSD,
        MessageType::Ipc,
    );
    assert_eq!(request.to_bytes(), expected.to_bytes());
}

/// Tests that a request is not built for more bytes than its buffer holds.
#[test]
fn build_raw_rejects_oversized_writes() {
    let bytes: [u8; PartialWriteRequest::BUFFER_SIZE + 1] =
        [0; PartialWriteRequest::BUFFER_SIZE + 1];
    // SAFETY: `bytes` is valid for reads of its length.
    let result: Result<MaybeUninit<Message>, Error> =
        unsafe { build_raw(bytes.as_ptr(), bytes.len()) };
    assert_eq!(result.map(|_| ()).map_err(|error| error.code), Err(ErrorCode::InvalidArgument));
}
