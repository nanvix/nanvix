/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// A flag of open() that pipe2() does not accept.
#define UNSUPPORTED_PIPE_FLAG O_APPEND

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests that pipe2() sets the requested flags on both ends of a new pipe, that a forked child does
// not inherit the ends of a pipe created with O_CLOFORK, and that pipe2() rejects other flags.
void test_pipe2(void)
{
    fprintf(stderr, "testing pipe2() ... ");

    // Each combination of flags sets exactly the requested flags on both ends.
    const int flags[] = {0, O_CLOEXEC, O_CLOFORK, O_NONBLOCK, O_CLOEXEC | O_CLOFORK | O_NONBLOCK};
    for (unsigned int i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        int fds[2] = {-1, -1};
        assert(pipe2(fds, flags[i]) == 0);
        const int fd_flags = ((flags[i] & O_CLOEXEC) ? FD_CLOEXEC : 0) |
                             ((flags[i] & O_CLOFORK) ? FD_CLOFORK : 0);
        for (int end = 0; end < 2; end++) {
            assert(fcntl(fds[end], F_GETFD) == fd_flags);
            assert((fcntl(fds[end], F_GETFL) & O_NONBLOCK) == (flags[i] & O_NONBLOCK));
        }
        assert(close(fds[0]) == 0);
        assert(close(fds[1]) == 0);
    }

    // O_NONBLOCK takes effect: a read of an empty pipe fails at once with EAGAIN.
    int nonblocking[2] = {-1, -1};
    assert(pipe2(nonblocking, O_NONBLOCK) == 0);
    char byte = 0;
    errno = 0;
    assert(read(nonblocking[0], &byte, 1) == -1);
    assert(errno == EAGAIN);
    assert(close(nonblocking[0]) == 0);
    assert(close(nonblocking[1]) == 0);

    // A forked child inherits the ends of a close-on-exec pipe, but not those of a close-on-fork
    // pipe, which the parent keeps.
    int cloexec[2] = {-1, -1};
    int clofork[2] = {-1, -1};
    assert(pipe2(cloexec, O_CLOEXEC) == 0);
    assert(pipe2(clofork, O_CLOFORK) == 0);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        for (int end = 0; end < 2; end++) {
            assert(fcntl(cloexec[end], F_GETFD) == FD_CLOEXEC);
            errno = 0;
            assert(fcntl(clofork[end], F_GETFD) == -1);
            assert(errno == EBADF);
        }
        _exit(0);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == 0);
    assert(write(clofork[1], "p", 1) == 1);
    assert(read(clofork[0], &byte, 1) == 1);
    assert(byte == 'p');
    for (int end = 0; end < 2; end++) {
        assert(close(cloexec[end]) == 0);
        assert(close(clofork[end]) == 0);
    }

    // Another flag fails with EINVAL, and leaves the array unmodified.
    int fds[2] = {-1, -1};
    errno = 0;
    assert(pipe2(fds, UNSUPPORTED_PIPE_FLAG) == -1);
    assert(errno == EINVAL);
    assert((fds[0] == -1) && (fds[1] == -1));

    fprintf(stderr, "passed\n");
}
