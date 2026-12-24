/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <pthread.h>
#include <signal.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/wait.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Microseconds that a thread waits before it writes, so that the initial thread exits first.
#define OUTLIVE_DELAY_US 100000

//==================================================================================================
// Global Variables
//==================================================================================================

// Fully buffered stream of a child, whose bytes reach the parent only once the stream is flushed.
static FILE *stream = NULL;

//==================================================================================================
// Private Functions
//==================================================================================================

// Handler that atexit() registered in a child, which checks that the signals of the exiting thread
// are not blocked, and writes to the stream before it is flushed.
static void write_at_exit(void)
{
    sigset_t blocked;
    assert(pthread_sigmask(SIG_BLOCK, NULL, &blocked) == 0);
    assert(sigismember(&blocked, SIGUSR1) == 0);
    assert(fputs("+atexit", stream) >= 0);
}

// Start routine of a thread that outlives the initial thread of a child, and exits the child by
// returning from it.
static void *outlive(void *arg)
{
    (void)arg;
    assert(usleep(OUTLIVE_DELAY_US) == 0);
    assert(fputs("+thread", stream) >= 0);
    return (NULL);
}

// Start routine of a thread that a handler of atexit() creates while the last thread of a child
// exits the child.
static void *help_at_exit(void *arg)
{
    (void)arg;
    assert(fputs("+helper", stream) >= 0);
    return (NULL);
}

// Handler that atexit() registered in a child, which creates a thread and joins it, so that the
// thread exits while the child exits, then writes to the stream before it is flushed.
static void join_at_exit(void)
{
    pthread_t thread;
    assert(pthread_create(&thread, NULL, help_at_exit, NULL) == 0);
    assert(pthread_join(thread, NULL) == 0);
    assert(fputs("+joined", stream) >= 0);
}

// Handler of SIGUSR1 in a child, which ends the calling thread.
static void end_thread(int signum)
{
    (void)signum;
    pthread_exit(NULL);
}

// Handler that atexit() registered in a child, which ends the thread that exits the child from the
// handler of a signal that it unblocks, so that the thread exits the child again from there.
static void signal_at_exit(void)
{
    sigset_t set;
    assert(sigemptyset(&set) == 0);
    assert(sigaddset(&set, SIGUSR1) == 0);
    assert(pthread_sigmask(SIG_BLOCK, &set, NULL) == 0);
    assert(fputs("+signal", stream) >= 0);
    assert(raise(SIGUSR1) == 0);
    // The pending signal is delivered before pthread_sigmask() returns, and its handler never does.
    assert(pthread_sigmask(SIG_UNBLOCK, &set, NULL) == 0);
    assert(fputs("+unreached", stream) >= 0);
}

// Handler that atexit() registered in a child before signal_at_exit(), which runs once the thread
// that exits the child exits it again.
static void write_late(void)
{
    assert(fputs("+late", stream) >= 0);
}

// Registers write_at_exit() with atexit().
static void register_write(void)
{
    assert(atexit(write_at_exit) == 0);
}

// Registers join_at_exit() with atexit().
static void register_join(void)
{
    assert(atexit(join_at_exit) == 0);
}

// Has SIGUSR1 end the thread that it is delivered to, and registers write_late() and then
// signal_at_exit() with atexit(), which runs them in the reverse order.
static void register_signal(void)
{
    struct sigaction action = {0};
    action.sa_handler = end_thread;
    assert(sigemptyset(&action.sa_mask) == 0);
    assert(sigaction(SIGUSR1, &action, NULL) == 0);
    assert(atexit(write_late) == 0);
    assert(atexit(signal_at_exit) == 0);
}

// Runs in a child that writes to the write end `fd` of a pipe through a fully buffered stream,
// registers its handlers of atexit() with `setup`, and exits its initial thread with
// pthread_exit(), after it starts a thread that exits last if `outlived` is set.
static void run_child(int fd, bool outlived, void (*setup)(void))
{
    stream = fdopen(fd, "w");
    assert(stream != NULL);
    assert(setvbuf(stream, NULL, _IOFBF, BUFSIZ) == 0);
    assert(fputs("main", stream) >= 0);
    setup();
    if (outlived) {
        pthread_t thread;
        assert(pthread_create(&thread, NULL, outlive, NULL) == 0);
        assert(pthread_detach(thread) == 0);
    }
    pthread_exit(NULL);
}

// Forks a child that registers its handlers of atexit() with `setup` and exits with its last
// thread, and checks that the child exits with status zero, once the handlers ran and its stream
// was flushed, which sends `expected`.
static void check_last_thread_exit(bool outlived, void (*setup)(void), const char *expected)
{
    int fds[2];
    assert(pipe(fds) == 0);
    pid_t pid = fork();
    assert(pid != -1);
    if (pid == 0) {
        assert(close(fds[0]) == 0);
        run_child(fds[1], outlived, setup);
    }

    assert(close(fds[1]) == 0);
    int status = -1;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);

    char buffer[64];
    size_t total = 0;
    ssize_t count = 0;
    while ((count = read(fds[0], buffer + total, sizeof(buffer) - total)) > 0) {
        total += (size_t)count;
    }
    assert(count == 0);
    assert(total == strlen(expected) && memcmp(buffer, expected, total) == 0);
    assert(close(fds[0]) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether a process exits as if it called exit(0) when its last thread exits: with
// pthread_exit() from its initial thread, and by returning from the start routine of a thread that
// outlives the initial thread. A thread that a handler of atexit() creates and joins meanwhile
// must not exit the process again before the handler returns, while the thread that exits the
// process still exits it, also if a signal handler ends that thread while the handlers of atexit()
// run: the handlers that remain then run, and the stream is flushed.
void test_pthread_exit_last(void)
{
    fprintf(stderr, "testing the exit of the last thread ... ");

    check_last_thread_exit(false, register_write, "main+atexit");
    check_last_thread_exit(true, register_write, "main+thread+atexit");
    check_last_thread_exit(false, register_join, "main+helper+joined");
    check_last_thread_exit(false, register_signal, "main+signal+late");

    fprintf(stderr, "passed\n");
}
