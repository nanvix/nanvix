// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::sys::error::{
    Error,
    ErrorCode,
};
use ::sysapi::sys_types::off_t;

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
