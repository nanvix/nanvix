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
#include <string.h>
#include <sys/times.h>
#include <time.h>
#include <unistd.h>

//==================================================================================================
// Constants
//==================================================================================================

// Byte that fills process times before each call. It sets the sign bit of every field, and no
// field holds a negative value, so fields that a call leaves unset are caught.
#define POISON 0xa5

// Number of nanoseconds in a second.
static const long long NANOSECONDS_PER_SECOND = 1000000000LL;

// CPU time that the busy loop must consume (50 ms), which spans several clock ticks.
static const long long SPIN_CPU_NS = 50000000LL;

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
    return ((long long)ts.tv_sec * NANOSECONDS_PER_SECOND) + ts.tv_nsec;
}

// Converts a time in nanoseconds into clock ticks, rounding down.
static long long to_ticks(long long ns, long long ticks_per_second)
{
    return ((ns / NANOSECONDS_PER_SECOND) * ticks_per_second) +
           (((ns % NANOSECONDS_PER_SECOND) * ticks_per_second) / NANOSECONDS_PER_SECOND);
}

// Checks that `times()` set every field of `buf`.
static void check_times(const struct tms *buf)
{
    assert(buf->tms_utime >= 0);
    assert(buf->tms_stime >= 0);

    // The calling process has not waited for any child, so no CPU time is reported for children.
    assert(buf->tms_cutime == 0);
    assert(buf->tms_cstime == 0);
}

//==================================================================================================
// Standalone Functions
//==================================================================================================

// Tests whether we can retrieve process times with `times()`.
void test_times(void)
{
    fprintf(stderr, "testing times() ... ");

    // Times are measured in clock ticks, whose rate is reported at runtime.
    const long long ticks_per_second = sysconf(_SC_CLK_TCK);
    assert(ticks_per_second > 0);

    // The CPU time of the calling process lies between two readings of its CPU-time clock, once
    // they are converted to clock ticks.
    struct tms start;
    memset(&start, POISON, sizeof(start));
    const long long monotonic_before_ns = read_clock_ns(CLOCK_MONOTONIC);
    const long long cpu_before_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    const clock_t start_elapsed = times(&start);
    const long long cpu_after_ns = read_clock_ns(CLOCK_PROCESS_CPUTIME_ID);
    const long long monotonic_after_ns = read_clock_ns(CLOCK_MONOTONIC);
    assert(start_elapsed != (clock_t)-1);
    check_times(&start);
    const long long start_cpu_ticks = start.tms_utime + start.tms_stime;
    assert(start_cpu_ticks >= to_ticks(cpu_before_ns, ticks_per_second));
    assert(start_cpu_ticks <= to_ticks(cpu_after_ns, ticks_per_second));

    // Busy work is charged to the calling process.
    const long long deadline_ns = monotonic_after_ns + SPIN_DEADLINE_NS;
    while ((read_clock_ns(CLOCK_PROCESS_CPUTIME_ID) - cpu_after_ns) < SPIN_CPU_NS)
    {
        assert(read_clock_ns(CLOCK_MONOTONIC) < deadline_ns);
    }
    struct tms end;
    memset(&end, POISON, sizeof(end));
    const long long monotonic_spun_ns = read_clock_ns(CLOCK_MONOTONIC);
    const clock_t end_elapsed = times(&end);
    const long long monotonic_end_ns = read_clock_ns(CLOCK_MONOTONIC);
    assert(end_elapsed != (clock_t)-1);
    check_times(&end);
    assert(end.tms_utime > 0);
    assert(((end.tms_utime + end.tms_stime) - start_cpu_ticks) >=
           to_ticks(SPIN_CPU_NS, ticks_per_second));

    // The return value is the elapsed real time, so it advances with the monotonic clock: by at
    // least the interval between the calls, and by at most the interval around them plus the
    // rounding of each reading.
    assert((end_elapsed - start_elapsed) >=
           to_ticks(monotonic_spun_ns - monotonic_after_ns, ticks_per_second));
    assert((end_elapsed - start_elapsed) <=
           (to_ticks(monotonic_end_ns - monotonic_before_ns, ticks_per_second) + 1));

    // A null buffer is accepted, and the elapsed real time never goes backwards.
    const clock_t null_elapsed = times(NULL);
    assert(null_elapsed != (clock_t)-1);
    assert(null_elapsed >= end_elapsed);

    fprintf(stderr, "passed\n");
}
