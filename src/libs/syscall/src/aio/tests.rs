// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::{
    ffi::c_int,
    sys_types::off_t,
};

#[test]
fn seekable_descriptor_has_a_position() {
    assert_eq!(seekable(Ok(42)).map_err(|error| error.code), Ok(true));
}

#[test]
fn illegal_seek_marks_a_stream() {
    let position: Result<off_t, Error> = Err(Error::new(ErrorCode::IllegalSeek, "illegal seek"));
    assert_eq!(seekable(position).map_err(|error| error.code), Ok(false));
}

#[test]
fn other_seek_errors_fail_the_request() {
    for code in [
        ErrorCode::ResourceBusy,
        ErrorCode::BadFile,
        ErrorCode::InvalidArgument,
    ] {
        let position: Result<off_t, Error> = Err(Error::new(code, "seek failed"));
        assert_eq!(seekable(position).map_err(|error| error.code), Err(code), "error {code:?}");
    }
}

/// Tests that the request of a list whose descriptor another thread closed since the list was
/// checked, and whose number the duplicate of an earlier request then took, is marked as not open
/// rather than held, so that it does not reach the file of that duplicate.
#[test]
fn requests_on_the_number_of_a_duplicate_are_not_held() {
    let fds: [c_int; 3] = [3, 1024, 5];
    let mut open: [bool; 3] = [true, true, true];
    let mut held: [bool; 3] = [false; 3];
    let result: Result<(), ErrorCode> = hold_list(&fds, &mut open, |index| {
        if let Some(slot) = held.get_mut(index) {
            *slot = true;
        }
        // The duplicate of the descriptor of the first request takes number 1024, as another thread
        // closed that descriptor.
        Ok((index == 0).then_some(1024))
    });
    assert_eq!(result, Ok(()));
    assert_eq!(held, [true, false, true], "the request on number 1024 should not be held");
    assert_eq!(open, [true, false, true], "the request on number 1024 should look closed");
}
