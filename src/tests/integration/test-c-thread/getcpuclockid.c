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
// Constants
//==================================================================================================

// CPU time that each busy loop must consume (20 ms).
static const long long SPIN_CPU_NS = 20000000LL;

// Wall-clock bound for each busy loop (10 s).
static const long long SPIN_DEADLINE_NS = 10000000000LL;

//==================================================================================================
// Private Functions
//==================================================================================================

// Reads a clock and returns its value in nanoseconds.
static long long read_clock_ns(clockid_t clock_id)
{
    struct timespec ts = {0};
    assert(clock_gettime(clock_id, &ts) == 0);
    assert(ts.tv_nsec >= 0);
    assert(ts.tv_nsec < 1000000000);
    return ((long long)ts.tv_sec * 1000000000LL) + ts.tv_nsec;
}

// Spins until the calling thread consumes `SPIN_CPU_NS` of CPU time.
static void spin(void)
{
    long long start_ns = read_clock_ns(CLOCK_THREAD_CPUTIME_ID);
    long long deadline_ns = read_clock_ns(CLOCK_MONOTONIC) + SPIN_DEADLINE_NS;
    while ((read_clock_ns(CLOCK_THREAD_CPUTIME_ID) - start_ns) < SPIN_CPU_NS)
    {
        assert(read_clock_ns(CLOCK_MONOTONIC) < deadline_ns);
    }
}

// CPU and wall-clock times observed by the child thread.
struct child_times
{
    clockid_t main_clock_id;
    int main_clock_errno;
    long long initial_ns;
    long long initial_monotonic_ns;
    long long final_ns;
};

// Child thread: checks that its clock starts afresh and then burns CPU time.
static void *child(void *arg)
{
    struct child_times *times = (struct child_times *)arg;

    // The clock of the main thread is not readable from here, rather than reading this thread.
    struct timespec ts = {0};
    errno = 0;
    assert(clock_gettime(times->main_clock_id, &ts) == -1);
    times->main_clock_errno = errno;

    clockid_t clock_id = 0;
    assert(pthread_getcpuclockid(pthread_self(), &clock_id) == 0);
    assert(clock_id != times->main_clock_id);

    times->initial_ns = read_clock_ns(clock_id);
    times->initial_monotonic_ns = read_clock_ns(CLOCK_MONOTONIC);
    spin();
    times->final_ns = read_clock_ns(clock_id);

    return (NULL);
}

// Checks that the CPU-time clock of a process is not readable by its forked child.
static void test_fork(void)
{
    clockid_t parent_clock_id = 0;
    assert(clock_getcpuclockid(0, &parent_clock_id) == 0);
    assert(read_clock_ns(parent_clock_id) >= SPIN_CPU_NS);

    pid_t pid = fork();
    assert(pid >= 0);
    if (pid == 0)
    {
        struct timespec ts = {0};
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

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests per-thread CPU-time clocks and their aggregation into the process CPU-time clock.
void test_pthread_getcpuclockid(void)
{
    fprintf(stderr, "testing pthread_getcpuclockid() ... ");

    clockid_t clock_id = 0;
    assert(pthread_getcpuclockid(pthread_self(), &clock_id) == 0);

    // Make the main thread consume CPU time, so that a fresh thread clock is distinguishable.
    spin();
    assert(read_clock_ns(clock_id) >= SPIN_CPU_NS);

    long long process_before_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    long long main_before_ns = read_clock_ns(CLOCK_THREAD_CPUTIME_ID);

    struct child_times times = {0};
    times.main_clock_id = clock_id;
    pthread_t tid;
    long long create_monotonic_ns = read_clock_ns(CLOCK_MONOTONIC);
    assert(pthread_create(&tid, NULL, child, &times) == 0);
    assert(pthread_getcpuclockid(tid, &clock_id) == ENOTSUP);
    assert(pthread_join(tid, NULL) == 0);

    long long main_after_ns = read_clock_ns(CLOCK_THREAD_CPUTIME_ID);
    long long process_after_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);

    // The clock of the main thread was rejected by the child thread.
    assert(times.main_clock_errno == EINVAL);

    // The child clock started at zero rather than at the CPU time of the main thread: it cannot
    // exceed the wall-clock time elapsed since the child was created, whereas an inherited clock
    // would also include the CPU time that the main thread consumed beforehand.
    assert(times.initial_ns <= (times.initial_monotonic_ns - create_monotonic_ns));
    assert(times.final_ns >= (times.initial_ns + SPIN_CPU_NS));

    // The process clock includes the CPU time of the joined child and of the main thread.
    assert((process_after_ns - process_before_ns) >=
           (times.final_ns + (main_after_ns - main_before_ns)));

    test_fork();

    fprintf(stderr, "passed\n");
}
