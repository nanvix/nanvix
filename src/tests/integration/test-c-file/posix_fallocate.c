/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200112L // posix_fadvise()

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can use posix_fallocate on a file, and whether it fails invalid ranges.
void test_posix_fallocate(void)
{
    fprintf(stderr, "testing posix_fallocate() ... ");

    const char *filename = "testfile.tmp";
    const off_t file_length = 1024;

    // Create and open a test file.
    int fd = open(filename, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);

    // Allocate space for the file.
    int ret = posix_fallocate(fd, 0, file_length);
    assert(ret == 0);

    // Verify the file size.
    off_t file_size = lseek(fd, 0, SEEK_END);
    assert(file_size == file_length);

    // Fail ranges with a negative offset or a length that is not positive, and ranges that end
    // past the largest offset. posix_fallocate() returns the error instead of setting errno.
    assert(posix_fallocate(fd, -1, 1) == EINVAL);
    assert(posix_fallocate(fd, 0, 0) == EINVAL);
    assert(posix_fallocate(fd, 0, -1) == EINVAL);
    assert(posix_fallocate(fd, INT64_MAX, 1) == EFBIG);

    // Fail ranges that end at 4 GiB, past the largest size of a file of a local (FAT) file system,
    // which is UINT32_MAX bytes, whether the length or only the end of the range does not fit in
    // 32 bits.
    assert(posix_fallocate(fd, 0, (off_t)UINT32_MAX + 1) == EFBIG);
    assert(posix_fallocate(fd, 1, (off_t)UINT32_MAX) == EFBIG);

    // Verify that the failed requests left the file size unchanged.
    assert(lseek(fd, 0, SEEK_END) == file_length);

    // Close the file.
    assert(close(fd) == 0);

    // Remove the test file.
    assert(unlink(filename) == 0);

    fprintf(stderr, "passed\n");
}
