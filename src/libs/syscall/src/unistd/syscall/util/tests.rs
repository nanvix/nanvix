// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::*;
use ::core::cell::Cell;

/// Number of distinct pages a `len`-byte buffer starting at `ptr` touches. This is the upper
/// bound on the number of scatter/gather segment descriptors the kernel builds for the chunk,
/// because the kernel emits at most one descriptor per page it spans (contiguous physical pages
/// are merged, so the real count is never larger).
fn pages_spanned(ptr: usize, len: usize) -> usize {
    if len == 0 {
        return 0;
    }
    let page_offset: usize = ptr & (PAGE_SIZE - 1);
    (page_offset + len).div_ceil(PAGE_SIZE)
}

/// A zero-length request transfers nothing.
#[test]
fn zero_remaining_yields_zero() {
    assert_eq!(sg_chunk_size(0, 0), 0, "an empty request must produce an empty chunk");
    assert_eq!(
        sg_chunk_size(PAGE_SIZE - 1, 0),
        0,
        "an empty request must produce an empty chunk regardless of alignment"
    );
}

/// A buffer that already fits within the limits is transferred whole.
#[test]
fn small_buffer_is_not_split() {
    assert_eq!(sg_chunk_size(0, 100), 100, "a small page-aligned buffer must not be split");
    assert_eq!(
        sg_chunk_size(PAGE_SIZE - 10, 5),
        5,
        "a small buffer within a single page must not be split"
    );
}

/// A page-aligned buffer larger than the limit is capped at the maximum transfer size.
#[test]
fn page_aligned_large_buffer_caps_at_max_bytes() {
    assert_eq!(
        sg_chunk_size(0, SG_BULK_MAX_BYTES * 4),
        SG_BULK_MAX_BYTES,
        "a page-aligned buffer must be capped at the maximum scatter/gather transfer size"
    );
}

/// The chunk size must never describe more pages than the kernel can turn into descriptors in a
/// single bounded heap allocation. This is the invariant that keeps the kernel's descriptor
/// list within one heap slab; violating it reintroduces an unbounded allocation that the
/// kernel-heap allocator rejects.
#[test]
fn chunk_never_exceeds_segment_budget() {
    let offsets: [usize; 6] = [0, 1, 37, PAGE_SIZE / 2, PAGE_SIZE - 100, PAGE_SIZE - 1];
    let remainings: [usize; 5] = [
        1,
        PAGE_SIZE,
        SG_BULK_MAX_BYTES - 1,
        SG_BULK_MAX_BYTES,
        SG_BULK_MAX_BYTES * 3,
    ];

    for &offset in &offsets {
        for &remaining in &remainings {
            let chunk: usize = sg_chunk_size(offset, remaining);

            assert!(
                chunk > 0,
                "a non-empty request must make progress (offset={offset}, remaining={remaining})"
            );
            assert!(
                chunk <= remaining,
                "a chunk must never exceed the requested length (offset={offset}, \
                 remaining={remaining}, chunk={chunk})"
            );
            assert!(
                chunk <= SG_BULK_MAX_BYTES,
                "a chunk must never exceed the maximum transfer size (offset={offset}, \
                 remaining={remaining}, chunk={chunk})"
            );
            assert!(
                pages_spanned(offset, chunk) <= SG_BULK_MAX_SEGMENTS as usize,
                "a chunk must never span more pages than the segment budget (offset={offset}, \
                 remaining={remaining}, chunk={chunk}, pages={}, max={SG_BULK_MAX_SEGMENTS})",
                pages_spanned(offset, chunk)
            );
        }
    }
}

//==================================================================================================
// read_chunks
//==================================================================================================

/// Address of an unaligned buffer, the worst case for chunking.
const UNALIGNED_PTR: usize = 3 * PAGE_SIZE + 100;

/// Per-request limit of vfsd before it filled multi-page reads: a single page.
const PAGE_CAP: usize = PAGE_SIZE;

/// Per-request limit of vfsd for reads of regular files.
const VFSD_READ_CAP: usize = 64 * 1024;

/// Reads a regular file of `file_len` bytes from its start into a buffer of `len` bytes at `ptr`.
///
/// The simulated source transfers at most `cap` bytes per request, and it asks for another request
/// when it fills a reply if `sets_more` is `true`, as vfsd and hostfs do. Every request is checked
/// to cover the buffer in order and to fit a single scatter/gather transfer.
///
/// Returns the number of bytes read and the number of requests.
fn read_file(
    ptr: usize,
    len: usize,
    file_len: usize,
    cap: usize,
    sets_more: bool,
) -> (usize, usize) {
    let mut position: usize = 0;
    let mut requests: usize = 0;
    let total: usize = read_chunks(ptr, len, |offset, chunk| {
        requests += 1;
        assert_eq!(offset, position, "requests must cover the buffer in order");
        assert!(
            chunk > 0 && chunk <= len - offset,
            "a request must fit the rest of the buffer (offset={offset}, chunk={chunk})"
        );
        assert!(
            pages_spanned(ptr + offset, chunk) <= SG_BULK_MAX_SEGMENTS as usize,
            "a request must fit a scatter/gather transfer (offset={offset}, chunk={chunk})"
        );
        let limit: usize = chunk.min(cap);
        let count: usize = limit.min(file_len - position);
        position += count;
        Ok(ReadReply {
            count,
            more: sets_more && count > 0 && count == limit,
            interrupted: false,
        })
    })
    .expect("reading a regular file must succeed");
    (total, requests)
}

/// A read of a regular file whose source caps every request returns the whole file, or a full
/// buffer, in a single call. A short reply that stops at the source's limit must not end the read
/// early: a loader that reads a library with one `read()` would get a truncated library.
#[test]
fn capped_regular_file_read_fills_the_buffer() {
    let file_len: usize = 5 * PAGE_SIZE + 123;
    for cap in [PAGE_CAP, VFSD_READ_CAP] {
        for ptr in [0, UNALIGNED_PTR] {
            assert_eq!(
                read_file(ptr, file_len + PAGE_SIZE, file_len, cap, true).0,
                file_len,
                "a read must return the whole file (cap={cap}, ptr={ptr:#x})"
            );
            assert_eq!(
                read_file(ptr, 3 * PAGE_SIZE + 7, file_len, cap, true).0,
                3 * PAGE_SIZE + 7,
                "a read must fill a buffer smaller than the file (cap={cap}, ptr={ptr:#x})"
            );
        }
    }

    // A file larger than a scatter/gather transfer takes requests from several chunks.
    let file_len: usize = 2 * SG_BULK_MAX_BYTES + 5;
    assert_eq!(
        read_file(UNALIGNED_PTR, file_len + 1, file_len, VFSD_READ_CAP, true).0,
        file_len,
        "a read must return a file that spans several scatter/gather transfers"
    );
}

/// A read of a regular file takes one request per source limit, plus one at the end of a file that
/// ends exactly at a limit.
#[test]
fn capped_regular_file_read_takes_one_request_per_limit() {
    let (total, requests): (usize, usize) =
        read_file(0, 1024 * 1024, 200 * 1024, VFSD_READ_CAP, true);
    assert_eq!(total, 200 * 1024, "the read must return the whole file");
    assert_eq!(requests, 4, "a 200 KiB file must take four 64 KiB requests");

    let (total, requests): (usize, usize) =
        read_file(0, 1024 * 1024, 2 * VFSD_READ_CAP, VFSD_READ_CAP, true);
    assert_eq!(total, 2 * VFSD_READ_CAP, "the read must return the whole file");
    assert_eq!(requests, 3, "the end of a file at a limit must take one more request");
}

/// A source that does not set the flag, as vfsd did before it, gets a single request: the read is
/// short, but it never asks for more.
#[test]
fn source_without_flag_gets_a_single_request() {
    let (total, requests): (usize, usize) =
        read_file(UNALIGNED_PTR, 8 * PAGE_SIZE, 5 * PAGE_SIZE, PAGE_CAP, false);
    assert_eq!(total, PAGE_SIZE, "the read must return the first reply");
    assert_eq!(requests, 1, "a reply without the flag must end the read");
}

/// A stream never sets the flag, so a read makes a single request and returns what is available,
/// even when the reply fills the request. Asking again would block until more data arrives, or
/// fail with `EAGAIN` and lose the bytes already consumed.
#[test]
fn stream_read_makes_a_single_request() {
    for (len, available) in [
        (2 * PAGE_SIZE, PAGE_SIZE),
        (4 * PAGE_SIZE, 2 * PAGE_SIZE),
        (2 * SG_BULK_MAX_BYTES, SG_BULK_MAX_BYTES),
    ] {
        let mut requests: usize = 0;
        let total: usize = read_chunks(0, len, |_offset, chunk| {
            requests += 1;
            Ok(ReadReply {
                count: chunk.min(available),
                more: false,
                interrupted: false,
            })
        })
        .expect("reading a stream must succeed");
        assert_eq!(total, available, "the read must return the available bytes (len={len})");
        assert_eq!(requests, 1, "a stream read must make a single request (len={len})");
    }
}

/// An error after some bytes were transferred ends the read with those bytes, which were already
/// consumed from the source. An error before any transfer is returned.
#[test]
fn error_after_progress_returns_the_bytes_transferred() {
    let mut requests: usize = 0;
    let result: Result<usize, Error> = read_chunks(0, 4 * PAGE_SIZE, |_offset, _chunk| {
        requests += 1;
        if requests == 1 {
            Ok(ReadReply {
                count: PAGE_SIZE,
                more: true,
                interrupted: false,
            })
        } else {
            Err(Error::new(ErrorCode::TryAgain, "no data available"))
        }
    });
    assert_eq!(result.expect("a partial read must succeed"), PAGE_SIZE);
    assert_eq!(requests, 2, "the failed request must end the read");

    let result: Result<usize, Error> = read_chunks(0, PAGE_SIZE, |_offset, _chunk| {
        Err(Error::new(ErrorCode::TryAgain, "no data available"))
    });
    let error: Error = result.expect_err("an error before any transfer must be returned");
    assert_eq!(error.code, ErrorCode::TryAgain, "the original error must be preserved");
}

/// A signal or the end of the input ends the read, even if the reply asks for another request.
#[test]
fn signal_or_end_of_input_ends_the_read() {
    for reply in [
        ReadReply {
            count: 100,
            more: true,
            interrupted: true,
        },
        ReadReply {
            count: 0,
            more: true,
            interrupted: false,
        },
    ] {
        let mut requests: usize = 0;
        let total: usize = read_chunks(0, 4 * PAGE_SIZE, |_offset, _chunk| {
            requests += 1;
            Ok(reply)
        })
        .expect("the read must succeed");
        assert_eq!(total, reply.count, "the read must return the reply ({reply:?})");
        assert_eq!(requests, 1, "the reply must end the read ({reply:?})");
    }
}

//==================================================================================================
// write_chunks
//==================================================================================================

/// Per-request limit of vfsd for pipe writes: a single page.
const PIPE_WRITE_CAP: usize = PAGE_SIZE;

/// Writes a buffer of `len` bytes at `ptr` to a destination that has room for `room` bytes, as a
/// pipe that does not block does, and fails a request that finds no room with `error`.
///
/// The simulated destination writes at most `cap` bytes per request. Every request is checked to
/// start at the first byte that was not written and to fit a single scatter/gather transfer.
///
/// Returns the outcome of the write and the number of requests.
fn write_capped(
    ptr: usize,
    len: usize,
    cap: usize,
    room: usize,
    error: ErrorCode,
) -> (Result<usize, Error>, usize) {
    let mut written: usize = 0;
    let mut requests: usize = 0;
    let result: Result<usize, Error> = write_chunks(ptr, len, |offset, chunk| {
        requests += 1;
        assert_eq!(offset, written, "a request must start at the first byte not written");
        assert!(
            chunk > 0 && chunk <= len - offset,
            "a request must fit the rest of the buffer (offset={offset}, chunk={chunk})"
        );
        assert!(
            pages_spanned(ptr + offset, chunk) <= SG_BULK_MAX_SEGMENTS as usize,
            "a request must fit a scatter/gather transfer (offset={offset}, chunk={chunk})"
        );
        if written == room {
            return Err(Error::new(error, "the destination has no room"));
        }
        let count: usize = chunk.min(cap).min(room - written);
        written += count;
        Ok(WriteReply {
            count,
            interrupted: false,
        })
    });
    (result, requests)
}

/// A write to a destination that caps every request writes the whole buffer in a single call: a
/// short reply that stops at the destination's limit must not end the write.
#[test]
fn capped_write_writes_the_whole_buffer() {
    let len: usize = 2 * SG_BULK_MAX_BYTES + 3 * PAGE_SIZE + 7;
    for ptr in [0, UNALIGNED_PTR] {
        let (result, _requests): (Result<usize, Error>, usize) =
            write_capped(ptr, len, PIPE_WRITE_CAP, usize::MAX, ErrorCode::TryAgain);
        assert_eq!(
            result.expect("a capped write must succeed"),
            len,
            "the write must write the whole buffer (ptr={ptr:#x})"
        );
    }
}

/// An error after some bytes were written ends the write with their count, whatever the error: a
/// caller that retried the whole buffer would write those bytes twice. An error before any byte was
/// written is returned.
#[test]
fn error_after_progress_returns_the_bytes_written() {
    for error in [
        ErrorCode::TryAgain,
        ErrorCode::NoSpaceOnDevice,
        ErrorCode::BrokenPipe,
        ErrorCode::OperationTimedOut,
        ErrorCode::Interrupted,
    ] {
        let (result, requests): (Result<usize, Error>, usize) =
            write_capped(0, 2 * PAGE_SIZE, PIPE_WRITE_CAP, PAGE_SIZE, error);
        assert_eq!(
            result.expect("a write that wrote some bytes must succeed"),
            PAGE_SIZE,
            "the write must return the bytes written ({error:?})"
        );
        assert_eq!(requests, 2, "the failed request must end the write ({error:?})");

        let (result, requests): (Result<usize, Error>, usize) =
            write_capped(0, 2 * PAGE_SIZE, PIPE_WRITE_CAP, 0, error);
        let returned: Error = result.expect_err("an error before any byte was written is returned");
        assert_eq!(returned.code, error, "the original error must be preserved");
        assert_eq!(requests, 1, "the failed request must end the write ({error:?})");
    }
}

/// A signal, or a reply that wrote nothing, ends the write.
#[test]
fn signal_or_no_progress_ends_the_write() {
    for reply in [
        WriteReply {
            count: 100,
            interrupted: true,
        },
        WriteReply {
            count: 0,
            interrupted: false,
        },
    ] {
        let mut requests: usize = 0;
        let total: usize = write_chunks(0, 4 * PAGE_SIZE, |_offset, _chunk| {
            requests += 1;
            Ok(reply)
        })
        .expect("the write must succeed");
        assert_eq!(total, reply.count, "the write must return the reply ({reply:?})");
        assert_eq!(requests, 1, "the reply must end the write ({reply:?})");
    }
}

/// Builds the busy report vfsd returns while earlier I/O on the descriptor is in flight.
fn in_progress() -> Error {
    Error::new(ErrorCode::OperationAlreadyInProgress, "earlier I/O is still in flight")
}

/// Builds a fake clock that starts at the epoch and advances one second per reading.
fn ticking_clock(readings: &Cell<u64>) -> impl FnMut() -> Result<SystemTime, Error> + '_ {
    move || {
        let seconds: u64 = readings.get();
        readings.set(seconds + 1);
        Ok(SystemTime::new(seconds, 0).expect("fake clock reading must be valid"))
    }
}

/// Builds a wait hook that counts how many times the retry loop yielded.
fn counting_wait(waits: &Cell<usize>) -> impl FnMut() -> Result<(), Error> + '_ {
    move || {
        waits.set(waits.get() + 1);
        Ok(())
    }
}

/// An uncontended request returns its outcome without reading the clock or waiting.
#[test]
fn retry_returns_first_outcome_without_reading_clock() {
    let readings: Cell<u64> = Cell::new(0);
    let waits: Cell<usize> = Cell::new(0);

    let result: Result<u32, Error> =
        retry_while_in_progress_with(|| Ok(7), ticking_clock(&readings), counting_wait(&waits));

    assert_eq!(result.expect("an uncontended request must succeed"), 7);
    assert_eq!(readings.get(), 0, "an uncontended request must not read the clock");
    assert_eq!(waits.get(), 0, "an uncontended request must not wait");
}

/// Errors other than the busy report are returned without retrying.
#[test]
fn retry_returns_other_errors_unchanged() {
    let attempts: Cell<usize> = Cell::new(0);
    let readings: Cell<u64> = Cell::new(0);
    let waits: Cell<usize> = Cell::new(0);

    let result: Result<(), Error> = retry_while_in_progress_with(
        || {
            attempts.set(attempts.get() + 1);
            Err(Error::new(ErrorCode::BadFile, "bad file descriptor"))
        },
        ticking_clock(&readings),
        counting_wait(&waits),
    );

    let error: Error = result.expect_err("a non-busy error must be returned");
    assert_eq!(error.code, ErrorCode::BadFile, "the original error must be preserved");
    assert_eq!(attempts.get(), 1, "a non-busy error must not be retried");
    assert_eq!(waits.get(), 0, "a non-busy error must not wait");
}

/// A busy request is retried until the earlier I/O drains.
#[test]
fn retry_waits_until_earlier_io_drains() {
    let attempts: Cell<usize> = Cell::new(0);
    let readings: Cell<u64> = Cell::new(0);
    let waits: Cell<usize> = Cell::new(0);

    let result: Result<u32, Error> = retry_while_in_progress_with(
        || {
            attempts.set(attempts.get() + 1);
            if attempts.get() < 3 {
                Err(in_progress())
            } else {
                Ok(3)
            }
        },
        ticking_clock(&readings),
        counting_wait(&waits),
    );

    assert_eq!(result.expect("the request must succeed once earlier I/O drains"), 3);
    assert_eq!(attempts.get(), 3, "each busy report must trigger exactly one retry");
    assert_eq!(waits.get(), 2, "the loop must yield before every retry");
}

/// A request fails with a timeout instead of retrying forever behind I/O that never drains.
#[test]
fn retry_times_out_when_earlier_io_never_drains() {
    let budget: usize =
        usize::try_from(IO_IN_PROGRESS_TIMEOUT.as_secs()).expect("retry budget must fit usize");
    let attempts: Cell<usize> = Cell::new(0);
    let readings: Cell<u64> = Cell::new(0);
    let waits: Cell<usize> = Cell::new(0);

    let result: Result<(), Error> = retry_while_in_progress_with(
        || {
            attempts.set(attempts.get() + 1);
            Err(in_progress())
        },
        ticking_clock(&readings),
        counting_wait(&waits),
    );

    let error: Error = result.expect_err("a request must not wait forever");
    assert_eq!(error.code, ErrorCode::OperationTimedOut, "an expired wait must time out");
    // The first busy report starts the budget, and the fake clock advances one second per
    // attempt, so the deadline is reached on the attempt after the budget is spent.
    assert_eq!(attempts.get(), budget + 1, "the request must stop once the budget is spent");
    assert_eq!(waits.get(), budget, "the loop must not yield after the deadline");
}

/// A failure to relinquish the processor aborts the retry.
#[test]
fn retry_propagates_wait_errors() {
    let readings: Cell<u64> = Cell::new(0);

    let result: Result<(), Error> = retry_while_in_progress_with(
        || Err(in_progress()),
        ticking_clock(&readings),
        || Err(Error::new(ErrorCode::Interrupted, "yield failed")),
    );

    let error: Error = result.expect_err("a wait failure must abort the retry");
    assert_eq!(error.code, ErrorCode::Interrupted, "the wait error must be preserved");
}
