/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/statvfs.h>
#include <unistd.h>

//==================================================================================================
// Private Functions
//==================================================================================================

// Asserts that the statistics of a writable file system are consistent.
static void assert_writable_statistics(const struct statvfs *st)
{
    assert(st->f_bsize > 0);
    assert(st->f_frsize > 0);
    assert(st->f_blocks > 0);
    assert(st->f_bfree <= st->f_blocks);
    assert(st->f_bavail <= st->f_bfree);
    assert(st->f_ffree <= st->f_files);
    assert(st->f_favail <= st->f_ffree);
    assert(st->f_namemax > 0);
    assert((st->f_flag & ST_NOSUID) != 0);
    assert((st->f_flag & ST_RDONLY) == 0);
}

// Asserts that two queries describe the same file system.
static void assert_same_file_system(const struct statvfs *a, const struct statvfs *b)
{
    assert(a->f_bsize == b->f_bsize);
    assert(a->f_frsize == b->f_frsize);
    assert(a->f_blocks == b->f_blocks);
    assert(a->f_files == b->f_files);
    assert(a->f_fsid == b->f_fsid);
    assert(a->f_flag == b->f_flag);
    assert(a->f_namemax == b->f_namemax);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether statvfs() and fstatvfs() report consistent file-system statistics.
void test_statvfs(void)
{
    fprintf(stderr, "testing statvfs() and fstatvfs() ... ");

    const char *filename = "testfile_statvfs.tmp";

    int fd = open(filename, O_CREAT | O_EXCL | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);

    struct statvfs path_stats = {0};
    struct statvfs fd_stats = {0};
    struct statvfs dir_stats = {0};

    // A file, the descriptor that is open on it, and its directory are on one file system.
    assert(statvfs(filename, &path_stats) == 0);
    assert_writable_statistics(&path_stats);
    assert(fstatvfs(fd, &fd_stats) == 0);
    assert_writable_statistics(&fd_stats);
    assert_same_file_system(&path_stats, &fd_stats);
    assert(statvfs(".", &dir_stats) == 0);
    assert_same_file_system(&path_stats, &dir_stats);

    // Writing data to the file takes free blocks.
    static char data[64 * 1024];
    memset(data, 'x', sizeof(data));
    assert(write(fd, data, sizeof(data)) == (ssize_t)sizeof(data));
    assert(fsync(fd) == 0);
    struct statvfs written_stats = {0};
    assert(fstatvfs(fd, &written_stats) == 0);
    assert_same_file_system(&path_stats, &written_stats);
    assert(written_stats.f_bfree + (sizeof(data) / written_stats.f_frsize) <=
           path_stats.f_bfree);

    // Removing the file gives its blocks back.
    assert(close(fd) == 0);
    assert(unlink(filename) == 0);
    struct statvfs removed_stats = {0};
    assert(statvfs(".", &removed_stats) == 0);
    assert(removed_stats.f_bfree == path_stats.f_bfree);

    // A missing path and an empty path name no file.
    errno = 0;
    assert(statvfs("testfile_statvfs_missing.tmp", &path_stats) == -1);
    assert(errno == ENOENT);
    errno = 0;
    assert(statvfs("", &path_stats) == -1);
    assert(errno == ENOENT);

    // A descriptor that is not open names no file.
    errno = 0;
    assert(fstatvfs(-1, &fd_stats) == -1);
    assert(errno == EBADF);
    errno = 0;
    assert(fstatvfs(fd, &fd_stats) == -1);
    assert(errno == EBADF);

    errno = 0;
    fprintf(stderr, "passed\n");
}
