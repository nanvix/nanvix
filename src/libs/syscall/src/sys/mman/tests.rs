// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::MemoryMapFlags;
use ::sys::error::ErrorCode;
use ::sysapi::sys_mman::flags::{
    MAP_ANONYMOUS,
    MAP_FIXED,
    MAP_PRIVATE,
    MAP_SHARED,
};

/// Returns whether flags parse as shared, anonymous, and fixed, or the code of the error.
fn parse(value: ::sysapi::ffi::c_int) -> Result<(bool, bool, bool), ErrorCode> {
    MemoryMapFlags::try_from(value)
        .map(|flags| (flags.is_shared(), flags.is_anonymous(), flags.is_fixed()))
        .map_err(|error| error.code)
}

/// Flags without `MAP_ANONYMOUS` describe a mapping of a file, shared or private.
#[test]
fn parses_file_mapping_flags() {
    assert_eq!(parse(MAP_PRIVATE), Ok((false, false, false)), "private file mapping");
    assert_eq!(parse(MAP_SHARED), Ok((true, false, false)), "shared file mapping");
}

/// `MAP_FIXED` and `MAP_ANONYMOUS` parse together, so that `mmap()` reports the former as
/// unsupported rather than the combination as invalid.
#[test]
fn parses_fixed_anonymous_flags() {
    assert_eq!(parse(MAP_PRIVATE | MAP_FIXED | MAP_ANONYMOUS), Ok((false, true, true)));
}
