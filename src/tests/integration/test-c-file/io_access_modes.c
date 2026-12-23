/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200809 // pread() and pwrite()

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Name of the test file.
#define FILE_NAME "io-access-modes.tmp"

// Size of the buffers of the reads.
#define BUFFER_SIZE 8

// Offsets at which the I/O starts: within the file, at its end, and past it.
static const off_t OFFSETS[] = {0, 2, 4, 10};

//==================================================================================================
// Private Functions
//==================================================================================================

// Asserts that read(), readv() and pread() through @p fd, which is not open for reading, fail with
// EBADF wherever they start, and leave the offset of @p fd unchanged.
static void expect_reads_fail(int fd)
{
    char buffer[BUFFER_SIZE];
    struct iovec iov = {.iov_base = buffer, .iov_len = sizeof(buffer)};
    for (size_t i = 0; i < sizeof(OFFSETS) / sizeof(OFFSETS[0]); i++) {
        assert(lseek(fd, OFFSETS[i], SEEK_SET) == OFFSETS[i]);
        errno = 0;
        assert((read(fd, buffer, sizeof(buffer)) == -1) && (errno == EBADF));
        errno = 0;
        assert((readv(fd, &iov, 1) == -1) && (errno == EBADF));
        errno = 0;
        assert((pread(fd, buffer, sizeof(buffer), OFFSETS[i]) == -1) && (errno == EBADF));
        assert(lseek(fd, 0, SEEK_CUR) == OFFSETS[i]);
    }
}

// Asserts that write(), writev() and pwrite() through @p fd, which is not open for writing, fail
// with EBADF wherever they start, and leave the offset of @p fd unchanged.
static void expect_writes_fail(int fd)
{
    char byte = 'x';
    struct iovec iov = {.iov_base = &byte, .iov_len = 1};
    for (size_t i = 0; i < sizeof(OFFSETS) / sizeof(OFFSETS[0]); i++) {
        assert(lseek(fd, OFFSETS[i], SEEK_SET) == OFFSETS[i]);
        errno = 0;
        assert((write(fd, &byte, 1) == -1) && (errno == EBADF));
        errno = 0;
        assert((writev(fd, &iov, 1) == -1) && (errno == EBADF));
        errno = 0;
        assert((pwrite(fd, &byte, 1, OFFSETS[i]) == -1) && (errno == EBADF));
        assert(lseek(fd, 0, SEEK_CUR) == OFFSETS[i]);
    }
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether read(), readv() and pread() through a descriptor that is not open for reading, and
// write(), writev() and pwrite() through one that is not open for writing, fail with EBADF, also at
// and past the end of the file and through a duplicate, and change neither the file nor the offset.
// A file that holds bytes may be read in place, and an empty one is read through its file system.
void test_io_access_modes(void)
{
    fprintf(stderr, "testing I/O that the access mode does not permit ... ");

    const char *contents[] = {"abcd", ""};
    for (size_t i = 0; i < sizeof(contents) / sizeof(contents[0]); i++) {
        size_t length = strlen(contents[i]);
        int fd = open(FILE_NAME, O_WRONLY | O_CREAT | O_TRUNC, S_IRUSR | S_IWUSR);
        assert(fd != -1);
        if (length > 0) {
            assert(write(fd, contents[i], length) == (ssize_t)length);
        }
        int other = dup(fd);
        assert(other != -1);
        expect_reads_fail(fd);
        expect_reads_fail(other);
        assert(close(other) == 0);
        assert(close(fd) == 0);

        fd = open(FILE_NAME, O_RDONLY);
        assert(fd != -1);
        other = dup(fd);
        assert(other != -1);
        expect_writes_fail(fd);
        expect_writes_fail(other);

        // The file is as it was.
        struct stat st = {0};
        assert((fstat(fd, &st) == 0) && (st.st_size == (off_t)length));
        char buffer[BUFFER_SIZE] = {0};
        assert(pread(fd, buffer, sizeof(buffer), 0) == (ssize_t)length);
        assert(memcmp(buffer, contents[i], length) == 0);
        assert(close(other) == 0);
        assert(close(fd) == 0);
    }
    assert(unlink(FILE_NAME) == 0);

    fprintf(stderr, "passed\n");
}
