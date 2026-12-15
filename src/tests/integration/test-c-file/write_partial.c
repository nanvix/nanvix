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
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Size of a page.
#define PAGE_LEN 4096

// Byte of the data that fills the pipe.
#define FILL_BYTE 0x31

// Byte of the data of the partial write.
#define WRITE_BYTE 0xa7

//==================================================================================================
// Global Variables
//==================================================================================================

// Buffer of the partial write: two pages, more than the room left in the pipe.
static unsigned char write_buffer[2 * PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

// Buffer of the writes that fill the pipe and of the reads that drain it.
static unsigned char page_buffer[PAGE_LEN] __attribute__((aligned(PAGE_LEN)));

//==================================================================================================
// Private Functions
//==================================================================================================

// Sets `O_NONBLOCK` on `fd`.
static void set_nonblocking(int fd)
{
    int flags = fcntl(fd, F_GETFL);
    assert(flags != -1);
    assert(fcntl(fd, F_SETFL, flags | O_NONBLOCK) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether a write() of more bytes than a pipe that does not block has room for returns the
// number of bytes that the pipe accepted, and whether the next write() fails with `EAGAIN`.
void test_write_partial(void)
{
    fprintf(stderr, "testing write() of more bytes than a pipe has room for ... ");

    int fds[2];
    assert(pipe(fds) == 0);
    set_nonblocking(fds[0]);
    set_nonblocking(fds[1]);

    // Fill the pipe, which leaves less than a page of room, then free one page.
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
    assert(read(fds[0], page_buffer, sizeof(page_buffer)) == (ssize_t)sizeof(page_buffer));
    size_t kept = filled - sizeof(page_buffer);

    // A write of two pages fills the free page and returns the number of bytes that the pipe
    // accepted, instead of failing once the pipe is full.
    memset(write_buffer, WRITE_BYTE, sizeof(write_buffer));
    ssize_t written = write(fds[1], write_buffer, sizeof(write_buffer));
    assert((written >= PAGE_LEN) && (written < (ssize_t)sizeof(write_buffer)));

    // The pipe is full, so the write of the rest fails.
    errno = 0;
    assert(write(fds[1], write_buffer + written, sizeof(write_buffer) - (size_t)written) == -1);
    assert(errno == EAGAIN);

    // The pipe holds the bytes that it kept, followed by exactly the bytes that the write reported.
    size_t drained = 0;
    for (;;) {
        ssize_t count = read(fds[0], page_buffer, sizeof(page_buffer));
        if (count == -1) {
            assert(errno == EAGAIN);
            break;
        }
        assert(count > 0);
        for (ssize_t i = 0; i < count; i++) {
            assert(page_buffer[i] == ((drained < kept) ? FILL_BYTE : WRITE_BYTE));
            drained++;
        }
    }
    assert(drained == kept + (size_t)written);

    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);

    fprintf(stderr, "passed\n");
}
