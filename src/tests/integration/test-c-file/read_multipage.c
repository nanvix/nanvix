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
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size of a page.
#define PAGE_LEN 4096

// Largest number of bytes that one read request transfers from a regular file of the local file
// system.
#define REQUEST_LEN (64 * 1024)

// Length of the local test file: several requests and pages, and a tail that ends inside a page.
#define FILE_LEN (3 * REQUEST_LEN + 2 * PAGE_LEN + 123)

// Length of the host test file: a host file transfers far fewer bytes per request.
#define HOSTFS_FILE_LEN (3 * PAGE_LEN + 123)

// Number of seconds after which a pipe read that waits for more data is killed by `SIGALRM`.
#define PIPE_READ_TIMEOUT 10

//==================================================================================================
// Global Variables
//==================================================================================================

// Buffer for file reads, larger than the test files.
static unsigned char file_buffer[FILE_LEN + 2 * PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

// Buffer for pipe reads, page aligned and larger than the data in the pipe.
static unsigned char pipe_buffer[4 * PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

//==================================================================================================
// Private Functions
//==================================================================================================

// Returns the byte at `offset` in the test data, which differs between consecutive pages.
static unsigned char pattern(size_t offset)
{
    return ((unsigned char)((offset % 251) + (offset / PAGE_LEN)));
}

// Asserts that `buffer` holds the `len` bytes of the test data that start at `offset`.
static void check_pattern(const unsigned char *buffer, size_t offset, size_t len)
{
    for (size_t i = 0; i < len; i++) {
        assert(buffer[i] == pattern(offset + i));
    }
}

// Writes all of `len` bytes to `fd`.
static void write_all(int fd, const unsigned char *data, size_t len)
{
    while (len > 0) {
        ssize_t written = write(fd, data, len);
        assert(written > 0);
        data += written;
        len -= (size_t)written;
    }
}

// Creates `path` with `len` bytes of the test data. If `other` is not `NULL`, it is created as
// well, and written in the middle of `path`, so that the clusters of `path` are not contiguous.
static void create_file(const char *path, const char *other, size_t len)
{
    for (size_t i = 0; i < len; i++) {
        file_buffer[i] = pattern(i);
    }

    int fd = open(path, O_CREAT | O_TRUNC | O_WRONLY, S_IRUSR | S_IWUSR);
    assert(fd != -1);
    if (other == NULL) {
        write_all(fd, file_buffer, len);
    } else {
        int other_fd = open(other, O_CREAT | O_TRUNC | O_WRONLY, S_IRUSR | S_IWUSR);
        assert(other_fd != -1);
        write_all(fd, file_buffer, len / 2);
        write_all(other_fd, file_buffer, PAGE_LEN);
        write_all(fd, file_buffer + len / 2, len - len / 2);
        assert(close(other_fd) == 0);
    }
    assert(close(fd) == 0);
}

// Checks that one read() returns every byte of the file at `path`, of `len` bytes, opened with
// `flags`, up to the end of the file or of the buffer. A loader reads a whole library this way.
static void check_file_reads(const char *path, int flags, size_t len)
{
    // An unaligned buffer that is larger than the file.
    unsigned char *buffer = file_buffer + 1;
    memset(file_buffer, 0, sizeof(file_buffer));

    int fd = open(path, flags);
    assert(fd != -1);
    assert(read(fd, buffer, len + PAGE_LEN) == (ssize_t)len);
    check_pattern(buffer, 0, len);
    assert(read(fd, buffer, PAGE_LEN) == 0);

    // A buffer that is smaller than the file is filled, and the next read returns the rest.
    size_t part = len / 2;
    assert(lseek(fd, 0, SEEK_SET) == 0);
    assert(read(fd, buffer, part) == (ssize_t)part);
    check_pattern(buffer, 0, part);
    assert(read(fd, buffer, len) == (ssize_t)(len - part));
    check_pattern(buffer, part, len - part);
    assert(close(fd) == 0);
}

// Checks that a read that fails after it transferred some bytes returns the bytes transferred.
static void check_partial_read(const char *path, size_t len)
{
    // The writable part of the buffer holds two whole read requests, and the rest is read-only, so
    // the third request fails.
    size_t writable = 2 * REQUEST_LEN;
    size_t mapped = len + PAGE_LEN - len % PAGE_LEN;
    unsigned char *buffer =
        mmap(NULL, mapped, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    assert(buffer != MAP_FAILED);
    assert(mprotect(buffer + writable, mapped - writable, PROT_READ) == 0);

    int fd = open(path, O_RDONLY);
    assert(fd != -1);
    ssize_t count = read(fd, buffer, len);
    assert((count > 0) && ((size_t)count <= writable));
    check_pattern(buffer, 0, (size_t)count);

    // The bytes that were not transferred are still in the file.
    assert(lseek(fd, 0, SEEK_CUR) == count);
    assert(close(fd) == 0);
    assert(munmap(buffer, mapped) == 0);
}

// Checks that one read() returns the `len` bytes that a pipe holds at once, with a larger buffer.
static void check_pipe_read(size_t len, bool nonblocking)
{
    int fds[2];
    assert(pipe(fds) == 0);
    if (nonblocking) {
        int flags = fcntl(fds[0], F_GETFL);
        assert(flags != -1);
        assert(fcntl(fds[0], F_SETFL, flags | O_NONBLOCK) == 0);
    }

    for (size_t i = 0; i < len; i++) {
        pipe_buffer[i] = pattern(i);
    }
    write_all(fds[1], pipe_buffer, len);
    memset(pipe_buffer, 0, sizeof(pipe_buffer));

    // A read that waits for more data is killed, so that the test fails instead of hanging.
    alarm(PIPE_READ_TIMEOUT);
    ssize_t count = read(fds[0], pipe_buffer, sizeof(pipe_buffer));
    alarm(0);
    assert(count == (ssize_t)len);
    check_pattern(pipe_buffer, 0, len);

    // The pipe is now empty, and no data was lost.
    if (nonblocking) {
        errno = 0;
        assert(read(fds[0], pipe_buffer, PAGE_LEN) == -1);
        assert(errno == EAGAIN);
    }

    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether one read() returns every byte of a regular file that fits in its buffer.
void test_read_multipage(void)
{
    fprintf(stderr, "testing read() of multiple pages ... ");

    const char *filename = "multipage.tmp";
    const char *other = "multipage-other.tmp";

    // A contiguous file is read in place when opened for reading only.
    create_file(filename, NULL, FILE_LEN);
    check_file_reads(filename, O_RDONLY, FILE_LEN);
    check_file_reads(filename, O_RDWR, FILE_LEN);
    check_partial_read(filename, FILE_LEN);
    assert(unlink(filename) == 0);

    // A fragmented file is read through its clusters.
    create_file(filename, other, FILE_LEN);
    check_file_reads(filename, O_RDONLY, FILE_LEN);
    assert(unlink(filename) == 0);
    assert(unlink(other) == 0);

    fprintf(stderr, "passed\n");
}

// Tests whether one read() returns every byte of a host file that fits in its buffer.
void test_read_multipage_hostfs(void)
{
    fprintf(stderr, "testing read() of multiple pages from a host file ... ");

    const char *filename = "multipage.tmp";

    create_file(filename, NULL, HOSTFS_FILE_LEN);
    check_file_reads(filename, O_RDONLY, HOSTFS_FILE_LEN);
    assert(unlink(filename) == 0);

    fprintf(stderr, "passed\n");
}

// Tests whether one read() returns whole pages that a pipe holds, without waiting for more data.
void test_read_pipe_pages(void)
{
    fprintf(stderr, "testing read() of whole pages from a pipe ... ");

    check_pipe_read(PAGE_LEN, false);
    check_pipe_read(2 * PAGE_LEN, false);
    check_pipe_read(PAGE_LEN, true);
    check_pipe_read(2 * PAGE_LEN, true);

    fprintf(stderr, "passed\n");
}
