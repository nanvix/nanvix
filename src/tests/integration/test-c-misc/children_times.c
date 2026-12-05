/*
 * Copyright(c) The Maintainers of Nanvix.
 * Licensed under the MIT License.
 */

//==================================================================================================
// Imports
//==================================================================================================

#include "common.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/times.h>
#include <sys/types.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Number of nanoseconds in a second.
static const long long NANOSECONDS_PER_SECOND = 1000000000LL;

// CPU time that the child and the grandchild each consume before they terminate (50 ms).
static const long long SPIN_CPU_NS = 50000000LL;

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
    return ((long long)ts.tv_sec * NANOSECONDS_PER_SECOND) + ts.tv_nsec;
}

// Converts a time in nanoseconds into clock ticks, rounding down.
static long long to_ticks(long long ns, long long ticks_per_second)
{
    return ((ns / NANOSECONDS_PER_SECOND) * ticks_per_second) +
           (((ns % NANOSECONDS_PER_SECOND) * ticks_per_second) / NANOSECONDS_PER_SECOND);
}

// Consumes `SPIN_CPU_NS` of CPU time in a descendant, which exits with a failure on timeout.
static void spin(void)
{
    const long long start_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    const long long deadline_ns = read_clock_ns(CLOCK_MONOTONIC) + SPIN_DEADLINE_NS;
    while ((read_clock_ns(CLOCK_PROCESS_CPUTIME_ID) - start_ns) < SPIN_CPU_NS)
    {
        if (read_clock_ns(CLOCK_MONOTONIC) >= deadline_ns)
        {
            _exit(EXIT_FAILURE);
        }
    }
}

// Runs the child: it forks a grandchild, both consume CPU time, and it waits for the grandchild.
static void run_child(void)
{
    const pid_t grandchild = fork();
    if (grandchild < 0)
    {
        _exit(EXIT_FAILURE);
    }
    if (grandchild == 0)
    {
        spin();
        _exit(EXIT_SUCCESS);
    }

    spin();

    int status = 0;
    const int reaped = (waitpid(grandchild, &status, 0) == grandchild) && WIFEXITED(status) &&
                       (WEXITSTATUS(status) == EXIT_SUCCESS);
    _exit(reaped ? EXIT_SUCCESS : EXIT_FAILURE);
}

// Returns the CPU time of the terminated children that the calling process waited for, as
// `times()` reports it, in clock ticks.
static long long children_ticks(void)
{
    struct tms buf;
    assert(times(&buf) != (clock_t)-1);
    assert(buf.tms_cutime >= 0);
    assert(buf.tms_cstime >= 0);
    return (buf.tms_cutime + buf.tms_cstime);
}

// Returns the CPU time of the terminated children that the calling process waited for, as
// `getrusage()` reports it, in microseconds.
static long long children_us(void)
{
    struct rusage ru;
    assert(getrusage(RUSAGE_CHILDREN, &ru) == 0);
    return (((long long)ru.ru_utime.tv_sec + ru.ru_stime.tv_sec) * 1000000LL) +
           ru.ru_utime.tv_usec + ru.ru_stime.tv_usec;
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether the CPU time of the terminated children that a process waits for is accounted.
void test_children_times(void)
{
    fprintf(stderr, "testing CPU time of children ... ");

    const long long ticks_per_second = sysconf(_SC_CLK_TCK);
    assert(ticks_per_second > 0);
    const long long ticks_before = children_ticks();
    const long long us_before = children_us();

    // The child holds the write end of a pipe until it terminates.
    int fds[2] = {-1, -1};
    assert(pipe(fds) == 0);
    const pid_t child = fork();
    assert(child >= 0);
    if (child == 0)
    {
        close(fds[0]);
        run_child();
    }
    assert(close(fds[1]) == 0);

    // The pipe reports end-of-file once the child has terminated. The calling process has not waited
    // for the child yet, so the CPU time of the child is not accounted yet.
    char byte = 0;
    assert(read(fds[0], &byte, 1) == 0);
    assert(close(fds[0]) == 0);
    assert(children_ticks() == ticks_before);
    assert(children_us() == us_before);

    // Waiting for the child accounts its CPU time, and that of the grandchild that it waited for.
    int status = 0;
    assert(waitpid(child, &status, 0) == child);
    assert(WIFEXITED(status));
    assert(WEXITSTATUS(status) == EXIT_SUCCESS);
    assert((children_ticks() - ticks_before) >= to_ticks(2 * SPIN_CPU_NS, ticks_per_second));
    assert((children_us() - us_before) >= ((2 * SPIN_CPU_NS) / 1000));

    fprintf(stderr, "passed\n");
}
