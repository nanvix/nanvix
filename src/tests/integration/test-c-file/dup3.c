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
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Scratch file of the test.
#define DUP3_FILE "dup3-file"

// A flag of open() that dup3() does not accept.
#define UNSUPPORTED_DUP3_FLAG O_NONBLOCK

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests that dup3() sets exactly the requested descriptor flags on the new descriptor, that a forked
// child does not inherit a descriptor duplicated with O_CLOFORK, and that dup3() fails with EINVAL
// when both descriptors are equal or a flag is not supported.
void test_dup3(void)
{
    fprintf(stderr, "testing dup3() ... ");
    int fd = open(DUP3_FILE, O_CREAT | O_TRUNC | O_RDWR, S_IRUSR | S_IWUSR);
    assert(fd >= 0);

    // The new descriptor has the flags that dup3() requests, whatever the flags of the descriptor
    // that it replaces, and it shares the open file description of the old one.
    int target = open(DUP3_FILE, O_RDONLY | O_CLOEXEC | O_CLOFORK);
    assert(target >= 0);
    const int flags[] = {0, O_CLOEXEC, O_CLOFORK, O_CLOEXEC | O_CLOFORK};
    const int fd_flags[] = {0, FD_CLOEXEC, FD_CLOFORK, FD_CLOEXEC | FD_CLOFORK};
    for (unsigned int i = 0; i < sizeof(flags) / sizeof(flags[0]); i++) {
        assert(dup3(fd, target, flags[i]) == target);
        assert(fcntl(target, F_GETFD) == fd_flags[i]);
        assert(fcntl(fd, F_GETFD) == 0);
    }
    assert(write(fd, "dup3", 4) == 4);
    assert(lseek(target, 0, SEEK_CUR) == 4);

    // A forked child inherits a descriptor duplicated with O_CLOEXEC, but not one duplicated with
    // O_CLOFORK, which the parent keeps.
    int cloexec = dup(fd);
    assert(cloexec >= 0);
    assert(dup3(fd, cloexec, O_CLOEXEC) == cloexec);
    assert(dup3(fd, target, O_CLOFORK) == target);
    pid_t child = fork();
    assert(child >= 0);
    if (child == 0) {
        assert(fcntl(fd, F_GETFD) == 0);
        assert(fcntl(cloexec, F_GETFD) == FD_CLOEXEC);
        errno = 0;
        assert(fcntl(target, F_GETFD) == -1);
        assert(errno == EBADF);
        _exit(0);
    }
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == 0);
    assert(fcntl(target, F_GETFD) == FD_CLOFORK);

    // Equal descriptors and other flags fail with EINVAL, and leave the descriptors unchanged.
    errno = 0;
    assert(dup3(target, target, 0) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(dup3(target, target, O_CLOEXEC) == -1);
    assert(errno == EINVAL);
    errno = 0;
    assert(dup3(fd, cloexec, UNSUPPORTED_DUP3_FLAG) == -1);
    assert(errno == EINVAL);
    assert(fcntl(target, F_GETFD) == FD_CLOFORK);
    assert(fcntl(cloexec, F_GETFD) == FD_CLOEXEC);

    // A descriptor that is not open, or out of range, fails with EBADF.
    assert(close(cloexec) == 0);
    errno = 0;
    assert(dup3(cloexec, target, 0) == -1);
    assert(errno == EBADF);
    assert(fcntl(target, F_GETFD) == FD_CLOFORK);
    errno = 0;
    assert(dup3(fd, -1, 0) == -1);
    assert(errno == EBADF);

    assert(close(target) == 0);
    assert(close(fd) == 0);
    assert(unlink(DUP3_FILE) == 0);
    fprintf(stderr, "passed\n");
}
