// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::alloc::vec::Vec;
use ::core::ptr;
use ::sys::error::ErrorCode;

/// Transfers a vector of buffers of the given lengths, with the given outcomes of the transfers, in
/// order. The transfers never touch the buffers, so the buffers have no memory.
///
/// Returns the outcome of the vector and the number of bytes that each transfer started at.
fn transfer(
    lengths: &[usize],
    outcomes: &[Result<usize, ErrorCode>],
) -> (Result<usize, Error>, Vec<usize>) {
    let vector: Vec<sys_uio::iovec> = lengths
        .iter()
        .map(|&iov_len| sys_uio::iovec {
            iov_base: ptr::null_mut(),
            iov_len,
        })
        .collect();
    let mut starts: Vec<usize> = Vec::new();
    let result: Result<usize, Error> = transfer_vector(&vector, |buffer, start| {
        let index: usize = starts.len();
        assert_eq!(buffer.iov_len, lengths[index], "buffers must be transferred in order");
        starts.push(start);
        outcomes[index].map_err(|code| Error::new(code, "transfer failed"))
    });
    (result, starts)
}

/// Every buffer is transferred, each one after the bytes before it, when no transfer is short. A
/// buffer of zero bytes does not end the vector.
#[test]
fn full_transfers_cover_the_vector() {
    let (result, starts): (Result<usize, Error>, Vec<usize>) =
        transfer(&[100, 0, 200], &[Ok(100), Ok(0), Ok(200)]);
    assert_eq!(result.expect("the transfer must succeed"), 300, "every byte must be transferred");
    assert_eq!(starts, [0, 100, 100], "each transfer must start after the bytes before it");
}

/// A short transfer ends the vector: a write of the next buffer would follow a gap in the data, and
/// a read into it would wait for data that is not there.
#[test]
fn short_transfer_ends_the_vector() {
    let (result, starts): (Result<usize, Error>, Vec<usize>) =
        transfer(&[100, 200, 300], &[Ok(100), Ok(150), Ok(300)]);
    assert_eq!(result.expect("a short transfer must succeed"), 250, "the bytes must be counted");
    assert_eq!(starts, [0, 100], "the short transfer must be the last one");
}

/// An error after some bytes were transferred ends the vector with their count, because they
/// already reached the file or the buffers. An error before any byte was transferred is returned.
#[test]
fn error_after_progress_returns_the_bytes_transferred() {
    let (result, starts): (Result<usize, Error>, Vec<usize>) =
        transfer(&[100, 200, 300], &[Ok(100), Err(ErrorCode::TryAgain), Ok(300)]);
    assert_eq!(result.expect("a partial transfer must succeed"), 100, "the bytes must be counted");
    assert_eq!(starts, [0, 100], "the failed transfer must be the last one");

    let (result, starts): (Result<usize, Error>, Vec<usize>) =
        transfer(&[100, 200], &[Err(ErrorCode::TryAgain), Ok(200)]);
    let error: Error = result.expect_err("an error before any transfer must be returned");
    assert_eq!(error.code, ErrorCode::TryAgain, "the original error must be preserved");
    assert_eq!(starts, [0], "the failed transfer must be the last one");
}
