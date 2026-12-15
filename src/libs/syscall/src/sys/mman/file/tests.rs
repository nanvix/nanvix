// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    check_access,
    check_file_type,
    check_range,
};
use ::arch::mem::PAGE_SIZE;
use ::sys::error::ErrorCode;
use ::sysapi::{
    fcntl::file_access_mode::{
        O_EXEC,
        O_RDONLY,
        O_RDWR,
        O_WRONLY,
    },
    sys_stat::file_type::{
        S_IFCHR,
        S_IFDIR,
        S_IFIFO,
        S_IFREG,
        S_IFSOCK,
    },
    sys_types::off_t,
};

/// Size of a page, as a file offset.
fn page_size() -> off_t {
    off_t::try_from(PAGE_SIZE).unwrap_or(off_t::MAX)
}

/// A page-aligned offset is accepted, wherever the mapping ends in the file.
#[test]
fn check_range_accepts_page_aligned_offsets() {
    for offset in [0, page_size(), 3 * page_size()] {
        assert_eq!(check_range(offset, 1).map_err(|e| e.code), Ok(()), "offset {offset}");
        assert_eq!(
            check_range(offset, 2 * PAGE_SIZE).map_err(|e| e.code),
            Ok(()),
            "offset {offset}"
        );
    }
}

/// A negative offset, or one that is not a multiple of the page size, fails with `EINVAL`.
#[test]
fn check_range_rejects_misaligned_offsets() {
    for offset in [
        1,
        page_size() / 2,
        page_size() + 1,
        -page_size(),
        off_t::MIN,
    ] {
        assert_eq!(
            check_range(offset, PAGE_SIZE).map_err(|e| e.code),
            Err(ErrorCode::InvalidArgument),
            "offset {offset}"
        );
    }
}

/// A mapping that ends past the largest file offset fails with `EOVERFLOW`.
#[test]
fn check_range_rejects_ranges_past_largest_offset() {
    let last_page: off_t = off_t::MAX - (off_t::MAX % page_size());
    assert_eq!(
        check_range(last_page, 2 * PAGE_SIZE).map_err(|e| e.code),
        Err(ErrorCode::ValueOverflow)
    );
    assert_eq!(
        check_range(last_page - page_size(), PAGE_SIZE).map_err(|e| e.code),
        Ok(()),
        "a mapping that ends before the largest offset"
    );
}

/// A regular file can be mapped.
#[test]
fn check_file_type_accepts_regular_files() {
    assert_eq!(check_file_type(S_IFREG).map_err(|e| e.code), Ok(()));
}

/// A file that is not a regular file fails with `ENODEV`.
#[test]
fn check_file_type_rejects_other_file_types() {
    for mode in [S_IFDIR, S_IFIFO, S_IFCHR, S_IFSOCK] {
        assert_eq!(
            check_file_type(mode).map_err(|e| e.code),
            Err(ErrorCode::NoSuchDevice),
            "mode {mode:#o}"
        );
    }
}

/// A descriptor that is open for reading gives the access that a mapping needs.
#[test]
fn check_access_accepts_readable_descriptors() {
    for flags in [O_RDONLY, O_RDWR] {
        assert_eq!(check_access(flags).map_err(|e| e.code), Ok(()), "flags {flags}");
    }
}

/// A descriptor that is not open for reading fails with `EACCES`.
#[test]
fn check_access_rejects_unreadable_descriptors() {
    for flags in [O_WRONLY, O_EXEC] {
        assert_eq!(
            check_access(flags).map_err(|e| e.code),
            Err(ErrorCode::PermissionDenied),
            "flags {flags:#x}"
        );
    }
}
