/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200809 // AT_FDCWD

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can truncate a file descriptor.
void test_ftruncate(void)
{
    fprintf(stderr, "testing ftruncate() ... ");

    const size_t SIZE = 1024;

    const char *filename = "testfile.tmp";
    assert(strlen(filename) <= NAME_MAX);

    // Create a test file.
    int fd = open(filename, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);

    assert(ftruncate(fd, SIZE) == 0);

    // Get file size and assert result.
    struct stat st = {0};
    assert(fstat(fd, &st) == 0);
    assert(st.st_size == SIZE);

    // Close and remove the test file.
    assert(close(fd) == 0);
    assert(unlinkat(AT_FDCWD, filename, 0) == 0);

    fprintf(stderr, "passed\n");
}

// Tests whether ftruncate() fails with EINVAL for a negative length, and with EFBIG for a length
// past the largest size of a file, leaving the file unchanged.
void test_ftruncate_invalid_length(void)
{
    fprintf(stderr, "testing ftruncate() invalid length ... ");

    const char *filename = "testfile.tmp";
    assert(strlen(filename) <= NAME_MAX);

    // Create a test file that is not empty.
    const char *data = "Nanvix";
    const size_t data_len = strlen(data);
    int fd = open(filename, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(write(fd, data, data_len) == (ssize_t)data_len);

    errno = 0;
    assert(ftruncate(fd, -1) == -1);
    assert(errno == EINVAL);

    // A file of a local (FAT) file system holds at most UINT32_MAX bytes.
    errno = 0;
    assert(ftruncate(fd, (off_t)UINT32_MAX + 1) == -1);
    assert(errno == EFBIG);

    // Verify that the failed calls left the file size unchanged.
    struct stat st = {0};
    assert(fstat(fd, &st) == 0);
    assert(st.st_size == (off_t)data_len);

    // Close and remove the test file.
    assert(close(fd) == 0);
    assert(unlinkat(AT_FDCWD, filename, 0) == 0);

    fprintf(stderr, "passed\n");
}
