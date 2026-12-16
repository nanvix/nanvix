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
#include <sys/uio.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size of a page.
#define PAGE_LEN 4096

// Room that the tests leave in a full pipe: more than one page and less than two, so that a write
// of two pages is short.
#define ROOM_LEN (PAGE_LEN + PAGE_LEN / 2)

// Length of a small buffer, which fits in the room that a short write of two pages leaves.
#define SMALL_LEN 100

// Number of seconds after which a read that waits for more data is killed by `SIGALRM`.
#define READ_TIMEOUT 10

// Byte of the data that fills a pipe.
#define FILL_BYTE 0x31

// Byte of the data of the first buffer of a vector.
#define FIRST_BYTE 0xa7

// Byte of the data of the second buffer of a vector.
#define SECOND_BYTE 0x5c

//==================================================================================================
// Global Variables
//==================================================================================================

// First buffer of a vector: two pages.
static unsigned char first_buffer[2 * PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

// Second buffer of a vector: one page.
static unsigned char second_buffer[PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

// Buffer of the writes that fill a pipe and of the reads that drain it.
static unsigned char page_buffer[PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

//==================================================================================================
// Private Functions
//==================================================================================================

// Opens a pipe whose write end does not block, and whose read end does not block if `nonblocking`
// is set.
static void open_pipe(int fds[2], bool nonblocking)
{
    assert(pipe(fds) == 0);
    for (int i = (nonblocking ? 0 : 1); i < 2; i++) {
        int flags = fcntl(fds[i], F_GETFL);
        assert(flags != -1);
        assert(fcntl(fds[i], F_SETFL, flags | O_NONBLOCK) == 0);
    }
}

// Closes the pipe whose ends are `fds`.
static void close_pipe(const int fds[2])
{
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
}

// Fills the pipe whose ends are `fds`, which do not block, then frees `ROOM_LEN` bytes of it.
// Returns the number of bytes that the pipe still holds.
static size_t leave_room(const int fds[2])
{
    memset(page_buffer, FILL_BYTE, sizeof(page_buffer));
    size_t filled = 0;
    for (;;) {
        ssize_t count = write(fds[1], page_buffer, sizeof(page_buffer));
        if (count == -1) {
            assert(errno == EAGAIN);
            break;
        }
        assert(count == (ssize_t)sizeof(page_buffer));
        filled += (size_t)count;
    }
    assert(filled >= ROOM_LEN);

    size_t freed = 0;
    while (freed < ROOM_LEN) {
        size_t len = ROOM_LEN - freed;
        ssize_t count = read(fds[0], page_buffer, (len < PAGE_LEN) ? len : PAGE_LEN);
        assert(count > 0);
        freed += (size_t)count;
    }
    return (filled - ROOM_LEN);
}

// Returns the byte at `offset` in the concatenation of the `count` buffers of `vector`.
static unsigned char vector_byte(const struct iovec *vector, int count, size_t offset)
{
    for (int i = 0; i < count; i++) {
        if (offset < vector[i].iov_len) {
            return (((const unsigned char *)vector[i].iov_base)[offset]);
        }
        offset -= vector[i].iov_len;
    }
    assert(false);
    return (0);
}

// Drains the pipe whose read end is `fd`, which does not block. Checks that the pipe holds the
// `kept` bytes that filled it, followed by exactly the first `written` bytes of the concatenation of
// the `count` buffers of `vector`, without a gap.
static void check_pipe(int fd, size_t kept, const struct iovec *vector, int count, size_t written)
{
    size_t drained = 0;
    for (;;) {
        ssize_t n = read(fd, page_buffer, sizeof(page_buffer));
        if (n == -1) {
            assert(errno == EAGAIN);
            break;
        }
        assert(n > 0);
        for (ssize_t i = 0; i < n; i++, drained++) {
            assert(drained < kept + written);
            unsigned char expected =
                (drained < kept) ? FILL_BYTE : vector_byte(vector, count, drained - kept);
            assert(page_buffer[i] == expected);
        }
    }
    assert(drained == kept + written);
}

// Writes a vector with a first buffer of `first_len` bytes and a second buffer of `second_len`
// bytes, more than the room left in a pipe that does not block. Checks that writev() returns the
// number of bytes that the pipe accepted, and that the pipe holds exactly these bytes of the vector.
static void check_writev(size_t first_len, size_t second_len)
{
    int fds[2];
    open_pipe(fds, true);
    size_t kept = leave_room(fds);

    memset(first_buffer, FIRST_BYTE, sizeof(first_buffer));
    memset(second_buffer, SECOND_BYTE, sizeof(second_buffer));
    struct iovec vector[2] = {
        {.iov_base = first_buffer, .iov_len = first_len},
        {.iov_base = second_buffer, .iov_len = second_len},
    };
    ssize_t written = writev(fds[1], vector, 2);
    assert((written >= PAGE_LEN) && (written <= ROOM_LEN));
    check_pipe(fds[0], kept, vector, 2, (size_t)written);

    close_pipe(fds);
}

// Reads a vector of two buffers of a page from a pipe that holds `len` bytes, at most a page, from a
// read end that does not block if `nonblocking` is set. Checks that readv() returns these bytes at
// once, in the first buffer.
static void check_readv(size_t len, bool nonblocking)
{
    int fds[2];
    open_pipe(fds, nonblocking);
    memset(page_buffer, FILL_BYTE, len);
    assert(write(fds[1], page_buffer, len) == (ssize_t)len);

    memset(first_buffer, 0, sizeof(first_buffer));
    memset(second_buffer, 0, sizeof(second_buffer));
    struct iovec vector[2] = {
        {.iov_base = first_buffer, .iov_len = PAGE_LEN},
        {.iov_base = second_buffer, .iov_len = PAGE_LEN},
    };

    // A read that waits for more data is killed, so that the test fails instead of hanging.
    alarm(READ_TIMEOUT);
    ssize_t count = readv(fds[0], vector, 2);
    alarm(0);
    assert(count == (ssize_t)len);
    for (size_t i = 0; i < len; i++) {
        assert(first_buffer[i] == FILL_BYTE);
    }
    assert(second_buffer[0] == 0);

    close_pipe(fds);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether a writev() of more bytes than a pipe that does not block has room for returns the
// number of bytes that the pipe accepted, and writes no byte of a buffer after a short one.
void test_writev_partial(void)
{
    fprintf(stderr, "testing writev() of more bytes than a pipe has room for ... ");

    // The first buffer does not fit: the small second buffer, which would, must not follow the part
    // of the first buffer that was written.
    check_writev(2 * PAGE_LEN, SMALL_LEN);

    // The first buffer fits and the second does not: the write returns the bytes of the first one.
    check_writev(PAGE_LEN, PAGE_LEN);

    fprintf(stderr, "passed\n");
}

// Tests whether a readv() of more bytes than a pipe holds returns the bytes that the pipe held, at
// once, without reading into a buffer after a short one.
void test_readv_partial(void)
{
    fprintf(stderr, "testing readv() of more bytes than a pipe holds ... ");

    check_readv(SMALL_LEN, true);
    check_readv(PAGE_LEN, true);
    check_readv(SMALL_LEN, false);

    fprintf(stderr, "passed\n");
}
