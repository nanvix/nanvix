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
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/time.h>
#include <time.h>

//==================================================================================================
// Constants
//==================================================================================================

// Byte that fills resource usages before each call. It sets the sign bit of every field, and no
// field holds a negative value, so fields that a call leaves unset are caught.
#define POISON 0xa5

// CPU time that the busy loop must consume (10 ms).
static const long long SPIN_CPU_NS = 10000000LL;

// Wall-clock bound for the busy loop (10 s).
static const long long SPIN_DEADLINE_NS = 10000000000LL;

//==================================================================================================
// Private Functions
//==================================================================================================

// Reads a clock and returns its value in nanoseconds.
static long long read_clock_ns(clockid_t clock_id)
{
    struct timespec ts = {0};
    assert(clock_gettime(clock_id, &ts) == 0);
    return ((long long)ts.tv_sec * 1000000000LL) + ts.tv_nsec;
}

// Checks that `tv` is a valid time interval and returns it in microseconds.
static long long check_time(const struct timeval *tv)
{
    assert(tv->tv_sec >= 0);
    assert(tv->tv_usec >= 0);
    assert(tv->tv_usec < 1000000);
    return ((long long)tv->tv_sec * 1000000LL) + tv->tv_usec;
}

// Gets the resources that `who` used with `getrusage()`, checks that every field is set, and
// returns the CPU time that they report, in microseconds.
static long long get_cpu_time_us(int who)
{
    struct rusage ru;
    memset(&ru, POISON, sizeof(ru));

    assert(getrusage(who, &ru) == 0);

    // Counters are never negative.
    const long counters[] = {
        ru.ru_maxrss,
        ru.ru_ixrss,
        ru.ru_idrss,
        ru.ru_isrss,
        ru.ru_minflt,
        ru.ru_majflt,
        ru.ru_nswap,
        ru.ru_inblock,
        ru.ru_oublock,
        ru.ru_msgsnd,
        ru.ru_msgrcv,
        ru.ru_nsignals,
        ru.ru_nvcsw,
        ru.ru_nivcsw,
    };
    for (size_t i = 0; i < (sizeof(counters) / sizeof(counters[0])); i++)
    {
        assert(counters[i] >= 0);
    }

    return (check_time(&ru.ru_utime) + check_time(&ru.ru_stime));
}

// Checks that `getrusage()` fails with `EINVAL` for `who`, which is not a valid set of processes,
// and leaves the resource usage unchanged.
static void check_invalid_who(int who)
{
    struct rusage ru;
    struct rusage poisoned;
    memset(&ru, POISON, sizeof(ru));
    memset(&poisoned, POISON, sizeof(poisoned));

    errno = 0;
    assert(getrusage(who, &ru) == -1);
    assert(errno == EINVAL);
    assert(memcmp(&ru, &poisoned, sizeof(ru)) == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can get resource usage with `getrusage()`.
void test_getrusage(void)
{
    fprintf(stderr, "testing getrusage() ... ");

    // Besides the CPU times, the structure has the counters of 4.4BSD.
    STATIC_ASSERT_SIZE(struct rusage, (2 * sizeof(struct timeval)) + (14 * sizeof(long)));

    // The CPU time of the calling process lies between two readings of its CPU-time clock, once
    // they are truncated to microseconds.
    const long long before_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    const long long self_us = get_cpu_time_us(RUSAGE_SELF);
    const long long after_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    assert(self_us >= (before_ns / 1000));
    assert(self_us <= (after_ns / 1000));

    // Busy work is charged to the calling process.
    const long long deadline_ns = read_clock_ns(CLOCK_MONOTONIC) + SPIN_DEADLINE_NS;
    while ((read_clock_ns(CLOCK_PROCESS_CPUTIME_ID) - after_ns) < SPIN_CPU_NS)
    {
        assert(read_clock_ns(CLOCK_MONOTONIC) < deadline_ns);
    }
    assert((get_cpu_time_us(RUSAGE_SELF) - self_us) >= (SPIN_CPU_NS / 1000));

    // The calling process has not waited for any child, so no CPU time is reported for children.
    assert(get_cpu_time_us(RUSAGE_CHILDREN) == 0);

    // Invalid sets of processes and null pointers are rejected.
    check_invalid_who(-2);
    check_invalid_who(2);
    errno = 0;
    assert(getrusage(RUSAGE_SELF, NULL) == -1);
    assert(errno == EINVAL);

    fprintf(stderr, "passed\n");
}
