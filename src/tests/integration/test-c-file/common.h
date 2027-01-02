/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

#ifndef _COMMON_H_
#define _COMMON_H_

#include <stdbool.h>

// Tests whether we can check access permissions of a file using access().
extern void test_access(void);

// Tests whether we can change the current working directory.
extern void test_chdir(void);

// Tests system calls on directory entries.
extern void test_dirent(void);

// Tests fdopendir(), dirfd(), rewinddir(), closedir(), and directory seeks in the working
// directory.
extern void test_dirent_streams(void);

// Tests if a directory descriptor follows its directory across a rename in the working directory.
extern void test_dirent_rename(void);

// Tests whether we can open and close a file.
extern void test_open_close(void);

// Tests O_NOFOLLOW, with symbolic links when supported by the filesystem.
extern void test_open_nofollow(bool links);

// Tests execute/search-only opens using the existing filesystem permissions.
extern void test_open_access_modes(bool host);

// Tests advisory synchronization flags and their descriptor status.
extern void test_open_sync_flags(void);

// Tests the descriptor flags that O_CLOEXEC and O_CLOFORK set, and their effect on fork().
extern void test_open_descriptor_flags(void);

// Tests the descriptor and status flags that pipe2() sets, and their effect on fork().
extern void test_pipe2(void);

// Tests the descriptor flags that dup3() sets, their effect on fork(), and the errors of dup3().
extern void test_dup3(void);

// Tests that a read or a write that blocks on a pipe ends once its descriptor is closed or
// replaced, and does not hold up those through other descriptors.
extern void test_pipe_displaced(void);

// Tests whether we can create and unlink a file.
extern void test_create_unlink(void);

// Tests the synthetic device namespace.
extern void test_device_namespace(void);

// Tests whether we can get the current working directory.
extern void test_getcwd(void);

// Tests whether we can check access permissions of a file.
extern void test_faccessat(void);

// Tests whether we can change the current working directory.
extern void test_fchdir(void);

// Tests whether we can change access permissions of a file.
extern void test_chmod(void);

// Tests whether we can change the ownership of a file.
extern void test_chown(void);

// Tests whether we can change access permissions of a file.
extern void test_fchmod(void);

// Tests whether we can change access permissions of a file.
extern void test_fchmodat(void);

// Tests whether we can change the ownership of a file descriptor.
extern void test_fchown(void);

// Tests whether we can change the ownership of a file.
extern void test_fchownat(void);

// Tests whether we can synchronize file data to disk.
extern void test_fdatasync(void);

// Tests flock(): conflicts, duplicates, renames, hard links when supported by the filesystem,
// fork(), and signals.
extern void test_flock(bool links);

// Tests whether we can truncate a file descriptor.
extern void test_ftruncate(void);

// Tests whether ftruncate() fails invalid lengths, leaving the file unchanged.
extern void test_ftruncate_invalid_length(void);

// Tests whether we can truncate a file referenced by a pathname.
extern void test_truncate(void);

// Tests whether truncate() fails invalid lengths, leaving the file unchanged.
extern void test_truncate_invalid_length(void);

// Tests whether we can change access permissions of a file.
extern void test_lchmod(void);

// Tests whether we can change the ownership of a file.
extern void test_lchown(void);

// Tests whether we can create a hard link to a file.
extern void test_link(void);

// Tests whether we can create a hard link to a file.
extern void test_linkat(void);

// Tests whether we can manipulate file offsets using lseek.
extern void test_lseek(void);

// Tests whether lseek() fails with EOVERFLOW when the resulting file offset would overflow.
extern void test_lseek_overflow(void);

// Tests whether we can update file timestamps with `futimens()`.
extern void test_futimens(void);

// Tests whether we can create a directory.
extern void test_mkdirat(void);

// Tests whether we can create a directory.
extern void test_mkdir(void);

// Tests path edge case errno values.
extern void test_path_errno(void);

// Tests whether a trailing slash after a file fails its unlink() and rename() with ENOTDIR.
extern void test_path_errno_trailing_slash(void);

// Tests whether `mkfifo()` reports that FIFO special files are unsupported.
extern void test_mkfifo(void);

// Tests whether `mknod()` reports that special files are unsupported.
extern void test_mknod(void);

// Tests whether mmap() maps files privately.
extern void test_mmap_private(void);

// Tests whether mmap() maps files shared, and writes their changes back to the files.
extern void test_mmap_shared(void);

// Tests whether we can use posix_fadvise on a file.
extern void test_posix_fadvise(void);

// Tests whether we can use posix_fallocate on a file, and whether it fails invalid ranges.
extern void test_posix_fallocate(void);

// Tests whether we can read from a file using pread.
extern void test_pread(void);

// Tests whether we can read from a file using preadv.
extern void test_preadv(void);

// Tests whether we can write to a file using pwrite.
extern void test_pwrite(void);

// Tests whether pwrite() and pwritev() write structures whose padding is uninitialized.
extern void test_pwrite_padding(void);

// Tests whether every write() through a descriptor with O_APPEND appends, whether pwrite() still
// writes at its offset, and whether fcntl() reports, sets and clears O_APPEND.
extern void test_append(void);

// Tests whether reads through a descriptor that is not open for reading, and writes through one
// that is not open for writing, fail with EBADF.
extern void test_io_access_modes(void);

// Tests whether we can write to a file using pwritev.
extern void test_pwritev(void);

// Tests whether we can read a symbolic link.
extern void test_readlink(void);

// Tests whether we can read a symbolic link.
extern void test_readlinkat(void);

// Tests physical path resolution and both realpath() output allocation modes.
extern void test_realpath(void);
extern void test_realpath_hostfs(void);
extern void test_record_locks(void);

// Tests whether we can read from a file using vectorized I/O.
extern void test_readv(void);

// Tests whether a readv() of more bytes than a pipe holds returns the bytes that the pipe held, at
// once, without reading into a buffer after a short one.
extern void test_readv_partial(void);

// Tests whether one read() returns every byte of a regular file that fits in its buffer.
extern void test_read_multipage(void);

// Tests whether one read() returns every byte of a host file that fits in its buffer.
extern void test_read_multipage_hostfs(void);

// Tests whether one read() returns whole pages that a pipe holds, without waiting for more data.
extern void test_read_pipe_pages(void);

// Tests whether we can rename a file.
extern void test_renameat(void);

// Tests rename within subdirectories and replace-existing.
extern void test_renameat_subdir(void);

// Tests whether we can create, list, rename, and remove files and directories of the RAMFS whose
// names start with a character that is not ASCII.
extern void test_non_ascii_names(void);

// Tests whether rename() and mkdir() fail with EINVAL, and change nothing, on names that the RAMFS
// rejects.
extern void test_rejected_names(void);

// Tests whether we can get file status information.
extern void test_stat(void);

// Tests whether statvfs() and fstatvfs() report consistent file-system statistics.
extern void test_statvfs(void);

// Tests whether statvfs() and fstatvfs() report the statistics of the host file system.
extern void test_statvfs_hostfs(void);

// Tests whether hostfs reports a consistent identity through stat(), lstat(), and fstat().
extern void test_hostfs_stat_identity(void);

// Tests whether the special file-type test macros tell file types apart.
extern void test_special_file_types(void);

extern void test_terminal_devices(void);

// Tests the standard descriptor aliases on console, pipe, and closed descriptors.
extern void test_stdio_aliases(void);

// Tests whether the standard descriptor aliases follow redirection to a file.
extern void test_stdio_alias_redirection(void);

// Tests whether we can create a symbolic link to a file.
extern void test_symlinkat(void);

// Tests whether we can remove a file.
extern void test_unlinkat(void);

// Tests whether we can set the file mode creation mask.
extern void test_umask(void);

// Tests whether we can create a RAMFS file while a file mode creation mask is active.
extern void test_umask_ramfs(void);

// Tests whether we can change file access and modification times.
extern void test_utimensat(bool update_access_time);
extern void test_utimensat_now(void);

// Tests whether we can update file timestamps with `utimes()`.
extern void test_utimes(void);

// Tests whether we can update file timestamps with `utime()`.
extern void test_utime(void);

// Tests whether `utime()` preserves timestamps imported by mkramfs.
extern void test_utime_preserve_imported_timestamps(void);

// Tests whether a write() of more bytes than a pipe that does not block has room for returns the
// number of bytes that the pipe accepted, and whether the next write() fails with `EAGAIN`.
extern void test_write_partial(void);

// Tests whether we can write and read to/from a file.
extern void test_write_read(void);

// Tests whether data written through a file descriptor is visible to file descriptors that are
// opened afterwards, while the writing file descriptor is still open.
extern void test_write_visibility(void);

// Tests whether we can write to a file using vectorized I/O.
extern void test_writev(void);

// Tests whether a writev() of more bytes than a pipe that does not block has room for returns the
// number of bytes that the pipe accepted, and writes no byte of a buffer after a short one.
extern void test_writev_partial(void);

// Tests whether we can poll a file descriptor for read/write readiness.
extern void test_poll(void);

// Tests whether we can poll a hostfsd-backed file descriptor for read/write readiness.
extern void test_poll_hostfs(void);

// Tests whether we can use select() to check read/write readiness on a file descriptor.
extern void test_select(void);

#endif
