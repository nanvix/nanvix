// Copyright(c) The Maintainers of Nanvix.
// Licensed under the MIT License.

use super::{
    check_access,
    check_file_type,
    check_range,
    check_shared_access,
    FileMapping,
    SharedFile,
};
use crate::sys::mman::segments::{
    remove_range,
    Segment,
};
use ::alloc::{
    collections::BTreeMap,
    sync::Arc,
};
use ::arch::mem::PAGE_SIZE;
use ::std::vec::Vec;
use ::sys::{
    error::{
        Error,
        ErrorCode,
    },
    mm::{
        Address,
        VirtualAddress,
    },
};
use ::sysapi::{
    fcntl::file_access_mode::{
        O_EXEC,
        O_RDONLY,
        O_RDWR,
        O_WRONLY,
    },
    ffi::c_int,
    sys_mman::prot_flags::{
        PROT_READ,
        PROT_WRITE,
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

/// A shared mapping may be written only through a descriptor that is open for writing.
#[test]
fn check_shared_access_requires_writable_descriptors() {
    let cases: [(c_int, c_int, Result<bool, ErrorCode>); 4] = [
        (O_RDWR, PROT_READ | PROT_WRITE, Ok(true)),
        (O_RDWR, PROT_READ, Ok(true)),
        (O_RDONLY, PROT_READ, Ok(false)),
        (O_RDONLY, PROT_READ | PROT_WRITE, Err(ErrorCode::PermissionDenied)),
    ];
    for (flags, prot, expected) in cases {
        assert_eq!(
            check_shared_access(flags, prot).map_err(|e| e.code),
            expected,
            "flags {flags:#x}, prot {prot:#x}"
        );
    }
}

/// Returns the address of a page.
fn page(number: usize) -> VirtualAddress {
    VirtualAddress::from_raw_value(number * PAGE_SIZE)
}

/// Returns the runs of a map, as `(first page, number of pages)` pairs.
fn runs<'a>(mappings: impl Iterator<Item = &'a FileMapping>) -> Vec<(usize, usize)> {
    mappings
        .map(|m| (m.base().into_raw_value() / PAGE_SIZE, m.capacity() / PAGE_SIZE))
        .collect()
}

/// Unmapping pages in the middle of a shared mapping keeps the pages around them recorded.
#[test]
fn remove_range_splits_file_mappings() -> Result<(), Error> {
    let mut files: BTreeMap<VirtualAddress, FileMapping> = BTreeMap::new();
    files.insert(page(4), FileMapping::new(page(4), 4 * PAGE_SIZE));

    let removed: Vec<FileMapping> = remove_range(&mut files, page(5), page(6))?;

    assert_eq!(runs(removed.iter()), [(5, 1)], "removed runs");
    assert_eq!(runs(files.values()), [(4, 1), (6, 2)], "remaining runs");
    Ok(())
}

/// Returns a run of four pages from page 4, which maps `backed` bytes of a file from `offset`.
fn mapping(offset: u64, backed: usize) -> Result<FileMapping, Error> {
    let bytes: Vec<u8> = (0..backed)
        .map(|i| u8::try_from((i + i / PAGE_SIZE) % 251).unwrap_or(0))
        .collect();
    FileMapping::writable(page(4), 4 * PAGE_SIZE, offset, Arc::new(SharedFile::new(3)), &bytes)
}

/// Returns the bytes that the snapshot of a run holds.
fn snapshot(mapping: &FileMapping) -> Vec<u8> {
    mapping.snapshot.concat()
}

/// Copies the first changed bytes of a run whose pages hold `memory`, from byte `from`, through a
/// buffer of `size` bytes, and returns their offset and number, once it checked them.
fn changes(
    mapping: &FileMapping,
    memory: &[u8],
    from: usize,
    size: usize,
) -> Option<(usize, usize)> {
    let mut buffer: Vec<u8> = ::alloc::vec![0; size];
    let found = mapping.copy_changes(from..memory.len(), &mut buffer, |at, bytes| {
        bytes.copy_from_slice(&memory[at..at + bytes.len()]);
        Ok(())
    });
    let (at, count): (usize, usize) = found.ok().flatten()?;
    assert_eq!(buffer[..count], memory[at..at + count], "bytes copied from {at}");
    Some((at, count))
}

/// Splitting a run moves the pages of its snapshot past the split to the tail, with its offset in
/// the file, and both parts keep the file.
#[test]
fn split_off_splits_snapshot() -> Result<(), Error> {
    let mut head: FileMapping = mapping(0x8000, 2 * PAGE_SIZE + 5)?;
    let bytes: Vec<u8> = snapshot(&head);
    let tail: FileMapping = head.split_off(page(6))?;
    assert_eq!((head.capacity, snapshot(&head)), (2 * PAGE_SIZE, bytes[..2 * PAGE_SIZE].to_vec()));
    assert_eq!((tail.base, tail.capacity), (page(6), 2 * PAGE_SIZE));
    assert_eq!((tail.offset, snapshot(&tail)), (0xa000, bytes[2 * PAGE_SIZE..].to_vec()));
    assert_eq!(tail.file().map(|file| file.fd()), Some(3), "descriptor of the tail");
    assert!(
        matches!((head.file(), tail.file()), (Some(h), Some(t)) if Arc::ptr_eq(h, t)),
        "both parts keep the file"
    );
    Ok(())
}

/// Unmapping alternating pages of a run leaves each run room in its snapshot for its own pages
/// only, not for those that it gave away, which would add up quadratically.
#[test]
fn remove_range_keeps_snapshot_room_proportional() -> Result<(), Error> {
    let mut files: BTreeMap<VirtualAddress, FileMapping> = BTreeMap::new();
    files.insert(page(4), mapping(0, 4 * PAGE_SIZE)?);
    remove_range(&mut files, page(5), page(6))?;
    remove_range(&mut files, page(7), page(8))?;
    for run in files.values() {
        assert!(run.snapshot.capacity() <= 2 * run.snapshot.len(), "room of {:?}", run.base);
    }
    Ok(())
}

/// The first bytes that differ from the snapshot are copied, as many of them as follow each other
/// in one page and fit in the buffer, and only bytes of the file.
#[test]
fn copy_changes_copies_first_changed_bytes() -> Result<(), Error> {
    let backed: usize = 3 * PAGE_SIZE + 100;
    let mapping: FileMapping = mapping(0, backed)?;
    let mut memory: Vec<u8> = snapshot(&mapping);
    memory.resize(4 * PAGE_SIZE, 0);
    memory[backed] = 1;
    assert_eq!(changes(&mapping, &memory, 0, PAGE_SIZE), None, "no byte of the file changed");

    memory[2 * PAGE_SIZE - 2..2 * PAGE_SIZE + 3]
        .iter_mut()
        .for_each(|byte| *byte ^= 1);
    memory[3 * PAGE_SIZE + 99] ^= 1;
    let first: usize = 2 * PAGE_SIZE - 2;
    assert_eq!(changes(&mapping, &memory, 0, PAGE_SIZE), Some((first, 2)), "end of page");
    assert_eq!(changes(&mapping, &memory, first + 2, 2), Some((first + 2, 2)), "end of buffer");
    assert_eq!(changes(&mapping, &memory, first + 3, 64), Some((first + 3, 2)), "end of bytes");
    assert_eq!(changes(&mapping, &memory, first + 5, 8), Some((3 * PAGE_SIZE + 99, 1)));
    Ok(())
}

/// The bytes that were written back, and all the bytes once the snapshot is reset, are unchanged.
#[test]
fn mark_written_and_reset_clear_changes() -> Result<(), Error> {
    let mut mapping: FileMapping = mapping(0, 2 * PAGE_SIZE)?;
    let mut memory: Vec<u8> = snapshot(&mapping);
    memory[3] ^= 1;
    memory[PAGE_SIZE + 3] ^= 1;
    mapping.mark_written(3, &memory[3..4]);
    assert_eq!(changes(&mapping, &memory, 0, PAGE_SIZE), Some((PAGE_SIZE + 3, 1)));

    mapping.reset(|at, bytes| {
        bytes.copy_from_slice(&memory[at..at + bytes.len()]);
        Ok(())
    })?;
    assert_eq!(changes(&mapping, &memory, 0, PAGE_SIZE), None);
    Ok(())
}
