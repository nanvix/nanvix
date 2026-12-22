/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Configuration
//==================================================================================================

/* Must come first. */
#define _POSIX_C_SOURCE 200809 // pwrite()

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Name of the test file.
#define FILE_NAME "append.tmp"

// Bytes that the test file holds at the end of the test.
#define EXPECTED "YXcdefghij"

//==================================================================================================
// Private Functions
//==================================================================================================

// Writes `data` through `fd`, and expects the whole of it to be written.
static void write_all(int fd, const char *data)
{
    size_t len = strlen(data);
    assert(write(fd, data, len) == (ssize_t)len);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether every write() through a descriptor with O_APPEND appends, whatever its offset,
// after the bytes that the file held when it was opened, also through a duplicate and through a
// descriptor that a child inherits, whether pwrite() still writes at its offset, whether fcntl()
// reports, sets and clears O_APPEND, whether a write through a descriptor that is not open for
// writing fails with EBADF and leaves the offset unchanged, and whether descriptors opened
// separately append after each other's bytes.
void test_append(void)
{
    fprintf(stderr, "testing O_APPEND ... ");

    // The first write appends after the bytes of the file, rather than at offset 0.
    int fd = open(FILE_NAME, O_WRONLY | O_CREAT | O_TRUNC, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    write_all(fd, "abcd");
    assert(close(fd) == 0);
    fd = open(FILE_NAME, O_RDWR | O_APPEND);
    assert(fd != -1);
    write_all(fd, "ef");
    assert(lseek(fd, 0, SEEK_CUR) == 6);
    assert((fcntl(fd, F_GETFL) & O_APPEND) == O_APPEND);

    // A duplicate, which shares the open file description, appends wherever the offset is.
    int other = dup(fd);
    assert(other != -1);
    assert(lseek(other, 0, SEEK_SET) == 0);
    write_all(other, "g");
    assert(lseek(fd, 0, SEEK_CUR) == 7);

    // So does a child, through the descriptor that it inherits.
    pid_t pid = fork();
    assert(pid != -1);
    if (pid == 0) {
        assert(lseek(fd, 0, SEEK_SET) == 0);
        write_all(fd, "h");
        exit(0);
    }
    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(lseek(fd, 0, SEEK_CUR) == 8);

    // A positional write lands at its offset, and leaves the file offset unchanged, while the next
    // write still appends.
    assert(lseek(fd, 0, SEEK_SET) == 0);
    assert(pwrite(fd, "X", 1, 1) == 1);
    assert(lseek(fd, 0, SEEK_CUR) == 0);
    write_all(fd, "i");
    assert(lseek(fd, 0, SEEK_CUR) == 9);

    // Once F_SETFL clears O_APPEND, a write lands at the file offset, and appends again once
    // F_SETFL sets O_APPEND.
    assert(fcntl(other, F_SETFL, 0) == 0);
    assert((fcntl(fd, F_GETFL) & O_APPEND) == 0);
    assert(lseek(other, 0, SEEK_SET) == 0);
    write_all(other, "Y");
    assert(fcntl(other, F_SETFL, O_APPEND) == 0);
    assert((fcntl(fd, F_GETFL) & O_APPEND) == O_APPEND);
    write_all(other, "j");

    char buffer[sizeof(EXPECTED) + 1];
    assert(pread(fd, buffer, sizeof(buffer), 0) == (ssize_t)strlen(EXPECTED));
    assert(memcmp(buffer, EXPECTED, strlen(EXPECTED)) == 0);
    assert(close(other) == 0);
    assert(close(fd) == 0);

    // A write through a descriptor that is not open for writing fails with EBADF and leaves the
    // offset where it was, also through a duplicate, and both still read the file from there.
    fd = open(FILE_NAME, O_RDONLY | O_APPEND);
    assert(fd != -1);
    other = dup(fd);
    assert(other != -1);
    errno = 0;
    assert((write(fd, "Z", 1) == -1) && (errno == EBADF));
    assert(lseek(other, 0, SEEK_CUR) == 0);
    memset(buffer, 0, sizeof(buffer));
    assert(read(other, buffer, 2) == 2);
    errno = 0;
    assert((write(other, "Z", 1) == -1) && (errno == EBADF));
    assert(lseek(fd, 0, SEEK_CUR) == 2);
    assert(read(fd, buffer + 2, sizeof(buffer) - 2) == (ssize_t)strlen(EXPECTED) - 2);
    assert(memcmp(buffer, EXPECTED, strlen(EXPECTED)) == 0);
    assert(close(other) == 0);
    assert(close(fd) == 0);

    // So does one through a descriptor of an empty file, whose offset is past the end of the file.
    // An empty file is read through its file system, whereas one that holds bytes may be read in
    // place, which rejects every write right away.
    fd = open(FILE_NAME, O_WRONLY | O_TRUNC);
    assert(fd != -1);
    assert(close(fd) == 0);
    fd = open(FILE_NAME, O_RDONLY | O_APPEND);
    assert(fd != -1);
    other = dup(fd);
    assert(other != -1);
    assert(lseek(fd, 3, SEEK_SET) == 3);
    errno = 0;
    assert((write(fd, "Z", 1) == -1) && (errno == EBADF));
    assert(lseek(other, 0, SEEK_CUR) == 3);
    errno = 0;
    assert((write(other, "Z", 1) == -1) && (errno == EBADF));
    assert(lseek(fd, 0, SEEK_CUR) == 3);
    assert(read(fd, buffer, sizeof(buffer)) == 0);
    assert(lseek(fd, 0, SEEK_END) == 0);
    assert(close(other) == 0);
    assert(close(fd) == 0);

    // Descriptors opened separately see each other's bytes, past the end that they knew of, and
    // append after them.
    fd = open(FILE_NAME, O_RDWR | O_APPEND);
    other = open(FILE_NAME, O_RDWR | O_APPEND);
    assert(fd != -1 && other != -1);
    write_all(fd, "ab");
    write_all(other, "cd");
    write_all(fd, "ef");
    assert(pread(other, buffer, sizeof(buffer), 0) == 6 && memcmp(buffer, "abcdef", 6) == 0);
    assert(close(other) == 0);
    assert(close(fd) == 0);
    assert(unlink(FILE_NAME) == 0);

    fprintf(stderr, "passed\n");
}
