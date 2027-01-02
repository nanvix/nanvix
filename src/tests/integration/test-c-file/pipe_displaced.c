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
#include <poll.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of seconds after which `SIGALRM` kills a call that never ends, which fails the suite.
#define CALL_TIMEOUT 30

// Number of microseconds that a thread gets to block in its call.
#define BLOCK_DELAY 200000

//==================================================================================================
// Global Variables
//==================================================================================================

// Pipe on which a call blocks. Its descriptor is closed, or replaced with the other end of the
// pipe, which the call may not use, so that a call that is too late to block fails, too.
static int fds[2];

// The call of another thread: a write() to the pipe, if `writes`, or a read() from it.
static struct {
    pthread_t thread;
    bool writes;
    size_t len;
    ssize_t result;
    int error;
} call;

// Data of the call, more than a pipe holds.
static unsigned char buffer[128 * 1024];

// Child that reads from the pipe, too.
static pid_t reading_child;

//==================================================================================================
// Private Functions
//==================================================================================================

// Makes the call, and records its outcome.
static void *run_call(void *arg)
{
    (void)arg;
    call.result = call.writes ? write(fds[1], buffer, call.len) : read(fds[0], buffer, call.len);
    call.error = errno;
    return (NULL);
}

// Starts a thread that reads or writes `len` bytes, and gives it time to block.
static void start_call(bool writes, size_t len)
{
    call.writes = writes;
    call.len = len;
    assert(pthread_create(&call.thread, NULL, run_call, NULL) == 0);
    assert(usleep(BLOCK_DELAY) == 0);
}

// Waits for the call to end, and returns its result. It may only fail with `EBADF`.
static ssize_t end_call(void)
{
    assert(pthread_join(call.thread, NULL) == 0);
    assert((call.result != -1) || (call.error == EBADF));
    return (call.result);
}

// Tests that a read that blocks on the only read end of a pipe fails once its descriptor is closed
// or replaced, although the write end stays open.
static void test_reads(void)
{
    assert(pipe(fds) == 0);
    start_call(false, 1);
    assert(close(fds[0]) == 0);
    assert(end_call() == -1);
    assert(close(fds[1]) == 0);

    assert(pipe(fds) == 0);
    start_call(false, 1);
    assert(dup2(fds[1], fds[0]) == fds[0]);
    assert(end_call() == -1);
    assert(close(fds[0]) == 0);
    assert(close(fds[1]) == 0);
}

// Tests that a write that blocks once it filled the pipe returns how much it wrote when its
// descriptor is replaced, and that one that wrote nothing fails when its descriptor is closed.
static void test_writes(void)
{
    assert(pipe(fds) == 0);
    int duplicate = dup(fds[1]);
    assert(duplicate != -1);

    // The write goes on until the pipe has no room.
    start_call(true, sizeof(buffer));
    struct pollfd room = {.fd = duplicate, .events = POLLOUT};
    while (poll(&room, 1, 0) == 1) {
        assert(usleep(BLOCK_DELAY) == 0);
    }
    assert(dup3(fds[0], fds[1], O_CLOEXEC) == fds[1]);
    ssize_t written = end_call();
    assert((written > 0) && (written < (ssize_t)sizeof(buffer)));

    assert(dup2(duplicate, fds[1]) == fds[1]);
    start_call(true, 1);
    assert(close(fds[1]) == 0);
    assert(end_call() == -1);

    // The pipe holds what the first write wrote, and nothing else.
    assert(close(duplicate) == 0);
    ssize_t count;
    while ((count = read(fds[0], buffer, sizeof(buffer))) > 0) {
        written -= count;
    }
    assert((count == 0) && (written == 0));
    assert(close(fds[0]) == 0);
}

// Closes the descriptor of the read that the signal interrupted, and waits for the child to read.
static void close_interrupted(int signum)
{
    (void)signum;
    int status = 0;
    assert(close(fds[0]) == 0);
    assert(write(fds[1], "x", 1) == 1);
    assert(waitpid(reading_child, &status, 0) == reading_child);
    assert(WIFEXITED(status) && (WEXITSTATUS(status) == 0));
}

// Tests that a read fails if the handler of a signal that interrupts it closes its descriptor, and
// that it holds up no read of a child, which has a descriptor of its own, while the handler runs.
static void test_interrupted_read(void)
{
    struct sigaction action = {.sa_handler = close_interrupted, .sa_flags = SA_RESTART};
    struct sigaction previous;
    assert(sigaction(SIGUSR1, &action, &previous) == 0);
    assert(pipe(fds) == 0);
    reading_child = fork();
    assert(reading_child != -1);
    if (reading_child == 0) {
        _exit((read(fds[0], buffer, 1) == 1) ? 0 : 1);
    }
    start_call(false, 1);
    assert(pthread_kill(call.thread, SIGUSR1) == 0);
    assert(end_call() == -1);
    assert(close(fds[1]) == 0);
    assert(sigaction(SIGUSR1, &previous, NULL) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests that a read or a write that blocks on a pipe ends once its descriptor is closed or
// replaced, and does not hold up those through other descriptors.
void test_pipe_displaced(void)
{
    fprintf(stderr, "testing blocked pipe calls whose descriptor is displaced ... ");

    alarm(CALL_TIMEOUT);
    test_reads();
    test_writes();
    test_interrupted_read();
    alarm(0);

    fprintf(stderr, "passed\n");
}
