/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include <assert.h>
#include <errno.h>
#include <pthread.h>
#include <stdio.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Private Functions
//==================================================================================================

// Results observed by the child thread.
struct child_result
{
    clockid_t main_clock_id;
    int main_clock_errno;
    int own_clock_ok;
};

// Child thread: checks that the clock of the main thread does not resolve to its own clock.
static void *child(void *arg)
{
    struct child_result *result = (struct child_result *)arg;

    struct timespec ts = {0};
    errno = 0;
    if (clock_gettime(result->main_clock_id, &ts) == -1)
    {
        result->main_clock_errno = errno;
    }

    clockid_t clock_id = 0;
    result->own_clock_ok = (pthread_getcpuclockid(pthread_self(), &clock_id) == 0) &&
                           (clock_id != result->main_clock_id) &&
                           (clock_gettime(clock_id, &ts) == 0);

    return (NULL);
}

// Checks that the CPU-time clock of a process does not resolve to the clock of its forked child.
static void test_fork(void)
{
    clockid_t parent_clock_id = 0;
    assert(clock_getcpuclockid(0, &parent_clock_id) == 0);
    struct timespec ts = {0};
    assert(clock_gettime(parent_clock_id, &ts) == 0);

    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0)
    {
        errno = 0;
        int rejected = (clock_gettime(parent_clock_id, &ts) == -1) && (errno == EINVAL);
        clockid_t child_clock_id = 0;
        int distinct = (clock_getcpuclockid(0, &child_clock_id) == 0) &&
                       (child_clock_id != parent_clock_id) &&
                       (clock_gettime(child_clock_id, &ts) == 0);
        _exit((rejected && distinct) ? 0 : 1);
    }

    int status = 0;
    assert(waitpid(pid, &status, 0) == pid);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == 0);
}

// Thread that forks: checks that the forked child does not inherit the clock of this thread.
static void *forking_thread(void *arg)
{
    int *ok = (int *)arg;

    clockid_t parent_clock_id = 0;
    struct timespec ts = {0};
    if ((pthread_getcpuclockid(pthread_self(), &parent_clock_id) != 0) ||
        (clock_gettime(parent_clock_id, &ts) != 0))
    {
        return (NULL);
    }

    pid_t pid = fork();
    if (pid == 0)
    {
        errno = 0;
        int rejected = (clock_gettime(parent_clock_id, &ts) == -1) && (errno == EINVAL);
        clockid_t child_clock_id = 0;
        int distinct = (pthread_getcpuclockid(pthread_self(), &child_clock_id) == 0) &&
                       (child_clock_id != parent_clock_id) &&
                       (clock_gettime(child_clock_id, &ts) == 0);
        _exit((rejected && distinct) ? 0 : 1);
    }

    int status = 0;
    *ok = (pid > 0) && (waitpid(pid, &status, 0) == pid) && WIFEXITED(status) &&
          (WEXITSTATUS(status) == 0);

    return (NULL);
}

// Checks that a child forked from a thread does not resolve the clock of that thread as its own.
static void test_fork_from_thread(void)
{
    int ok = 0;
    pthread_t tid;
    assert(pthread_create(&tid, NULL, forking_thread, &ok) == 0);
    assert(pthread_join(tid, NULL) == 0);
    assert(ok);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests that CPU-time clock identifiers name their target thread or process.
void test_pthread_getcpuclockid(void)
{
    fprintf(stderr, "testing pthread_getcpuclockid() ... ");

    // The clock of the calling thread is readable through its identifier.
    clockid_t clock_id = 0;
    assert(pthread_getcpuclockid(pthread_self(), &clock_id) == 0);
    struct timespec ts = {0};
    assert(clock_gettime(clock_id, &ts) == 0);
    assert(clock_getres(clock_id, &ts) == 0);

    // The clock of the main thread is rejected by another thread, rather than read as its own.
    struct child_result result = {0};
    result.main_clock_id = clock_id;
    pthread_t tid;
    assert(pthread_create(&tid, NULL, child, &result) == 0);
    assert(pthread_getcpuclockid(tid, &clock_id) == ENOTSUP);
    assert(pthread_join(tid, NULL) == 0);
    assert(result.main_clock_errno == EINVAL);
    assert(result.own_clock_ok);

    test_fork();
    test_fork_from_thread();

    fprintf(stderr, "passed\n");
}
