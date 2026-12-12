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
#include <limits.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Maximum length for file content.
#define DATA_LEN_MAX 256

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can manipulate file offsets using lseek.
void test_lseek(void)
{
    fprintf(stderr, "testing lseek() ... ");

    const char *filename = "testfile.tmp";
    assert(strlen(filename) <= NAME_MAX);

    // Data to write using write.
    const char *data1 = "Hello ";
    const char *data2 = "Nanvix!";
    size_t data1_len = strlen(data1);
    size_t data2_len = strlen(data2);
    assert(data1_len + data2_len <= DATA_LEN_MAX);

    char buffer[DATA_LEN_MAX + 1];

    // Create and open a test file.
    int fd = open(filename, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);

    // Write data1 to the file.
    ssize_t bytes_written = write(fd, data1, data1_len);
    assert(bytes_written == (ssize_t)data1_len);

    // Use lseek to move the file offset to the end of data1.
    off_t offset = lseek(fd, 0, SEEK_END);
    assert(offset == (off_t)data1_len);

    // Write data2 at the current offset.
    bytes_written = write(fd, data2, data2_len);
    assert(bytes_written == (ssize_t)data2_len);

    // Use lseek to move the file offset back to the beginning.
    offset = lseek(fd, 0, SEEK_SET);
    assert(offset == 0);

    // Read the data back.
    ssize_t bytes_read = read(fd, buffer, data1_len + data2_len);
    assert(bytes_read == (ssize_t)(data1_len + data2_len));

    // Null-terminate the buffer and assert contents.
    buffer[bytes_read] = '\0';
    assert(strcmp(buffer, "Hello Nanvix!") == 0);

    // Close the file.
    assert(close(fd) == 0);

    // Remove the test file.
    assert(unlink(filename) == 0);

    fprintf(stderr, "passed\n");
}

// Tests whether lseek() fails with EOVERFLOW, leaving the file offset unchanged, when the
// resulting file offset would overflow.
void test_lseek_overflow(void)
{
    fprintf(stderr, "testing lseek() overflow ... ");

    const char *filename = "testfile_overflow.tmp";
    assert(strlen(filename) <= NAME_MAX);

    // Create a test file that is not empty, so that its end is past its start.
    const char *data = "Nanvix";
    size_t data_len = strlen(data);
    int fd = open(filename, O_CREAT | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    assert(write(fd, data, data_len) == (ssize_t)data_len);

    // Seek past the largest offset from the current offset.
    assert(lseek(fd, INT64_MAX, SEEK_SET) == INT64_MAX);
    errno = 0;
    assert(lseek(fd, 1, SEEK_CUR) == -1);
    assert(errno == EOVERFLOW);
    assert(lseek(fd, 0, SEEK_CUR) == INT64_MAX);

    // Seek past the largest offset from the end of the file.
    errno = 0;
    assert(lseek(fd, INT64_MAX, SEEK_END) == -1);
    assert(errno == EOVERFLOW);
    assert(lseek(fd, 0, SEEK_CUR) == INT64_MAX);

    assert(close(fd) == 0);
    assert(unlink(filename) == 0);

    fprintf(stderr, "passed\n");
}
